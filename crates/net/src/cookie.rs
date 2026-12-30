//! The cookie jar (RFC 6265bis storage and retrieval with Chrome's
//! `SameSite` rules) and the cookies importers hand to it.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lumen_common::fetch::SiteContext;
use lumen_common::net::SameSite;
use lumen_common::{Url, site};

/// How long after its creation a cookie without a `SameSite` attribute is
/// still sent with a cross-site top-level POST (Chrome's "Lax+POST"
/// exception: single sign-on answers by form post).
const LAX_UNSAFE_AGE: Duration = Duration::from_secs(120);

/// Longest name and value together, and longest `Path` attribute (longer
/// ones are ignored), as in Chrome.
const MAX_PAIR: usize = 4096;
const MAX_PATH: usize = 1024;

/// Most cookies of one site and of all, and how many are left when one more
/// comes: Chrome's numbers.
const SITE_LIMIT: Limit = Limit {
    max: 180,
    keep: 150,
};
const JAR_LIMIT: Limit = Limit {
    max: 3300,
    keep: 3000,
};

struct Limit {
    max: usize,
    keep: usize,
}

/// One cookie as browsers store it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CookieIn {
    /// Host, without the leading dot of a domain cookie.
    pub domain: String,
    /// `true` when the original cookie carried a `Domain` attribute.
    pub domain_suffixed: bool,
    pub path: String,
    pub name: String,
    pub value: String,
    /// Unix seconds; `None` = session cookie.
    pub expires: Option<u64>,
    pub secure: bool,
    pub http_only: bool,
    pub same_site: SameSite,
}

impl CookieIn {
    /// The cookie a `Set-Cookie` value (or a `document.cookie` assignment)
    /// received from `url` in `context` creates; `None` when it is refused.
    fn parse(set_cookie: &str, url: &Url, context: SiteContext, now: u64) -> Option<CookieIn> {
        // Control characters anywhere refuse the whole thing, except tabs
        // around a name or value.
        let clean = |part: &str| !part.trim_matches([' ', '\t']).contains('\t');
        if set_cookie.contains(|c: char| c.is_ascii_control() && c != '\t')
            || !set_cookie
                .split(';')
                .all(|pair| pair.splitn(2, '=').all(clean))
        {
            return None;
        }
        let parsed = cookie::Cookie::parse(set_cookie).ok()?;
        let host = url.host_str()?;
        let (domain, domain_suffixed) = match parsed
            .domain()
            .map(|d| d.trim_start_matches('.').to_ascii_lowercase())
            .filter(|d| !d.is_empty())
        {
            // A host may name itself, even when it is a public suffix or
            // an IP address: a host-only cookie then.
            Some(domain) if domain == host => {
                let suffixed = site::registrable_domain(host).is_some();
                (domain, suffixed)
            }
            // Only sites own the hosts below them.
            Some(domain) => {
                let covers = host
                    .strip_suffix(&domain)
                    .is_some_and(|below| below.ends_with('.'));
                if !covers || site::registrable_domain(&domain).is_none() {
                    return None;
                }
                (domain, true)
            }
            None => (host.to_owned(), false),
        };
        let secure = parsed.secure().unwrap_or(false);
        let same_site = match parsed.same_site() {
            Some(cookie::SameSite::None) => SameSite::None,
            Some(cookie::SameSite::Lax) => SameSite::Lax,
            Some(cookie::SameSite::Strict) => SameSite::Strict,
            None => SameSite::Unspecified,
        };
        let allowed = if same_site == SameSite::None {
            secure
        } else {
            context != SiteContext::CrossSite
        };
        if !allowed || (secure && !trustworthy(url)) {
            return None;
        }
        let expires = match (parsed.max_age(), parsed.expires_datetime()) {
            (Some(age), _) => Some(now.saturating_add_signed(age.whole_seconds())),
            (None, Some(time)) => Some(u64::try_from(time.unix_timestamp()).unwrap_or(0)),
            (None, None) => None,
        };
        // A `__Host-` cookie says so itself; defaults do not count.
        if has_prefix(parsed.name(), "__host-")
            && (parsed.domain().is_some() || parsed.path() != Some("/"))
        {
            return None;
        }
        let cookie = CookieIn {
            domain,
            domain_suffixed,
            path: parsed
                .path()
                .filter(|p| p.starts_with('/') && p.len() <= MAX_PATH)
                .unwrap_or_else(|| default_path(url.path()))
                .to_owned(),
            name: parsed.name().to_owned(),
            value: parsed.value().to_owned(),
            expires,
            secure,
            http_only: parsed.http_only().unwrap_or(false),
            same_site,
        };
        cookie.valid().then_some(cookie)
    }

    /// Whether a jar may hold it, wherever it comes from: no control
    /// characters (a line of the cookie file is a cookie), a sane size, and
    /// what its name's prefix promises.
    fn valid(&self) -> bool {
        let clean = |s: &str| !s.contains(|c: char| c.is_ascii_control());
        clean(&self.name)
            && clean(&self.value)
            && clean(&self.path)
            && self.path.starts_with('/')
            && self.name.len() + self.value.len() <= MAX_PAIR
            && match () {
                () if has_prefix(&self.name, "__host-http-") => {
                    self.secure && self.http_only && !self.domain_suffixed && self.path == "/"
                }
                () if has_prefix(&self.name, "__host-") => {
                    self.secure && !self.domain_suffixed && self.path == "/"
                }
                () if has_prefix(&self.name, "__http-") => self.secure && self.http_only,
                () if has_prefix(&self.name, "__secure-") => self.secure,
                () => true,
            }
    }

    fn is_same(&self, other: &CookieIn) -> bool {
        self.name == other.name && self.domain == other.domain && self.path == other.path
    }

    fn matches(&self, url: &Url) -> bool {
        let Some(host) = url.host_str() else {
            return false;
        };
        let on_host = host == self.domain || (self.domain_suffixed && is_below(host, &self.domain));
        on_host && self.on_path(url.path()) && (!self.secure || trustworthy(url))
    }

    /// Whether requests for `path` get it.
    fn on_path(&self, path: &str) -> bool {
        path.strip_prefix(&self.path).is_some_and(|rest| {
            rest.is_empty() || rest.starts_with('/') || self.path.ends_with('/')
        })
    }

    /// Whether this cookie, from an insecure response, would replace or
    /// hide `kept`, one that only secure responses set.
    fn shadows(&self, kept: &CookieIn) -> bool {
        kept.secure
            && self.name == kept.name
            && (self.domain == kept.domain
                || is_below(&self.domain, &kept.domain)
                || is_below(&kept.domain, &self.domain))
            && kept.on_path(&self.path)
    }

    fn expired(&self, now: u64) -> bool {
        self.expires.is_some_and(|e| e <= now)
    }
}

/// `host` is a subdomain of `domain`.
fn is_below(host: &str, domain: &str) -> bool {
    host.strip_suffix(domain)
        .is_some_and(|below| below.ends_with('.'))
}

/// Cookie name prefixes ignore case.
fn has_prefix(name: &str, prefix: &str) -> bool {
    name.get(..prefix.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
}

/// `domain` is a host as URLs have it.
fn is_host(domain: &str) -> bool {
    Url::parse(&format!("http://{domain}/"))
        .is_ok_and(|url| url.host_str() == Some(domain) && url.path() == "/")
}

/// Where `Secure` cookies are accepted and sent: encrypted schemes, and the
/// local machine as in Chrome.
pub(crate) fn trustworthy(url: &Url) -> bool {
    matches!(url.scheme(), "https" | "wss")
        || url.host_str().is_some_and(|host| {
            host == "localhost"
                || host.ends_with(".localhost")
                || host == "[::1]"
                || host
                    .parse::<std::net::Ipv4Addr>()
                    .is_ok_and(|ip| ip.is_loopback())
        })
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

struct Stored {
    cookie: CookieIn,
    /// Unix seconds.
    created: u64,
    /// When a request last carried it (or it was last set), Unix seconds.
    used: Cell<u64>,
}

/// The site whose share of the jar cookies for `domain` count against.
fn site_of(domain: &str) -> &str {
    site::registrable_domain(domain).unwrap_or(domain)
}

/// The profile's cookies, oldest first.
#[derive(Default)]
pub(crate) struct Jar {
    cookies: Vec<Stored>,
}

impl Jar {
    /// Forget the cookies made since `from` (Unix seconds; 0: all).
    pub fn clear(&mut self, from: u64) {
        self.cookies.retain(|c| c.created < from);
    }

    /// The cookies that survive a restart.
    /// With when they were made (Unix seconds).
    pub fn persistent(&self) -> impl Iterator<Item = (&CookieIn, u64)> {
        let now = unix_now();
        self.cookies
            .iter()
            .map(|s| (&s.cookie, s.created))
            .filter(move |(c, _)| c.expires.is_some() && !c.expired(now))
    }

    /// Store an imported or restored cookie; `false` when it has expired,
    /// covers a public suffix or no server could have set it.
    /// `created`: 0 if nothing vouches for its age (it is not a new one).
    pub fn insert(&mut self, cookie: CookieIn, created: u64) -> bool {
        let allowed = cookie.valid()
            && is_host(&cookie.domain)
            && !(cookie.domain_suffixed && site::is_public_suffix(&cookie.domain));
        allowed && self.put(cookie, created)
    }

    /// Apply a `Set-Cookie` value from a response to `url` whose request
    /// had `context`.
    pub fn set(&mut self, set_cookie: &str, url: &Url, context: SiteContext) {
        let now = unix_now();
        if let Some(cookie) = CookieIn::parse(set_cookie, url, context, now)
            && self.may_set(&cookie, url)
        {
            self.put(cookie, now);
        }
    }

    /// Insecure responses leave `Secure` cookies alone.
    fn may_set(&self, cookie: &CookieIn, url: &Url) -> bool {
        trustworthy(url) || !self.cookies.iter().any(|s| cookie.shadows(&s.cookie))
    }

    /// A `document.cookie` assignment: neither creates nor replaces
    /// `HttpOnly` cookies.
    pub fn set_from_script(&mut self, set_cookie: &str, url: &Url, context: SiteContext) {
        let now = unix_now();
        let Some(cookie) = CookieIn::parse(set_cookie, url, context, now) else {
            return;
        };
        let hidden = self
            .cookies
            .iter()
            .any(|s| s.cookie.http_only && s.cookie.is_same(&cookie));
        if !cookie.http_only && !hidden && self.may_set(&cookie, url) {
            self.put(cookie, now);
        }
    }

    /// Replace the cookie of the same name, domain and path; an expired one
    /// only deletes it (`false`).
    fn put(&mut self, cookie: CookieIn, created: u64) -> bool {
        let now = unix_now();
        let expired = cookie.expired(now);
        let old = self.cookies.iter().position(|s| s.cookie.is_same(&cookie));
        if let Some(i) = old {
            // Setting the same value again does not make it new.
            if !expired && self.cookies[i].cookie.value == cookie.value {
                self.cookies[i].cookie = cookie;
                return true;
            }
            self.cookies.remove(i);
        }
        if !expired {
            self.make_room(&cookie.domain, now);
            self.cookies.push(Stored {
                cookie,
                created,
                used: Cell::new(now),
            });
        }
        !expired
    }

    /// Make room for a new cookie for `domain` when its site, or the jar,
    /// is full.
    fn make_room(&mut self, domain: &str, now: u64) {
        let site = site_of(domain);
        let of_site = |s: &Stored| s.cookie.domain == site || is_below(&s.cookie.domain, site);
        let count = self.cookies.iter().filter(|s| of_site(s)).count();
        if count >= SITE_LIMIT.max {
            self.evict(count + 1 - SITE_LIMIT.keep, now, of_site);
        }
        if self.cookies.len() < JAR_LIMIT.max {
            return;
        }
        // The sites with the most cookies pay, so that a flood does not
        // drive out everyone else's.
        while self.cookies.len() >= JAR_LIMIT.keep {
            let mut counts: HashMap<&str, usize> = HashMap::new();
            for s in &self.cookies {
                *counts.entry(site_of(&s.cookie.domain)).or_default() += 1;
            }
            let largest = counts.into_iter().max_by_key(|(site, n)| (*n, *site));
            let Some((site, count)) = largest else {
                return;
            };
            let site = site.to_owned();
            self.evict(count.div_ceil(10), now, |s| {
                site_of(&s.cookie.domain) == site
            });
        }
    }

    /// Drop the `n` least valuable cookies of `among`: expired ones, then
    /// (as Chrome) those without `Secure`, then the least recently used.
    fn evict(&mut self, n: usize, now: u64, among: impl Fn(&Stored) -> bool) {
        let mut found: Vec<(bool, bool, u64, usize)> = self
            .cookies
            .iter()
            .enumerate()
            .filter(|(_, s)| among(s))
            .map(|(i, s)| (!s.cookie.expired(now), s.cookie.secure, s.used.get(), i))
            .collect();
        found.sort_unstable();
        found.truncate(n);
        let gone: HashSet<usize> = found.into_iter().map(|(.., i)| i).collect();
        let mut i = 0;
        self.cookies.retain(|_| {
            i += 1;
            !gone.contains(&(i - 1))
        });
    }

    /// The cookies for `url`, whatever their `SameSite`.
    pub fn shown(&self, url: &Url) -> Vec<lumen_common::net::CookieInfo> {
        let now = unix_now();
        let found = self.cookies.iter().map(|s| &s.cookie);
        found
            .filter(|c| !c.expired(now) && c.matches(url))
            .map(|c| lumen_common::net::CookieInfo {
                name: c.name.clone(),
                value: c.value.clone(),
                domain: format!("{}{}", if c.domain_suffixed { "." } else { "" }, c.domain),
                path: c.path.clone(),
                expires: c.expires,
                secure: c.secure,
                http_only: c.http_only,
                same_site: c.same_site,
            })
            .collect()
    }

    /// The `Cookie` header of a request to `url`: `name=value; name=value`,
    /// longest path first, then oldest first. Without `http_only`, what
    /// `document.cookie` shows.
    pub fn header(&self, url: &Url, context: SiteContext, http_only: bool) -> String {
        let now = unix_now();
        let mut found: Vec<&Stored> = self
            .cookies
            .iter()
            .filter(|s| {
                let same_site = match s.cookie.same_site {
                    SameSite::None => true,
                    SameSite::Strict => context == SiteContext::Strict,
                    SameSite::Lax => context >= SiteContext::Lax,
                    SameSite::Unspecified => {
                        context >= SiteContext::Lax
                            || (context == SiteContext::LaxUnsafe
                                && now.saturating_sub(s.created) <= LAX_UNSAFE_AGE.as_secs())
                    }
                };
                same_site
                    && (http_only || !s.cookie.http_only)
                    && !s.cookie.expired(now)
                    && s.cookie.matches(url)
            })
            .collect();
        found.sort_by_key(|s| std::cmp::Reverse(s.cookie.path.len()));
        let mut out = String::new();
        for Stored { cookie, used, .. } in found {
            used.set(now);
            if !out.is_empty() {
                out.push_str("; ");
            }
            out.push_str(&cookie.name);
            out.push('=');
            out.push_str(&cookie.value);
        }
        out
    }
}

/// RFC 6265 §5.1.4 default-path of a request path.
fn default_path(path: &str) -> &str {
    match path.rfind('/') {
        Some(0) | None => "/",
        Some(i) => &path[..i],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    /// What a same-site request to `there` carries after `set` from `from`.
    fn seen(set: &str, from: &str, there: &str) -> String {
        let mut jar = Jar::default();
        jar.set(set, &url(from), SiteContext::Strict);
        jar.header(&url(there), SiteContext::Strict, true)
    }

    /// A site cannot fill the jar, from any of its hosts, and keeps its
    /// secure and its used cookies when it tries.
    #[test]
    fn cookies_per_site_are_limited() {
        let mut jar = Jar::default();
        let page = url("https://a.flood.com/");
        jar.set("safe=1; Secure", &page, SiteContext::Strict);
        jar.set("read=1", &page, SiteContext::Strict);
        jar.set("other=1", &url("https://ex.com/"), SiteContext::Strict);
        for s in &jar.cookies[1..] {
            s.used.set(5);
        }
        for i in 0..SITE_LIMIT.max - 2 {
            let host = url(&format!("https://h{}.flood.com/", i % 7));
            jar.set(&format!("n{i}=1"), &host, SiteContext::Strict);
            jar.cookies.last().unwrap().used.set(1);
        }
        assert_eq!(jar.cookies.len(), SITE_LIMIT.max + 1);
        jar.set_from_script("one=more", &page, SiteContext::Strict);
        assert_eq!(jar.cookies.len(), SITE_LIMIT.keep + 1);
        let left = jar.header(&page, SiteContext::Strict, true);
        assert_eq!(left, "safe=1; read=1; one=more");
        let other = jar.header(&url("https://ex.com/"), SiteContext::Strict, true);
        assert_eq!(other, "other=1");
    }

    /// The whole jar is limited too (when a file is loaded as well), at the
    /// expense of the sites with the most cookies.
    #[test]
    fn the_jar_is_limited() {
        let cookie = |host: String, i: usize| CookieIn {
            domain: host,
            domain_suffixed: false,
            path: "/".to_owned(),
            name: format!("n{i}"),
            value: "1".to_owned(),
            expires: Some(unix_now() + 1000),
            secure: true,
            http_only: false,
            same_site: SameSite::Unspecified,
        };
        let mut jar = Jar::default();
        for site in 0..500 {
            assert!(jar.insert(cookie(format!("small{site}.com"), 0), 0));
        }
        for i in 0..4_000 {
            assert!(jar.insert(cookie(format!("flood{}.com", i / 170), i), 0));
            assert!(jar.cookies.len() <= JAR_LIMIT.max);
        }
        let small = |s: &&Stored| s.cookie.domain.starts_with("small");
        assert_eq!(jar.cookies.iter().filter(small).count(), 500);
    }

    #[test]
    fn domains_paths_and_secure() {
        let a = "https://www.ex.com/a/b";
        assert_eq!(seen("k=1", a, "https://www.ex.com/a/c"), "k=1");
        assert_eq!(seen("k=1", a, "https://www.ex.com/ab"), "", "default path");
        assert_eq!(seen("k=1; Path=rel", a, "https://www.ex.com/a/c"), "k=1");
        assert_eq!(seen("k=1; Path=/", a, "https://ex.com/"), "", "host-only");
        let wide = "k=1; Path=/; Domain=.Ex.com";
        for there in ["https://ex.com/", "https://x.y.ex.com/"] {
            assert_eq!(seen(wide, a, there), "k=1");
        }
        assert_eq!(seen(wide, a, "https://notex.com/"), "");
        assert_eq!(
            seen("k=1; Path=/; Domain=other.com", a, "https://other.com/"),
            ""
        );
        assert_eq!(
            seen(
                "k=1; Path=/; Domain=a.www.ex.com",
                a,
                "https://a.www.ex.com/"
            ),
            ""
        );
        let secure = "k=1; Path=/; Secure";
        assert_eq!(seen(secure, a, "http://www.ex.com/"), "");
        assert_eq!(
            seen(secure, "http://www.ex.com/", "https://www.ex.com/"),
            ""
        );
        assert_eq!(
            seen(secure, "http://127.0.0.1/", "http://127.0.0.1:81/"),
            "k=1"
        );
    }

    #[test]
    fn public_suffixes_own_no_cookies() {
        for (host, domain) in [
            ("evil.github.io", "github.io"),
            ("evil.co.uk", "co.uk"),
            ("evil.com", "com"),
            ("evil.com", ".com"),
            ("a.b.kobe.jp", "b.kobe.jp"),
        ] {
            let from = format!("https://{host}/");
            let set = format!("k=1; Path=/; Domain={domain}");
            assert_eq!(seen(&set, &from, &from), "", "{host} {domain}");
        }
        // The suffix itself may name itself, for itself only.
        let own = "k=1; Path=/; Domain=github.io";
        assert_eq!(seen(own, "https://github.io/", "https://github.io/"), "k=1");
        assert_eq!(
            seen(own, "https://github.io/", "https://bob.github.io/"),
            ""
        );
        let own = "k=1; Path=/; Domain=127.0.0.1";
        assert_eq!(seen(own, "http://127.0.0.1/", "http://127.0.0.1/"), "k=1");
        // One planted by an earlier version is not restored.
        let mut jar = Jar::default();
        let mut old = CookieIn::parse(
            "k=1; Domain=ex.com; Max-Age=60",
            &url("https://ex.com/"),
            SiteContext::Strict,
            unix_now(),
        )
        .unwrap();
        assert!(jar.insert(old.clone(), 0));
        old.domain = "github.io".to_owned();
        assert!(!jar.insert(old, 0));
    }

    #[test]
    fn same_site_matrix() {
        use SiteContext::*;
        let page = url("https://ex.com/");
        let mut jar = Jar::default();
        for set in [
            "none=1; SameSite=None; Secure",
            "insecure=1; SameSite=None",
            "lax=1; SameSite=Lax",
            "strict=1; SameSite=Strict",
            "plain=1",
        ] {
            jar.set(set, &page, Strict);
        }
        assert_eq!(jar.header(&page, CrossSite, true), "none=1");
        assert_eq!(jar.header(&page, LaxUnsafe, true), "none=1; plain=1");
        assert_eq!(jar.header(&page, Lax, true), "none=1; lax=1; plain=1");
        assert_eq!(
            jar.header(&page, Strict, true),
            "none=1; lax=1; strict=1; plain=1"
        );
        // Two minutes later the plain cookie is Lax; setting the same value
        // again does not renew it.
        for stored in &mut jar.cookies {
            stored.created -= 121;
        }
        jar.set("plain=1", &page, Strict);
        assert_eq!(jar.header(&page, LaxUnsafe, true), "none=1");
        jar.set("plain=2", &page, Strict);
        assert_eq!(jar.header(&page, LaxUnsafe, true), "none=1; plain=2");
        // Cross-site subresources only set SameSite=None cookies.
        let mut jar = Jar::default();
        for set in [
            "none=1; SameSite=None; Secure",
            "plain=1",
            "lax=1; SameSite=Lax",
        ] {
            jar.set(set, &page, CrossSite);
        }
        assert_eq!(jar.header(&page, Strict, true), "none=1");
    }

    #[test]
    fn deleted_and_persistent() {
        let page = url("https://ex.com/");
        let mut jar = Jar::default();
        jar.set("a=1; Max-Age=100", &page, SiteContext::Strict);
        jar.set("b=1", &page, SiteContext::Strict);
        jar.set("c=1; HttpOnly", &page, SiteContext::Strict);
        let names =
            |jar: &Jar| -> Vec<String> { jar.persistent().map(|(c, _)| c.name.clone()).collect() };
        assert_eq!(names(&jar), ["a"]);
        jar.set_from_script("c=2", &page, SiteContext::Strict);
        jar.set_from_script("d=1; HttpOnly", &page, SiteContext::Strict);
        assert_eq!(
            jar.header(&page, SiteContext::Strict, true),
            "a=1; b=1; c=1"
        );
        assert_eq!(jar.header(&page, SiteContext::Strict, false), "a=1; b=1");
        jar.set("a=; Max-Age=0", &page, SiteContext::Strict);
        jar.set(
            "b=; Expires=Thu, 01 Jan 1970 00:00:00 GMT",
            &page,
            SiteContext::Strict,
        );
        assert_eq!(jar.header(&page, SiteContext::Strict, false), "");
        assert!(names(&jar).is_empty());
    }

    /// Values accepted by Chrome 159 for the same assignments.
    #[test]
    fn prefixes_are_enforced() {
        let page = "https://www.ex.com/a/b";
        for (set, kept) in [
            ("__Secure-a=1", false),
            ("__secure-a=1", false),
            ("__Secure-a=1; Secure", true),
            ("__Host-a=1; Secure", false),
            ("__Host-a=1; Path=/", false),
            ("__HOST-a=1; Secure; Path=/; Domain=www.ex.com", false),
            ("__Host-a=1; Secure; Path=/; Domain=ex.com", false),
            ("__Host-a=1; Secure; Path=/", true),
            ("__Http-a=1; Secure", false),
            ("__Http-a=1; Secure; HttpOnly", true),
            ("__Host-Http-a=1; Secure; HttpOnly", false),
            ("__Host-Http-a=1; Secure; Path=/; HttpOnly", true),
            ("__Hosta=1", true),
        ] {
            assert_eq!(!seen(set, page, page).is_empty(), kept, "{set}");
        }
    }

    /// An insecure response neither replaces, deletes nor shadows a cookie
    /// a secure one set.
    #[test]
    fn insecure_responses_leave_secure_cookies_alone() {
        let secure = url("https://www.ex.com/login/");
        let check = |set: &str, from: &str, expected: &str| {
            let mut jar = Jar::default();
            jar.set(
                "s=good; Secure; Domain=ex.com; Path=/login",
                &secure,
                SiteContext::Strict,
            );
            jar.set(set, &url(from), SiteContext::Strict);
            assert_eq!(
                jar.header(&secure, SiteContext::Strict, true),
                expected,
                "{set}"
            );
        };
        for set in [
            "s=evil; Domain=ex.com; Path=/login",
            "s=; Max-Age=0; Domain=ex.com; Path=/login",
            "s=evil; Path=/login",
            "s=evil; Path=/login/deeper",
            "s=evil; Domain=ex.com; Path=/login/",
        ] {
            check(set, "http://www.ex.com/login/", "s=good");
        }
        check(
            "s=evil; Domain=ex.com; Path=/login",
            "http://evil.ex.com/",
            "s=good",
        );
        // Not in its way: another name, or a path above the secure one's.
        check("t=1; Path=/", "http://www.ex.com/", "s=good; t=1");
        check("s=1; Path=/", "http://www.ex.com/", "s=good; s=1");
        check(
            "s=new; Secure; Domain=ex.com; Path=/login",
            "https://www.ex.com/",
            "s=new",
        );
    }
}
