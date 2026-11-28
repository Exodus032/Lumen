//! # lumen-net (WP1) — resource loading
//!
//! [`NetFetcher`] implements [`lumen_common::net::Fetcher`] for the whole
//! process (see `PLAN.md` WP1):
//!
//! * `http`/`https` through **one** shared [`ureq::Agent`]: rustls, connection
//!   pool, cookie jar, transparent gzip/brotli decoding, at most
//!   [`MAX_REDIRECTS`] redirects, 30 s connect/response/per-read timeouts and a
//!   [`BODY_LIMIT`] of 32 MiB on the decoded body (→ [`Error::TooLarge`]).
//!   Non-2xx statuses are returned as `Ok(Response)`.
//! * `data:` (percent-encoded and base64), `file:` (MIME from the extension,
//!   directories as an HTML listing), `about:blank` and `about:newtab`.
//! * A bounded in-memory LRU cache (8 MiB total budget, `GET` only) honouring
//!   `Cache-Control`/`Expires` and [`CacheMode`].
//!
//! When a response carries no `Content-Type`, one is sniffed from the body
//! (image magic bytes, HTML signatures, otherwise `text/plain`) and added.

#![forbid(unsafe_code)]

mod cache;
mod cookie;
mod local;
mod sniff;

use std::io::{BufRead, Read};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use lumen_common::net::{CacheMode, Destination, Fetcher, Method, Request, Response};
use lumen_common::{Error, Result, Url};
use ureq::ResponseExt;

use crate::cache::MemoryCache;
pub use crate::cookie::CookieIn;

/// Maximum (decoded) body size of any response: 32 MiB.
pub const BODY_LIMIT: usize = 32 * 1024 * 1024;
/// Maximum number of redirects followed before failing.
pub const MAX_REDIRECTS: u32 = 10;
/// Connect, response-header and per-read timeout.
pub const TIMEOUT: Duration = Duration::from_secs(30);
/// `User-Agent` sent with every HTTP request.
pub const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Lumen/0.1";

/// Process-wide fetcher: one ureq agent (connection pool, cookie jar) and one
/// bounded in-memory HTTP cache (8 MiB), shared by all tabs.
pub struct NetFetcher {
    agent: ureq::Agent,
    cache: Mutex<MemoryCache>,
    /// `%APPDATA%\Lumen\cookies.tsv` when persistence is enabled.
    cookie_file: Option<PathBuf>,
    /// Cookies imported from another browser (what `save_cookies` writes).
    imported: Mutex<Vec<CookieIn>>,
}

impl std::fmt::Debug for NetFetcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NetFetcher")
            .field("cache", &*self.cache())
            .finish_non_exhaustive()
    }
}

impl Default for NetFetcher {
    fn default() -> Self {
        NetFetcher::new()
    }
}

impl NetFetcher {
    /// Create the fetcher (cheap: no connections are opened until first use).
    pub fn new() -> NetFetcher {
        let config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(MAX_REDIRECTS)
            .max_redirects_will_error(true)
            .user_agent(USER_AGENT)
            .timeout_resolve(Some(TIMEOUT))
            .timeout_connect(Some(TIMEOUT))
            .timeout_send_request(Some(TIMEOUT))
            .timeout_send_body(Some(TIMEOUT))
            .timeout_recv_response(Some(TIMEOUT))
            .timeout_per_read(Some(TIMEOUT))
            .build();
        NetFetcher {
            agent: ureq::Agent::new_with_config(config),
            cache: Mutex::default(),
            cookie_file: None,
            imported: Mutex::default(),
        }
    }

    /// Persist imported cookies at `path` and re-install the ones already
    /// written there.
    ///
    /// Only imported cookies are persisted; browsing-session cookies stay in
    /// memory (the request that needs them, staying signed in, is importing).
    pub fn with_cookie_file(path: PathBuf) -> NetFetcher {
        let mut fetcher = NetFetcher::new();
        fetcher.cookie_file = Some(path.clone());
        if let Ok(file) = std::fs::File::open(&path) {
            fetcher.load_cookies(std::io::BufReader::new(file));
        }
        fetcher
    }

    /// The default cookie file, `%APPDATA%\\Lumen\\cookies.tsv`, or `None`.
    pub fn default_cookie_file() -> Option<PathBuf> {
        std::env::var_os("APPDATA").map(|d| Path::new(&d).join("Lumen").join("cookies.tsv"))
    }

    /// Import cookies (e.g. from another browser) into the jar and remember
    /// them for [`NetFetcher::save_cookies`]. Returns how many were accepted.
    pub fn import_cookies(&self, cookies: &[CookieIn]) -> usize {
        let mut jar = self.agent.cookie_jar_lock();
        let mut accepted = 0;
        for cookie in cookies {
            let Some(uri) = cookie
                .base_uri()
                .and_then(|u| u.as_str().parse::<ureq::http::Uri>().ok())
            else {
                continue;
            };
            let mut set_cookie = format!("{}={}", cookie.name, cookie.value);
            for extra in cookie.set_cookie_attributes() {
                set_cookie.push_str(&extra);
            }
            if let Ok(parsed) = ureq::Cookie::parse(set_cookie, &uri)
                && jar.insert(parsed, &uri).is_ok()
            {
                accepted += 1;
            }
        }
        drop(jar);
        if accepted > 0
            && let Ok(mut kept) = self.imported.lock()
        {
            for cookie in cookies {
                if let Some(i) = kept
                    .iter()
                    .position(|k: &CookieIn| {
                        k.domain == cookie.domain && k.path == cookie.path && k.name == cookie.name
                    })
                {
                    kept[i] = cookie.clone();
                } else {
                    kept.push(cookie.clone());
                }
            }
        }
        accepted
    }

    /// Rewrite the cookie file with the imported cookies.
    pub fn save_cookies(&self) {
        let Some(path) = &self.cookie_file else {
            return;
        };
        let Ok(kept) = self.imported.lock() else {
            return;
        };
        let now = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let mut text = String::new();
        for c in kept.iter().filter(|c| c.expires.is_some_and(|e| e > now)) {
            let expires = c.expires.map_or_else(|| "0".to_owned(), |e| e.to_string());
            text.push_str(&format!(
                "{}{}\t{}\t{}\t{}\t{expires}\t{}\t{}\n",
                if c.domain_suffixed { "." } else { "" },
                c.domain,
                c.path,
                c.name,
                c.value,
                u8::from(c.secure),
                u8::from(c.http_only),
            ));
        }
        drop(kept);
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = path.with_extension("tsv.tmp");
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }

    /// Load cookies from a file written by [`NetFetcher::save_cookies`].
    pub fn load_cookies(&self, reader: impl BufRead) {
        let mut cookies = Vec::new();
        for line in reader.lines().map_while(std::result::Result::ok) {
            let mut cols = line.split('\t');
            let (Some(domain), Some(path), Some(name), Some(value), Some(expires)) = (
                cols.next(),
                cols.next(),
                cols.next(),
                cols.next(),
                cols.next(),
            ) else {
                continue;
            };
            let expires = expires.parse::<u64>().unwrap_or(0);
            cookies.push(CookieIn {
                domain_suffixed: domain.starts_with('.'),
                domain: domain.trim_start_matches('.').to_owned(),
                path: path.to_owned(),
                name: name.to_owned(),
                value: value.to_owned(),
                expires: (expires > 0).then_some(expires),
                secure: cols.next() == Some("1"),
                http_only: cols.next() == Some("1"),
            });
        }
        self.import_cookies(&cookies);
    }
    fn cache(&self) -> MutexGuard<'_, MemoryCache> {
        self.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn fetch_http(&self, request: &Request) -> Result<Response> {
        let key = without_fragment(&request.url);
        match request.method {
            Method::Get if request.cache == CacheMode::Default => {
                if let Some(mut hit) = self.cache().get(key, Instant::now()) {
                    hit.url.set_fragment(request.url.fragment());
                    return Ok(hit);
                }
            }
            Method::Post | Method::Put | Method::Delete | Method::Patch => self.cache().remove(key),
            Method::Get | Method::Head | Method::Options => {}
        }

        let response = self.load_http(request)?;

        match request.method {
            Method::Get if request.cache != CacheMode::NoStore => {
                self.cache()
                    .store(&response, Instant::now(), SystemTime::now());
            }
            Method::Post | Method::Put | Method::Delete | Method::Patch => {
                self.cache().remove(without_fragment(&response.url))
            }
            _ => {}
        }
        Ok(response)
    }

    /// One network round trip (plus redirects), fully buffering the body.
    fn load_http(&self, request: &Request) -> Result<Response> {
        let uri = without_fragment(&request.url);
        let method = match request.method {
            Method::Get => ureq::http::Method::GET,
            Method::Head => ureq::http::Method::HEAD,
            Method::Post => ureq::http::Method::POST,
            Method::Put => ureq::http::Method::PUT,
            Method::Delete => ureq::http::Method::DELETE,
            Method::Patch => ureq::http::Method::PATCH,
            Method::Options => ureq::http::Method::OPTIONS,
        };
        let mut builder = ureq::http::Request::builder().method(method).uri(uri);
        let has_header = |name: &str| {
            request
                .headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case(name))
        };
        if !has_header("accept") {
            builder = builder.header("Accept", accept_for(request.destination));
        }
        if !has_header("referer")
            && let Some(referer) = request
                .referrer
                .as_ref()
                .and_then(|r| referer_value(r, &request.url))
        {
            builder = builder.header("Referer", referer);
        }
        for (name, value) in &request.headers {
            builder = builder.header(name.as_str(), value.as_str());
        }
        let invalid = |e: ureq::http::Error| Error::Other(format!("invalid request: {e}"));
        let result = match &request.body {
            Some(body) => self
                .agent
                .run(builder.body(body.as_slice()).map_err(invalid)?),
            None => self.agent.run(builder.body(()).map_err(invalid)?),
        };
        let mut res = result.map_err(map_ureq_error)?;

        let final_uri = res.get_uri().to_string();
        let url = if final_uri == uri {
            request.url.clone()
        } else {
            let mut url = Url::parse(&final_uri)?;
            if url.fragment().is_none() {
                url.set_fragment(request.url.fragment());
            }
            url
        };
        let status = res.status().as_u16();
        let mut headers: Vec<(String, String)> = res
            .headers()
            .iter()
            .map(|(k, v)| {
                (
                    k.as_str().to_owned(),
                    String::from_utf8_lossy(v.as_bytes()).into_owned(),
                )
            })
            .collect();

        let body = if request.method == Method::Head {
            Vec::new()
        } else {
            let declared = res
                .headers()
                .get("content-length")
                .and_then(|v| v.to_str().ok()?.trim().parse::<u64>().ok());
            if declared.is_some_and(|len| len > BODY_LIMIT as u64) {
                return Err(Error::TooLarge);
            }
            let capacity = declared.map_or(0, |len| len as usize);
            let mut body = Vec::with_capacity(capacity);
            res.body_mut()
                .with_config()
                .limit(BODY_LIMIT as u64)
                .reader()
                .read_to_end(&mut body)
                .map_err(|e| map_ureq_error(ureq::Error::from(e)))?;
            body.shrink_to_fit();
            body
        };

        if request.method != Method::Head
            && !matches!(status, 204 | 304)
            && !headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        {
            headers.push(("content-type".to_owned(), sniff::sniff(&body).to_owned()));
        }
        Ok(Response {
            url,
            status,
            headers,
            body,
        })
    }
}

impl Fetcher for NetFetcher {
    fn fetch(&self, request: &Request) -> Result<Response> {
        match request.url.scheme() {
            "http" | "https" => self.fetch_http(request),
            "data" => local::fetch_data(request),
            "file" => local::fetch_file(request),
            "about" => local::fetch_about(request),
            other => Err(Error::UnsupportedScheme(other.to_owned())),
        }
    }

    /// Non-`HttpOnly` imported cookies that apply to `url`, in the
    /// `name=value; name=value` shape `document.cookie` uses.
    ///
    /// The jar itself cannot be enumerated with attributes (ureq exposes only
    /// name and value), so this reads the imported list, which is also what
    /// [`NetFetcher::save_cookies`] persists.
    fn document_cookies(&self, url: &Url) -> String {
        if !matches!(url.scheme(), "http" | "https") {
            return String::new();
        }
        let Some(host) = url.host_str() else {
            return String::new();
        };
        let path = url.path();
        let now = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let Ok(kept) = self.imported.lock() else {
            return String::new();
        };
        let mut out = String::new();
        for cookie in kept.iter() {
            if cookie.http_only || cookie.expires.is_some_and(|e| e <= now) {
                continue;
            }
            let host_matches = if cookie.domain_suffixed {
                host == cookie.domain
                    || host
                        .strip_suffix(&cookie.domain)
                        .is_some_and(|prefix| prefix.ends_with('.'))
            } else {
                host.eq_ignore_ascii_case(&cookie.domain)
            };
            let path_matches = path.starts_with(cookie.path.as_str())
                && (path.len() == cookie.path.len()
                    || cookie.path.ends_with('/')
                    || path.as_bytes()[cookie.path.len()] == b'/');
            if !host_matches || !path_matches || (cookie.secure && url.scheme() != "https") {
                continue;
            }
            if !out.is_empty() {
                out.push_str("; ");
            }
            out.push_str(&cookie.name);
            out.push('=');
            out.push_str(&cookie.value);
        }
        out
    }

    /// Store one script-written cookie, as `document.cookie = "a=b; Path=/"`.
    /// `HttpOnly` is refused, per the DOM.
    fn set_document_cookie(&self, url: &Url, cookie: &str) {
        let Some(host) = url.host_str() else {
            return;
        };
        let mut parts = cookie.split(';');
        let Some((name, value)) = parts.next().and_then(|p| p.split_once('=')) else {
            return;
        };
        let (name, value) = (name.trim(), value.trim());
        if name.is_empty() {
            return;
        }
        let mut set = CookieIn {
            domain: host.to_owned(),
            domain_suffixed: false,
            path: url.path().to_owned(),
            name: name.to_owned(),
            value: value.to_owned(),
            expires: None,
            secure: url.scheme() == "https",
            http_only: false,
        };
        set.path.truncate(set.path.rfind('/').map_or(1, |i| i.max(1)));
        let mut max_age = None;
        let mut expires = None;
        for part in parts {
            let Some((key, val)) = part.split_once('=') else {
                continue;
            };
            match key.trim().to_ascii_lowercase().as_str() {
                "path" if val.trim().starts_with('/') => {
                    set.path = val.trim().to_owned();
                }
                "domain" => {
                    set.domain = val.trim().trim_start_matches('.').to_owned();
                    set.domain_suffixed = true;
                }
                "secure" => set.secure = true,
                "httponly" => {}
                "max-age" => max_age = val.trim().parse::<i64>().ok(),
                _ => {}
            }
        }
        if let Some(secs) = max_age {
            let now = SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            expires = Some(now.saturating_add_signed(secs));
        }
        set.expires = expires;
        if let Ok(mut kept) = self.imported.lock() {
            if let Some(i) = kept.iter().position(|k| {
                k.domain.eq_ignore_ascii_case(&set.domain)
                    && k.path == set.path
                    && k.name == set.name
            }) {
                kept[i] = set;
            } else {
                kept.push(set);
            }
        }
    }
}

/// The URL serialization without its `#fragment`.
pub(crate) fn without_fragment(url: &Url) -> &str {
    let s = url.as_str();
    match url.fragment() {
        Some(fragment) => &s[..s.len() - fragment.len() - 1],
        None => s,
    }
}

/// `Accept` header value per destination (Chromium-like, minus formats we
/// cannot decode).
fn accept_for(destination: Destination) -> &'static str {
    match destination {
        Destination::Document => {
            "text/html,application/xhtml+xml,application/xml;q=0.9,image/webp,*/*;q=0.8"
        }
        Destination::Style => "text/css,*/*;q=0.1",
        Destination::Image => "image/webp,image/png,image/gif,image/jpeg,image/*;q=0.8,*/*;q=0.5",
        Destination::Script | Destination::Font | Destination::Other => "*/*",
    }
}

/// `Referer` value under the default `strict-origin-when-cross-origin` policy:
/// full URL (no fragment/credentials) for same-origin requests, the origin for
/// cross-origin ones, nothing on an HTTPS → HTTP downgrade or for non-HTTP
/// referrers.
fn referer_value(referrer: &Url, target: &Url) -> Option<String> {
    if !matches!(referrer.scheme(), "http" | "https") {
        return None;
    }
    if referrer.scheme() == "https" && target.scheme() != "https" {
        return None;
    }
    if referrer.origin() == target.origin() {
        let mut url = referrer.clone();
        url.set_fragment(None);
        // Infallible for http(s) URLs, which always have a host.
        let _ = url.set_username("");
        let _ = url.set_password(None);
        Some(url.into())
    } else {
        Some(format!("{}/", referrer.origin().ascii_serialization()))
    }
}

fn map_ureq_error(error: ureq::Error) -> Error {
    use std::io::ErrorKind;
    match error {
        ureq::Error::Timeout(_) => Error::Timeout,
        ureq::Error::BodyExceedsLimit(_) => Error::TooLarge,
        ureq::Error::BadUri(uri) => Error::InvalidUrl(uri),
        ureq::Error::Decompress(encoding, e) => Error::Decode(format!("{encoding}: {e}")),
        ureq::Error::Io(e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => {
            Error::Timeout
        }
        ureq::Error::Io(e) if e.kind() == ErrorKind::InvalidData => Error::Decode(e.to_string()),
        ureq::Error::TooManyRedirects => {
            Error::Network(format!("too many redirects (max {MAX_REDIRECTS})"))
        }
        other => Error::Network(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn strips_fragment() {
        assert_eq!(without_fragment(&url("http://a/b?c#d")), "http://a/b?c");
        assert_eq!(without_fragment(&url("http://a/b#")), "http://a/b");
        assert_eq!(without_fragment(&url("http://a/b")), "http://a/b");
    }

    #[test]
    fn referrer_policy() {
        let page = url("https://user:pw@a.com/p?q#frag");
        assert_eq!(
            referer_value(&page, &url("https://a.com/x")).as_deref(),
            Some("https://a.com/p?q")
        );
        assert_eq!(
            referer_value(&page, &url("https://b.com/x")).as_deref(),
            Some("https://a.com/")
        );
        assert_eq!(referer_value(&page, &url("http://a.com/x")), None);
        assert_eq!(
            referer_value(&url("about:blank"), &url("http://a.com/")),
            None
        );
    }

    #[test]
    fn unsupported_scheme() {
        let fetcher = NetFetcher::new();
        let request = Request::get(url("ftp://example.com/f"), Destination::Other);
        assert_eq!(
            fetcher.fetch(&request),
            Err(Error::UnsupportedScheme("ftp".to_owned()))
        );
    }
}
