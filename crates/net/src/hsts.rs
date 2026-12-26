//! Sites that want to be visited over HTTPS only (`Strict-Transport-Security`,
//! RFC 6797). As in Chrome only the documents of tabs are sent there by it:
//! which hosts are known would tell a page's subresources who the user is.

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use lumen_common::Url;

/// Hosts remembered.
const MAX_HOSTS: usize = 2000;

#[derive(Debug, Default)]
pub(crate) struct Hsts {
    /// Host → until when (Unix seconds), and whether for its subdomains too.
    hosts: HashMap<String, (u64, bool)>,
    path: Option<PathBuf>,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// `max-age` and `includeSubDomains` of a header; `None`: it is not valid.
fn parse(header: &str) -> Option<(u64, bool)> {
    let mut max_age = None;
    let mut subdomains = false;
    for part in header.split(';').map(str::trim).filter(|p| !p.is_empty()) {
        let (name, value) = part.split_once('=').unwrap_or((part, ""));
        if name.trim().eq_ignore_ascii_case("max-age") {
            if max_age.is_some() {
                return None;
            }
            let digits = value.trim().trim_matches('"');
            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            max_age = Some(digits.parse().unwrap_or(u64::MAX));
        } else if name.trim().eq_ignore_ascii_case("includesubdomains") {
            subdomains = true;
        }
    }
    Some((max_age?, subdomains))
}

impl Hsts {
    /// The hosts written down at `path`.
    pub fn load(path: PathBuf) -> Hsts {
        let mut hsts = Hsts::default();
        for line in std::fs::read_to_string(&path).unwrap_or_default().lines() {
            let mut cols = line.split('\t');
            if let (Some(host), Some(until), Some(sub)) = (cols.next(), cols.next(), cols.next())
                && let Ok(until) = until.parse::<u64>()
                && until > now()
                && hsts.hosts.len() < MAX_HOSTS
            {
                hsts.hosts.insert(host.to_owned(), (until, sub == "1"));
            }
        }
        hsts.path = Some(path);
        hsts
    }

    fn save(&self) {
        let Some(path) = &self.path else { return };
        let mut text = String::new();
        for (host, (until, sub)) in &self.hosts {
            text.push_str(&format!("{host}\t{until}\t{}\n", u8::from(*sub)));
        }
        write_file(path, &text);
    }

    /// The header came from `url` over a connection without a fault.
    pub fn learn(&mut self, url: &Url, header: &str) {
        let Some(host) = url
            .host_str()
            .filter(|h| url.scheme() == "https" && !is_ip(h))
        else {
            return;
        };
        let Some((max_age, sub)) = parse(header) else {
            return;
        };
        if max_age == 0 {
            if self.hosts.remove(host).is_some() {
                self.save();
            }
            return;
        }
        let until = now().saturating_add(max_age);
        let known = self.hosts.get(host);
        // (Every answer renews it: a day more is no reason to write.)
        if known.is_some_and(|k| k.1 == sub && k.0.abs_diff(until) < 86_400) {
            return;
        }
        if known.is_none() && self.hosts.len() >= MAX_HOSTS {
            let first = self.hosts.iter().min_by_key(|(_, v)| v.0);
            if let Some(host) = first.map(|(k, _)| k.clone()) {
                self.hosts.remove(&host);
            }
        }
        self.hosts.insert(host.to_owned(), (until, sub));
        self.save();
    }

    /// Whether `host` wants HTTPS only.
    pub fn applies(&self, host: &str) -> bool {
        let mut name = host;
        loop {
            if let Some((until, sub)) = self.hosts.get(name)
                && *until > now()
                && (*sub || name.len() == host.len())
            {
                return true;
            }
            match name.split_once('.') {
                Some((_, parent)) => name = parent,
                None => return false,
            }
        }
    }

    /// `url` over HTTPS, if its host wants that.
    pub fn upgrade(&self, url: &Url) -> Option<Url> {
        if url.scheme() != "http" || !self.applies(url.host_str()?) {
            return None;
        }
        let mut url = url.clone();
        url.set_scheme("https").ok()?;
        Some(url)
    }

    pub fn clear(&mut self) {
        self.hosts.clear();
        self.save();
    }
}

fn is_ip(host: &str) -> bool {
    host.starts_with('[') || host.parse::<IpAddr>().is_ok()
}

/// Replaces the file at `path`.
pub(crate) fn write_file(path: &Path, text: &str) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = path.with_extension("tsv.tmp");
    if std::fs::write(&tmp, text).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn hosts_are_upgraded_as_they_ask() {
        let dir = std::env::temp_dir().join(format!("lumen-hsts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("hsts.tsv");
        let mut hsts = Hsts::load(path.clone());
        hsts.learn(&u("https://a.test/"), "max-age=1000; includeSubDomains");
        hsts.learn(&u("https://one.b.test/"), "Max-Age=\"1000\"");
        hsts.learn(&u("http://plain.test/"), "max-age=1000");
        hsts.learn(&u("https://10.0.0.1/"), "max-age=1000");
        hsts.learn(&u("https://bad.test/"), "max-age=1; max-age=2");
        let to = |h: &Hsts, s: &str| h.upgrade(&u(s)).map(String::from);
        for h in [&hsts, &Hsts::load(path.clone())] {
            assert_eq!(
                to(h, "http://a.test/x").as_deref(),
                Some("https://a.test/x")
            );
            assert_eq!(
                to(h, "http://deep.www.a.test:80/").as_deref(),
                Some("https://deep.www.a.test/")
            );
            assert_eq!(
                to(h, "http://one.b.test:8080/").as_deref(),
                Some("https://one.b.test:8080/")
            );
            for other in [
                "two.one.b.test",
                "b.test",
                "plain.test",
                "10.0.0.1",
                "bad.test",
            ] {
                assert_eq!(to(h, &format!("http://{other}/")), None, "{other}");
            }
        }
        hsts.learn(&u("https://a.test/"), "max-age=0");
        assert!(!hsts.applies("a.test"));
        hsts.clear();
        assert!(!Hsts::load(path).applies("one.b.test"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
