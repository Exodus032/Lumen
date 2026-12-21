//! # lumen-net (WP1) — resource loading
//!
//! [`NetFetcher`] implements [`lumen_common::net::Fetcher`] for the whole
//! process (see `PLAN.md` WP1):
//!
//! * HTTPS origins that advertised `Alt-Svc: h3` are fetched over **HTTP/3**
//!   (QUIC v1, `quic.rs`/`h3.rs`) first: the same headers, cookie policy,
//!   redirect loop, decompression and body limit as the HTTP/1.1 path, with
//!   any QUIC failure falling back to ureq within [`H3_TIMEOUT`] (plus a short
//!   per-origin/network cooldown so a blocked UDP path costs the timeout only
//!   once). Alternative services are cached per origin and persisted next to
//!   the cookie file; `LUMEN_LOG_HTTP3=1` logs which protocol served a
//!   request.
//! * Other `https` origins whose server selects `h2` through ALPN are fetched
//!   over **HTTP/2** (`h2.rs`, HPACK in `hpack.rs`): one multiplexed
//!   connection per origin and credential partition, opened with Chrome's
//!   HTTP/2 fingerprint. Every TCP TLS connection offers ALPN
//!   `h2, http/1.1` (`tcp.rs`); a server choosing HTTP/1.1 gets the ureq path
//!   below on the same TLS session. Both protocols share the request
//!   headers, cookie policy, redirect loop, decompression, body limit and
//!   streaming. `LUMEN_HTTP2=0` disables HTTP/2.
//! * `http`/`https` through **one** shared [`ureq::Agent`]: rustls, connection
//!   pool, cookie jar, transparent gzip/brotli decoding, at most
//!   [`MAX_REDIRECTS`] redirects (only to `http`/`https` URLs: a redirect to
//!   any other scheme, e.g. `about:settings` or `file:`, fails the request),
//!   30 s connect/response/per-read timeouts and a [`BODY_LIMIT`] of 32 MiB
//!   on the decoded body (→ [`Error::TooLarge`]).
//!   Non-2xx statuses are returned as `Ok(Response)`.
//!   `Credentials::Omit` requests go through a second, lazily created agent
//!   whose jar is never shared and is emptied after every request, so they
//!   carry no ambient cookies and their `Set-Cookie` never reaches the jar.
//!   With `Prefs::block_third_party_cookies`, every hop whose URL is
//!   third-party to [`Request::top_level`] (another site, see `site.rs` for
//!   the PSL-free approximation) is sent the same way.
//! * `document.cookie` reads/writes the shared jar (`HttpOnly` excluded).
//! * `data:` (percent-encoded and base64), `file:` (MIME from the extension,
//!   directories as an HTML listing), `about:blank` and `about:newtab`.
//! * A bounded in-memory LRU cache (8 MiB total budget, `GET` only) honouring
//!   `Cache-Control`/`Expires` and [`CacheMode`].
//!
//! When a response carries no `Content-Type`, one is sniffed from the body
//! (image magic bytes, HTML signatures, otherwise `text/plain`) and added.

#![forbid(unsafe_code)]

mod alt_svc;
mod cache;
mod cookie;
mod h2;
#[cfg(test)]
mod h2_loopback;
mod h3;
mod hpack;
mod huffman;
mod local;
mod quic;
mod site;
mod sniff;
mod socket;
mod tcp;

use std::io::{BufRead, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use lumen_common::net::{
    CHROME_UA_BRANDS, CacheMode, Credentials, Destination, EventSourceConn, EventSourceRequest,
    FetchStream, Fetcher, Method, Request, Response, ResponseHead, WebSocketConn, WebSocketRequest,
    user_agent_for, uses_chrome_ua,
};
use lumen_common::prefs::{EnginePrefs, Prefs};
use lumen_common::{Error, Result, Url};

use crate::cache::MemoryCache;
pub use crate::cookie::CookieIn;

/// Maximum (decoded) body size of any response: 32 MiB.
pub const BODY_LIMIT: usize = 32 * 1024 * 1024;
/// Maximum number of redirects followed before failing.
pub const MAX_REDIRECTS: u32 = 10;
/// Connect, response-header and per-read timeout.
pub const TIMEOUT: Duration = Duration::from_secs(30);
/// Total budget for one HTTP/3 attempt (handshake + response) before falling
/// back to HTTP/1.1, so a blackholed UDP path costs at most this long once.
const H3_TIMEOUT: Duration = Duration::from_secs(3);
/// `LUMEN_LOG_REQUESTS=1` prints every request and its outcome to stderr
/// (protocol debugging, like `LUMEN_LOG_HTTP3`; off by default).
static LOG_REQUESTS: LazyLock<bool> =
    LazyLock::new(|| std::env::var_os("LUMEN_LOG_REQUESTS").is_some());
/// `Accept-Language` sent with every HTTP request that does not set its own.
/// Must agree with `navigator.languages` (`['en-US', 'en']`, lumen-script's
/// prelude): bot managers (Akamai on text.npr.org and microsoft.com) answer
/// requests without the header with "Access Denied", and compare it with what
/// script reports.
pub const ACCEPT_LANGUAGE: &str = "en-US,en;q=0.9";

/// Process-wide fetcher: one ureq agent (connection pool, cookie jar) and one
/// bounded in-memory HTTP cache (8 MiB), shared by all tabs.
pub struct NetFetcher {
    agent: ureq::Agent,
    /// Cookie-less agent for `Credentials::Omit`, created on first use.
    anonymous: OnceLock<ureq::Agent>,
    /// TLS over TCP for both agents and the HTTP/2 connection pool.
    tcp: Arc<tcp::Tcp>,
    cache: Mutex<MemoryCache>,
    /// `%APPDATA%\Lumen\cookies.tsv` when persistence is enabled.
    cookie_file: Option<PathBuf>,
    /// Cookies written by `save_cookies`: imported ones plus every
    /// persistent (`Max-Age`/`Expires`) cookie pages and script set.
    persisted: Mutex<Vec<CookieIn>>,
    /// User preferences (DNT/GPC headers, third-party cookies; phase 4).
    prefs: Arc<EnginePrefs>,
    /// `blob:` URLs created by script (`URL.createObjectURL`), by URL.
    blobs: Mutex<std::collections::HashMap<String, (String, Vec<u8>)>>,
    /// Origins that advertised an HTTP/3 alternative service (`Alt-Svc`).
    alt_svc: Mutex<alt_svc::AltSvcCache>,
    /// `altsvc.tsv` next to the cookie file, when persistence is enabled.
    alt_svc_file: Option<PathBuf>,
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
        NetFetcher::with_tcp(Arc::new(tcp::Tcp::new()))
    }

    fn with_tcp(tcp: Arc<tcp::Tcp>) -> NetFetcher {
        NetFetcher {
            agent: new_agent(&tcp, false),
            anonymous: OnceLock::new(),
            tcp,
            cache: Mutex::default(),
            cookie_file: None,
            persisted: Mutex::default(),
            prefs: Arc::default(),
            blobs: Mutex::default(),
            alt_svc: Mutex::default(),
            alt_svc_file: None,
        }
    }

    /// Share the shell's engine preferences (the same `Arc` as
    /// `EngineServices::prefs`), read on every request.
    pub fn with_prefs(mut self, prefs: Arc<EnginePrefs>) -> NetFetcher {
        self.prefs = prefs;
        self
    }

    /// Drop every cached response ("Clear browsing data": cache).
    pub fn clear_cache(&self) {
        *self.cache() = MemoryCache::default();
    }

    /// Bytes the HTTP memory cache currently holds (≤ 8 MiB).
    pub fn cache_bytes(&self) -> usize {
        self.cache().bytes()
    }

    /// Delete every cookie, imported ones included, and rewrite the cookie
    /// file ("Clear browsing data": cookies).
    pub fn clear_cookies(&self) {
        self.agent.cookie_jar_lock().clear();
        self.persisted
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        self.save_cookies();
    }

    /// Persist cookies at `path` and re-install the ones already written
    /// there.
    ///
    /// Session cookies (no `Max-Age`/`Expires`) stay in memory, like a
    /// browser's; imported and page-set cookies with an expiry survive
    /// restarts (which is what keeps a signed-in/consented profile usable).
    pub fn with_cookie_file(path: PathBuf) -> NetFetcher {
        let mut fetcher = NetFetcher::new();
        fetcher.cookie_file = Some(path.clone());
        if let Ok(file) = std::fs::File::open(&path) {
            fetcher.load_cookies(std::io::BufReader::new(file));
        }
        // Alt-Svc lives next to the cookies and survives restarts, so the
        // first navigation of a later session already uses HTTP/3.
        let alt_path = path.with_file_name("altsvc.tsv");
        fetcher.alt_svc().load(&alt_path, Instant::now());
        fetcher.alt_svc_file = Some(alt_path);
        fetcher
    }

    /// The default cookie file, `%APPDATA%\\Lumen\\cookies.tsv`, or `None`.
    pub fn default_cookie_file() -> Option<PathBuf> {
        std::env::var_os("APPDATA").map(|d| Path::new(&d).join("Lumen").join("cookies.tsv"))
    }

    /// Import cookies (e.g. from another browser) into the jar and remember
    /// them for [`NetFetcher::save_cookies`]. Returns how many were accepted
    /// (already expired ones are not).
    pub fn import_cookies(&self, cookies: &[CookieIn]) -> usize {
        let now = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let mut jar = self.agent.cookie_jar_lock();
        let mut accepted = 0;
        for cookie in cookies {
            if cookie.expires.is_some_and(|e| e <= now) {
                continue;
            }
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
            && let Ok(mut kept) = self.persisted.lock()
        {
            for cookie in cookies {
                if let Some(i) = kept.iter().position(|k: &CookieIn| {
                    k.domain == cookie.domain && k.path == cookie.path && k.name == cookie.name
                }) {
                    kept[i] = cookie.clone();
                } else {
                    kept.push(cookie.clone());
                }
            }
        }
        accepted
    }

    /// Store every `Set-Cookie` value of a response to `url` in the shared
    /// jar and remember the persistent ones for [`Self::save_cookies`].
    fn store_response_cookies<'a>(&self, url: &Url, values: impl Iterator<Item = &'a str>) {
        let values: Vec<&str> = values.collect();
        if values.is_empty() {
            return;
        }
        cookie::store_set_cookies(&self.agent, url, values.iter().copied());
        let now = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let Ok(mut kept) = self.persisted.lock() else {
            return;
        };
        for value in values {
            cookie::remember_set_cookie(&mut kept, value, url, now);
        }
    }

    /// Rewrite the cookie file with every unexpired persistent cookie.
    pub fn save_cookies(&self) {
        let Some(path) = &self.cookie_file else {
            return;
        };
        let Ok(kept) = self.persisted.lock() else {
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

    fn anonymous(&self) -> &ureq::Agent {
        self.anonymous.get_or_init(|| new_agent(&self.tcp, true))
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

    /// One network round trip plus redirects (followed here, not by ureq, so
    /// every hop's `Set-Cookie` is stored with all its attributes), fully
    /// buffering the final body. Cookies are decided per hop: none for
    /// `Credentials::Omit` or, when blocking is on, a hop third-party to
    /// `request.top_level`.
    fn load_http(&self, request: &Request) -> Result<Response> {
        // HTTP/3 first when the origin advertised an alternative service;
        // any QUIC failure falls through to the HTTP/1.1 path below.
        if let Some(response) = self.try_h3(request) {
            return Ok(response);
        }
        let prefs = self.prefs.get();
        let omit = matches!(request.credentials, Credentials::Omit);
        let mut url = request.url.clone();
        let mut method = request.method;
        let mut body = request.body.as_deref();
        let mut redirects = 0;
        let mut res = loop {
            let with_cookies = !omit
                && !(prefs.block_third_party_cookies
                    && request
                        .top_level
                        .as_ref()
                        .is_some_and(|top| site::is_third_party(&url, top)));
            let res = self.send(with_cookies, prefs, request, &url, method, body)?;
            self.learn_alt_svc(
                &url,
                res.headers.iter().map(|(k, v)| (k.as_str(), v.as_str())),
            );
            let status = res.status;
            let location = res.header("location");
            let Some(location) = location.filter(|_| matches!(status, 301 | 302 | 303 | 307 | 308))
            else {
                break res;
            };
            if redirects == MAX_REDIRECTS {
                return Err(Error::Network(format!(
                    "too many redirects (max {MAX_REDIRECTS})"
                )));
            }
            redirects += 1;
            let mut next = url.join(location)?;
            // §10.5: web content must not reach `about:`/`file:` (or any
            // other local scheme) through a server redirect.
            if !matches!(next.scheme(), "http" | "https") {
                return Err(Error::Network(format!(
                    "redirect to a {}: URL refused",
                    next.scheme()
                )));
            }
            if next.fragment().is_none() {
                next.set_fragment(request.url.fragment());
            }
            // Fetch §4.4 HTTP-redirect fetch, step 12.
            if (status == 303 && method != Method::Head)
                || (matches!(status, 301 | 302) && method == Method::Post)
            {
                method = Method::Get;
                body = None;
            }
            url = next;
        };
        let status = res.status;

        let body = if request.method == Method::Head {
            Vec::new()
        } else {
            let declared = res.declared_length();
            if declared.is_some_and(|len| len > BODY_LIMIT as u64) {
                return Err(Error::TooLarge);
            }
            let capacity = declared.map_or(0, |len| len as usize);
            let mut body = Vec::with_capacity(capacity);
            let h2 = res.is_h2();
            if let Err(e) = res.reader().read_to_end(&mut body) {
                // A truncated compressed body (often an empty one labelled
                // gzip) keeps what was decoded, as in Chrome.
                match read_error(h2, e) {
                    Error::Decode(msg) if msg.ends_with("unexpected end of file") => {}
                    err => return Err(err),
                }
            }
            body.shrink_to_fit();
            body
        };
        let mut headers = res.headers;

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

    /// Send one HTTP request (no redirect following) for `request` at `url`:
    /// over the origin's HTTP/2 connection when its server speaks `h2`,
    /// otherwise over HTTP/1.1.
    fn send(
        &self,
        with_cookies: bool,
        prefs: Prefs,
        request: &Request,
        url: &Url,
        method: Method,
        body: Option<&[u8]>,
    ) -> Result<Hop> {
        let key = match (url.host_str(), url.port_or_known_default()) {
            (Some(host), Some(port))
                if url.scheme() == "https"
                    && self.tcp.http2_enabled()
                    && self.agent.config().proxy().is_none() =>
            {
                Some(tcp::PoolKey {
                    host: host
                        .trim_start_matches('[')
                        .trim_end_matches(']')
                        .to_owned(),
                    port,
                    anonymous: !with_cookies,
                })
            }
            _ => None,
        };
        if let Some(key) = &key
            && let Some(hop) = self.send_h2(key, prefs, request, url, method, body)?
        {
            return Ok(hop);
        }
        match self.send_h1(with_cookies, prefs, request, url, method, body) {
            // ureq's new connection came back `h2` and joined the pool.
            Err(ureq::Error::Other(e)) if e.is::<tcp::UseHttp2>() => {
                let hop = match &key {
                    Some(key) => self.send_h2(key, prefs, request, url, method, body)?,
                    None => None,
                };
                hop.ok_or_else(|| Error::Network("HTTP/2 connection unavailable".into()))
            }
            Err(ureq::Error::Http(e)) => Err(Error::Other(format!("invalid request: {e}"))),
            result => result.map_err(map_ureq_error),
        }
    }

    /// One HTTP/2 exchange; `Ok(None)` when the origin speaks HTTP/1.1.
    /// Cookies are used unless `key` is the anonymous partition. Requests
    /// the server did not process (GOAWAY, `REFUSED_STREAM`, a reused
    /// connection that died) are retried on a new connection.
    fn send_h2(
        &self,
        key: &tcp::PoolKey,
        prefs: Prefs,
        request: &Request,
        url: &Url,
        method: Method,
        body: Option<&[u8]>,
    ) -> Result<Option<Hop>> {
        let with_cookies = !key.anonymous;
        let body_dropped = body.is_none() && request.body.is_some();
        let cross_origin = url.origin() != request.url.origin();
        let mut headers = request_headers(prefs, request, url, body_dropped, cross_origin);
        headers.retain(|(name, value)| match name.as_str() {
            "host" | "connection" | "keep-alive" | "proxy-connection" | "transfer-encoding"
            | "upgrade" => false,
            "te" => value.eq_ignore_ascii_case("trailers"),
            _ => true,
        });
        // The extra headers the HTTP/1.1 agent appends, in its order.
        let has = |headers: &[(String, String)], name: &str| headers.iter().any(|(k, _)| k == name);
        if with_cookies && !has(&headers, "cookie") {
            let cookies = cookie::jar_cookies(&self.agent, url, true);
            if !cookies.is_empty() {
                headers.push(("cookie".to_owned(), cookies));
            }
        }
        if let Some(body) = body
            && !has(&headers, "content-length")
        {
            // Chrome sends it first.
            headers.insert(0, ("content-length".to_owned(), body.len().to_string()));
        }
        // The same validation the HTTP/1.1 request builder applies.
        for (name, value) in &headers {
            ureq::http::HeaderName::from_bytes(name.as_bytes())
                .map(drop)
                .map_err(ureq::http::Error::from)
                .and_then(|()| {
                    ureq::http::HeaderValue::from_bytes(value.as_bytes())
                        .map(drop)
                        .map_err(ureq::http::Error::from)
                })
                .map_err(|e| Error::Other(format!("invalid request: {e}")))?;
        }
        // Chrome's RFC 9218 priority header (it sends one on HTTP/2).
        if uses_chrome_ua(url) {
            let priority = match request.destination {
                Destination::Document => "u=0, i",
                Destination::Style | Destination::Font => "u=0",
                Destination::Script => "u=1",
                Destination::Image => "i",
                Destination::Other => "u=1, i",
            };
            headers.push(("priority".to_owned(), priority.to_owned()));
        }
        let authority = match url.port() {
            Some(port) => format!("{}:{port}", url.host_str().unwrap_or_default()),
            None => url.host_str().unwrap_or_default().to_owned(),
        };
        let path = match url.query() {
            Some(query) => format!("{}?{query}", url.path()),
            None => url.path().to_owned(),
        };
        let h2_request = h2::Request {
            method: method_name(method),
            authority: &authority,
            path: &path,
            headers: &headers,
            body,
            priority: match request.destination {
                Destination::Document | Destination::Style | Destination::Font => 0,
                Destination::Script | Destination::Other => 1,
                Destination::Image => 3,
            },
        };
        let mut attempts = 0;
        let response = loop {
            let Some(conn) = self.tcp.h2(key)? else {
                return Ok(None);
            };
            if *LOG_REQUESTS {
                eprintln!("net h2 {} {}", h2_request.method, without_fragment(url));
            }
            match conn.request(&h2_request) {
                Ok(response) => break response,
                Err(h2::StreamError::Retry) if attempts < 2 => attempts += 1,
                Err(h2::StreamError::Retry) => {
                    return Err(Error::Network("HTTP/2 request refused repeatedly".into()));
                }
                Err(h2::StreamError::Http11Required) => {
                    self.tcp.mark_h1(&key.host, key.port);
                    return Ok(None);
                }
                Err(h2::StreamError::Fatal(error)) => {
                    if *LOG_REQUESTS {
                        eprintln!("net h2 !! {error} {}", without_fragment(url));
                    }
                    return Err(error);
                }
            }
        };
        if *LOG_REQUESTS {
            eprintln!("net h2 <- {} {}", response.status, without_fragment(url));
        }
        if with_cookies {
            self.store_response_cookies(
                url,
                response
                    .headers
                    .iter()
                    .filter(|(k, _)| k == "set-cookie")
                    .map(|(_, v)| v.as_str()),
            );
        }
        let status = response.status;
        let mut headers = response.headers;
        let reader = h2_body(method, status, &mut headers, response.body);
        Ok(Some(Hop {
            status,
            headers,
            body: HopBody::H2(reader),
        }))
    }

    /// One HTTP/1.1 exchange through ureq. `with_cookies` uses the shared jar
    /// and (re-)stores every `Set-Cookie` from its header (ureq's own storage
    /// drops `HttpOnly`/`Secure`); otherwise the anonymous agent is used and
    /// whatever its jar picked up is discarded.
    fn send_h1(
        &self,
        with_cookies: bool,
        prefs: Prefs,
        request: &Request,
        url: &Url,
        method: Method,
        body: Option<&[u8]>,
    ) -> std::result::Result<Hop, ureq::Error> {
        let agent = if with_cookies {
            &self.agent
        } else {
            self.anonymous()
        };
        let uri = without_fragment(url);
        let http_method = match method {
            Method::Get => ureq::http::Method::GET,
            Method::Head => ureq::http::Method::HEAD,
            Method::Post => ureq::http::Method::POST,
            Method::Put => ureq::http::Method::PUT,
            Method::Delete => ureq::http::Method::DELETE,
            Method::Patch => ureq::http::Method::PATCH,
            Method::Options => ureq::http::Method::OPTIONS,
        };
        if *LOG_REQUESTS {
            eprintln!("net {http_method} {uri}");
        }
        let mut builder = ureq::http::Request::builder().method(http_method).uri(uri);
        // A redirect that turned the request into a GET drops the body and
        // its headers; a cross-origin one drops `Authorization`.
        let body_dropped = body.is_none() && request.body.is_some();
        let cross_origin = url.origin() != request.url.origin();
        for (name, value) in request_headers(prefs, request, url, body_dropped, cross_origin) {
            builder = builder.header(name, value);
        }
        let result = match body {
            Some(body) => agent.run(builder.body(body)?),
            None => agent.run(builder.body(())?),
        };
        if *LOG_REQUESTS {
            match &result {
                Ok(res) => eprintln!("net <- {} {uri}", res.status().as_u16()),
                Err(e) => eprintln!("net !! {e} {uri}"),
            }
        }
        if !with_cookies {
            agent.cookie_jar_lock().clear();
        } else if let Ok(res) = &result {
            self.store_response_cookies(
                url,
                res.headers()
                    .get_all("set-cookie")
                    .into_iter()
                    .filter_map(|v| v.to_str().ok()),
            );
        }
        let res = result?;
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
        let status = res.status().as_u16();
        // ureq decodes gzip and br itself (and drops the header); the other
        // codings Lumen advertises are decoded by `Hop::reader`.
        let coding = (method != Method::Head && !matches!(status, 204 | 304))
            .then(|| {
                headers
                    .iter()
                    .find(|(k, _)| k == "content-encoding")
                    .and_then(|(_, v)| known_coding(v))
            })
            .flatten();
        if coding.is_some() {
            headers.retain(|(k, _)| k != "content-encoding" && k != "content-length");
        }
        Ok(Hop {
            status,
            headers,
            body: match coding {
                Some(coding) => HopBody::H1Coded(res.into_body(), coding),
                None => HopBody::H1(res.into_body()),
            },
        })
    }
}

fn method_name(method: Method) -> &'static str {
    match method {
        Method::Get => "GET",
        Method::Head => "HEAD",
        Method::Post => "POST",
        Method::Put => "PUT",
        Method::Delete => "DELETE",
        Method::Patch => "PATCH",
        Method::Options => "OPTIONS",
    }
}

/// One response hop from either TCP protocol: status, headers (minus
/// `Content-Encoding`/`Content-Length` when the body is decoded) and the
/// body still to be read.
struct Hop {
    status: u16,
    headers: Vec<(String, String)>,
    body: HopBody,
}

enum HopBody {
    H1(ureq::Body),
    /// An HTTP/1.1 body in a content coding ureq does not decode (deflate,
    /// zstd): decoded here.
    H1Coded(ureq::Body, &'static str),
    H2(H2Reader<'static>),
}

impl Hop {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn declared_length(&self) -> Option<u64> {
        self.header("content-length")?.trim().parse().ok()
    }

    fn is_h2(&self) -> bool {
        matches!(self.body, HopBody::H2(_))
    }

    /// The decoded body, limited to [`BODY_LIMIT`]; map errors with
    /// [`read_error`].
    fn reader(&mut self) -> Box<dyn Read + '_> {
        match &mut self.body {
            HopBody::H1(body) => Box::new(body.with_config().limit(BODY_LIMIT as u64).reader()),
            HopBody::H1Coded(body, coding) => {
                let coding: &'static str = coding;
                let raw = body.with_config().limit(BODY_LIMIT as u64).reader();
                Box::new(H2Reader {
                    inner: content_decoder(coding, raw),
                    encoding: Some(coding),
                    total: 0,
                })
            }
            HopBody::H2(reader) => Box::new(reader),
        }
    }
}

/// The error behind a failed [`Hop::reader`] read: decoding/limit errors
/// carry an [`h2::BodyError`]; other HTTP/1.1 errors come from ureq.
fn read_error(h2: bool, e: std::io::Error) -> Error {
    if let Some(h2::BodyError(error)) = e
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<h2::BodyError>())
    {
        return error.clone();
    }
    if h2 {
        Error::Network(format!("io: {e}"))
    } else {
        map_ureq_error(ureq::Error::from(e))
    }
}

/// The content coding a `Content-Encoding` value names, if Lumen decodes
/// it: gzip, br, deflate and zstd, what Chrome's `Accept-Encoding`
/// advertises.
fn known_coding(value: &str) -> Option<&'static str> {
    let value = value.trim();
    ["gzip", "br", "deflate", "zstd"]
        .into_iter()
        .find(|c| value.eq_ignore_ascii_case(c))
        .or_else(|| value.eq_ignore_ascii_case("x-gzip").then_some("gzip"))
}

/// A decoder for `body` in a [`known_coding`].
fn content_decoder<'a, R: Read + Send + 'a>(coding: &str, body: R) -> Box<dyn Read + Send + 'a> {
    match coding {
        "gzip" => Box::new(flate2::read::MultiGzDecoder::new(body)),
        "br" => Box::new(brotli_decompressor::Decompressor::new(body, 32 * 1024)),
        "deflate" => Box::new(flate2::read::ZlibDecoder::new(body)),
        _ => Box::new(ZstdReader::Pending(Some(body))),
    }
}

/// A zstd decoder (`ruzstd`, one frame) that reads the frame header on its
/// first read, so building it cannot fail.
enum ZstdReader<R: Read> {
    Pending(Option<R>),
    Frame(Box<ruzstd::StreamingDecoder<R, ruzstd::FrameDecoder>>),
}

impl<R: Read> Read for ZstdReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if let ZstdReader::Pending(source) = self {
            let Some(source) = source.take() else {
                return Err(std::io::Error::other("invalid zstd frame"));
            };
            let decoder = ruzstd::StreamingDecoder::new(source).map_err(std::io::Error::other)?;
            *self = ZstdReader::Frame(Box::new(decoder));
        }
        match self {
            ZstdReader::Frame(decoder) => decoder.read(buf),
            ZstdReader::Pending(_) => unreachable!("started above"),
        }
    }
}

/// An HTTP/2 response body (or an HTTP/1.1 one in a coding ureq does not
/// decode), decoded like ureq decodes HTTP/1.1 ones, with the body limit
/// and every decoding/limit error carried as an [`h2::BodyError`].
struct H2Reader<'a> {
    inner: Box<dyn Read + Send + 'a>,
    /// The content coding being decoded, if any.
    encoding: Option<&'static str>,
    total: usize,
}

impl Read for H2Reader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf).map_err(|e| {
            let transport = e.get_ref().is_some_and(|inner| inner.is::<h2::BodyError>());
            match self.encoding {
                Some(encoding) if !transport => {
                    std::io::Error::other(h2::BodyError(Error::Decode(format!("{encoding}: {e}"))))
                }
                _ => e,
            }
        })?;
        self.total += n;
        if self.total > BODY_LIMIT {
            return Err(std::io::Error::other(h2::BodyError(Error::TooLarge)));
        }
        Ok(n)
    }
}

/// Wrap an HTTP/2 body in the decoder its `Content-Encoding` names
/// (gzip, br, deflate, zstd: what the HTTP/1.1 and HTTP/3 paths decode) and
/// drop the headers that no longer describe the decoded body.
fn h2_body(
    method: Method,
    status: u16,
    headers: &mut Vec<(String, String)>,
    body: h2::Body,
) -> H2Reader<'static> {
    let plain = |body| H2Reader {
        inner: Box::new(body),
        encoding: None,
        total: 0,
    };
    if method == Method::Head || matches!(status, 204 | 304) {
        return plain(body);
    }
    let Some(encoding) = headers
        .iter()
        .find(|(k, _)| k == "content-encoding")
        .and_then(|(_, v)| known_coding(v))
    else {
        return plain(body);
    };
    let inner = content_decoder(encoding, body);
    headers.retain(|(k, _)| k != "content-encoding" && k != "content-length");
    H2Reader {
        inner,
        encoding: Some(encoding),
        total: 0,
    }
}

fn stream_buffered(response: Response, out: &mut dyn FetchStream) -> Result<()> {
    let head = ResponseHead {
        url: response.url,
        status: response.status,
        headers: response.headers,
    };
    if !out.head(head) {
        return Ok(());
    }
    if !response.body.is_empty() {
        out.chunk(&response.body);
    }
    Ok(())
}

impl NetFetcher {
    fn fetch_blob(&self, request: &Request) -> Result<Response> {
        let key = request.url.as_str().to_owned();
        let map = self.blobs.lock().unwrap_or_else(PoisonError::into_inner);
        let Some((content_type, bytes)) = map.get(&key) else {
            return Err(Error::Network(format!("blob URL not found: {key}")));
        };
        Ok(Response {
            url: request.url.clone(),
            status: 200,
            headers: vec![
                ("content-type".to_owned(), content_type.clone()),
                ("content-length".to_owned(), bytes.len().to_string()),
            ],
            body: bytes.clone(),
        })
    }

    /// Streaming variant of [`Self::fetch_http`]: headers first, then the
    /// decoded body in chunks as ureq reads it (no cache store; a cache hit
    /// is replayed in chunks).
    fn fetch_http_stream(&self, request: &Request, out: &mut dyn FetchStream) -> Result<()> {
        let key = without_fragment(&request.url);
        if request.method == Method::Get
            && request.cache == CacheMode::Default
            && let Some(mut hit) = self.cache().get(key, Instant::now())
        {
            hit.url.set_fragment(request.url.fragment());
            return stream_buffered(hit, out);
        }
        let prefs = self.prefs.get();
        let omit = matches!(request.credentials, Credentials::Omit);
        let mut url = request.url.clone();
        let mut method = request.method;
        let mut body = request.body.as_deref();
        let mut redirects = 0;
        let mut res = loop {
            let with_cookies = !omit
                && !(prefs.block_third_party_cookies
                    && request
                        .top_level
                        .as_ref()
                        .is_some_and(|top| site::is_third_party(&url, top)));
            let res = self.send(with_cookies, prefs, request, &url, method, body)?;
            let status = res.status;
            let location = res.header("location");
            let Some(location) = location.filter(|_| matches!(status, 301 | 302 | 303 | 307 | 308))
            else {
                break res;
            };
            if redirects == MAX_REDIRECTS {
                return Err(Error::Network(format!(
                    "too many redirects (max {MAX_REDIRECTS})"
                )));
            }
            redirects += 1;
            let mut next = url.join(location)?;
            if !matches!(next.scheme(), "http" | "https") {
                return Err(Error::Network(format!(
                    "redirect to a {}: URL refused",
                    next.scheme()
                )));
            }
            if next.fragment().is_none() {
                next.set_fragment(request.url.fragment());
            }
            if (status == 303 && method != Method::Head)
                || (matches!(status, 301 | 302) && method == Method::Post)
            {
                method = Method::Get;
                body = None;
            }
            url = next;
        };
        let status = res.status;
        let declared = res.declared_length();
        let mut headers = std::mem::take(&mut res.headers);
        if request.method != Method::Head
            && !matches!(status, 204 | 304)
            && !headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        {
            // No body sniffing here: it would delay the headers.
            headers.push((
                "content-type".to_owned(),
                "application/octet-stream".to_owned(),
            ));
        }
        let head = ResponseHead {
            url: url.clone(),
            status,
            headers,
        };
        if !out.head(head) {
            return Ok(());
        }
        if request.method == Method::Head || matches!(status, 204 | 304) {
            return Ok(());
        }
        if declared.is_some_and(|len| len > BODY_LIMIT as u64) {
            return Err(Error::TooLarge);
        }
        let h2 = res.is_h2();
        let mut reader = res.reader();
        let mut buf = vec![0u8; 32 * 1024];
        loop {
            let n = reader.read(&mut buf).map_err(|e| read_error(h2, e))?;
            if n == 0 {
                break;
            }
            if !out.chunk(&buf[..n]) {
                break;
            }
        }
        Ok(())
    }
}

impl Fetcher for NetFetcher {
    fn fetch(&self, request: &Request) -> Result<Response> {
        match request.url.scheme() {
            "blob" => self.fetch_blob(request),
            "http" | "https" => self.fetch_http(request),
            "data" => local::fetch_data(request),
            "file" => local::fetch_file(request),
            "about" => local::fetch_about(request),
            other => Err(Error::UnsupportedScheme(other.to_owned())),
        }
    }

    fn fetch_stream(&self, request: &Request, out: &mut dyn FetchStream) -> Result<()> {
        match request.url.scheme() {
            "http" | "https" => self.fetch_http_stream(request, out),
            "blob" => {
                let response = self.fetch_blob(request)?;
                stream_buffered(response, out)
            }
            _ => {
                let response = self.fetch(request)?;
                stream_buffered(response, out)
            }
        }
    }

    fn register_blob(&self, url: &Url, content_type: &str, bytes: Vec<u8>) {
        self.blobs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(url.as_str().to_owned(), (content_type.to_owned(), bytes));
    }

    fn revoke_blob(&self, url: &Url) {
        self.blobs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(url.as_str());
    }

    fn websocket(&self, request: WebSocketRequest) -> Result<WebSocketConn> {
        Ok(socket::websocket(
            request,
            self.agent.clone(),
            self.prefs.clone(),
        ))
    }

    fn event_source(self: Arc<Self>, request: EventSourceRequest) -> Result<EventSourceConn> {
        Ok(socket::event_source(self, request))
    }

    /// The non-`HttpOnly` cookies of the shared jar that a request to `url`
    /// would carry, longest path first, as `name=value; name=value`.
    fn document_cookies(&self, url: &Url) -> String {
        cookie::jar_cookies(&self.agent, url, false)
    }

    /// Store one script-written cookie (`document.cookie = "a=b; Path=/"`)
    /// in the shared jar as if it came in a `Set-Cookie` from `url`
    /// (`Max-Age`/`Expires` honoured; an expired one deletes). Refused when
    /// it is `HttpOnly` or would replace an `HttpOnly` cookie.
    fn set_document_cookie(&self, url: &Url, cookie: &str) {
        if !matches!(url.scheme(), "http" | "https") {
            return;
        }
        let (Some(host), Ok(uri)) = (
            url.host_str(),
            without_fragment(url).parse::<ureq::http::Uri>(),
        ) else {
            return;
        };
        let attrs = cookie::Attributes::parse(cookie);
        if attrs.http_only {
            return;
        }
        let Ok(parsed) = ureq::Cookie::parse(cookie.to_owned(), &uri) else {
            return;
        };
        let domain = attrs
            .domain
            .map_or_else(|| host.to_owned(), str::to_ascii_lowercase);
        let path = attrs
            .path
            .unwrap_or_else(|| cookie::default_path(url.path()));
        let mut jar = self.agent.cookie_jar_lock();
        if let Some(old) = jar.get(&domain, path, parsed.name())
            && cookie::Attributes::parse(&old.to_string()).http_only
        {
            return;
        }
        let inserted = jar.insert(parsed, &uri).is_ok();
        drop(jar);
        if inserted {
            self.store_response_cookies(url, std::iter::once(cookie));
        }
    }
}

/// A ureq agent with the fetcher's configuration (own pool and jar; TLS
/// connections through `tcp`, see `tcp.rs`).
fn new_agent(tcp: &Arc<tcp::Tcp>, anonymous: bool) -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .http_status_as_error(false)
        // Redirects are followed by `load_http` (cookie storage per hop).
        .max_redirects(0)
        .timeout_resolve(Some(TIMEOUT))
        .timeout_connect(Some(TIMEOUT))
        .timeout_send_request(Some(TIMEOUT))
        .timeout_send_body(Some(TIMEOUT))
        .timeout_recv_response(Some(TIMEOUT))
        .timeout_per_read(Some(TIMEOUT))
        .build();
    ureq::Agent::with_parts(
        config,
        tcp::Connector::new(Arc::clone(tcp), anonymous),
        ureq::unversioned::resolver::DefaultResolver::default(),
    )
}

/// The URL serialization without its `#fragment`.
pub(crate) fn without_fragment(url: &Url) -> &str {
    let s = url.as_str();
    match url.fragment() {
        Some(fragment) => &s[..s.len() - fragment.len() - 1],
        None => s,
    }
}

/// Chrome's `Accept` for navigations (documents and frames).
const CHROME_DOCUMENT_ACCEPT: &str = "text/html,application/xhtml+xml,application/xml;q=0.9,\
     image/jxl,image/avif,image/webp,image/apng,*/*;q=0.8,application/signed-exchange;v=b3;q=0.7";

/// `Accept` header value per destination: Chrome's values, except Lumen's
/// own (shorter) document list for non-Chrome-UA hosts and no AVIF/JPEG XL
/// in image requests (Lumen cannot decode them, and CDNs negotiate on it).
fn accept_for(destination: Destination, chrome: bool) -> &'static str {
    match destination {
        Destination::Document if chrome => CHROME_DOCUMENT_ACCEPT,
        Destination::Document => {
            "text/html,application/xhtml+xml,application/xml;q=0.9,image/webp,*/*;q=0.8"
        }
        Destination::Style => "text/css,*/*;q=0.1",
        Destination::Image => "image/webp,image/apng,image/svg+xml,image/*,*/*;q=0.8",
        Destination::Script | Destination::Font | Destination::Other => "*/*",
    }
}

/// Chrome's `Accept-Encoding`: brotli and zstd only where the transfer is
/// opaque to proxies (HTTPS) or local, like Chromium's
/// `URLRequestHttpJob::AddExtraHeaders`.
fn accept_encoding(url: &Url) -> &'static str {
    let host = url.host_str().unwrap_or_default();
    let local = match host.trim_matches(['[', ']']).parse::<std::net::IpAddr>() {
        Ok(ip) => ip.is_loopback(),
        Err(_) => host.eq_ignore_ascii_case("localhost") || host.ends_with(".localhost"),
    };
    if url.scheme() == "https" || local {
        "gzip, deflate, br, zstd"
    } else {
        "gzip, deflate"
    }
}

/// `Sec-Fetch-Site` for a request: the relation between the request's URL and
/// the document that caused it (`none` for a browser-initiated top-level
/// navigation, which has no referrer). Same-site is the schemeful site
/// (`site.rs`' registrable-domain approximation).
fn sec_fetch_site(request: &Request, url: &Url, top_level_navigation: bool) -> &'static str {
    let initiator = match (&request.referrer, &request.top_level) {
        (Some(referrer), _) => referrer,
        (None, Some(top)) if !top_level_navigation => top,
        _ => return "none",
    };
    if initiator.origin() == url.origin() {
        "same-origin"
    } else if initiator.scheme() == url.scheme() && !site::is_third_party(url, initiator) {
        "same-site"
    } else {
        "cross-site"
    }
}

/// Remove the header `name` (lowercase) from `headers`, returning its value.
fn take_header(headers: &mut Vec<(String, String)>, name: &str) -> Option<String> {
    let i = headers.iter().position(|(k, _)| k == name)?;
    Some(headers.remove(i).1)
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

/// The headers of one HTTP hop, shared by the HTTP/1.1, HTTP/2 and HTTP/3
/// senders so all carry exactly the same set (lowercase names: HTTP/2 and
/// HTTP/3 require them and header names are case-insensitive in HTTP/1.1),
/// in Chrome's order (measured against Chrome 158 on an echo server):
///
/// * navigations (documents, frames): `sec-ch-ua`, `-mobile`, `-platform`,
///   the request's own headers (a form's `origin`, `content-type`),
///   `upgrade-insecure-requests`, `user-agent`, `accept`, `sec-fetch-site`,
///   `-mode`, `-user` (top level only), `-dest`, `referer`,
///   `accept-encoding`, `accept-language`;
/// * subresources and script fetches: (`origin` for fonts),
///   `sec-ch-ua-platform`, `user-agent`, `sec-ch-ua`, the request's own
///   headers, `sec-ch-ua-mobile`, `accept`, `origin`, `sec-fetch-site`,
///   `-mode`, `-dest`, `referer`, `accept-encoding`, `accept-language`;
/// * CORS preflights: `accept`, the `access-control-request-*` headers,
///   `origin`, `user-agent`, `sec-fetch-mode`, `-site`, `-dest`, `referer`,
///   `accept-encoding`, `accept-language` (no client hints).
///
/// The senders append `cookie` (and on HTTP/2 Chrome's `priority`) after
/// them. Client hints and Fetch Metadata go only to Chrome-UA hosts.
fn request_headers(
    prefs: Prefs,
    request: &Request,
    url: &Url,
    body_dropped: bool,
    cross_origin: bool,
) -> Vec<(String, String)> {
    // A redirect that drops the body drops its content headers; a
    // cross-origin one drops `authorization`.
    let mut own: Vec<(String, String)> = request
        .headers
        .iter()
        .map(|(name, value)| (name.to_ascii_lowercase(), value.clone()))
        .filter(|(name, _)| {
            !(body_dropped && name.starts_with("content-")
                || cross_origin && name == "authorization")
        })
        .collect();
    // Per hop: a redirect to or from a site intervention host switches it.
    // A Chrome-shaped UA without Chrome's client hints and Fetch Metadata is
    // itself a bot signal (Google's anti-abuse checks look at both).
    let chrome = uses_chrome_ua(url);
    let destination = request.destination;
    let navigation = destination == Destination::Document;
    let top_level_navigation =
        navigation && request.top_level.as_ref().is_none_or(|t| *t == request.url);
    let preflight = request.method == Method::Options;

    let accept = take_header(&mut own, "accept")
        .unwrap_or_else(|| accept_for(destination, chrome).to_owned());
    let accept_language =
        take_header(&mut own, "accept-language").unwrap_or_else(|| ACCEPT_LANGUAGE.to_owned());
    let encoding =
        take_header(&mut own, "accept-encoding").unwrap_or_else(|| accept_encoding(url).to_owned());
    let referer = take_header(&mut own, "referer").or_else(|| {
        request
            .referrer
            .as_ref()
            .and_then(|r| referer_value(r, url))
    });
    // Fonts are CORS requests and every method other than GET/HEAD sends
    // `Origin`: Chrome includes it even same-origin.
    let mut origin = take_header(&mut own, "origin");
    if origin.is_none()
        && (destination == Destination::Font
            || !navigation && !matches!(request.method, Method::Get | Method::Head))
    {
        origin = request
            .referrer
            .as_ref()
            .map(|r| r.origin())
            .filter(|o| o.is_tuple())
            .map(|o| o.ascii_serialization());
    }
    let site = sec_fetch_site(request, url, top_level_navigation);
    let (mode, dest) = match destination {
        Destination::Document if top_level_navigation => ("navigate", "document"),
        Destination::Document => ("navigate", "iframe"),
        Destination::Style => ("no-cors", "style"),
        Destination::Image => ("no-cors", "image"),
        Destination::Script => ("no-cors", "script"),
        Destination::Font => ("cors", "font"),
        // `fetch()`/XHR (made by a document) are CORS requests.
        Destination::Other if request.referrer.is_some() => ("cors", "empty"),
        Destination::Other => ("no-cors", "empty"),
    };

    let mut headers: Vec<(String, String)> = Vec::with_capacity(own.len() + 16);
    let mut push = |name: &str, value: &str| headers.push((name.to_owned(), value.to_owned()));
    // `prefs` is one snapshot per request, so every hop agrees.
    let privacy = [
        (prefs.do_not_track, "dnt"),
        (prefs.global_privacy_control, "sec-gpc"),
    ];
    let user_agent = user_agent_for(url);
    if preflight {
        push("accept", &accept);
        for (name, value) in &own {
            push(name, value);
        }
        if let Some(origin) = &origin {
            push("origin", origin);
        }
        push("user-agent", user_agent);
        if chrome {
            push("sec-fetch-mode", "cors");
            push("sec-fetch-site", site);
            push("sec-fetch-dest", dest);
        }
    } else if navigation {
        if chrome {
            push("sec-ch-ua", CHROME_UA_BRANDS);
            push("sec-ch-ua-mobile", "?0");
            push("sec-ch-ua-platform", "\"Windows\"");
        }
        for (_, name) in privacy.iter().filter(|(on, _)| *on) {
            push(name, "1");
        }
        if let Some(origin) = &origin {
            push("origin", origin);
        }
        for (name, value) in &own {
            push(name, value);
        }
        push("upgrade-insecure-requests", "1");
        push("user-agent", user_agent);
        push("accept", &accept);
        if chrome {
            push("sec-fetch-site", site);
            push("sec-fetch-mode", mode);
            if top_level_navigation {
                push("sec-fetch-user", "?1");
            }
            push("sec-fetch-dest", dest);
        }
    } else {
        if destination == Destination::Font
            && let Some(origin) = &origin
        {
            push("origin", origin);
        }
        if chrome {
            push("sec-ch-ua-platform", "\"Windows\"");
        }
        push("user-agent", user_agent);
        if chrome {
            push("sec-ch-ua", CHROME_UA_BRANDS);
        }
        for (name, value) in &own {
            push(name, value);
        }
        if chrome {
            push("sec-ch-ua-mobile", "?0");
        }
        for (_, name) in privacy.iter().filter(|(on, _)| *on) {
            push(name, "1");
        }
        push("accept", &accept);
        if destination != Destination::Font
            && let Some(origin) = &origin
        {
            push("origin", origin);
        }
        if chrome {
            push("sec-fetch-site", site);
            push("sec-fetch-mode", mode);
            push("sec-fetch-dest", dest);
        }
    }
    if let Some(referer) = &referer {
        push("referer", referer);
    }
    push("accept-encoding", &encoding);
    push("accept-language", &accept_language);
    headers
}

/// Decompress an HTTP/3 response body like the HTTP/1.1 path does (ureq
/// strips `Content-Encoding`/`Content-Length` after decoding; do the same).
fn decompress(headers: &mut Vec<(String, String)>, body: Vec<u8>) -> Result<Vec<u8>> {
    let Some(index) = headers
        .iter()
        .position(|(name, _)| name.eq_ignore_ascii_case("content-encoding"))
    else {
        return Ok(body);
    };
    let Some(encoding) = known_coding(&headers[index].1) else {
        return Ok(body);
    };
    let mut out = Vec::new();
    let decoded = match content_decoder(encoding, &body[..])
        .take(BODY_LIMIT as u64 + 1)
        .read_to_end(&mut out)
    {
        Ok(_) => out,
        // A truncated compressed body keeps what was decoded.
        Err(_) if !out.is_empty() => out,
        Err(e) => return Err(Error::Decode(e.to_string())),
    };
    if decoded.len() > BODY_LIMIT {
        return Err(Error::TooLarge);
    }
    headers.retain(|(name, _)| {
        !name.eq_ignore_ascii_case("content-encoding")
            && !name.eq_ignore_ascii_case("content-length")
    });
    Ok(decoded)
}

/// One protocol marker on stderr when `LUMEN_LOG_HTTP3` (or the load logger)
/// is set.
fn log_http3(url: &Url, protocol: &str, elapsed: Duration) {
    if std::env::var_os("LUMEN_LOG_HTTP3").is_some() || std::env::var_os("LUMEN_LOG_LOAD").is_some()
    {
        eprintln!(
            "lumen-net: {} {protocol} ({} ms)",
            url.as_str(),
            elapsed.as_millis()
        );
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
        other => Error::Network(other.to_string()),
    }
}

impl NetFetcher {
    fn alt_svc(&self) -> MutexGuard<'_, alt_svc::AltSvcCache> {
        self.alt_svc.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Record every `Alt-Svc` from a response for `url`'s origin.
    fn learn_alt_svc<'a>(&self, url: &Url, headers: impl IntoIterator<Item = (&'a str, &'a str)>) {
        let now = Instant::now();
        let changed = self.alt_svc().learn(url, headers, now);
        if changed && let Some(path) = &self.alt_svc_file {
            self.alt_svc().save(path, now);
        }
    }

    /// Fetch `request` over HTTP/3 when its origin advertised an `h3`
    /// alternative service. Returns `None` when the request is not eligible
    /// or the QUIC attempt failed (the caller then uses HTTP/1.1); a failure
    /// also clears the alternative service so the next request does not pay
    /// the timeout again.
    fn try_h3(&self, request: &Request) -> Option<Response> {
        if !matches!(request.method, Method::Get | Method::Head) || request.url.scheme() != "https"
        {
            return None;
        }
        self.alt_svc().get(&request.url, Instant::now())?;
        let started = Instant::now();
        match self.load_h3(request) {
            Ok(response) => {
                log_http3(&request.url, "h3", started.elapsed());
                Some(response)
            }
            Err(error) => {
                let now = Instant::now();
                if matches!(error, Error::Timeout) {
                    // No packet came back at all: the UDP path is probably
                    // blocked, so stop paying the timeout for every origin.
                    self.alt_svc().fail_all(now + Duration::from_secs(60));
                }
                self.alt_svc()
                    .fail(&request.url, now + Duration::from_secs(300));
                if let Some(path) = &self.alt_svc_file {
                    self.alt_svc().save(path, now);
                }
                log_http3(
                    &request.url,
                    &format!("h3 failed ({error}); falling back to http/1.1"),
                    started.elapsed(),
                );
                None
            }
        }
    }

    /// HTTP/3 version of [`Self::load_http`]: the same redirect loop, cookie
    /// policy per hop, body limit and content sniffing, with every hop sent
    /// over QUIC. Only `GET`/`HEAD` reach this path.
    fn load_h3(&self, request: &Request) -> Result<Response> {
        let prefs = self.prefs.get();
        let omit = matches!(request.credentials, Credentials::Omit);
        let mut url = request.url.clone();
        let mut redirects = 0;
        loop {
            let with_cookies = !omit
                && !(prefs.block_third_party_cookies
                    && request
                        .top_level
                        .as_ref()
                        .is_some_and(|top| site::is_third_party(&url, top)));
            let alt = self
                .alt_svc()
                .get(&url, Instant::now())
                .ok_or_else(|| Error::Network("no HTTP/3 alternative service".into()))?;
            let response = self.h3_exchange(request, &url, with_cookies, prefs, &alt)?;
            self.learn_alt_svc(
                &url,
                response
                    .headers
                    .iter()
                    .map(|(k, v)| (k.as_str(), v.as_str())),
            );
            let status = response.status;
            let location = response
                .headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("location"))
                .map(|(_, v)| v.clone());
            let Some(location) = location
                .as_deref()
                .filter(|_| matches!(status, 301 | 302 | 303 | 307 | 308))
            else {
                return Ok(response);
            };
            if redirects == MAX_REDIRECTS {
                return Err(Error::Network(format!(
                    "too many redirects (max {MAX_REDIRECTS})"
                )));
            }
            redirects += 1;
            let mut next = url.join(location)?;
            if !matches!(next.scheme(), "http" | "https") {
                return Err(Error::Network(format!(
                    "redirect to a {}: URL refused",
                    next.scheme()
                )));
            }
            if next.fragment().is_none() {
                next.set_fragment(request.url.fragment());
            }
            url = next;
        }
    }

    /// One HTTP/3 request/response on `url` (no redirects).
    fn h3_exchange(
        &self,
        request: &Request,
        url: &Url,
        with_cookies: bool,
        prefs: Prefs,
        alt: &alt_svc::AltSvc,
    ) -> Result<Response> {
        let origin_host = url
            .host_str()
            .ok_or_else(|| Error::Network("URL has no host".into()))?
            .to_owned();
        let origin_port = url.port_or_known_default().unwrap_or(443);
        let authority = if origin_port == 443 {
            origin_host.clone()
        } else {
            format!("{origin_host}:{origin_port}")
        };
        let path = match url.query() {
            Some(query) => format!("{}?{query}", url.path()),
            None => url.path().to_owned(),
        };
        let cross_origin = url.origin() != request.url.origin();
        let mut headers = request_headers(prefs, request, url, false, cross_origin);
        headers.retain(|(name, _)| {
            !name.eq_ignore_ascii_case("host") && !name.eq_ignore_ascii_case("connection")
        });
        if with_cookies && !headers.iter().any(|(name, _)| name == "cookie") {
            let cookies = cookie::jar_cookies(&self.agent, url, true);
            if !cookies.is_empty() {
                headers.push(("cookie".to_owned(), cookies));
            }
        }
        let method = if request.method == Method::Head {
            "HEAD"
        } else {
            "GET"
        };
        let target = format!("{authority}{path}");
        if *LOG_REQUESTS {
            eprintln!("net h3 {method} {target}");
        }
        let response = quic::fetch(quic::H3Request {
            connect_host: alt.connect_host(url).to_owned(),
            sni: origin_host,
            port: alt.port,
            authority,
            method: method.to_owned(),
            path,
            headers,
            deadline: Instant::now() + H3_TIMEOUT,
        })?;
        if *LOG_REQUESTS {
            eprintln!("net h3 <- {} {target}", response.status);
        }
        if with_cookies {
            self.store_response_cookies(
                url,
                response
                    .headers
                    .iter()
                    .filter(|(k, _)| k.eq_ignore_ascii_case("set-cookie"))
                    .map(|(_, v)| v.as_str()),
            );
        }
        let status = response.status;
        let mut headers = response.headers;
        let mut body = response.body;
        if request.method != Method::Head && !matches!(status, 204 | 304) {
            body = decompress(&mut headers, body)?;
            if !headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            {
                headers.push(("content-type".to_owned(), sniff::sniff(&body).to_owned()));
            }
        }
        Ok(Response {
            url: url.clone(),
            status,
            headers,
            body,
        })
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

    /// Header lines of a request as `name: value`.
    fn lines(request: &Request, at: &Url) -> Vec<String> {
        request_headers(Prefs::default(), request, at, false, false)
            .into_iter()
            .map(|(k, v)| format!("{k}: {v}"))
            .collect()
    }

    /// Chrome-UA hosts get Chrome's header sets and orders (captured from
    /// Chrome 158 on an echo server and tls.peet.ws; the version is
    /// Lumen's Chrome 159).
    #[test]
    fn google_requests_carry_chrome_client_hints_and_sec_fetch() {
        let ua = format!("user-agent: {}", lumen_common::net::CHROME_USER_AGENT);
        let brands = format!("sec-ch-ua: {CHROME_UA_BRANDS}");
        let target = url("https://www.google.com/search?q=x");
        let mut request = Request::get(target.clone(), Destination::Document);
        request.top_level = Some(target.clone());
        // A typed top-level navigation.
        assert_eq!(
            lines(&request, &target),
            [
                brands.as_str(),
                "sec-ch-ua-mobile: ?0",
                "sec-ch-ua-platform: \"Windows\"",
                "upgrade-insecure-requests: 1",
                ua.as_str(),
                "accept: text/html,application/xhtml+xml,application/xml;q=0.9,image/jxl,\
                 image/avif,image/webp,image/apng,*/*;q=0.8,application/signed-exchange;v=b3;q=0.7",
                "sec-fetch-site: none",
                "sec-fetch-mode: navigate",
                "sec-fetch-user: ?1",
                "sec-fetch-dest: document",
                "accept-encoding: gzip, deflate, br, zstd",
                "accept-language: en-US,en;q=0.9",
            ]
        );

        // A frame: no `sec-fetch-user`, destination `iframe`, its parent
        // as referrer.
        let frame = url("https://accounts.google.com/frame");
        let mut iframe = Request::get(frame.clone(), Destination::Document);
        iframe.referrer = Some(target.clone());
        iframe.top_level = Some(target.clone());
        let got = lines(&iframe, &frame);
        assert_eq!(
            got[6..],
            [
                "sec-fetch-site: same-site",
                "sec-fetch-mode: navigate",
                "sec-fetch-dest: iframe",
                "referer: https://www.google.com/",
                "accept-encoding: gzip, deflate, br, zstd",
                "accept-language: en-US,en;q=0.9",
            ]
        );

        // A subresource: Chrome's renderer order, `no-cors`.
        let css = url("https://www.google.com/x.css");
        let mut style = Request::get(css.clone(), Destination::Style);
        style.referrer = Some(target.clone());
        style.top_level = Some(target.clone());
        assert_eq!(
            lines(&style, &css),
            [
                "sec-ch-ua-platform: \"Windows\"",
                ua.as_str(),
                brands.as_str(),
                "sec-ch-ua-mobile: ?0",
                "accept: text/css,*/*;q=0.1",
                "sec-fetch-site: same-origin",
                "sec-fetch-mode: no-cors",
                "sec-fetch-dest: style",
                "referer: https://www.google.com/search?q=x",
                "accept-encoding: gzip, deflate, br, zstd",
                "accept-language: en-US,en;q=0.9",
            ]
        );

        // `fetch()` POST: the page's headers after `sec-ch-ua`, `origin`
        // after `accept`, CORS mode, empty destination.
        let api = url("https://www.google.com/api");
        let mut post = Request::get(api.clone(), Destination::Other);
        post.method = Method::Post;
        post.referrer = Some(target.clone());
        post.top_level = Some(target.clone());
        post.headers = vec![("Content-Type".into(), "text/plain;charset=UTF-8".into())];
        let got = lines(&post, &api);
        assert_eq!(
            got[2..8],
            [
                brands.as_str(),
                "content-type: text/plain;charset=UTF-8",
                "sec-ch-ua-mobile: ?0",
                "accept: */*",
                "origin: https://www.google.com",
                "sec-fetch-site: same-origin",
            ]
        );
        assert_eq!(
            got[8..10],
            ["sec-fetch-mode: cors", "sec-fetch-dest: empty"]
        );

        // Fonts are CORS requests with `Origin` first, even same-origin.
        let font = url("https://www.google.com/f.woff2");
        let mut woff = Request::get(font.clone(), Destination::Font);
        woff.referrer = Some(target.clone());
        let got = lines(&woff, &font);
        assert_eq!(got[0], "origin: https://www.google.com");
        // A page-supplied `Origin` (cross-origin font) is sent once, first.
        woff.headers = vec![("Origin".into(), "https://www.google.com".into())];
        let with_page_origin = lines(&woff, &font);
        assert_eq!(with_page_origin, got);
        assert_eq!(
            got[6..9],
            [
                "sec-fetch-site: same-origin",
                "sec-fetch-mode: cors",
                "sec-fetch-dest: font",
            ]
        );

        // Other hosts keep Lumen's UA and send no client hints.
        let other = url("https://example.com/");
        let request = Request::get(other.clone(), Destination::Document);
        let headers = request_headers(Prefs::default(), &request, &other, false, false);
        let names: Vec<&str> = headers.iter().map(|(k, _)| k.as_str()).collect();
        assert!(!names.contains(&"sec-ch-ua"));
        assert!(!names.iter().any(|n| n.starts_with("sec-fetch-")));
        assert_eq!(
            headers
                .iter()
                .find(|(k, _)| k == "user-agent")
                .map(|(_, v)| v.as_str()),
            Some(lumen_common::net::LUMEN_USER_AGENT)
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
