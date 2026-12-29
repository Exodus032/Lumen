//! The HTTP cache (a private cache, RFC 9111): the entries used last in
//! memory, all of them on disk ([`crate::disk`]) when the profile has a
//! place for them.
//!
//! In memory at most [`CACHE_BUDGET`] for the whole process, accounted as
//! body + URL + header bytes + a fixed per-entry/per-header overhead. Single
//! entries larger than [`MAX_ENTRY`] (a quarter of the budget) are only on
//! disk, so one big script cannot flush every other entry. Eviction is LRU.
//!
//! Only `200` responses to `GET` are stored, keyed by `NetFetcher::cache_key`
//! of their final URL. `no-store` prevents storage; `max-age` wins over
//! `Expires`, and responses with only `Last-Modified` get the usual 10 %
//! heuristic (capped at one day). What is stale (`no-cache` always is) stays
//! when the server can be asked whether it changed ([`Found::Stale`]). An
//! entry whose response has `Vary` answers only requests with the same values
//! of those headers (`Vary: *` prevents storage), and there is one entry per
//! key, the latest variant. `Set-Cookie` is never stored, of the headers
//! `Vary` names only a digest.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lumen_common::net::Response;

use crate::disk::Disk;

/// Total byte budget in memory.
pub(crate) const CACHE_BUDGET: usize = 8 * 1024 * 1024;
/// Largest single entry in memory.
pub(crate) const MAX_ENTRY: usize = CACHE_BUDGET / 4;
/// Fixed bookkeeping overhead charged per entry (map nodes, `Response`, `Url`).
const ENTRY_OVERHEAD: usize = 256;
/// Fixed overhead charged per stored header (two `String`s).
const HEADER_OVERHEAD: usize = 48;
/// Upper bound for heuristic freshness (no explicit lifetime given).
const MAX_HEURISTIC: Duration = Duration::from_secs(24 * 60 * 60);
/// Longest lifetime honoured: one year, as RFC 9111 suggests.
const MAX_LIFETIME: Duration = Duration::from_secs(365 * 24 * 60 * 60);

/// Request headers: lowercase names.
type Headers = [(String, String)];

fn header<'a>(headers: &'a Headers, name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

/// What stands for a request header's value.
pub(crate) type Digest = [u8; 16];

pub(crate) fn digest(value: &str) -> Digest {
    let hash = ring::digest::digest(&ring::digest::SHA256, value.as_bytes());
    hash.as_ref()[..16].try_into().expect("32 bytes")
}

/// A stored response.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Entry {
    pub response: Response,
    /// The request headers its `Vary` names, with what they were.
    pub vary: Vec<(String, Option<Digest>)>,
    /// Milliseconds since 1970.
    pub fresh_until: u64,
}

impl Entry {
    /// `None`: `response` must not be stored, or is of no use later. `asked`:
    /// when the request was sent (it ages from then on, RFC 9111 §4.2.3).
    fn of(response: Cow<'_, Response>, sent: &Headers, asked: SystemTime) -> Option<Entry> {
        if response.status != 200 {
            return None;
        }
        let lifetime = lifetime(&response, asked)?;
        if lifetime.is_zero() && conditions(&response).is_empty() {
            return None;
        }
        let vary = (response.headers.iter())
            .filter(|(k, _)| k.eq_ignore_ascii_case("vary"))
            .flat_map(|(_, v)| v.split(','))
            .map(|name| name.trim().to_ascii_lowercase())
            .filter(|name| !name.is_empty())
            .map(|name| {
                let value = header(sent, &name).map(digest);
                (name, value)
            })
            .collect();
        let mut response = response.into_owned();
        (response.headers).retain(|(k, _)| !k.eq_ignore_ascii_case("set-cookie"));
        Some(Entry {
            response,
            vary,
            fresh_until: millis(asked) + lifetime.as_millis() as u64,
        })
    }

    fn answers(&self, sent: &dyn Fn() -> Vec<(String, String)>) -> bool {
        if self.vary.is_empty() {
            return true;
        }
        let sent = sent();
        let same =
            |(name, value): &(String, Option<Digest>)| header(&sent, name).map(digest) == *value;
        self.vary.iter().all(same)
    }

    fn size(&self, key: &str) -> usize {
        let response = &self.response;
        let headers: usize = (response.headers.iter())
            .map(|(k, v)| k.len() + v.len() + HEADER_OVERHEAD)
            .sum();
        let vary: usize = (self.vary.iter())
            .map(|(k, _)| k.len() + HEADER_OVERHEAD)
            .sum();
        let url = response.url.as_str().len();
        ENTRY_OVERHEAD + key.len() + url + headers + vary + response.body.len()
    }
}

/// What the cache has for a request.
#[derive(Debug, PartialEq)]
pub(crate) enum Found {
    Fresh(Response),
    /// To be used if the server says it did not change ([`conditions`]).
    Stale(Response),
}

/// Both parts of the cache.
#[derive(Debug, Default)]
pub(crate) struct HttpCache {
    memory: Mutex<MemoryCache>,
    disk: Option<Disk>,
}

impl HttpCache {
    pub(crate) fn on_disk(dir: PathBuf) -> HttpCache {
        HttpCache {
            memory: Mutex::default(),
            disk: Some(Disk::new(dir)),
        }
    }

    fn memory(&self) -> MutexGuard<'_, MemoryCache> {
        self.memory.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The stored response for `key`, if any, that answers a request with
    /// the headers `sent` (made only when `Vary` asks).
    pub(crate) fn get(
        &self,
        key: &str,
        sent: &dyn Fn() -> Vec<(String, String)>,
        now: SystemTime,
    ) -> Option<Found> {
        let kept = self.memory().get(key);
        let entry = match kept {
            Some(entry) => entry,
            None => {
                let entry = Arc::new(self.disk.as_ref()?.read(key)?);
                self.memory().insert(key, entry.clone());
                entry
            }
        };
        if !entry.answers(sent) {
            return None;
        }
        let response = entry.response.clone();
        Some(if entry.fresh_until > millis(now) {
            Found::Fresh(response)
        } else {
            Found::Stale(response)
        })
    }

    /// Store `response` to a request with the headers `sent` at `asked` if it
    /// is cacheable; otherwise make sure no older copy for the same URL
    /// survives.
    pub(crate) fn store(
        &self,
        key: &str,
        response: Cow<'_, Response>,
        sent: &Headers,
        asked: SystemTime,
    ) {
        match Entry::of(response, sent, asked) {
            Some(entry) => {
                let entry = Arc::new(entry);
                self.memory().insert(key, entry.clone());
                if let Some(disk) = &self.disk {
                    disk.write(key, entry);
                }
            }
            None => self.remove(key),
        }
    }

    fn remove(&self, key: &str) {
        self.memory().remove(key);
        if let Some(disk) = &self.disk {
            disk.remove(key);
        }
    }

    /// The server said the stored response is still the one; `response` has
    /// the headers it is to have now. (On disk only the lifetime changes.)
    pub(crate) fn renew(
        &self,
        key: &str,
        response: Cow<'_, Response>,
        sent: &Headers,
        asked: SystemTime,
    ) {
        let Some(entry) = Entry::of(response, sent, asked) else {
            return self.remove(key);
        };
        let fresh_until = entry.fresh_until;
        self.memory().insert(key, Arc::new(entry));
        if let Some(disk) = &self.disk {
            disk.renew(key, fresh_until);
        }
    }

    /// Drop every entry for `url` (the last part of its key).
    pub(crate) fn remove_url(&self, url: &str) {
        self.memory().remove_url(url);
        if let Some(disk) = &self.disk {
            disk.remove_url(url);
        }
    }

    pub(crate) fn clear(&self) {
        *self.memory() = MemoryCache::default();
        if let Some(disk) = &self.disk {
            disk.clear();
        }
    }

    /// Bytes in memory.
    pub(crate) fn bytes(&self) -> usize {
        self.memory().bytes
    }
}

/// The request headers that ask whether `response` is still the one.
pub(crate) fn conditions(response: &Response) -> Vec<(String, String)> {
    let value = |name| response.header(name).filter(|v| !v.trim().is_empty());
    let pairs = [
        ("if-none-match", value("etag")),
        ("if-modified-since", value("last-modified")),
    ];
    (pairs.into_iter())
        .filter_map(|(name, value)| Some((name.to_owned(), value?.to_owned())))
        .collect()
}

/// The headers of a stored response after a `304` with the headers `news`.
pub(crate) fn updated(mut stored: Vec<(String, String)>, news: &Headers) -> Vec<(String, String)> {
    // (The body stays as it is, decoded.)
    let about_body = |name: &str| {
        let name = name.to_ascii_lowercase();
        name.starts_with("content-") || matches!(name.as_str(), "transfer-encoding" | "connection")
    };
    let news: Vec<_> = news.iter().filter(|(k, _)| !about_body(k)).collect();
    stored.retain(|(k, _)| !news.iter().any(|(n, _)| n.eq_ignore_ascii_case(k)));
    stored.extend(news.into_iter().cloned());
    stored
}

struct Kept {
    entry: Arc<Entry>,
    size: usize,
    tick: u64,
}

/// LRU map from key to entry.
#[derive(Default)]
struct MemoryCache {
    entries: HashMap<String, Kept>,
    /// Recency order: tick → key; the smallest tick is least recently used.
    order: BTreeMap<u64, String>,
    next_tick: u64,
    bytes: usize,
}

impl std::fmt::Debug for MemoryCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoryCache")
            .field("entries", &self.entries.len())
            .field("bytes", &self.bytes)
            .finish()
    }
}

impl MemoryCache {
    /// Hits become most recently used.
    fn get(&mut self, key: &str) -> Option<Arc<Entry>> {
        let kept = self.entries.get_mut(key)?;
        self.order.remove(&kept.tick);
        kept.tick = self.next_tick;
        self.next_tick += 1;
        self.order.insert(kept.tick, key.to_owned());
        Some(kept.entry.clone())
    }

    fn remove(&mut self, key: &str) {
        if let Some(kept) = self.entries.remove(key) {
            self.order.remove(&kept.tick);
            self.bytes -= kept.size;
        }
    }

    fn remove_url(&mut self, url: &str) {
        let keys: Vec<String> = (self.entries.keys())
            .filter(|key| url_of(key) == url)
            .cloned()
            .collect();
        for key in keys {
            self.remove(&key);
        }
    }

    fn insert(&mut self, key: &str, entry: Arc<Entry>) {
        self.remove(key);
        let size = entry.size(key);
        if size > MAX_ENTRY {
            return;
        }
        while self.bytes + size > CACHE_BUDGET {
            let Some((_, oldest)) = self.order.pop_first() else {
                break;
            };
            if let Some(kept) = self.entries.remove(&oldest) {
                self.bytes -= kept.size;
            }
        }
        let tick = self.next_tick;
        self.next_tick += 1;
        self.order.insert(tick, key.to_owned());
        self.bytes += size;
        (self.entries).insert(key.to_owned(), Kept { entry, size, tick });
    }
}

/// The URL a key is for.
pub(crate) fn url_of(key: &str) -> &str {
    key.rsplit(' ').next().unwrap_or(key)
}

/// How long `response` to a request sent at `now` stays fresh, or `None` if it
/// must not be stored.
fn lifetime(response: &Response, now: SystemTime) -> Option<Duration> {
    let mut max_age = None;
    let mut has_cache_control = false;
    let mut always_ask = false;
    for (name, value) in &response.headers {
        if !name.eq_ignore_ascii_case("cache-control") {
            continue;
        }
        has_cache_control = true;
        for directive in value.split(',') {
            let (dname, dvalue) = match directive.split_once('=') {
                Some((n, v)) => (n.trim(), Some(v.trim().trim_matches('"'))),
                None => (directive.trim(), None),
            };
            if dname.eq_ignore_ascii_case("no-store") {
                return None;
            }
            always_ask |= dname.eq_ignore_ascii_case("no-cache");
            if dname.eq_ignore_ascii_case("max-age") && max_age.is_none() {
                // Invalid max-age values mean "stale" (RFC 9111 §4.2.1),
                // ones too large to represent "for as long as possible".
                max_age = Some(dvalue.map_or(0, |v| {
                    if !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()) {
                        v.parse::<u64>().unwrap_or(u64::MAX)
                    } else {
                        0
                    }
                }));
            }
        }
    }
    always_ask |= !has_cache_control
        && response
            .header("pragma")
            .is_some_and(|p| p.to_ascii_lowercase().contains("no-cache"));
    let mut vary = (response.headers.iter()).filter(|(k, _)| k.eq_ignore_ascii_case("vary"));
    if vary.any(|(_, v)| v.split(',').any(|name| name.trim() == "*")) {
        return None;
    }
    if always_ask {
        return Some(Duration::ZERO);
    }

    let now = millis(now) / 1000;
    let date = response.header("date").and_then(parse_http_date);
    let base = date.unwrap_or(now);
    let lifetime = if let Some(secs) = max_age {
        secs
    } else if let Some(expires) = response.header("expires") {
        // Unparseable Expires (e.g. "0") means already expired.
        parse_http_date(expires).map_or(0, |at| at.saturating_sub(base))
    } else {
        let modified = response.header("last-modified").and_then(parse_http_date);
        modified.map_or(0, |at| {
            (base.saturating_sub(at) / 10).min(MAX_HEURISTIC.as_secs())
        })
    };

    let age_header = response
        .header("age")
        .and_then(|a| a.trim().parse::<u64>().ok())
        .unwrap_or(0);
    let apparent_age = date.map_or(0, |d| now.saturating_sub(d));
    let age = age_header.max(apparent_age);
    Some(Duration::from_secs(lifetime.saturating_sub(age)).min(MAX_LIFETIME))
}

pub(crate) fn millis(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Parse an HTTP-date (IMF-fixdate, RFC 850 or asctime) into Unix seconds.
pub(crate) fn parse_http_date(s: &str) -> Option<u64> {
    let s = s.trim();
    let (day, month, year, time) = if let Some((_, rest)) = s.split_once(", ") {
        let parts: Vec<&str> = rest.split_whitespace().collect();
        match parts.as_slice() {
            // IMF-fixdate: "06 Nov 1994 08:49:37 GMT"
            [d, m, y, t, "GMT"] => (d.parse().ok()?, month_index(m)?, y.parse::<i64>().ok()?, *t),
            // RFC 850: "06-Nov-94 08:49:37 GMT"
            [dmy, t, "GMT"] => {
                let mut it = dmy.split('-');
                let d = it.next()?.parse().ok()?;
                let m = month_index(it.next()?)?;
                let y: i64 = it.next()?.parse().ok()?;
                let y = if y < 100 {
                    if y < 70 { 2000 + y } else { 1900 + y }
                } else {
                    y
                };
                (d, m, y, *t)
            }
            _ => return None,
        }
    } else {
        // asctime: "Sun Nov  6 08:49:37 1994"
        let parts: Vec<&str> = s.split_whitespace().collect();
        match parts.as_slice() {
            [_, m, d, t, y] => (d.parse().ok()?, month_index(m)?, y.parse().ok()?, *t),
            _ => return None,
        }
    };
    let mut hms = time.split(':');
    let h: u64 = hms.next()?.parse().ok()?;
    let mi: u64 = hms.next()?.parse().ok()?;
    let se: u64 = hms.next()?.parse().ok()?;
    if hms.next().is_some()
        || h > 23
        || mi > 59
        || se > 60
        || !(1..=31).contains(&day)
        || !(0..=9999).contains(&year)
    {
        return None;
    }
    let days = days_from_civil(year, month, day);
    let secs = days * 86_400 + (h * 3600 + mi * 60 + se) as i64;
    u64::try_from(secs).ok()
}

fn month_index(m: &str) -> Option<u32> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    MONTHS
        .iter()
        .position(|x| x.eq_ignore_ascii_case(m))
        .map(|i| i as u32 + 1)
}

/// Days since 1970-01-01 for a proleptic Gregorian date (H. Hinnant's algorithm).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(m);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_common::Url;
    use lumen_common::net::Tainting;

    /// Store `response` under its URL.
    fn store(cache: &HttpCache, response: &Response, now: SystemTime) {
        cache.store(response.url.as_str(), Cow::Borrowed(response), &[], now);
    }

    fn get(cache: &HttpCache, key: &str, now: SystemTime) -> Option<Found> {
        cache.get(key, &Vec::new, now)
    }

    /// The largest lifetimes a server can name neither panic nor leave
    /// bytes accounted for without an entry.
    #[test]
    fn huge_lifetimes_are_capped() {
        let cache = HttpCache::default();
        let now = SystemTime::now();
        for (i, header) in [
            ("cache-control", "max-age=18446744073709551615"),
            ("cache-control", "max-age=99999999999999999999999"),
            ("expires", "Fri, 31 Dec 9999 23:59:59 GMT"),
        ]
        .into_iter()
        .enumerate()
        {
            let r = resp(&format!("http://a.com/{i}"), &[header], 10);
            assert_eq!(lifetime(&r, now), Some(MAX_LIFETIME));
            store(&cache, &r, now);
            assert_eq!(cache.memory().entries.len(), i + 1);
        }
        assert_eq!(
            parse_http_date("Sun, 06 Nov 9223372036854775807 08:49:37 GMT"),
            None
        );
    }

    #[test]
    fn vary_compares_the_request_headers() {
        let cache = HttpCache::default();
        let now = SystemTime::now();
        let r = resp(
            "http://a.com/",
            &[
                ("cache-control", "max-age=60"),
                ("vary", "Accept-Encoding, Accept"),
                ("vary", "X-Lang"),
            ],
            10,
        );
        let sent = |accept: &str| {
            vec![
                ("accept-encoding".to_owned(), "br".to_owned()),
                ("accept".to_owned(), accept.to_owned()),
            ]
        };
        cache.store("k", Cow::Borrowed(&r), &sent("a/b"), now);
        assert!(cache.get("k", &|| sent("a/b"), now).is_some());
        assert!(cache.get("k", &|| sent("c/d"), now).is_none());
        let mut more = sent("a/b");
        more.push(("x-lang".into(), "en".into()));
        assert!(cache.get("k", &|| more.clone(), now).is_none());
        let any = resp(
            "http://a.com/",
            &[("cache-control", "max-age=60"), ("vary", "accept, *")],
            10,
        );
        assert_eq!(lifetime(&any, now), None);
    }

    #[test]
    fn lru_eviction_respects_budget() {
        let cache = HttpCache::default();
        let now = SystemTime::now();
        let cc = [("Cache-Control", "max-age=600")];
        let chunk = MAX_ENTRY - 4096;
        for i in 0..4 {
            store(&cache, &resp(&format!("http://a/{i}"), &cc, chunk), now);
        }
        // Touch /0 so /1 becomes least recently used.
        assert!(get(&cache, "http://a/0", now).is_some());
        store(&cache, &resp("http://a/4", &cc, chunk), now);
        assert!(cache.bytes() <= CACHE_BUDGET);
        assert!(get(&cache, "http://a/1", now).is_none());
        assert!(get(&cache, "http://a/0", now).is_some());
        assert!(get(&cache, "http://a/4", now).is_some());

        // Too large for a single entry: not stored, and evicts nothing.
        store(&cache, &resp("http://a/big", &cc, MAX_ENTRY + 1), now);
        assert_eq!(cache.memory().entries.len(), 4);
        assert!(get(&cache, "http://a/big", now).is_none());
    }

    #[test]
    fn stale_entries_need_the_server() {
        let cache = HttpCache::default();
        let now = SystemTime::now();
        let r = resp(
            "http://a/x",
            &[("Cache-Control", "max-age=5"), ("ETag", "1")],
            10,
        );
        store(&cache, &r, now);
        let later = |s| now + Duration::from_secs(s);
        assert_eq!(
            get(&cache, "http://a/x", later(4)),
            Some(Found::Fresh(r.clone()))
        );
        assert_eq!(
            get(&cache, "http://a/x", later(5)),
            Some(Found::Stale(r.clone()))
        );
        cache.renew("http://a/x", Cow::Borrowed(&r), &[], later(5));
        assert_eq!(get(&cache, "http://a/x", later(9)), Some(Found::Fresh(r)));
        // Without anything to ask by it is of no use.
        store(
            &cache,
            &resp("http://a/x", &[("Cache-Control", "max-age=0")], 10),
            now,
        );
        assert_eq!(get(&cache, "http://a/x", now), None);
        assert_eq!(cache.bytes(), 0);
    }

    #[test]
    fn a_304_changes_the_headers_only() {
        let pair = |k: &str, v: &str| (k.to_owned(), v.to_owned());
        let stored = vec![
            pair("Content-Type", "text/css"),
            pair("ETag", "a"),
            pair("X", "1"),
        ];
        let news = [
            pair("etag", "b"),
            pair("content-length", "0"),
            pair("date", "now"),
        ];
        assert_eq!(
            updated(stored, &news),
            [
                pair("Content-Type", "text/css"),
                pair("X", "1"),
                pair("etag", "b"),
                pair("date", "now")
            ]
        );
    }

    #[test]
    fn non_200_and_uncacheable_replace_old_entry() {
        let cache = HttpCache::default();
        let now = SystemTime::now();
        let fresh = [("Cache-Control", "max-age=60")];
        store(&cache, &resp("http://a/x", &fresh, 10), now);
        store(
            &cache,
            &resp(
                "http://a/x",
                &[("Cache-Control", "no-store"), ("ETag", "1")],
                10,
            ),
            now,
        );
        assert!(get(&cache, "http://a/x", now).is_none());
        let mut r = resp("http://a/y", &fresh, 10);
        r.status = 404;
        store(&cache, &r, now);
        assert!(get(&cache, "http://a/y", now).is_none());
    }

    /// Another process finds what this one stored, but no cookies in it.
    #[test]
    fn entries_outlive_the_process() {
        let dir = std::env::temp_dir().join(format!("lumen-http-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let now = SystemTime::now();
        let headers = [
            ("Cache-Control", "max-age=60"),
            ("Vary", "cookie"),
            ("ETag", "7"),
        ];
        let r = resp("http://a/x", &headers, MAX_ENTRY + 1);
        let mut with_cookie = r.clone();
        (with_cookie.headers).push(("Set-Cookie".into(), "id=secret".into()));
        let sent = || vec![("cookie".to_owned(), "id=secret".to_owned())];
        let cache = HttpCache::on_disk(dir.clone());
        cache.store(
            "l site http://a/x",
            Cow::Borrowed(&with_cookie),
            &sent(),
            now,
        );
        // (Also while it is still being written.)
        let found = |c: &HttpCache, at| c.get("l site http://a/x", &sent, at);
        assert_eq!(found(&cache, now), Some(Found::Fresh(r.clone())));
        cache.disk.as_ref().unwrap().settle();
        let again = HttpCache::on_disk(dir.clone());
        assert_eq!(found(&again, now), Some(Found::Fresh(r.clone())));
        assert_eq!(again.get("l other http://a/x", &sent, now), None);
        let later = now + Duration::from_secs(61);
        assert_eq!(found(&again, later), Some(Found::Stale(r.clone())));
        again.renew("l site http://a/x", Cow::Borrowed(&r), &sent(), later);
        assert_eq!(found(&cache, later), Some(Found::Fresh(r)));
        let mut files = Vec::new();
        for folder in std::fs::read_dir(&dir).unwrap().flatten() {
            files.extend(std::fs::read_dir(folder.path()).unwrap().flatten());
        }
        let data = std::fs::read(files[0].path()).unwrap();
        assert_eq!(files.len(), 1);
        assert!(!data.windows(6).any(|w| w == b"secret"));
        // Damaged files are none.
        for at in [3, 8, 20, 30, 40, 60, data.len() - 1] {
            let mut bad = data.clone();
            bad[at] ^= 1;
            std::fs::write(files[0].path(), bad).unwrap();
            assert_eq!(found(&HttpCache::on_disk(dir.clone()), now), None);
        }
        std::fs::write(files[0].path(), &data).unwrap();
        assert!(found(&again, now).is_some());
        again.remove_url("http://a/x");
        assert_eq!(found(&again, now), None);
        assert!(!files[0].path().exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn resp(url: &str, headers: &[(&str, &str)], body: usize) -> Response {
        Response {
            url: Url::parse(url).unwrap(),
            status: 200,
            headers: headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            body: vec![b'x'; body],
            tainting: Tainting::Basic,
        }
    }

    #[test]
    fn parses_all_http_date_formats() {
        let expected = 784_111_777;
        assert_eq!(
            parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT"),
            Some(expected)
        );
        assert_eq!(
            parse_http_date("Sunday, 06-Nov-94 08:49:37 GMT"),
            Some(expected)
        );
        assert_eq!(parse_http_date("Sun Nov  6 08:49:37 1994"), Some(expected));
        assert_eq!(parse_http_date("0"), None);
        assert_eq!(parse_http_date("Thu, 01 Jan 1970 00:00:00 GMT"), Some(0));
    }

    #[test]
    fn freshness_rules() {
        let now = SystemTime::now();
        let ttl = |h: &[(&str, &str)]| lifetime(&resp("http://a/", h, 1), now);
        let stale = Some(Duration::ZERO);
        assert_eq!(
            ttl(&[("Cache-Control", "public, max-age=60")]),
            Some(Duration::from_secs(60))
        );
        assert_eq!(ttl(&[("Cache-Control", "max-age=60, no-store")]), None);
        assert_eq!(ttl(&[("Cache-Control", "no-cache, max-age=9")]), stale);
        assert_eq!(ttl(&[("Pragma", "no-cache")]), stale);
        assert_eq!(
            ttl(&[("Cache-Control", "max-age=60"), ("Age", "50")]),
            Some(Duration::from_secs(10))
        );
        assert_eq!(
            ttl(&[("Cache-Control", "max-age=60"), ("Age", "60")]),
            stale
        );
        assert_eq!(ttl(&[("Cache-Control", "max-age=60"), ("Vary", "*")]), None);
        assert_eq!(ttl(&[("Expires", "0")]), stale);
        assert_eq!(ttl(&[]), stale);
        assert_eq!(
            ttl(&[
                ("Date", "Sun, 06 Nov 1994 08:49:37 GMT"),
                ("Expires", "Sun, 06 Nov 1994 08:50:37 GMT")
            ]),
            stale,
            "apparent age since 1994 exceeds the one-minute lifetime"
        );
        let wall = UNIX_EPOCH + Duration::from_secs(784_111_777);
        let r = resp(
            "http://a/",
            &[
                ("Date", "Sun, 06 Nov 1994 08:49:37 GMT"),
                ("Expires", "Sun, 06 Nov 1994 08:50:37 GMT"),
            ],
            1,
        );
        assert_eq!(lifetime(&r, wall), Some(Duration::from_secs(60)));
        let r = resp(
            "http://a/",
            &[
                ("Date", "Sun, 06 Nov 1994 08:49:37 GMT"),
                ("Last-Modified", "Sun, 06 Nov 1994 08:39:37 GMT"),
            ],
            1,
        );
        assert_eq!(lifetime(&r, wall), Some(Duration::from_secs(60)));
    }
}
