//! A cookie handed to the jar by the importer, with the attributes to
//! re-install it.
//!
//! Browsers store `(host, path, name, value, expiry, secure, http_only)`; the
//! jar wants a `Set-Cookie` line plus the origin it belongs to. A leading
//! `.` in the host means the cookie was valid for subdomains (a `Domain`
//! attribute, not host-only).

use lumen_common::Url;

/// One imported cookie.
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
}

impl CookieIn {
    /// The URL the cookie was set from (scheme, host, path).
    pub fn base_uri(&self) -> Option<Url> {
        let scheme = if self.secure { "https" } else { "http" };
        Url::parse(&format!("{scheme}://{}{}", self.domain, self.path)).ok()
    }

    /// `Set-Cookie` attributes re-creating the stored scope and lifetime.
    pub fn set_cookie_attributes(&self) -> Vec<String> {
        let mut out = vec![format!("; Path={}", self.path)];
        if self.domain_suffixed {
            out.push(format!("; Domain={}", self.domain));
        }
        if let Some(expires) = self.expires {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            if expires > now {
                out.push(format!("; Max-Age={}", expires - now));
            }
        }
        if self.secure {
            out.push("; Secure".to_owned());
        }
        if self.http_only {
            out.push("; HttpOnly".to_owned());
        }
        out
    }
}

/// The attributes of a cookie that `document.cookie` cares about, read from
/// a `Set-Cookie` string (the script's input, or a stored cookie's
/// serialization, which keeps the attributes it was set with).
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Attributes<'a> {
    pub http_only: bool,
    pub secure: bool,
    /// The `Domain` attribute without a leading dot (a domain cookie).
    pub domain: Option<&'a str>,
    /// The `Path` attribute, when it is a valid (`/`-prefixed) path.
    pub path: Option<&'a str>,
}

impl<'a> Attributes<'a> {
    pub fn parse(set_cookie: &'a str) -> Attributes<'a> {
        let mut out = Attributes::default();
        for part in set_cookie.split(';').skip(1) {
            let (key, value) = match part.split_once('=') {
                Some((k, v)) => (k.trim(), v.trim()),
                None => (part.trim(), ""),
            };
            if key.eq_ignore_ascii_case("httponly") {
                out.http_only = true;
            } else if key.eq_ignore_ascii_case("secure") {
                out.secure = true;
            } else if key.eq_ignore_ascii_case("domain") {
                let domain = value.trim_start_matches('.');
                out.domain = (!domain.is_empty()).then_some(domain);
            } else if key.eq_ignore_ascii_case("path") {
                out.path = value.starts_with('/').then_some(value);
            }
        }
        out
    }
}

/// The `Cookie` header value a request to `url` would carry from `agent`'s
/// shared jar (domain, path and `Secure` matching, unexpired), longest path
/// first, as `name=value; name=value`. `include_http_only` also sends
/// `HttpOnly` cookies (WebSocket handshakes carry them; `document.cookie`
/// does not).
///
/// ureq's jar exposes only lookups by `(domain, path, name)` plus each
/// cookie's `Set-Cookie` serialization, so the candidate domains (the host
/// and its parents) and paths (every path-matching prefix) are probed for
/// every stored name.
pub(crate) fn jar_cookies(agent: &ureq::Agent, url: &Url, include_http_only: bool) -> String {
    if !matches!(url.scheme(), "http" | "https") {
        return String::new();
    }
    let Some(host) = url.host_str() else {
        return String::new();
    };
    let https = url.scheme() == "https";
    let jar = agent.cookie_jar_lock();
    let mut names: Vec<String> = jar.iter().map(|c| c.name().to_owned()).collect();
    names.sort_unstable();
    names.dedup();
    // (path length, "name=value")
    let mut found: Vec<(usize, String)> = Vec::new();
    for name in &names {
        for domain in matching_domains(host) {
            for path in matching_paths(url.path()) {
                let Some(c) = jar.get(domain, path, name) else {
                    continue;
                };
                let serialized = c.to_string();
                let attrs = Attributes::parse(&serialized);
                // A cookie stored under a parent domain applies only when it
                // is a domain cookie (not host-only).
                if (attrs.http_only && !include_http_only)
                    || (attrs.secure && !https)
                    || (domain != host && attrs.domain.is_none())
                {
                    continue;
                }
                found.push((path.len(), format!("{}={}", c.name(), c.value())));
            }
        }
    }
    drop(jar);
    found.sort_by_key(|f| std::cmp::Reverse(f.0));
    let mut out = String::new();
    for (_, pair) in found {
        if !out.is_empty() {
            out.push_str("; ");
        }
        out.push_str(&pair);
    }
    out
}

/// Store every `Set-Cookie` value of a response to `url` in `agent`'s shared
/// jar (ureq's own storage drops `HttpOnly`/`Secure`, so the attributes are
/// re-parsed from the raw header).
pub(crate) fn store_set_cookies<'a>(
    agent: &ureq::Agent,
    url: &Url,
    values: impl Iterator<Item = &'a str>,
) {
    let mut url = url.clone();
    url.set_fragment(None);
    let Ok(uri) = url.as_str().parse::<ureq::http::Uri>() else {
        return;
    };
    let mut jar = agent.cookie_jar_lock();
    for value in values {
        if let Ok(cookie) = ureq::Cookie::parse(value.to_owned(), &uri) {
            let _ = jar.insert(cookie, &uri);
        }
    }
}

/// Record a `Set-Cookie` value received from `url` in the persistent list
/// (`NetFetcher::save_cookies` writes it): a stored cookie of the same
/// name/domain/path is replaced, and only cookies with a future expiry are
/// kept — session cookies live in the jar only, and a deletion (`Max-Age=0`
/// or a past `Expires`) removes the persisted copy.
pub(crate) fn remember_set_cookie(list: &mut Vec<CookieIn>, set_cookie: &str, url: &Url, now: u64) {
    let Ok(parsed) = cookie::Cookie::parse(set_cookie.to_owned()) else {
        return;
    };
    let Some(host) = url.host_str() else {
        return;
    };
    let host = host.to_ascii_lowercase();
    let domain = parsed.domain().map_or_else(
        || host.clone(),
        |d| d.trim_start_matches('.').to_ascii_lowercase(),
    );
    // The jar rejects a Domain that does not cover the request host; do the
    // same so persistence never widens a cookie's scope.
    if domain != host && !host.ends_with(&format!(".{domain}")) {
        return;
    }
    let domain_suffixed = parsed.domain().is_some();
    let path = parsed
        .path()
        .map_or_else(|| default_path(url.path()).to_owned(), str::to_owned);
    let name = parsed.name().to_owned();
    list.retain(|c| !(c.domain == domain && c.path == path && c.name == name));
    if name.is_empty() {
        return;
    }
    let expires = match (parsed.max_age(), parsed.expires_datetime()) {
        (Some(max_age), _) => {
            let at = i64::try_from(now)
                .unwrap_or(i64::MAX)
                .saturating_add(max_age.whole_seconds());
            u64::try_from(at).unwrap_or(u64::MAX)
        }
        (None, Some(time)) => u64::try_from(time.unix_timestamp()).unwrap_or(0),
        (None, None) => return,
    };
    if expires <= now {
        return;
    }
    list.push(CookieIn {
        domain,
        domain_suffixed,
        path,
        name,
        value: parsed.value().to_owned(),
        expires: Some(expires),
        secure: parsed.secure().unwrap_or(false),
        http_only: parsed.http_only().unwrap_or(false),
    });
}

/// RFC 6265 §5.1.4 default-path of a request path.
pub(crate) fn default_path(path: &str) -> &str {
    match path.rfind('/') {
        Some(0) | None => "/",
        Some(i) => &path[..i],
    }
}

/// Every cookie path that path-matches `path` (RFC 6265 §5.1.4).
pub(crate) fn matching_paths(path: &str) -> impl Iterator<Item = &str> {
    let bytes = path.as_bytes();
    (1..=path.len())
        .filter(move |&k| k == bytes.len() || bytes[k - 1] == b'/' || bytes[k] == b'/')
        .map(move |k| &path[..k])
}

/// `host` and every parent domain of it (the domains a cookie sent to `host`
/// can be stored under). IP addresses only match themselves.
pub(crate) fn matching_domains(host: &str) -> impl Iterator<Item = &str> {
    let is_ip = host.starts_with('[') || host.parse::<std::net::Ipv4Addr>().is_ok();
    std::iter::once(host).chain(
        host.match_indices('.')
            .filter(move |_| !is_ip)
            .map(move |(i, _)| &host[i + 1..]),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attributes() {
        let a = Attributes::parse("a=b; Path=/x; Domain=.Ex.com; Secure; HttpOnly");
        assert!(a.http_only && a.secure);
        assert_eq!(a.domain, Some("Ex.com"));
        assert_eq!(a.path, Some("/x"));
        assert_eq!(
            Attributes::parse("httponly=1; path=rel"),
            Attributes::default()
        );
    }

    #[test]
    fn path_and_domain_candidates() {
        assert_eq!(default_path("/a/b/c"), "/a/b");
        assert_eq!(default_path("/a"), "/");
        let paths: Vec<_> = matching_paths("/a/bc/d").collect();
        assert_eq!(paths, ["/", "/a", "/a/", "/a/bc", "/a/bc/", "/a/bc/d"]);
        let domains: Vec<_> = matching_domains("www.ex.com").collect();
        assert_eq!(domains, ["www.ex.com", "ex.com", "com"]);
        assert_eq!(matching_domains("10.0.0.1").count(), 1);
    }
}
