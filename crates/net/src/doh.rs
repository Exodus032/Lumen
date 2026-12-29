//! Secure DNS: looking up names over HTTPS (RFC 8484) at a server the user
//! chose.

use std::collections::HashMap;
use std::io::{self, Read};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, UdpSocket};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use lumen_common::dns::{self, Lookup};
use lumen_common::net::{Destination, Method};
use lumen_common::{Error, Result, Url};

use crate::route::Routes;
use crate::{Exchange, NetFetcher, tcp};

const A: u16 = 1;
const AAAA: u16 = 28;
/// Longest answer.
const MAX_ANSWER: u64 = 64 << 10;
/// How long the server has for one.
const PATIENCE: Duration = Duration::from_secs(5);
/// Bounds of how long an answer is kept.
const KEPT: (u32, u32) = (30, 3600);
/// Names remembered at most.
const MAX_NAMES: usize = 1024;
/// How long Windows is asked instead after the server failed.
const RESTED: Duration = Duration::from_secs(60);

/// Looks names up at a DNS server over HTTPS.
struct SecureDns(Arc<Inner>);

struct Inner {
    /// A URL, perhaps with `{?dns}` (then asked by `GET`).
    url: Url,
    get: bool,
    /// The user wants no other way than this one.
    strict: bool,
    fetcher: NetFetcher,
    known: Mutex<HashMap<String, (Vec<IpAddr>, Instant)>>,
    failed: Mutex<Option<Instant>>,
    hosts: Mutex<Hosts>,
}

/// Have names looked up at `template` (`https://…/dns-query`, perhaps with
/// `{?dns}`). `strict`: never by Windows if that fails.
pub fn use_secure_dns(template: &str, strict: bool) -> Result<()> {
    dns::install(Some(Arc::new(SecureDns(Arc::new(Inner::new(
        template,
        strict,
        NetFetcher::with_tcp(Arc::new(tcp::Tcp::new()), Routes::default()),
    )?)))));
    Ok(())
}

/// Whether `template` is one [`use_secure_dns`] takes.
pub fn secure_dns_address(template: &str) -> Option<(Url, bool)> {
    let template = template.trim();
    let get = template.contains("{?dns}");
    let plain = template.replace("{?dns}", "");
    let url = Url::parse(&plain).ok()?;
    let good = url.scheme() == "https" && url.host_str().is_some() && !plain.contains('{');
    good.then_some((url, get))
}

impl Inner {
    fn new(template: &str, strict: bool, fetcher: NetFetcher) -> Result<Inner> {
        let (url, get) = secure_dns_address(template)
            .ok_or_else(|| Error::Other(format!("not a DNS server: {template}")))?;
        Ok(Inner {
            url,
            get,
            strict,
            fetcher,
            known: Mutex::default(),
            failed: Mutex::default(),
            hosts: Mutex::default(),
        })
    }

    fn ask(&self, host: &str, kind: u16) -> Result<(Vec<IpAddr>, u32)> {
        let question = question(host, kind).ok_or(Error::Decode("not a host name".into()))?;
        let mut url = self.url.clone();
        if self.get {
            url.set_query(Some(&format!("dns={}", base64url(&question))));
        }
        let mut headers = vec![("accept".to_owned(), "application/dns-message".to_owned())];
        if !self.get {
            headers.push((
                "content-type".to_owned(),
                "application/dns-message".to_owned(),
            ));
        }
        let mut hop = self.fetcher.send(
            &Exchange {
                url: &url,
                method: if self.get { Method::Get } else { Method::Post },
                body: (!self.get).then_some(&question[..]),
                headers,
                destination: Destination::Other,
                anonymous: true,
                unbounded: false,
                partition: "",
            },
            false,
        )?;
        if hop.status != 200 {
            return Err(Error::Status(hop.status));
        }
        let mut answer = Vec::new();
        hop.reader(MAX_ANSWER)
            .read_to_end(&mut answer)
            .map_err(|e| Error::Network(e.to_string()))?;
        addresses(&answer, kind).ok_or_else(|| Error::Decode("damaged DNS answer".to_owned()))
    }

    /// Asks for all the addresses of `host`.
    fn look(self: &Arc<Inner>, host: &str) -> Result<(Vec<IpAddr>, u32)> {
        let (sender, answers) = std::sync::mpsc::channel();
        let six = UdpSocket::bind("[::]:0").is_ok_and(|s| s.connect("[2001:db8::1]:9").is_ok());
        let kinds: &[u16] = if six { &[AAAA, A] } else { &[A] };
        for (i, &kind) in kinds.iter().enumerate() {
            let (who, host, sender) = (Arc::clone(self), host.to_owned(), sender.clone());
            std::thread::Builder::new()
                .name("lumen-dns".to_owned())
                .stack_size(512 << 10)
                .spawn(move || {
                    let _ = sender.send((i, who.ask(&host, kind)));
                })
                .map_err(|e| Error::Other(e.to_string()))?;
        }
        drop(sender);
        let until = Instant::now() + PATIENCE;
        let mut found = [const { Vec::new() }; 2];
        let (mut kept, mut answered, mut error) = (KEPT.1, false, Error::Timeout);
        while let Ok((i, answer)) =
            answers.recv_timeout(until.saturating_duration_since(Instant::now()))
        {
            match answer {
                Ok((ips, ttl)) => {
                    (found[i], answered) = (ips, true);
                    kept = kept.min(ttl);
                }
                Err(e) => error = e,
            }
        }
        match answered {
            true => Ok((found.concat(), kept)),
            false => Err(error),
        }
    }
}

impl Lookup for SecureDns {
    fn lookup(&self, host: &str) -> io::Result<Vec<IpAddr>> {
        let by_windows = |host: &str| -> io::Result<Vec<IpAddr>> {
            Ok(dns::system(host, 0)?.iter().map(|a| a.ip()).collect())
        };
        let inner = &self.0;
        let name = host.trim_end_matches('.').to_ascii_lowercase();
        // Names of this computer and this network, and the server's own.
        let near = !name.contains('.')
            || [".localhost", ".local", ".internal", ".home.arpa"]
                .iter()
                .any(|end| name.ends_with(end));
        if near || inner.url.host_str() == Some(&name) {
            return by_windows(host);
        }
        let lock = |hosts: &Mutex<Hosts>| {
            let mut hosts = hosts.lock().unwrap_or_else(PoisonError::into_inner);
            hosts.of(&name)
        };
        let listed = lock(&inner.hosts);
        if !listed.is_empty() {
            return Ok(listed);
        }
        let known = || inner.known.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((ips, until)) = known().get(&name)
            && *until > Instant::now()
        {
            return if ips.is_empty() {
                Err(dns::not_found())
            } else {
                Ok(ips.clone())
            };
        }
        let failed = || inner.failed.lock().unwrap_or_else(PoisonError::into_inner);
        if !inner.strict && failed().is_some_and(|at| at.elapsed() < RESTED) {
            return by_windows(host);
        }
        match inner.look(&name) {
            Ok((ips, ttl)) => {
                let until = Instant::now() + Duration::from_secs(ttl.clamp(KEPT.0, KEPT.1).into());
                let mut known = known();
                if known.len() >= MAX_NAMES {
                    known.clear();
                }
                known.insert(name, (ips.clone(), until));
                if ips.is_empty() {
                    Err(dns::not_found())
                } else {
                    Ok(ips)
                }
            }
            Err(e) => {
                eprintln!("lumen: secure DNS: {e}");
                if inner.strict {
                    return Err(dns::not_found());
                }
                *failed() = Some(Instant::now());
                by_windows(host)
            }
        }
    }
}

/// The `hosts` file of Windows.
#[derive(Default)]
struct Hosts {
    names: HashMap<String, Vec<IpAddr>>,
    read: Option<SystemTime>,
}

impl Hosts {
    fn of(&mut self, name: &str) -> Vec<IpAddr> {
        let path = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_default())
            .join(r"System32\drivers\etc\hosts");
        let changed = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
        if changed != self.read {
            self.read = changed;
            let text = std::fs::read(&path).unwrap_or_default();
            self.names = Hosts::parse(&String::from_utf8_lossy(&text));
        }
        self.names.get(name).cloned().unwrap_or_default()
    }

    fn parse(text: &str) -> HashMap<String, Vec<IpAddr>> {
        let mut names: HashMap<String, Vec<IpAddr>> = HashMap::new();
        for line in text.lines() {
            let line = line.split('#').next().unwrap_or_default();
            let mut words = line.split_whitespace();
            let Some(ip) = words.next().and_then(|ip| ip.parse().ok()) else {
                continue;
            };
            for name in words {
                names.entry(name.to_ascii_lowercase()).or_default().push(ip);
            }
        }
        names
    }
}

fn base64url(data: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let bits =
            chunk.iter().fold(0u32, |bits, &b| bits << 8 | u32::from(b)) << (8 * (3 - chunk.len()));
        for i in 0..=chunk.len() {
            out.push(DIGITS[(bits >> (18 - 6 * i)) as usize & 63] as char);
        }
    }
    out
}

/// The query for the addresses of `kind` of `host`.
fn question(host: &str, kind: u16) -> Option<Vec<u8>> {
    if host.len() > 253 {
        return None;
    }
    // (Id 0, so that answers can be cached on the way; recursion desired.)
    let mut out = vec![0, 0, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0];
    for label in host.split('.') {
        if label.is_empty() || label.len() > 63 {
            return None;
        }
        out.push(label.len() as u8);
        out.extend_from_slice(label.as_bytes());
    }
    out.push(0);
    out.extend_from_slice(&kind.to_be_bytes());
    out.extend_from_slice(&[0, 1]);
    Some(out)
}

/// Where the name at `at` ends.
fn skip_name(answer: &[u8], mut at: usize) -> Option<usize> {
    loop {
        match *answer.get(at)? {
            0 => return Some(at + 1),
            len if len & 0xc0 == 0xc0 => return Some(at + 2),
            len if len & 0xc0 == 0 => at += 1 + usize::from(len),
            _ => return None,
        }
    }
}

/// The addresses of `kind` in `answer` and for how many seconds they hold;
/// none when there is no such name. `None`: damaged, or the server failed.
fn addresses(answer: &[u8], kind: u16) -> Option<(Vec<IpAddr>, u32)> {
    let number = |at: usize| {
        let bytes = answer.get(at..at + 2)?;
        Some(u16::from_be_bytes([bytes[0], bytes[1]]))
    };
    let flags = number(2)?;
    // (An answer; 0: fine, 3: no such name.)
    if flags & 0x8000 == 0 || !matches!(flags & 15, 0 | 3) {
        return None;
    }
    let (questions, answers) = (number(4)?, number(6)?);
    let mut at = 12;
    for _ in 0..questions {
        at = skip_name(answer, at)? + 4;
    }
    let (mut ips, mut ttl) = (Vec::new(), if answers == 0 { KEPT.0 } else { KEPT.1 });
    for _ in 0..answers {
        at = skip_name(answer, at)?;
        let held = u32::from(number(at + 4)?) << 16 | u32::from(number(at + 6)?);
        let len = usize::from(number(at + 8)?);
        let data = answer.get(at + 10..at + 10 + len)?;
        ttl = ttl.min(held);
        if number(at)? == kind && number(at + 2)? == 1 {
            ips.push(match kind {
                A => IpAddr::from(Ipv4Addr::from(<[u8; 4]>::try_from(data).ok()?)),
                _ => IpAddr::from(Ipv6Addr::from(<[u8; 16]>::try_from(data).ok()?)),
            });
        }
        at += 10 + len;
    }
    Some((ips, ttl))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_are_read() {
        // The example of RFC 8484 §4.1.1.
        let asked = question("www.example.com", A).unwrap();
        assert_eq!(
            base64url(&asked),
            "AAABAAABAAAAAAAAA3d3dwdleGFtcGxlA2NvbQAAAQAB"
        );
        let mut answer = asked.clone();
        answer[2..8].copy_from_slice(&[0x81, 0x80, 0, 1, 0, 2]);
        // An alias, then the address.
        answer.extend_from_slice(&[0xc0, 12, 0, 5, 0, 1, 0, 0, 0, 90, 0, 2, 0xc0, 16]);
        answer.extend_from_slice(&[0xc0, 16, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 192, 0, 2, 7]);
        let ip: IpAddr = "192.0.2.7".parse().unwrap();
        assert_eq!(addresses(&answer, A), Some((vec![ip], 60)));
        assert_eq!(addresses(&answer, AAAA), Some((vec![], 60)));
        for end in 0..answer.len() {
            assert_eq!(addresses(&answer[..end], A), None, "{end}");
        }
        answer[3] = 0x83;
        answer.truncate(asked.len());
        answer[7] = 0;
        assert_eq!(
            addresses(&answer, A),
            Some((vec![], KEPT.0)),
            "no such name"
        );
        answer[3] = 0x82;
        assert_eq!(addresses(&answer, A), None, "the server failed");
        assert_eq!(question("a..b", A), None);
    }

    #[test]
    fn servers_are_https_addresses() {
        let of = |s: &str| secure_dns_address(s).map(|(url, get)| (url.to_string(), get));
        assert_eq!(
            of(" https://dns.example/q{?dns} "),
            Some(("https://dns.example/q".to_owned(), true))
        );
        assert_eq!(of("http://dns.example/q"), None);
        assert_eq!(of("https://dns.example/{q}"), None);
        assert_eq!(of("dns.example"), None);
    }

    #[test]
    fn the_hosts_file_comes_first() {
        let hosts = Hosts::parse("# x\n10.1.1.1 A.test b.test # c.test\n::1\tb.test\n");
        assert_eq!(hosts["b.test"].len(), 2);
        assert!(hosts.contains_key("a.test") && !hosts.contains_key("c.test"));
    }
}
