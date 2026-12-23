//! Per-origin `Alt-Svc` cache for HTTP/3 (RFC 7838).
//!
//! An `Alt-Svc: h3=":443"; ma=86400` response marks the origin as reachable
//! over QUIC for `ma` seconds (default one day, capped at seven). The entry is
//! consulted before the next request to that origin; a failed QUIC attempt
//! removes it so later requests stay on the HTTP/1.1 path.
//!
//! Entries belong to the top-level site they were learned under (as Chrome's
//! do): a host or port made for one user would otherwise follow them around.

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use lumen_common::Url;
use lumen_common::fetch::is_bad_port;

/// Most entries kept; the ones that expire first go.
const MAX_ENTRIES: usize = 1000;
/// A QUIC attempt without any answer says nothing about the network when
/// another one worked this recently.
const RECENT_SUCCESS: Duration = Duration::from_secs(300);
/// Default alternative-service lifetime when `ma` is absent.
const DEFAULT_MAX_AGE: Duration = Duration::from_secs(86_400);
/// Longest lifetime honoured (clients cap this; we use a week).
const MAX_MAX_AGE: Duration = Duration::from_secs(7 * 86_400);

/// One usable alternative service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AltSvc {
    /// Alternative host; `None` means "the origin's host".
    pub host: Option<String>,
    /// Alternative port (the authority's port, or 443).
    pub port: u16,
    pub expires: Instant,
}

impl AltSvc {
    /// Host to connect to for a request to `url`.
    pub fn connect_host<'a>(&'a self, url: &'a Url) -> &'a str {
        self.host
            .as_deref()
            .or_else(|| url.host_str())
            .unwrap_or_default()
    }
}

/// Origins mapped to their advertised HTTP/3 alternative service.
#[derive(Debug, Default)]
pub(crate) struct AltSvcCache {
    /// By top-level site and origin.
    entries: HashMap<(String, String), AltSvc>,
    /// Origins whose QUIC attempt failed recently; skip them for a while even
    /// if a later HTTP/1.1 response advertises `h3` again (a blackholed UDP
    /// path would otherwise cost the connect timeout on every request).
    cooldowns: HashMap<String, Instant>,
    /// Set when a QUIC attempt timed out with no response at all: the UDP
    /// path is probably blocked for the whole network, so stop trying every
    /// origin (falls back to HTTP/1.1 immediately) for a short while.
    global_until: Option<Instant>,
    /// When a QUIC attempt last worked.
    worked_at: Option<Instant>,
}

impl AltSvcCache {
    /// `scheme://host:port` with the scheme's default port filled in. Only
    /// HTTPS can be upgraded.
    fn key(url: &Url) -> Option<String> {
        if url.scheme() != "https" {
            return None;
        }
        let host = url.host_str()?;
        let port = url.port_or_known_default()?;
        Some(format!("https://{host}:{port}"))
    }

    /// The unexpired alternative service for `url` under the top-level site
    /// `top`, if any.
    pub fn get(&mut self, top: &str, url: &Url, now: Instant) -> Option<AltSvc> {
        let key = Self::key(url)?;
        if self.global_until.is_some_and(|until| until > now) {
            return None;
        }
        if let Some(until) = self.cooldowns.get(&key) {
            if *until > now {
                return None;
            }
            self.cooldowns.remove(&key);
        }
        let key = (top.to_owned(), key);
        match self.entries.get(&key) {
            Some(entry) if entry.expires > now => Some(entry.clone()),
            Some(_) => {
                self.entries.remove(&key);
                None
            }
            None => None,
        }
    }

    /// Remember that `url`'s QUIC endpoint just failed: no HTTP/3 attempt
    /// before `until`, and drop the stale alternative service.
    pub fn fail(&mut self, url: &Url, until: Instant) {
        if let Some(key) = Self::key(url) {
            self.entries.retain(|(_, origin), _| *origin != key);
            if self.cooldowns.len() >= MAX_ENTRIES {
                self.cooldowns.clear();
            }
            self.cooldowns.insert(key, until);
        }
    }

    /// A QUIC attempt got its response.
    pub fn worked(&mut self, now: Instant) {
        self.worked_at = Some(now);
    }

    /// A QUIC attempt to an origin got no packet back at all: assume the whole
    /// UDP path is unusable and pause HTTP/3 for every origin until `until`,
    /// unless it worked a moment ago (then it is that server's doing).
    pub fn fail_all(&mut self, now: Instant, until: Instant) {
        if self.worked_at.is_none_or(|at| now - at > RECENT_SUCCESS) {
            self.global_until = Some(until);
        }
    }

    /// Forget every alternative service.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.cooldowns.clear();
    }

    fn insert(&mut self, key: (String, String), entry: AltSvc) {
        if self.entries.len() >= MAX_ENTRIES
            && !self.entries.contains_key(&key)
            && let Some(first) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.expires)
                .map(|(key, _)| key.clone())
        {
            self.entries.remove(&first);
        }
        self.entries.insert(key, entry);
    }

    /// Learn `Alt-Svc` from the headers of a response received under the
    /// top-level site `top`. Non-`h3` protocols (`h3-29`, `h2`, …) and bad
    /// ports are ignored; `ma=0` and `clear` remove the entry.
    pub fn learn<'a>(
        &mut self,
        top: &str,
        url: &Url,
        headers: impl IntoIterator<Item = (&'a str, &'a str)>,
        now: Instant,
    ) -> bool {
        let Some(key) = Self::key(url) else {
            return false;
        };
        let key = (top.to_owned(), key);
        let mut changed = false;
        for (name, value) in headers {
            if !name.eq_ignore_ascii_case("alt-svc") {
                continue;
            }
            for element in value.split(',') {
                let element = element.trim();
                if element.is_empty() {
                    continue;
                }
                if element.eq_ignore_ascii_case("clear") {
                    changed |= self.entries.remove(&key).is_some();
                    continue;
                }
                let Some((protocol, rest)) = element.split_once('=') else {
                    continue;
                };
                if protocol.trim() != "h3" {
                    continue;
                }
                let Some((authority, params)) = split_quoted(rest) else {
                    continue;
                };
                // The host becomes a column of the file.
                if authority.contains(|c: char| c.is_control() || c == ' ') {
                    continue;
                }
                let mut max_age = DEFAULT_MAX_AGE;
                for param in params.split(';') {
                    let Some((name, value)) = param.split_once('=') else {
                        continue;
                    };
                    if name.trim().eq_ignore_ascii_case("ma")
                        && let Ok(seconds) = value.trim().parse::<u64>()
                    {
                        max_age = Duration::from_secs(seconds).min(MAX_MAX_AGE);
                    }
                }
                if max_age.is_zero() {
                    changed |= self.entries.remove(&key).is_some();
                    continue;
                }
                let (host, port) = parse_authority(authority.trim());
                if is_bad_port(port) {
                    continue;
                }
                let entry = AltSvc {
                    host,
                    port,
                    expires: now + max_age,
                };
                // A plain lifetime refresh is not a change worth persisting;
                // a new origin or a different authority is.
                let notable = self
                    .entries
                    .get(&key)
                    .is_none_or(|old| old.host != entry.host || old.port != entry.port);
                self.insert(key.clone(), entry);
                changed |= notable;
            }
        }
        changed
    }

    /// Persist unexpired entries as tab-separated `origin host port expiry
    /// top-level-site` lines (Chrome keeps Alt-Svc across restarts too).
    pub fn save(&self, path: &Path, now: Instant) {
        let mut text = String::new();
        let unix_now = unix_seconds();
        for ((top, origin), entry) in &self.entries {
            if entry.expires <= now {
                continue;
            }
            let remaining = entry.expires.saturating_duration_since(now).as_secs();
            text.push_str(&format!(
                "{origin}\t{}\t{}\t{}\t{top}\n",
                entry.host.as_deref().unwrap_or(""),
                entry.port,
                unix_now + remaining,
            ));
        }
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = path.with_extension("tsv.tmp");
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }

    /// Restore entries written by [`Self::save`] whose lifetime has not run
    /// out; the origin is only used when it is a valid `https` URL.
    pub fn load(&mut self, path: &Path, now: Instant) {
        let Ok(text) = std::fs::read_to_string(path) else {
            return;
        };
        let unix_now = unix_seconds();
        for line in text.lines() {
            let mut cols = line.split('\t');
            // (Files of older versions do not name the top-level site.)
            let (Some(origin), Some(host), Some(port), Some(expires), Some(top)) = (
                cols.next(),
                cols.next(),
                cols.next(),
                cols.next(),
                cols.next(),
            ) else {
                continue;
            };
            let Some(port) = port.parse::<u16>().ok().filter(|p| !is_bad_port(*p)) else {
                continue;
            };
            let Ok(expires) = expires.parse::<u64>() else {
                continue;
            };
            if expires <= unix_now {
                continue;
            }
            let Ok(url) = Url::parse(origin) else {
                continue;
            };
            let Some(key) = Self::key(&url) else {
                continue;
            };
            self.insert(
                (top.to_owned(), key),
                AltSvc {
                    host: (!host.is_empty()).then(|| host.to_owned()),
                    port,
                    expires: now + Duration::from_secs(expires - unix_now).min(MAX_MAX_AGE),
                },
            );
        }
    }
}

fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Split `"value" ;params` at the closing quote. Returns the unquoted value
/// and the remainder after it.
fn split_quoted(input: &str) -> Option<(String, &str)> {
    let input = input.trim_start();
    let rest = input.strip_prefix('"')?;
    let end = rest.find('"')?;
    Some((rest[..end].to_owned(), &rest[end + 1..]))
}

/// Parse an Alt-Svc authority: `:443`, `example.com:443`, `example.com`.
fn parse_authority(authority: &str) -> (Option<String>, u16) {
    if let Some(port) = authority.strip_prefix(':') {
        return (None, port.parse().unwrap_or(443));
    }
    // Bracketed IPv6 literal.
    if let Some(end) = authority.rfind(']') {
        let host = &authority[..=end];
        let port = authority[end + 1..]
            .strip_prefix(':')
            .and_then(|p| p.parse().ok())
            .unwrap_or(443);
        return (Some(host.to_ascii_lowercase()), port);
    }
    match authority.rsplit_once(':') {
        Some((host, port)) if !host.contains(':') => (
            (!host.is_empty()).then(|| host.to_ascii_lowercase()),
            port.parse().unwrap_or(443),
        ),
        _ => (
            (!authority.is_empty()).then(|| authority.to_ascii_lowercase()),
            443,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The top-level site of the tests below.
    const TOP: &str = "https://top.test";

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    /// Entries stay with the top-level site they were learned under, on disk
    /// too; there are only so many, and `clear` drops them all.
    #[test]
    fn entries_are_partitioned_bounded_and_cleared() {
        let mut cache = AltSvcCache::default();
        let now = Instant::now();
        let cdn = url("https://cdn.test/x");
        let header = [("alt-svc", "h3=\"user-17.cdn.test:4433\"; ma=600")];
        assert!(cache.learn(TOP, &cdn, header, now));
        assert!(cache.get(TOP, &cdn, now).is_some());
        assert!(cache.get("https://other.test", &cdn, now).is_none());
        let dir = std::env::temp_dir().join(format!("lumen-altsvc-top-{}", std::process::id()));
        let path = dir.join("altsvc.tsv");
        cache.save(&path, now);
        let mut loaded = AltSvcCache::default();
        loaded.load(&path, now);
        assert!(loaded.get(TOP, &cdn, now).is_some());
        assert!(loaded.get("https://other.test", &cdn, now).is_none());
        let _ = std::fs::remove_dir_all(&dir);
        for i in 0..2 * MAX_ENTRIES {
            let host = url(&format!("https://h{i}.cdn.test/"));
            cache.learn(TOP, &host, [("alt-svc", "h3=\":443\"; ma=900")], now);
        }
        assert_eq!(cache.entries.len(), MAX_ENTRIES);
        assert!(cache.get(TOP, &cdn, now).is_none(), "it expired first");
        cache.clear();
        assert!(cache.entries.is_empty());
    }

    #[test]
    fn bad_ports_are_ignored() {
        let mut cache = AltSvcCache::default();
        let now = Instant::now();
        let page = url("https://example.com/");
        cache.learn(TOP, &page, [("alt-svc", "h3=\":6667\"; ma=600")], now);
        assert!(cache.get(TOP, &page, now).is_none());
    }

    #[test]
    fn learns_and_expires() {
        let mut cache = AltSvcCache::default();
        let now = Instant::now();
        let page = url("https://www.google.com/search?q=x");
        cache.learn(
            TOP,
            &page,
            [("alt-svc", "h3=\":443\"; ma=600, h3-29=\":443\"; ma=600")],
            now,
        );
        let entry = cache.get(TOP, &page, now + Duration::from_secs(1)).unwrap();
        assert_eq!(entry.host, None);
        assert_eq!(entry.port, 443);
        assert_eq!(entry.connect_host(&page), "www.google.com");
        assert!(
            cache
                .get(TOP, &page, now + Duration::from_secs(601))
                .is_none()
        );
    }

    #[test]
    fn alternative_host_and_clear() {
        let mut cache = AltSvcCache::default();
        let now = Instant::now();
        let page = url("https://example.com/");
        cache.learn(
            TOP,
            &page,
            [("alt-svc", "h3=\"alt.example.net:8443\"; ma=60")],
            now,
        );
        let entry = cache.get(TOP, &page, now).unwrap();
        assert_eq!(entry.host.as_deref(), Some("alt.example.net"));
        assert_eq!(entry.port, 8443);
        assert_eq!(entry.connect_host(&page), "alt.example.net");
        cache.learn(TOP, &page, [("alt-svc", "clear")], now);
        assert!(cache.get(TOP, &page, now).is_none());
        cache.learn(TOP, &page, [("alt-svc", "h3=\":443\"; ma=0")], now);
        assert!(cache.get(TOP, &page, now).is_none());
    }

    #[test]
    fn ignores_http_and_other_protocols() {
        let mut cache = AltSvcCache::default();
        let now = Instant::now();
        let insecure = url("http://example.com/");
        cache.learn(TOP, &insecure, [("alt-svc", "h3=\":443\"")], now);
        assert!(cache.get(TOP, &insecure, now).is_none());
        let secure = url("https://example.com/");
        cache.learn(TOP, &secure, [("alt-svc", "h2=\":443\"; ma=60")], now);
        assert!(cache.get(TOP, &secure, now).is_none());
    }

    #[test]
    fn failures_are_cooled_down() {
        let mut cache = AltSvcCache::default();
        let now = Instant::now();
        let page = url("https://example.com/");
        let later = |seconds| now + Duration::from_secs(seconds);
        let header = [("alt-svc", "h3=\":443\"; ma=6000")];
        cache.learn(TOP, &page, header, now);
        assert!(cache.get(TOP, &page, now).is_some());
        cache.fail(&page, later(300));
        assert!(cache.get(TOP, &page, now).is_none());
        // A fresh advertisement during the cooldown does not re-enable it.
        cache.learn(TOP, &page, header, now);
        assert!(cache.get(TOP, &page, now).is_none());
        assert!(cache.get(TOP, &page, later(301)).is_some());
        // A network-wide timeout pauses every origin.
        cache.fail_all(now, later(60));
        let other = url("https://other.example/");
        cache.learn(TOP, &other, header, now);
        assert!(cache.get(TOP, &other, now).is_none());
        assert!(cache.get(TOP, &other, later(61)).is_some());
        // A silent server is no such thing when another one just answered.
        cache.worked(later(70));
        cache.fail_all(later(80), later(140));
        assert!(cache.get(TOP, &other, later(81)).is_some());
        cache.fail_all(later(500), later(560));
        assert!(cache.get(TOP, &other, later(501)).is_none());
    }

    #[test]
    fn persistence_round_trip() {
        let dir = std::env::temp_dir().join(format!(
            "lumen-altsvc-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("altsvc.tsv");
        let now = Instant::now();
        let mut cache = AltSvcCache::default();
        let page = url("https://example.com/x");
        assert!(cache.learn(TOP, &page, [("alt-svc", "h3=\":443\"; ma=600")], now));
        cache.save(&path, now);
        let mut loaded = AltSvcCache::default();
        loaded.load(&path, now);
        let entry = loaded.get(TOP, &page, now).expect("restored");
        assert_eq!((entry.host.as_deref(), entry.port), (None, 443));
        assert!(entry.expires > now);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn default_port_and_max_age() {
        let mut cache = AltSvcCache::default();
        let now = Instant::now();
        let page = url("https://example.com/x");
        cache.learn(TOP, &page, [("alt-svc", "h3=\"alt.example.com\"")], now);
        let entry = cache.get(TOP, &page, now).unwrap();
        assert_eq!(entry.host.as_deref(), Some("alt.example.com"));
        assert_eq!(entry.port, 443);
        assert_eq!(entry.expires, now + DEFAULT_MAX_AGE);
    }
}
