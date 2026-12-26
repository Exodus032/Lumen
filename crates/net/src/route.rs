//! The way to a server: directly or through a proxy, by the rules of the user
//! or of a setup script.

use std::net::IpAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use lumen_common::net::{Destination, Fetcher, Request};
use lumen_common::proxy_script::{Compile, ProxyScript};
use lumen_common::{Error, Result, Url};
use ureq::{Proxy, ProxyProtocol};

use crate::{NetFetcher, tcp};

/// How long a proxy that did not answer is tried last.
const AVOIDED: Duration = Duration::from_secs(300);
/// When a setup script that could not be loaded is tried again.
const SCRIPT_RETRY: Duration = Duration::from_secs(60);
/// Longest setup script.
const MAX_SCRIPT: usize = 1 << 20;

#[derive(Default)]
pub(crate) struct Routes {
    kind: Kind,
    /// Proxies that did not answer, and since when.
    avoided: Mutex<Vec<(Proxy, Instant)>>,
}

#[derive(Default)]
enum Kind {
    #[default]
    Direct,
    Fixed {
        proxy: Proxy,
        bypass: Bypass,
    },
    Script {
        address: Url,
        compile: Compile,
        loaded: Mutex<Option<Loaded>>,
    },
}

/// A setup script, or that there is none, and since when.
type Loaded = (Option<Arc<dyn ProxyScript>>, Instant);

impl From<Option<Proxy>> for Routes {
    fn from(proxy: Option<Proxy>) -> Routes {
        Routes {
            kind: proxy.map_or(Kind::Direct, |proxy| Kind::Fixed {
                proxy,
                // (`NO_PROXY` says all there is to say.)
                bypass: Bypass(vec![Rule::Loopback]),
            }),
            avoided: Mutex::default(),
        }
    }
}

impl Routes {
    pub(crate) fn fixed(server: &str, bypass: &str) -> Result<Routes> {
        let kind = Kind::Fixed {
            proxy: proxy_at(server)?,
            bypass: Bypass::parse(bypass),
        };
        Ok(Routes {
            kind,
            avoided: Mutex::default(),
        })
    }

    pub(crate) fn script(address: Url, compile: Compile) -> Routes {
        Routes {
            kind: Kind::Script {
                address,
                compile,
                loaded: Mutex::default(),
            },
            avoided: Mutex::default(),
        }
    }

    pub(crate) fn always_direct(&self) -> bool {
        matches!(self.kind, Kind::Direct)
    }

    /// The ways to `url`, the one to try first in front (at least one;
    /// `None`: directly).
    pub(crate) fn of(&self, url: &Url) -> Vec<Option<Proxy>> {
        match &self.kind {
            Kind::Direct => vec![None],
            Kind::Fixed { proxy, bypass } => {
                let direct = bypass.matches(url)
                    || url
                        .as_str()
                        .parse()
                        .is_ok_and(|uri| proxy.is_no_proxy(&uri));
                vec![(!direct).then(|| proxy.clone())]
            }
            Kind::Script {
                address,
                compile,
                loaded,
            } => {
                if is_loopback(url) {
                    return vec![None];
                }
                let script = {
                    let mut loaded = loaded.lock().unwrap_or_else(PoisonError::into_inner);
                    let current = loaded
                        .as_ref()
                        .is_some_and(|(s, at)| s.is_some() || at.elapsed() < SCRIPT_RETRY);
                    if !current {
                        *loaded = Some((load(address, *compile), Instant::now()));
                    }
                    loaded.as_ref().and_then(|(s, _)| s.clone())
                };
                let host = url.host_str().unwrap_or_default();
                let host = host.trim_start_matches('[').trim_end_matches(']');
                let answer = script.and_then(|s| s.find(&told(url), host));
                let mut ways = answer.map_or_else(|| vec![None], |a| parse_answer(&a));
                let mut avoided = self.avoided.lock().unwrap_or_else(PoisonError::into_inner);
                avoided.retain(|(_, at)| at.elapsed() < AVOIDED);
                ways.sort_by_key(|way| avoided.iter().any(|(p, _)| Some(p) == way.as_ref()));
                ways
            }
        }
    }

    pub(crate) fn first(&self, url: &Url) -> Option<Proxy> {
        self.of(url).into_iter().next().flatten()
    }

    /// `proxy` did not answer.
    pub(crate) fn avoid(&self, proxy: Proxy) {
        let mut avoided = self.avoided.lock().unwrap_or_else(PoisonError::into_inner);
        avoided.retain(|(p, _)| *p != proxy);
        avoided.push((proxy, Instant::now()));
    }
}

fn load(address: &Url, compile: Compile) -> Option<Arc<dyn ProxyScript>> {
    let direct = NetFetcher::with_tcp(Arc::new(tcp::Tcp::new()), Routes::default());
    let source = direct
        .fetch(&Request::from_browser(address.clone(), Destination::Other))
        .and_then(|r| match r.status {
            200 if r.body.len() <= MAX_SCRIPT => Ok(r.body),
            200 => Err(Error::TooLarge),
            status => Err(Error::Status(status)),
        });
    match source {
        Ok(body) => {
            let script = compile(&String::from_utf8_lossy(&body));
            if script.is_none() {
                eprintln!("lumen: proxy: the setup script {address} is damaged");
            }
            script
        }
        Err(e) => {
            eprintln!("lumen: proxy: no setup script at {address}: {e}");
            None
        }
    }
}

/// What a setup script hears of `url`: no names and passwords, and of secure
/// ones only the server.
fn told(url: &Url) -> String {
    let mut url = url.clone();
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_fragment(None);
    if matches!(url.scheme(), "https" | "wss") {
        url.set_path("/");
        url.set_query(None);
    }
    url.into()
}

/// The ways of a setup script's answer; those it does not name properly are
/// left out.
fn parse_answer(answer: &str) -> Vec<Option<Proxy>> {
    let way = |entry: &str| {
        let entry = entry.trim();
        let (kind, server) = entry.split_once(char::is_whitespace).unwrap_or((entry, ""));
        let scheme = match kind.to_ascii_uppercase().as_str() {
            "DIRECT" => return Some(None),
            "PROXY" | "HTTP" => "http",
            "HTTPS" => "https",
            "SOCKS" | "SOCKS4" => "socks4",
            "SOCKS5" => "socks5",
            _ => return None,
        };
        proxy_at(&format!("{scheme}://{}", server.trim()))
            .ok()
            .map(Some)
    };
    let ways: Vec<Option<Proxy>> = answer.split(';').filter_map(way).collect();
    if ways.is_empty() { vec![None] } else { ways }
}

/// The proxy at `server` (`http://host:port`, `https:`, `socks4:`, `socks4a:`,
/// `socks5:`, perhaps with a name and password).
fn proxy_at(server: &str) -> Result<Proxy> {
    let bad = |e: &dyn std::fmt::Display| Error::Other(format!("not a proxy: {e}"));
    let url = Url::parse(server).map_err(|e| bad(&e))?;
    let (protocol, usual_port) = match url.scheme() {
        "http" => (ProxyProtocol::Http, 80),
        "https" => (ProxyProtocol::Https, 443),
        "socks4" => (ProxyProtocol::Socks4, 1080),
        "socks4a" => (ProxyProtocol::Socks4A, 1080),
        // (It finds the hosts itself, as in Chrome.)
        "socks5" => (ProxyProtocol::Socks5h, 1080),
        other => return Err(bad(&other)),
    };
    let host = url
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| bad(&"no host"))?;
    let mut proxy = Proxy::builder(protocol)
        .host(host)
        .port(url.port().unwrap_or(usual_port));
    if !url.username().is_empty() {
        let plain = |s: &str| {
            let bytes = lumen_common::net::percent_decode(s.as_bytes());
            String::from_utf8_lossy(&bytes).into_owned()
        };
        proxy = proxy.username(&plain(url.username()));
        if let Some(password) = url.password() {
            proxy = proxy.password(&plain(password));
        }
    }
    proxy.build().map_err(|e| bad(&e))
}

fn address_of(host: &str) -> Option<IpAddr> {
    host.trim_start_matches('[')
        .trim_end_matches(']')
        .parse()
        .ok()
}

/// This computer, or another on the same cable: never through a proxy.
fn is_loopback(url: &Url) -> bool {
    let host = url.host_str().unwrap_or_default().trim_end_matches('.');
    match address_of(host) {
        Some(IpAddr::V4(ip)) => ip.is_loopback() || ip.is_link_local(),
        Some(IpAddr::V6(ip)) => ip.is_loopback() || ip.is_unicast_link_local(),
        None => host == "localhost" || host.ends_with(".localhost"),
    }
}

/// Whom to reach without the proxy, as Windows writes it down.
#[derive(Default)]
struct Bypass(Vec<Rule>);

enum Rule {
    /// `<local>`: names without a dot.
    Plain,
    /// `<-loopback>`: this computer too goes through the proxy.
    Loopback,
    /// `10.0.0.0/8`
    Net(IpAddr, u8),
    /// `*.corp.example`, `https://10.*:8443`
    Host {
        scheme: Option<String>,
        pattern: String,
        port: Option<u16>,
    },
}

impl Bypass {
    fn parse(list: &str) -> Bypass {
        let rules = list.split([';', ',']).flat_map(str::split_whitespace);
        Bypass(rules.map(Rule::parse).collect())
    }

    fn matches(&self, url: &Url) -> bool {
        let host = url.host_str().unwrap_or_default();
        let ip = address_of(host);
        let own = !self.0.iter().any(|r| matches!(r, Rule::Loopback));
        own && is_loopback(url)
            || self.0.iter().any(|rule| match rule {
                Rule::Loopback => false,
                Rule::Plain => ip.is_none() && !host.contains('.'),
                Rule::Net(net, bits) => ip.is_some_and(|ip| in_net(ip, *net, *bits)),
                Rule::Host {
                    scheme,
                    pattern,
                    port,
                } => {
                    scheme.as_ref().is_none_or(|s| s == url.scheme())
                        && port.is_none_or(|p| Some(p) == url.port_or_known_default())
                        && glob(pattern.as_bytes(), host.as_bytes())
                }
            })
    }
}

impl Rule {
    fn parse(rule: &str) -> Rule {
        let rule = rule.to_ascii_lowercase();
        match rule.as_str() {
            "<local>" => return Rule::Plain,
            "<-loopback>" => return Rule::Loopback,
            _ => {}
        }
        if let Some((net, bits)) = rule.split_once('/')
            && let (Some(net), Ok(bits)) = (address_of(net), bits.parse::<u8>())
        {
            return Rule::Net(net, bits);
        }
        let (scheme, rest) = match rule.split_once("://") {
            Some((scheme, rest)) => (Some(scheme.to_owned()), rest),
            None => (None, rule.as_str()),
        };
        // (Not the last part of an IPv6 address.)
        let (host, port) = match rest.rsplit_once(':') {
            Some((host, port)) if !host.contains(':') || host.ends_with(']') => {
                match port.parse() {
                    Ok(port) => (host, Some(port)),
                    Err(_) => (rest, None),
                }
            }
            _ => (rest, None),
        };
        let pattern = match host.strip_prefix('.') {
            Some(domain) => format!("*.{domain}"),
            None => host.to_owned(),
        };
        Rule::Host {
            scheme,
            pattern,
            port,
        }
    }
}

fn in_net(ip: IpAddr, net: IpAddr, bits: u8) -> bool {
    let shift = |width: u32| width.saturating_sub(bits.into());
    match (ip, net) {
        (IpAddr::V4(a), IpAddr::V4(b)) => {
            let (a, b) = (a.to_bits(), b.to_bits());
            a.checked_shr(shift(32)) == b.checked_shr(shift(32))
        }
        (IpAddr::V6(a), IpAddr::V6(b)) => {
            let (a, b) = (a.to_bits(), b.to_bits());
            a.checked_shr(shift(128)) == b.checked_shr(shift(128))
        }
        _ => false,
    }
}

/// Whether `text` is as `pattern` says, whose `*` stand for anything.
fn glob(pattern: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t) = (0, 0);
    // (Where the last star was, and what it stood for so far.)
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        if pattern.get(p) == Some(&b'*') {
            star = Some((p, t));
            p += 1;
        } else if pattern.get(p) == Some(&text[t]) {
            (p, t) = (p + 1, t + 1);
        } else if let Some((at, taken)) = star {
            star = Some((at, taken + 1));
            (p, t) = (at + 1, taken + 1);
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&c| c == b'*')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn direct(rules: &str, url: &str) -> bool {
        Bypass::parse(rules).matches(&Url::parse(url).unwrap())
    }

    #[test]
    fn windows_rules_name_who_is_reached_directly() {
        let rules = "<local>;*.corp.example;.dept.example, 10.0.0.0/8 192.168.*;https://s.example;p.example:8080";
        for url in [
            "http://intranet/",
            "http://a.b.corp.example/",
            "https://x.dept.example/",
            "http://10.200.3.4/",
            "http://192.168.7.7:81/",
            "https://s.example/",
            "http://p.example:8080/",
            "http://localhost:9/",
            "http://127.3.2.1/",
            "http://[::1]/",
        ] {
            assert!(direct(rules, url), "{url}");
        }
        for url in [
            "http://corp.example/",
            "http://11.0.0.1/",
            "http://s.example/",
            "http://p.example/",
            "http://a.test/",
        ] {
            assert!(!direct(rules, url), "{url}");
        }
        assert!(!direct("<-loopback>", "http://localhost/"));
        assert!(direct("*", "http://a.test/") && !direct("", "http://intranet/"));
        assert!(direct("0.0.0.0/0", "http://8.8.8.8/"));
    }

    #[test]
    fn answers_of_scripts_are_read_in_order() {
        let ways = parse_answer("PROXY a.test:3128; nonsense; SOCKS5 b.test ;DIRECT");
        let of = |w: &Option<Proxy>| w.as_ref().map(|p| (p.host().to_owned(), p.port()));
        assert_eq!(
            ways.iter().map(of).collect::<Vec<_>>(),
            [
                Some(("a.test".to_owned(), 3128)),
                Some(("b.test".to_owned(), 1080)),
                None
            ]
        );
        assert_eq!(parse_answer(""), [None]);
    }

    #[test]
    fn scripts_hear_only_the_server_of_secure_addresses() {
        let of = |u: &str| told(&Url::parse(u).unwrap());
        assert_eq!(of("https://u:p@a.test/x?y#z"), "https://a.test/");
        assert_eq!(of("http://u:p@a.test/x?y#z"), "http://a.test/x?y");
    }
}
