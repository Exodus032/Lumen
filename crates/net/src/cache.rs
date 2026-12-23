//! Bounded in-memory HTTP cache (private browser cache semantics, no
//! revalidation).
//!
//! Byte budget: [`CACHE_BUDGET`] (8 MiB) for the whole process, accounted as
//! body + URL + header bytes + a fixed per-entry/per-header overhead. Single
//! entries larger than [`MAX_ENTRY`] (a quarter of the budget) are never
//! stored so one big image cannot flush every other entry. Eviction is LRU.
//!
//! Only `200` responses to `GET` are stored, keyed by `NetFetcher::cache_key`
//! of their final URL. Freshness follows RFC 9111 for a private cache: `no-store` and
//! `no-cache` (also `Pragma: no-cache`) prevent storage (we never revalidate),
//! `max-age` wins over `Expires`, and responses with
//! only `Last-Modified` get the usual 10 % heuristic (capped at one day).
//! Stale entries are dropped on lookup. An entry whose response has `Vary`
//! answers only requests with the same values of those headers (`Vary: *`
//! prevents storage), and there is one entry per key, the latest variant.

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use lumen_common::net::Response;

/// Total byte budget of the cache.
pub(crate) const CACHE_BUDGET: usize = 8 * 1024 * 1024;
/// Largest single entry the cache accepts.
pub(crate) const MAX_ENTRY: usize = CACHE_BUDGET / 4;
/// Fixed bookkeeping overhead charged per entry (map nodes, `Response`, `Url`).
const ENTRY_OVERHEAD: usize = 256;
/// Fixed overhead charged per stored header (two `String`s).
const HEADER_OVERHEAD: usize = 48;
/// Upper bound for heuristic freshness (no explicit lifetime given).
const MAX_HEURISTIC: Duration = Duration::from_secs(24 * 60 * 60);
/// Longest lifetime honoured: one year, as RFC 9111 suggests (and far from
/// what `Instant` cannot represent).
const MAX_LIFETIME: Duration = Duration::from_secs(365 * 24 * 60 * 60);

/// Request headers: lowercase names.
type Headers = [(String, String)];

fn header<'a>(headers: &'a Headers, name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

struct Entry {
    response: Response,
    /// The request headers its `Vary` names, with the values it was sent for.
    vary: Vec<(String, Option<String>)>,
    expires_at: Instant,
    size: usize,
    tick: u64,
}

/// LRU map from URL (without fragment) to a fresh response.
#[derive(Default)]
pub(crate) struct MemoryCache {
    entries: HashMap<String, Entry>,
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
    /// Bytes currently charged against [`CACHE_BUDGET`].
    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    /// A fresh copy of the cached response for `key`, if any, that answers a
    /// request with the headers `sent` (made only when `Vary` asks). Stale
    /// entries are removed; hits become most recently used.
    pub(crate) fn get(
        &mut self,
        key: &str,
        sent: impl FnOnce() -> Vec<(String, String)>,
        now: Instant,
    ) -> Option<Response> {
        let entry = self.entries.get_mut(key)?;
        if entry.expires_at <= now {
            self.remove(key);
            return None;
        }
        if !entry.vary.is_empty() {
            let sent = sent();
            let same =
                |(name, value): &(String, Option<String>)| header(&sent, name) == value.as_deref();
            if !entry.vary.iter().all(same) {
                return None;
            }
        }
        self.order.remove(&entry.tick);
        entry.tick = self.next_tick;
        self.next_tick += 1;
        self.order.insert(entry.tick, key.to_owned());
        Some(entry.response.clone())
    }

    fn remove(&mut self, key: &str) {
        if let Some(entry) = self.entries.remove(key) {
            self.order.remove(&entry.tick);
            self.bytes -= entry.size;
        }
    }

    /// Drop every entry for `url` (the last part of its key).
    pub(crate) fn remove_url(&mut self, url: &str) {
        let keys: Vec<String> = self
            .entries
            .keys()
            .filter(|key| key.rsplit(' ').next() == Some(url))
            .cloned()
            .collect();
        for key in keys {
            self.remove(&key);
        }
    }

    /// Store `response` to a request with the headers `sent` if it is
    /// cacheable and fits; otherwise make sure no older copy for the same URL
    /// survives.
    pub(crate) fn store(
        &mut self,
        key: String,
        response: &Response,
        sent: &Headers,
        now: Instant,
        now_wall: SystemTime,
    ) {
        self.remove(&key);
        if response.status != 200 {
            return;
        }
        let Some(expires_at) =
            remaining_freshness(response, now_wall).and_then(|ttl| now.checked_add(ttl))
        else {
            return;
        };
        let vary: Vec<(String, Option<String>)> = response
            .headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("vary"))
            .flat_map(|(_, v)| v.split(','))
            .map(|name| name.trim().to_ascii_lowercase())
            .filter(|name| !name.is_empty())
            .map(|name| {
                let value = header(sent, &name).map(str::to_owned);
                (name, value)
            })
            .collect();
        let size = entry_size(&key, response)
            + vary
                .iter()
                .map(|(k, v)| k.len() + v.as_ref().map_or(0, String::len) + HEADER_OVERHEAD)
                .sum::<usize>();
        if size > MAX_ENTRY {
            return;
        }
        while self.bytes + size > CACHE_BUDGET {
            let Some((_, oldest)) = self.order.pop_first() else {
                break;
            };
            if let Some(entry) = self.entries.remove(&oldest) {
                self.bytes -= entry.size;
            }
        }
        let tick = self.next_tick;
        self.next_tick += 1;
        self.order.insert(tick, key.clone());
        self.bytes += size;
        self.entries.insert(
            key,
            Entry {
                response: response.clone(),
                vary,
                expires_at,
                size,
                tick,
            },
        );
    }
}

fn entry_size(key: &str, response: &Response) -> usize {
    let headers: usize = response
        .headers
        .iter()
        .map(|(k, v)| k.len() + v.len() + HEADER_OVERHEAD)
        .sum();
    ENTRY_OVERHEAD + key.len() + response.url.as_str().len() + headers + response.body.len()
}

/// How long `response` (just received at `now_wall`) stays fresh, or `None`
/// if it must not be stored.
pub(crate) fn remaining_freshness(response: &Response, now_wall: SystemTime) -> Option<Duration> {
    let mut max_age = None;
    let mut has_cache_control = false;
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
            if dname.eq_ignore_ascii_case("no-store") || dname.eq_ignore_ascii_case("no-cache") {
                return None;
            }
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
    if !has_cache_control
        && response
            .header("pragma")
            .is_some_and(|p| p.to_ascii_lowercase().contains("no-cache"))
    {
        return None;
    }
    if response
        .headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("vary"))
        .flat_map(|(_, v)| v.split(','))
        .any(|name| name.trim() == "*")
    {
        return None;
    }

    let now = unix_secs(now_wall);
    let date = response.header("date").and_then(parse_http_date);
    let base = date.unwrap_or(now);
    let lifetime = if let Some(secs) = max_age {
        secs
    } else if let Some(expires) = response.header("expires") {
        // Unparseable Expires (e.g. "0") means already expired.
        parse_http_date(expires)?.saturating_sub(base)
    } else {
        let modified = response.header("last-modified").and_then(parse_http_date)?;
        (base.saturating_sub(modified) / 10).min(MAX_HEURISTIC.as_secs())
    };

    let age_header = response
        .header("age")
        .and_then(|a| a.trim().parse::<u64>().ok())
        .unwrap_or(0);
    let apparent_age = date.map_or(0, |d| now.saturating_sub(d));
    let age = age_header.max(apparent_age);
    (lifetime > age).then(|| Duration::from_secs(lifetime - age).min(MAX_LIFETIME))
}

fn unix_secs(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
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
    fn store(cache: &mut MemoryCache, response: &Response, now: Instant, wall: SystemTime) {
        cache.store(response.url.as_str().to_owned(), response, &[], now, wall);
    }

    fn get(cache: &mut MemoryCache, key: &str, now: Instant) -> Option<Response> {
        cache.get(key, Vec::new, now)
    }

    /// The largest lifetimes a server can name neither panic nor leave
    /// bytes accounted for without an entry.
    #[test]
    fn huge_lifetimes_are_capped() {
        let mut cache = MemoryCache::default();
        let now = Instant::now();
        for (i, header) in [
            ("cache-control", "max-age=18446744073709551615"),
            ("cache-control", "max-age=99999999999999999999999"),
            ("expires", "Fri, 31 Dec 9999 23:59:59 GMT"),
        ]
        .into_iter()
        .enumerate()
        {
            let r = resp(&format!("http://a.com/{i}"), &[header], 10);
            assert_eq!(
                remaining_freshness(&r, SystemTime::now()),
                Some(MAX_LIFETIME)
            );
            store(&mut cache, &r, now, SystemTime::now());
            assert_eq!(cache.len(), i + 1);
        }
        assert_eq!(
            parse_http_date("Sun, 06 Nov 9223372036854775807 08:49:37 GMT"),
            None
        );
    }

    #[test]
    fn vary_compares_the_request_headers() {
        let mut cache = MemoryCache::default();
        let (now, wall) = (Instant::now(), SystemTime::now());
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
        cache.store("k".into(), &r, &sent("a/b"), now, wall);
        assert!(cache.get("k", || sent("a/b"), now).is_some());
        assert!(cache.get("k", || sent("c/d"), now).is_none());
        let mut more = sent("a/b");
        more.push(("x-lang".into(), "en".into()));
        assert!(cache.get("k", || more, now).is_none());
        let any = resp(
            "http://a.com/",
            &[("cache-control", "max-age=60"), ("vary", "accept, *")],
            10,
        );
        assert_eq!(remaining_freshness(&any, wall), None);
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
        let ttl = |h: &[(&str, &str)]| remaining_freshness(&resp("http://a/", h, 1), now);
        assert_eq!(
            ttl(&[("Cache-Control", "public, max-age=60")]),
            Some(Duration::from_secs(60))
        );
        assert_eq!(ttl(&[("Cache-Control", "max-age=60, no-store")]), None);
        assert_eq!(ttl(&[("Cache-Control", "no-cache")]), None);
        assert_eq!(ttl(&[("Pragma", "no-cache")]), None);
        assert_eq!(
            ttl(&[("Cache-Control", "max-age=60"), ("Age", "50")]),
            Some(Duration::from_secs(10))
        );
        assert_eq!(ttl(&[("Cache-Control", "max-age=60"), ("Age", "60")]), None);
        assert_eq!(ttl(&[("Cache-Control", "max-age=60"), ("Vary", "*")]), None);
        assert_eq!(ttl(&[("Expires", "0")]), None);
        assert_eq!(ttl(&[]), None);
        assert_eq!(
            ttl(&[
                ("Date", "Sun, 06 Nov 1994 08:49:37 GMT"),
                ("Expires", "Sun, 06 Nov 1994 08:50:37 GMT")
            ]),
            None,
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
        assert_eq!(remaining_freshness(&r, wall), Some(Duration::from_secs(60)));
        let r = resp(
            "http://a/",
            &[
                ("Date", "Sun, 06 Nov 1994 08:49:37 GMT"),
                ("Last-Modified", "Sun, 06 Nov 1994 08:39:37 GMT"),
            ],
            1,
        );
        assert_eq!(remaining_freshness(&r, wall), Some(Duration::from_secs(60)));
    }

    #[test]
    fn lru_eviction_respects_budget() {
        let mut cache = MemoryCache::default();
        let now = Instant::now();
        let wall = SystemTime::now();
        let cc = [("Cache-Control", "max-age=600")];
        let chunk = MAX_ENTRY - 4096;
        for i in 0..4 {
            store(
                &mut cache,
                &resp(&format!("http://a/{i}"), &cc, chunk),
                now,
                wall,
            );
        }
        assert_eq!(cache.len(), 4);
        // Touch /0 so /1 becomes least recently used.
        assert!(get(&mut cache, "http://a/0", now).is_some());
        store(&mut cache, &resp("http://a/4", &cc, chunk), now, wall);
        assert!(cache.bytes() <= CACHE_BUDGET);
        assert!(get(&mut cache, "http://a/1", now).is_none());
        assert!(get(&mut cache, "http://a/0", now).is_some());
        assert!(get(&mut cache, "http://a/4", now).is_some());

        // Too large for a single entry: not stored, and evicts nothing.
        let before = cache.len();
        store(
            &mut cache,
            &resp("http://a/big", &cc, MAX_ENTRY + 1),
            now,
            wall,
        );
        assert_eq!(cache.len(), before);
        assert!(get(&mut cache, "http://a/big", now).is_none());
    }

    #[test]
    fn stale_entries_expire() {
        let mut cache = MemoryCache::default();
        let now = Instant::now();
        store(
            &mut cache,
            &resp("http://a/x", &[("Cache-Control", "max-age=5")], 10),
            now,
            SystemTime::now(),
        );
        assert!(get(&mut cache, "http://a/x", now + Duration::from_secs(4)).is_some());
        assert!(get(&mut cache, "http://a/x", now + Duration::from_secs(5)).is_none());
        assert_eq!(cache.len(), 0);
        assert_eq!(cache.bytes(), 0);
    }

    #[test]
    fn non_200_and_uncacheable_replace_old_entry() {
        let mut cache = MemoryCache::default();
        let now = Instant::now();
        let wall = SystemTime::now();
        store(
            &mut cache,
            &resp("http://a/x", &[("Cache-Control", "max-age=60")], 10),
            now,
            wall,
        );
        store(
            &mut cache,
            &resp("http://a/x", &[("Cache-Control", "no-store")], 10),
            now,
            wall,
        );
        assert!(get(&mut cache, "http://a/x", now).is_none());
        let mut r = resp("http://a/y", &[("Cache-Control", "max-age=60")], 10);
        r.status = 404;
        store(&mut cache, &r, now, wall);
        assert!(get(&mut cache, "http://a/y", now).is_none());
    }
}
