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
//!   pool, 30 s connect/response/per-read
//!   timeouts and a [`BODY_LIMIT`] of 32 MiB on the decoded body
//!   ([`SCRIPT_BODY_LIMIT`] for script's own requests; →
//!   [`Error::TooLarge`]). Non-2xx statuses are returned as `Ok(Response)`.
//! * Redirects (at most [`MAX_REDIRECTS`], only to `http`/`https` URLs) are
//!   followed by one loop for all protocols, [`NetFetcher::follow`]. It
//!   applies the rules of [`lumen_common::fetch`] to every hop: CORS checks
//!   and preflights once the request leaves the initiator's origin,
//!   credentials, `Origin`, response tainting. Hops without credentials go
//!   through a second, lazily created agent, so they share no connection
//!   with the others.
//! * One cookie jar (`cookie.rs`) with Chrome's `SameSite` rules, decided
//!   per hop. With `Prefs::block_third_party_cookies`, a hop whose URL is
//!   third-party to [`Request::top_level`] carries and stores none.
//! * `document.cookie` reads/writes the shared jar (`HttpOnly` excluded).
//! * `data:` (percent-encoded and base64), `file:` (MIME from the extension,
//!   directories as an HTML listing), `about:blank` and `about:newtab`.
//! * A cache in memory and, for a profile, on disk (`cache.rs`, `disk.rs`;
//!   `GET` only) honouring `Cache-Control`/`Expires`, `Vary` and
//!   [`CacheMode`]; stale entries are validated.
//! * With a proxy (`ALL_PROXY`, `HTTPS_PROXY`, `HTTP_PROXY`, [`use_proxy`];
//!   `route.rs` says which one for whom) everything goes through it: HTTP over
//!   ureq's HTTP/1.1, WebSockets through a tunnel (`proxy.rs`), no HTTP/3,
//!   WebRTC only over TURN relays reached through it by TCP or TLS.
//!
//! When a response carries no `Content-Type`, one is sniffed from the body
//! (image magic bytes, HTML signatures, otherwise `text/plain`) and added.

#![forbid(unsafe_code)]

mod alt_svc;
mod cache;
mod certs;
mod cookie;
#[cfg(test)]
mod damaged;
mod disk;
mod doh;
mod h2;
#[cfg(test)]
mod h2_loopback;
mod h3;
mod hints;
mod hpack;
mod hsts;
mod huffman;
mod local;
mod proxy;
mod quic;
#[cfg(test)]
mod quic_loopback;
mod route;
mod shield;
mod sniff;
mod socket;
mod tcp;

use std::borrow::Cow;
use std::collections::HashSet;
use std::io::{BufRead, Read};
use std::path::{Path, PathBuf};
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime};

pub use lumen_common::fetch::MAX_REDIRECTS;
use lumen_common::fetch::{SiteContext, Walk, method_name};
use lumen_common::net::{
    BodyPart, CHROME_UA_BRANDS, CacheMode, Client, Destination, EventSourceConn,
    EventSourceRequest, FetchStream, FetchTiming, Fetcher, Initiator, Method, Mode, Request,
    Response, ResponseHead, SameSite, Tainting, WebSocketConn, WebSocketRequest, user_agent_for,
    uses_chrome_ua,
};
use lumen_common::net_error::NetCode;
use lumen_common::prefs::{EnginePrefs, Prefs};
use lumen_common::{Error, Result, Url, site};
use ureq::http::{HeaderName, HeaderValue};

use crate::cache::{Found, HttpCache};
pub use crate::certs::Shown as ShownCertificate;
pub use crate::cookie::CookieIn;
use crate::cookie::Jar;
pub use crate::doh::{secure_dns_address, use_secure_dns};
use crate::hints::Hints;
use crate::hsts::Hsts;
pub use crate::quic::random_bytes;
use crate::route::Routes;
use crate::shield::Shield;

/// Maximum (decoded) body size of responses the engine reads: 32 MiB.
pub const BODY_LIMIT: usize = 32 * 1024 * 1024;
/// The same for what script asks for itself (`fetch()`, XHR): games come as
/// one large WebAssembly module and one large file of data.
pub const SCRIPT_BODY_LIMIT: usize = 512 * 1024 * 1024;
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

/// Process-wide fetcher: one connection pool, one cookie jar and one HTTP
/// cache, shared by all tabs.
pub struct NetFetcher {
    agent: ureq::Agent,
    /// Connections of requests without credentials, created on first use.
    anonymous: OnceLock<ureq::Agent>,
    /// TLS for both agents and HTTP/3, and the HTTP/2 connection pool.
    tcp: Arc<tcp::Tcp>,
    routes: Arc<Routes>,
    rtc: lumen_rtc::Rtc,
    /// [`H3_TIMEOUT`] except in tests.
    h3_timeout: Duration,
    cache: HttpCache,
    underway: Underway,
    /// `%APPDATA%\Lumen\cookies.tsv` when persistence is enabled.
    cookie_file: Option<PathBuf>,
    jar: Arc<Mutex<Jar>>,
    /// User preferences (DNT/GPC headers, third-party cookies; phase 4).
    prefs: Arc<EnginePrefs>,
    /// `blob:` URLs created by script (`URL.createObjectURL`), by URL.
    blobs: Mutex<std::collections::HashMap<String, (String, Vec<u8>)>>,
    /// Origins that advertised an HTTP/3 alternative service (`Alt-Svc`).
    alt_svc: Mutex<alt_svc::AltSvcCache>,
    /// `altsvc.tsv` next to the cookie file, when persistence is enabled.
    alt_svc_file: Option<PathBuf>,
    /// Sites to visit over HTTPS only.
    hsts: Mutex<Hsts>,
    hints: Mutex<Hints>,
    /// Keeps adverts and trackers out.
    shield: Option<Shield>,
    /// How the last responses came, by requested URL (newest last).
    /// By initiator and URL: what one origin may see, another may not.
    timings: Mutex<std::collections::VecDeque<(String, FetchTiming)>>,
}

/// The files on their way, by cache key: who else wants one waits for it and
/// finds it in the cache, as in Chromium (pages name the same script or
/// picture many times).
#[derive(Default)]
struct Underway {
    keys: Mutex<HashSet<String>>,
    ended: Condvar,
}

/// Until it is dropped, others wait for this file.
struct Turn<'a> {
    of: &'a Underway,
    key: &'a str,
}

impl Underway {
    /// `None`: somebody else was at it, and is done now or takes long.
    fn turn<'a>(&'a self, key: &'a str) -> Option<Turn<'a>> {
        const PATIENCE: Duration = Duration::from_secs(20);
        let mut keys = self.keys.lock().unwrap_or_else(PoisonError::into_inner);
        if keys.insert(key.to_owned()) {
            return Some(Turn { of: self, key });
        }
        let there = |keys: &mut HashSet<String>| keys.contains(key);
        drop(self.ended.wait_timeout_while(keys, PATIENCE, there));
        None
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        let keys = self.of.keys.lock();
        keys.unwrap_or_else(PoisonError::into_inner)
            .remove(self.key);
        self.of.ended.notify_all();
    }
}

/// Longest streamed body that is kept for the cache.
const MAX_STREAM_KEPT: usize = 8 << 20;

/// Responses [`NetFetcher::timings`] remembers: what one page waits for.
const MAX_TIMINGS: usize = 256;

impl std::fmt::Debug for NetFetcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NetFetcher")
            .field("cache", &self.cache)
            .finish_non_exhaustive()
    }
}

impl Default for NetFetcher {
    fn default() -> Self {
        NetFetcher::new()
    }
}

/// How to reach the servers.
pub enum ProxyConfig {
    /// Through `server` (`http://host:port`, `https:`, `socks4:`, `socks4a:`,
    /// `socks5:`) but for the hosts `bypass` names, as Windows writes them.
    Server { server: String, bypass: String },
    /// As the setup script at the address says.
    Script {
        address: Url,
        compile: lumen_common::proxy_script::Compile,
    },
}

/// See [`use_proxy`].
static ROUTES: OnceLock<Arc<Routes>> = OnceLock::new();

/// Have the fetchers made from now on go where `config` says, unless the
/// environment names a proxy.
pub fn use_proxy(config: ProxyConfig) -> Result<()> {
    let routes = match config {
        ProxyConfig::Server { server, bypass } => Routes::fixed(&server, &bypass)?,
        ProxyConfig::Script { address, compile } => Routes::script(address, compile),
    };
    let _ = ROUTES.set(Arc::new(routes));
    Ok(())
}

impl NetFetcher {
    /// Create the fetcher (cheap: no connections are opened until first use).
    pub fn new() -> NetFetcher {
        let routes = match ureq::Proxy::try_from_env() {
            Some(proxy) => Arc::new(Routes::from(Some(proxy))),
            None => ROUTES.get().cloned().unwrap_or_default(),
        };
        NetFetcher::with_routes(Arc::new(tcp::Tcp::new()), routes)
    }

    fn with_tcp(tcp: Arc<tcp::Tcp>, routes: impl Into<Routes>) -> NetFetcher {
        NetFetcher::with_routes(tcp, Arc::new(routes.into()))
    }

    fn with_routes(tcp: Arc<tcp::Tcp>, routes: Arc<Routes>) -> NetFetcher {
        NetFetcher {
            agent: new_agent(&tcp, false),
            anonymous: OnceLock::new(),
            rtc: match routes.always_direct() {
                true => Default::default(),
                false => {
                    let tunnel = proxy::tunnel(Arc::clone(&routes), Arc::clone(&tcp));
                    lumen_rtc::Rtc::through(tunnel)
                }
            },
            tcp,
            routes,
            h3_timeout: H3_TIMEOUT,
            cache: HttpCache::default(),
            underway: Underway::default(),
            cookie_file: None,
            jar: Arc::default(),
            prefs: Arc::default(),
            blobs: Mutex::default(),
            alt_svc: Mutex::default(),
            alt_svc_file: None,
            hsts: Mutex::default(),
            hints: Mutex::default(),
            shield: None,
            timings: Mutex::default(),
        }
    }

    /// Keep responses in `dir`, too (made on first use).
    pub fn with_cache_dir(mut self, dir: PathBuf) -> NetFetcher {
        self.cache = HttpCache::on_disk(dir);
        self
    }

    /// Share the shell's engine preferences (the same `Arc` as
    /// `EngineServices::prefs`), read on every request.
    pub fn with_prefs(mut self, prefs: Arc<EnginePrefs>) -> NetFetcher {
        self.prefs = prefs;
        self
    }

    /// Have `blocker` look at every request of a page, but where the user
    /// switched it off (`sites`, and [`Prefs::block_ads`] of
    /// [`Self::with_prefs`], which comes first).
    pub fn with_blocker(
        mut self,
        blocker: Arc<lumen_blocker::Blocker>,
        sites: Arc<lumen_common::permissions::PermissionStore>,
    ) -> NetFetcher {
        self.shield = Some(Shield::new(blocker, sites, Arc::clone(&self.prefs)));
        self
    }

    pub fn blocker(&self) -> Option<&Arc<lumen_blocker::Blocker>> {
        self.shield.as_ref().map(|s| s.blocker())
    }

    /// How many requests the blocker stopped on the page at `url` since it
    /// loaded.
    pub fn blocked_on(&self, url: &Url) -> u32 {
        self.shield.as_ref().map_or(0, |s| s.blocked_on(url))
    }

    /// Whether the page at `opener` may not open a window with `url`.
    pub fn blocks_popup(&self, url: &Url, opener: &Url) -> bool {
        self.shield
            .as_ref()
            .is_some_and(|s| s.blocks_popup(url, opener))
    }

    /// The harmless file that answers `request` instead of the server;
    /// an error when nothing does.
    fn stand_in(&self, request: &Request, walk: &Walk<'_>) -> Result<Option<Response>> {
        let Some(shield) = &self.shield else {
            return Ok(None);
        };
        Ok(shield.check(request, &walk.url)?.map(|file| Response {
            url: walk.url.clone(),
            status: 200,
            headers: vec![
                ("content-type".to_owned(), file.content_type.to_owned()),
                ("access-control-allow-origin".to_owned(), "*".to_owned()),
            ],
            body: file.bytes(),
            tainting: walk.tainting,
        }))
    }

    /// Drop every cached response ("Clear browsing data": cache) and what
    /// else servers left here.
    pub fn clear_cache(&self) {
        self.cache.clear();
        self.forget_servers();
    }

    /// Drop the sites that want HTTPS only, alternative services (and their
    /// file) and TLS session tickets: a
    /// server can know a client again by any of them.
    fn forget_servers(&self) {
        self.hsts().clear();
        self.hints().clear();
        self.tcp.certs().forget();
        self.alt_svc().clear();
        if let Some(path) = &self.alt_svc_file {
            self.alt_svc().save(path, Instant::now());
        }
        self.tcp.forget();
    }

    /// Bytes the HTTP cache holds in memory (≤ 8 MiB).
    pub fn cache_bytes(&self) -> usize {
        self.cache.bytes()
    }

    /// Delete every cookie, imported ones included, and rewrite the cookie
    /// file ("Clear browsing data": cookies); with them everything else that
    /// identifies this profile to servers.
    pub fn clear_cookies(&self) {
        self.jar().clear(0);
        self.save_cookies();
        self.forget_servers();
    }

    /// The same for the cookies made since `from` (Unix seconds).
    pub fn clear_cookies_since(&self, from: u64) {
        self.jar().clear(from);
        self.save_cookies();
        self.forget_servers();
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
        *fetcher.hsts() = Hsts::load(path.with_file_name("hsts.tsv"));
        *fetcher.hints() = Hints::load(path.with_file_name("hints.txt"));
        fetcher
    }

    /// The default cookie file, `%APPDATA%\\Lumen\\cookies.tsv`, or `None`.
    pub fn default_cookie_file() -> Option<PathBuf> {
        std::env::var_os("APPDATA").map(|d| Path::new(&d).join("Lumen").join("cookies.tsv"))
    }

    fn hsts(&self) -> MutexGuard<'_, Hsts> {
        self.hsts.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn hints(&self) -> MutexGuard<'_, Hints> {
        self.hints.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What `host` showed to prove who it is, on the last connection made.
    pub fn certificate(&self, host: &str) -> Option<ShownCertificate> {
        self.tcp.certs().shown(host)
    }

    /// The user goes on to `host` although its certificate is not good; until
    /// the browser closes, and for this certificate only.
    pub fn allow_certificate(&self, host: &str, fingerprint: [u8; 32]) {
        self.tcp.certs().allow(host, fingerprint);
    }

    fn jar(&self) -> MutexGuard<'_, Jar> {
        self.jar.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Import cookies (e.g. from another browser) into the jar. Returns how
    /// many were accepted (expired ones and those of public suffixes are
    /// not).
    pub fn import_cookies(&self, cookies: &[CookieIn]) -> usize {
        let mut jar = self.jar();
        cookies
            .iter()
            .filter(|cookie| jar.insert((*cookie).clone(), 0))
            .count()
    }

    /// Rewrite the cookie file with every unexpired persistent cookie.
    pub fn save_cookies(&self) {
        let Some(path) = &self.cookie_file else {
            return;
        };
        let mut text = String::new();
        for (c, created) in self.jar().persistent() {
            let same_site = match c.same_site {
                SameSite::Unspecified => "",
                SameSite::None => "none",
                SameSite::Lax => "lax",
                SameSite::Strict => "strict",
            };
            text.push_str(&format!(
                "{}{}\t{}\t{}\t{}\t{}\t{}\t{}\t{same_site}\t{created}\n",
                if c.domain_suffixed { "." } else { "" },
                c.domain,
                c.path,
                c.name,
                c.value,
                c.expires.unwrap_or(0),
                u8::from(c.secure),
                u8::from(c.http_only),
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

    /// Load cookies from a file written by [`NetFetcher::save_cookies`];
    /// lines it would not write are skipped.
    pub fn load_cookies(&self, reader: impl BufRead) {
        let mut jar = self.jar();
        for line in reader.lines().map_while(std::result::Result::ok) {
            let cols: Vec<&str> = line.split('\t').collect();
            // Files of older versions have no `SameSite` column, or no last one.
            let (Ok([domain, path, name, value, expires, secure, http_only]), same_site) = (
                <[&str; 7]>::try_from(&cols[..cols.len().min(7)]),
                &cols[cols.len().min(7)..],
            ) else {
                continue;
            };
            let flag = |s: &str| match s {
                "0" => Some(false),
                "1" => Some(true),
                _ => None,
            };
            let (same_site, created) = match same_site {
                [same_site, created] => match created.parse::<u64>() {
                    Ok(created) => (&[*same_site][..], created),
                    Err(_) => continue,
                },
                other => (other, 0),
            };
            let same_site = match same_site {
                [] | [""] => SameSite::Unspecified,
                ["none"] => SameSite::None,
                ["lax"] => SameSite::Lax,
                ["strict"] => SameSite::Strict,
                _ => continue,
            };
            let (Ok(expires), Some(secure), Some(http_only)) =
                (expires.parse::<u64>(), flag(secure), flag(http_only))
            else {
                continue;
            };
            let cookie = CookieIn {
                domain_suffixed: domain.starts_with('.'),
                domain: domain.strip_prefix('.').unwrap_or(domain).to_owned(),
                path: path.to_owned(),
                name: name.to_owned(),
                value: value.to_owned(),
                expires: (expires > 0).then_some(expires),
                secure,
                http_only,
                same_site,
            };
            jar.insert(cookie, created);
        }
    }
    fn anonymous(&self) -> &ureq::Agent {
        self.anonymous.get_or_init(|| new_agent(&self.tcp, true))
    }

    /// The cache entry `request` uses at the current hop of `walk`. Entries
    /// are partitioned by the top-level site, by the site that asks (a frame
    /// shares nothing with the page around it, neither reading what its
    /// cookies produced nor choosing what it gets) and by which cookies the
    /// request may carry.
    fn cache_key(request: &Request, walk: &Walk<'_>) -> String {
        let cookies = match walk.site_context() {
            _ if !walk.with_credentials() => '-',
            SiteContext::CrossSite => 'c',
            SiteContext::LaxUnsafe => 'u',
            SiteContext::Lax => 'l',
            SiteContext::Strict => 's',
        };
        let from = match &request.initiator {
            // (What a document may get depends on `cookies` alone.)
            _ if request.destination == Destination::Document => String::new(),
            Initiator::Browser => "browser".to_owned(),
            Initiator::LocalFile => "file".to_owned(),
            Initiator::Origin(origin) => site::site_key(origin),
        };
        format!(
            "{cookies} {} {from} {}",
            partition(request, walk),
            without_fragment(&walk.url),
        )
    }

    /// Drop what is cached for `walk`'s current URL, in every partition.
    fn invalidate(&self, walk: &Walk<'_>) {
        self.cache.remove_url(without_fragment(&walk.url));
    }

    /// The cached response this request may see: to be used ([`Found::Fresh`]),
    /// or to ask the server about.
    fn cached(&self, request: &Request, walk: &mut Walk<'_>, key: &str) -> Result<Option<Found>> {
        let mode = cache_mode(request);
        let found = match mode {
            CacheMode::NoStore | CacheMode::Reload => None,
            _ => {
                let sent = || self.hop_headers(self.prefs.get(), request, walk).0;
                self.cache.get(key, &sent, SystemTime::now())
            }
        };
        // (What was cached for a request without CORS may not be for this
        // one: the server is asked again.)
        let found = found.filter(|(Found::Fresh(hit) | Found::Stale(hit))| {
            walk.check_response(&hit.headers).is_ok()
        });
        let any_age = matches!(mode, CacheMode::Stored | CacheMode::OnlyStored);
        Ok(match found {
            Some(Found::Fresh(hit)) if mode == CacheMode::Validate => Some(Found::Stale(hit)),
            Some(Found::Stale(hit)) if !any_age => Some(Found::Stale(hit)),
            Some(Found::Fresh(mut hit) | Found::Stale(mut hit)) => {
                hit.url.set_fragment(request.url.fragment());
                hit.tainting = walk.tainting;
                Some(Found::Fresh(hit))
            }
            None if mode == CacheMode::OnlyStored => {
                return Err(Error::Network("not in the cache".into()));
            }
            None => None,
        })
    }

    /// Keep the final response of a request that was `sent` with these
    /// headers at that time. `renewed`: the server said that the stored one
    /// is still right.
    fn remember(
        &self,
        key: &str,
        response: Cow<'_, Response>,
        (sent, asked): (&Headers, SystemTime),
        renewed: bool,
    ) {
        if renewed {
            self.cache.renew(key, response, sent, asked);
        } else {
            self.cache.store(key, response, sent, asked);
        }
    }

    fn fetch_http(&self, request: &Request, mut walk: Walk<'_>) -> Result<Response> {
        let asked = Self::cache_key(request, &walk);
        let mut found = self.cached(request, &mut walk, &asked)?;
        // (Files only: others may be answers that take their time.)
        let file = matches!(
            request.destination,
            Destination::Script | Destination::Style | Destination::Font | Destination::Image
        ) && matches!(cache_mode(request), CacheMode::Default | CacheMode::Stored);
        let mut turn = None;
        if file && !matches!(found, Some(Found::Fresh(_))) {
            turn = self.underway.turn(&asked);
            if turn.is_none() {
                found = self.cached(request, &mut walk, &asked)?;
            }
        }
        let stored = match found {
            Some(Found::Fresh(hit)) => {
                if let Some(watch) = &request.watch {
                    watch.0.cached();
                }
                return Ok(hit);
            }
            Some(Found::Stale(hit)) => Some(hit),
            None => None,
        };
        let unsafe_method = !matches!(request.method, Method::Get | Method::Head | Method::Options);
        if unsafe_method {
            self.invalidate(&walk);
        }
        let (walk, hop, sent, asked) = self.follow(request, walk, true, stored)?;
        if let Some(divert) = &request.divert
            && hop.status != 204
        {
            let head = ResponseHead {
                url: walk.url.clone(),
                status: hop.status,
                headers: hop.headers.clone(),
                tainting: walk.tainting,
            };
            if let Some(parts) = (divert.0)(&head) {
                pump(hop, parts);
                return Err(Error::Diverted);
            }
        }
        if unsafe_method {
            self.invalidate(&walk);
        }
        let key = Self::cache_key(request, &walk);
        let renewed = matches!(hop.body, HopBody::Stored(..));
        let response = read_response(request, walk, hop)?;
        if cacheable(request) && response.tainting != Tainting::OpaqueRedirect {
            self.remember(&key, Cow::Borrowed(&response), (&sent, asked), renewed);
        }
        drop(turn);
        Ok(response)
    }

    /// The headers of the current hop, cookies included, and whether it may
    /// carry and store cookies.
    fn hop_headers(
        &self,
        prefs: Prefs,
        request: &Request,
        walk: &Walk<'_>,
    ) -> (Vec<(String, String)>, bool) {
        let third_party = prefs.block_third_party_cookies
            && request
                .top_level
                .as_ref()
                .is_some_and(|top| site::is_third_party(&walk.url, top));
        let with_cookies = walk.with_credentials() && !third_party;
        let mut headers = request_headers(prefs, request, walk, None);
        if request.destination == Destination::Document && self.hints().asked(&walk.url) {
            let scheme = if prefs.dark || prefs.dark_pages {
                "dark"
            } else {
                "light"
            };
            headers.push((hints::COLOR_SCHEME.to_owned(), scheme.to_owned()));
        }
        if with_cookies {
            let cookies = self.jar().header(&walk.url, walk.site_context(), true);
            if !cookies.is_empty() {
                headers.push(("cookie".to_owned(), cookies));
            }
        }
        (headers, with_cookies)
    }

    /// Send `request` and follow its redirects to the final response: the
    /// one redirect loop of all protocols. Also returns the headers of the
    /// last hop's request and when it was sent. `buffered`: the caller waits for the whole body
    /// anyway, so HTTP/3 (which delivers it at once) may answer. `stored`: the
    /// cached response for the first hop, used if the server says it is still
    /// right ([`HopBody::Stored`]).
    fn follow<'a>(
        &self,
        request: &Request,
        mut walk: Walk<'a>,
        buffered: bool,
        mut stored: Option<Response>,
    ) -> Result<(Walk<'a>, Hop, Headers, SystemTime)> {
        let prefs = self.prefs.get();
        let mut redirects = Some(0);
        loop {
            if request.destination == Destination::Document
                && let Some(secure) = self.hsts().upgrade(&walk.url)
            {
                walk.url = secure;
            }
            let partition = partition(request, &walk);
            if let Some(names) = walk.preflight() {
                let hop = self.send(
                    &Exchange {
                        url: &walk.url,
                        method: Method::Options,
                        body: None,
                        headers: request_headers(prefs, request, &walk, Some(&names)),
                        destination: request.destination,
                        anonymous: true,
                        unbounded: false,
                        partition: &partition,
                    },
                    buffered,
                )?;
                walk.check_preflight(&names, hop.status, &hop.headers)?;
            }
            let (mut headers, with_cookies) = self.hop_headers(prefs, request, &walk);
            if let Some(stored) = &stored {
                headers.extend(cache::conditions(stored));
            }
            let exchange = Exchange {
                url: &walk.url,
                method: walk.method,
                // (These say it when they have none.)
                body: walk.body.or(match walk.method {
                    Method::Post | Method::Put => Some(&[]),
                    _ => None,
                }),
                headers,
                destination: request.destination,
                anonymous: !with_cookies,
                unbounded: request.unbounded,
                partition: &partition,
            };
            let (started, asked) = (Instant::now(), SystemTime::now());
            if let Some(watch) = &request.watch {
                watch.0.sent(&walk.url, walk.method, &exchange.headers);
            }
            let mut hop = self.send(&exchange, buffered)?;
            if let Some(watch) = &request.watch {
                watch.0.answered(hop.status, &hop.headers, hop.protocol());
            }
            let sent = exchange.headers;
            if with_cookies {
                let context = walk.site_context();
                let mut set = hop
                    .headers
                    .iter()
                    .filter(|(k, _)| k.eq_ignore_ascii_case("set-cookie"))
                    .peekable();
                if set.peek().is_some() {
                    let mut jar = self.jar();
                    for (_, value) in set {
                        jar.set(value, &walk.url, context);
                    }
                }
            }
            self.learn_alt_svc(
                &partition,
                &walk.url,
                hop.headers.iter().map(|(k, v)| (k.as_str(), v.as_str())),
            );
            if walk.url.scheme() == "https"
                && let Some(header) = hop.header("strict-transport-security")
                && let Some(host) = walk.url.host_str()
                && self.certificate(host).is_none_or(|c| c.problem.is_none())
            {
                self.hsts().learn(&walk.url, header);
            }
            if let Some(stored) = stored.take()
                && hop.status == 304
            {
                hop = Hop {
                    status: stored.status,
                    headers: cache::updated(stored.headers, &hop.headers),
                    body: HopBody::Stored(std::io::Cursor::new(stored.body), hop.protocol()),
                };
            }
            if request.destination == Destination::Document
                && cookie::trustworthy(&walk.url)
                && let Some(accept) = hop.header("accept-ch")
                && self.hints().learn(&walk.url, accept)
                && (prefs.dark || prefs.dark_pages)
                && walk.method == Method::Get
                && (200..300).contains(&hop.status)
            {
                // The page is light, as far as the server knew. (Chrome hears
                // of the wish while it connects.)
                continue;
            }
            walk.check_response(&hop.headers)?;
            if !walk.redirect(hop.status, hop.header("location"))? {
                self.remember_timing(request, &walk, &hop, started, redirects.unwrap_or(0));
                return Ok((walk, hop, sent, asked));
            }
            // (A document is told only about a chain within its origin.)
            let told = request.mode != Mode::Navigate || walk.url.origin() == request.url.origin();
            redirects = redirects.filter(|_| told).map(|n| n + 1);
            if let Some(shield) = &self.shield
                && shield.check(request, &walk.url)?.is_some()
            {
                // (There is no answer to put in the place of this one's.)
                return Err(Error::Blocked(lumen_common::blocking::REFUSAL.to_owned()));
            }
        }
    }

    fn remember_timing(
        &self,
        request: &Request,
        walk: &Walk<'_>,
        hop: &Hop,
        sent: Instant,
        redirects: u16,
    ) {
        let text = |name: &str| hop.header(name).map(str::to_owned);
        let timing = FetchTiming {
            protocol: hop.protocol(),
            request: sent,
            response: Instant::now(),
            redirects,
            status: hop.status,
            content_type: text("content-type"),
            server_timing: text("server-timing"),
            allowed: walk.timing_allowed,
            encoded: hop.header("content-length").and_then(|v| v.parse().ok()),
        };
        let mut timings = self.timings.lock().unwrap_or_else(PoisonError::into_inner);
        let key = timing_key(request);
        timings.retain(|(k, _)| *k != key);
        if timings.len() >= MAX_TIMINGS {
            timings.pop_front();
        }
        timings.push_back((key, timing));
    }

    /// One HTTP exchange (no redirect following): over HTTP/3 when the
    /// origin advertised it (`buffered` only; any QUIC failure falls through),
    /// over the origin's HTTP/2 connection when its server speaks `h2`,
    /// otherwise over HTTP/1.1.
    fn send(&self, x: &Exchange<'_>, buffered: bool) -> Result<Hop> {
        let ways = self.routes.of(x.url);
        let last = ways.len() - 1;
        for (i, proxy) in ways.into_iter().enumerate() {
            match self.send_by(x, buffered, proxy.as_ref()) {
                Err(Error::Connection(NetCode::ProxyConnectionFailed)) if i < last => {
                    if let Some(proxy) = proxy {
                        self.routes.avoid(proxy);
                    }
                }
                result => return result,
            }
        }
        Err(Error::Connection(NetCode::ProxyConnectionFailed))
    }

    fn send_by(&self, x: &Exchange<'_>, buffered: bool, by: Option<&ureq::Proxy>) -> Result<Hop> {
        self.send_once(x, buffered, by).map_err(|error| {
            let proxied = by.is_some();
            match &error {
                Error::Connection(NetCode::CertInvalid) => {
                    let host = x.url.host_str().unwrap_or_default();
                    let host = host.trim_start_matches('[').trim_end_matches(']');
                    let port = x.url.port_or_known_default().unwrap_or(443);
                    match self.tcp.certs().refused(host, port) {
                        Some(mut bad) => {
                            bad.strict = self.hsts().applies(host);
                            Error::Certificate(Box::new(bad))
                        }
                        None => error,
                    }
                }
                // (With a proxy only the proxy is ever connected to.)
                Error::Connection(NetCode::ConnectionRefused | NetCode::NameNotResolved)
                    if proxied =>
                {
                    Error::Connection(NetCode::ProxyConnectionFailed)
                }
                Error::Connection(NetCode::NameNotResolved | NetCode::AddressUnreachable)
                    if offline() =>
                {
                    Error::Connection(NetCode::InternetDisconnected)
                }
                _ => error,
            }
        })
    }

    fn send_once(&self, x: &Exchange<'_>, buffered: bool, by: Option<&ureq::Proxy>) -> Result<Hop> {
        for (name, value) in &x.headers {
            HeaderName::from_bytes(name.as_bytes())
                .map(drop)
                .map_err(ureq::http::Error::from)
                .and_then(|()| {
                    HeaderValue::from_bytes(&wire(value))
                        .map(drop)
                        .map_err(ureq::http::Error::from)
                })
                .map_err(|e| Error::Other(format!("invalid request: {e}")))?;
        }
        // (A proxy takes no UDP.)
        if buffered
            && by.is_none()
            && let Some(result) = self.try_h3(x)
        {
            return result;
        }
        let key = match (x.url.host_str(), x.url.port_or_known_default()) {
            (Some(host), Some(port))
                if x.url.scheme() == "https" && self.tcp.http2_enabled() && by.is_none() =>
            {
                Some(tcp::PoolKey {
                    host: host
                        .trim_start_matches('[')
                        .trim_end_matches(']')
                        .to_owned(),
                    port,
                    anonymous: x.anonymous,
                })
            }
            _ => None,
        };
        if let Some(key) = &key
            && let Some(hop) = self.send_h2(key, x)?
        {
            return Ok(hop);
        }
        match self.send_h1(x, by) {
            // ureq's new connection came back `h2` and joined the pool.
            Err(ureq::Error::Other(e)) if e.is::<tcp::UseHttp2>() => {
                let hop = match &key {
                    Some(key) => self.send_h2(key, x)?,
                    None => None,
                };
                hop.ok_or_else(|| Error::Network("HTTP/2 connection unavailable".into()))
            }
            Err(ureq::Error::Http(e)) => Err(Error::Other(format!("invalid request: {e}"))),
            result => result.map_err(map_ureq_error),
        }
    }

    /// One HTTP/2 exchange; `Ok(None)` when the origin speaks HTTP/1.1.
    /// Requests the server did not process (GOAWAY, `REFUSED_STREAM`, a
    /// reused connection that died) are retried on a new connection.
    fn send_h2(&self, key: &tcp::PoolKey, x: &Exchange<'_>) -> Result<Option<Hop>> {
        let url = x.url;
        let mut headers = x.headers.clone();
        headers.retain(|(name, value)| match name.as_str() {
            "host" | "connection" | "keep-alive" | "proxy-connection" | "transfer-encoding"
            | "upgrade" => false,
            "te" => value.eq_ignore_ascii_case("trailers"),
            _ => true,
        });
        if let Some(body) = x.body
            && !headers.iter().any(|(k, _)| k == "content-length")
        {
            // Chrome sends it first.
            headers.insert(0, ("content-length".to_owned(), body.len().to_string()));
        }
        // Chrome's RFC 9218 priority header (it sends one on HTTP/2).
        if uses_chrome_ua(url) {
            let priority = priority_of(x.destination);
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
            method: method_name(x.method),
            authority: &authority,
            path: &path,
            headers: &headers,
            body: x.body,
            priority: match x.destination {
                Destination::Document
                | Destination::Frame
                | Destination::Style
                | Destination::Font => 0,
                Destination::Script | Destination::Track | Destination::Other => 1,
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
        let status = response.status;
        let mut headers = response.headers;
        let reader = h2_body(x.method, status, &mut headers, response.body);
        Ok(Some(Hop {
            status,
            headers,
            body: HopBody::H2(reader),
        }))
    }

    /// One HTTP/1.1 exchange through ureq.
    fn send_h1(
        &self,
        x: &Exchange<'_>,
        by: Option<&ureq::Proxy>,
    ) -> std::result::Result<Hop, ureq::Error> {
        let agent = if x.anonymous {
            self.anonymous()
        } else {
            &self.agent
        };
        let uri = without_fragment(x.url);
        let http_method = match x.method {
            Method::Get => ureq::http::Method::GET,
            Method::Head => ureq::http::Method::HEAD,
            Method::Post => ureq::http::Method::POST,
            Method::Put => ureq::http::Method::PUT,
            Method::Delete => ureq::http::Method::DELETE,
            Method::Patch => ureq::http::Method::PATCH,
            Method::Options => ureq::http::Method::OPTIONS,
            Method::Other(name) => {
                ureq::http::Method::from_bytes(name.as_bytes()).map_err(ureq::http::Error::from)?
            }
        };
        if *LOG_REQUESTS {
            eprintln!("net {http_method} {uri}");
        }
        let mut builder = ureq::http::Request::builder().method(http_method).uri(uri);
        for (name, value) in &x.headers {
            builder = builder.header(name, &*wire(value));
        }
        // (A film that is paused would keep its place.)
        let slot = (!x.unbounded).then(|| self.tcp.h1.take(x.url, TIMEOUT));
        let result = match x.body {
            Some(body) => run(agent, builder.body(body)?, by),
            None => run(agent, builder.body(())?, by),
        };
        if *LOG_REQUESTS {
            match &result {
                Ok(res) => eprintln!("net <- {} {uri}", res.status().as_u16()),
                Err(e) => eprintln!("net !! {e} {uri}"),
            }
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
        // Decoded by `Hop::reader`.
        let coding = (x.method != Method::Head && !matches!(status, 204 | 304))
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
                Some(coding) => HopBody::H1Coded(Held::new(res, slot), coding),
                None => HopBody::H1(Held::new(res, slot)),
            },
        })
    }
}

/// Chrome's `priority` header (RFC 9218).
fn priority_of(destination: Destination) -> &'static str {
    match destination {
        Destination::Document | Destination::Frame => "u=0, i",
        Destination::Style | Destination::Font => "u=0",
        Destination::Script => "u=1",
        Destination::Image | Destination::Track => "i",
        Destination::Other => "u=1, i",
    }
}

/// One HTTP request as it goes on the wire.
struct Exchange<'a> {
    url: &'a Url,
    method: Method,
    body: Option<&'a [u8]>,
    /// All of them, cookies included.
    headers: Vec<(String, String)>,
    destination: Destination,
    /// Without credentials: on connections of its own.
    anonymous: bool,
    /// The body may stay on its way for as long as its reader likes.
    unbounded: bool,
    /// The top-level site it is made under.
    partition: &'a str,
}

/// Whose request it was, and for what ([`NetFetcher::timings`]).
fn timing_key(request: &Request) -> String {
    format!(
        "{} {}",
        request.initiator.serialized(),
        without_fragment(&request.url)
    )
}

/// The site of the top-level document `request` is made under: a document's
/// own.
fn partition(request: &Request, walk: &Walk<'_>) -> String {
    let top = match &request.top_level {
        Some(top) if request.destination != Destination::Document => top,
        _ => &walk.url,
    };
    // (Opaque origins would each be a partition: `about:`, `data:` pages.)
    match top.host_str() {
        Some(_) => site::site_key(&top.origin()),
        None => top.scheme().to_owned(),
    }
}

/// How `request` uses the cache, by its mode and by the headers script gave
/// it: who asks for a part, or whether something changed, gets the server's
/// own answer, and so does who has a secret in `Authorization`.
fn cache_mode(request: &Request) -> CacheMode {
    const OWN: [&str; 6] = [
        "if-modified-since",
        "if-none-match",
        "if-unmodified-since",
        "if-match",
        "if-range",
        "range",
    ];
    let header = |wanted: &str| {
        let mut all = request.headers.iter();
        all.any(|(name, _)| name.eq_ignore_ascii_case(wanted))
    };
    if request.method != Method::Get
        || request.unbounded
        || has_authorization(&request.headers)
        || OWN.into_iter().any(header)
    {
        return CacheMode::NoStore;
    }
    let mut mode = request.cache;
    for (name, value) in &request.headers {
        let control = name.eq_ignore_ascii_case("cache-control");
        if !control && !name.eq_ignore_ascii_case("pragma") {
            continue;
        }
        for directive in value.split(',').map(|d| d.trim().to_ascii_lowercase()) {
            match &*directive {
                "no-store" if control => return CacheMode::NoStore,
                "no-cache" if mode != CacheMode::NoStore => mode = CacheMode::Reload,
                "max-age=0" if control && mode == CacheMode::Default => {
                    mode = CacheMode::Validate;
                }
                _ => {}
            }
        }
    }
    mode
}

fn cacheable(request: &Request) -> bool {
    cache_mode(request) != CacheMode::NoStore
}

/// Such a response is for whoever knows the secret: not for the cache.
fn has_authorization(headers: &[(String, String)]) -> bool {
    headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("authorization"))
}

/// How long the decoded body of the response may be.
fn body_limit(request: &Request) -> u64 {
    if request.unbounded {
        u64::MAX
    } else if request.unsafe_request {
        SCRIPT_BODY_LIMIT as u64
    } else {
        BODY_LIMIT as u64
    }
}

/// Read the body of the final hop.
fn read_response(request: &Request, walk: Walk<'_>, mut res: Hop) -> Result<Response> {
    let status = res.status;

    let body = if request.method == Method::Head {
        Vec::new()
    } else {
        let declared = res.declared_length();
        let limit = body_limit(request);
        if declared.is_some_and(|len| len > limit) {
            return Err(Error::TooLarge);
        }
        // (A header alone reserves no more than this.)
        let capacity = declared.map_or(0, |len| len.min(1 << 20) as usize);
        let mut body = Vec::with_capacity(capacity);
        let h2 = res.is_h2();
        if let Err(e) = res.reader(limit).read_to_end(&mut body) {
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
        url: walk.url,
        status,
        headers,
        body,
        tainting: walk.tainting,
    })
}

type Headers = Vec<(String, String)>;

/// One response hop from any protocol: status, headers (minus
/// `Content-Encoding`/`Content-Length` when the body is decoded) and the
/// body still to be read.
struct Hop {
    status: u16,
    headers: Vec<(String, String)>,
    body: HopBody,
}

/// An HTTP/1.1 body on its way; its connection is one of those the server
/// has ([`tcp::H1Slots`]).
struct Held {
    body: ureq::Body,
    _slot: Option<tcp::H1Slot>,
}

impl Held {
    fn new(response: ureq::http::Response<ureq::Body>, slot: Option<tcp::H1Slot>) -> Held {
        Held {
            body: response.into_body(),
            _slot: slot,
        }
    }
}

enum HopBody {
    H1(Held),
    /// An HTTP/1.1 body in a content coding.
    H1Coded(Held, &'static str),
    H2(H2Reader<'static>),
    /// An HTTP/3 body, complete and decoded.
    H3(std::io::Cursor<Vec<u8>>),
    /// The cached body, decoded, of a response that did not change; how the
    /// server said so.
    Stored(std::io::Cursor<Vec<u8>>, &'static str),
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

    fn protocol(&self) -> &'static str {
        match self.body {
            HopBody::H1(..) | HopBody::H1Coded(..) => "http/1.1",
            HopBody::H2(_) => "h2",
            HopBody::H3(_) => "h3",
            HopBody::Stored(_, protocol) => protocol,
        }
    }

    fn is_h2(&self) -> bool {
        matches!(self.body, HopBody::H2(_))
    }

    /// The decoded body, at most `limit` bytes; map errors with
    /// [`read_error`].
    fn reader(&mut self, limit: u64) -> Box<dyn Read + '_> {
        match &mut self.body {
            HopBody::H1(held) => Box::new(held.body.with_config().limit(limit).reader()),
            HopBody::H1Coded(held, coding) => {
                let coding: &'static str = coding;
                let raw = held.body.with_config().limit(limit).reader();
                Box::new(H2Reader {
                    inner: content_decoder(coding, raw),
                    encoding: Some(coding),
                    total: 0,
                    limit,
                })
            }
            HopBody::H2(reader) => {
                reader.limit = limit;
                Box::new(reader)
            }
            HopBody::H3(body) | HopBody::Stored(body, _) => Box::new(body),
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
        "br" => Box::new(brotli_decompressor::Decompressor::new(
            NoLargeWindow {
                inner: body,
                started: false,
            },
            32 * 1024,
        )),
        "deflate" => Box::new(flate2::read::ZlibDecoder::new(body)),
        _ => Box::new(ZstdReader {
            source: body,
            decoder: ruzstd::FrameDecoder::new(),
            inside: false,
        }),
    }
}

/// Refuses brotli's "large window" extension, which HTTP does not have (nor
/// does Chrome) but the decoder accepts: a few bytes could make it reserve
/// 1 GiB. Its marker, a value RFC 7932 leaves unused, leads the stream.
struct NoLargeWindow<R> {
    inner: R,
    started: bool,
}

impl<R: Read> Read for NoLargeWindow<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        if n > 0 && !std::mem::replace(&mut self.started, true) && buf[0] & 0x7f == 0x11 {
            return Err(std::io::Error::other("window too large"));
        }
        Ok(n)
    }
}

/// Decodes the zstd frames of a body one after the other: a server that
/// compresses while it sends may begin a new one at any time (Spotify does
/// every 64 KiB).
struct ZstdReader<R> {
    source: R,
    decoder: ruzstd::FrameDecoder,
    /// A frame has begun and not everything in it was read.
    inside: bool,
}

impl<R: Read> ZstdReader<R> {
    /// Begin the next frame; `false`: the body ends here.
    fn open(&mut self) -> std::io::Result<bool> {
        use ruzstd::frame::ReadFrameHeaderError::SkipFrame;
        use ruzstd::frame_decoder::FrameDecoderError::ReadFrameHeaderError;
        let mut first = [0];
        loop {
            match self.source.read(&mut first) {
                Ok(0) => return Ok(false),
                Ok(_) => break,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        match self.decoder.init((&first[..]).chain(&mut self.source)) {
            Ok(()) => self.inside = true,
            Err(ReadFrameHeaderError(SkipFrame { length, .. })) => {
                let length = u64::from(length);
                let mut content = self.source.by_ref().take(length);
                if std::io::copy(&mut content, &mut std::io::sink())? < length {
                    return Err(std::io::ErrorKind::UnexpectedEof.into());
                }
            }
            Err(error) => return Err(std::io::Error::other(error)),
        }
        Ok(true)
    }
}

impl<R: Read> Read for ZstdReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            while self.inside {
                let missing = buf.len().saturating_sub(self.decoder.can_collect());
                if missing > 0 && !self.decoder.is_finished() {
                    let some = ruzstd::BlockDecodingStrategy::UptoBytes(missing);
                    let decoded = self.decoder.decode_blocks(&mut self.source, some);
                    decoded.map_err(std::io::Error::other)?;
                    continue;
                }
                let n = self.decoder.read(buf)?;
                if n > 0 {
                    return Ok(n);
                }
                self.inside = false;
            }
            if !self.open()? {
                return Ok(0);
            }
        }
    }
}

/// An HTTP/2 response body or a coded HTTP/1.1 one, decoded, with the body
/// limit and every decoding/limit error carried as an [`h2::BodyError`].
struct H2Reader<'a> {
    inner: Box<dyn Read + Send + 'a>,
    /// The content coding being decoded, if any.
    encoding: Option<&'static str>,
    total: u64,
    limit: u64,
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
        self.total += n as u64;
        if self.total > self.limit {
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
        limit: BODY_LIMIT as u64,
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
        limit: BODY_LIMIT as u64,
    }
}

/// Send the body of `hop` to `parts` on a thread of its own; it ends when
/// nobody takes it any more.
fn pump(mut hop: Hop, parts: SyncSender<BodyPart>) {
    let failed = parts.clone();
    let spawned = std::thread::Builder::new()
        .name("lumen-body".to_owned())
        .stack_size(512 << 10)
        .spawn(move || {
            let h2 = hop.is_h2();
            let mut reader = hop.reader(u64::MAX);
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                let part = match reader.read(&mut buf) {
                    Ok(0) => return,
                    Ok(n) => Ok(buf[..n].to_vec()),
                    Err(e) => Err(read_error(h2, e)),
                };
                let last = part.is_err();
                if parts.send(part).is_err() || last {
                    return;
                }
            }
        });
    if let Err(e) = spawned {
        let _ = failed.try_send(Err(Error::Io(e.to_string())));
    }
}

fn stream_buffered(response: Response, out: &mut dyn FetchStream) -> Result<()> {
    let head = ResponseHead {
        url: response.url,
        status: response.status,
        headers: response.headers,
        tainting: response.tainting,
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
        let key = without_fragment(&request.url).to_owned();
        let map = self.blobs.lock().unwrap_or_else(PoisonError::into_inner);
        let Some((content_type, bytes)) = map.get(&key) else {
            return Err(Error::Network(format!("blob URL not found: {key}")));
        };
        Ok(local::fetch_bytes(request, content_type, bytes))
    }

    /// Streaming variant of [`Self::fetch_http`]: headers first, then the
    /// decoded body in chunks as they arrive (no cache store; a cache hit
    /// is replayed in chunks).
    fn fetch_http_stream(
        &self,
        request: &Request,
        mut walk: Walk<'_>,
        out: &mut dyn FetchStream,
    ) -> Result<()> {
        let key = Self::cache_key(request, &walk);
        let stored = match self.cached(request, &mut walk, &key)? {
            Some(Found::Fresh(hit)) => {
                if let Some(watch) = &request.watch {
                    watch.0.cached();
                }
                return stream_buffered(hit, out);
            }
            Some(Found::Stale(hit)) => Some(hit),
            None => None,
        };
        let unsafe_method = !matches!(request.method, Method::Get | Method::Head | Method::Options);
        if unsafe_method {
            self.invalidate(&walk);
        }
        let (walk, mut res, sent, asked) = self.follow(request, walk, false, stored)?;
        if unsafe_method {
            self.invalidate(&walk);
        }
        let status = res.status;
        let declared = res.declared_length();
        let renewed = matches!(res.body, HopBody::Stored(..));
        let mut keep = (cacheable(request)
            && status == 200
            && walk.tainting != Tainting::OpaqueRedirect
            && declared.is_none_or(|len| len <= MAX_STREAM_KEPT as u64)
            && res.header("content-type").is_some())
        .then(|| Response {
            url: walk.url.clone(),
            status,
            headers: res.headers.clone(),
            body: Vec::new(),
            tainting: walk.tainting,
        });
        let key = Self::cache_key(request, &walk);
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
            url: walk.url,
            status,
            headers,
            tainting: walk.tainting,
        };
        if !out.head(head) {
            return Ok(());
        }
        if request.method == Method::Head || matches!(status, 204 | 304) {
            return Ok(());
        }
        let limit = body_limit(request);
        if declared.is_some_and(|len| len > limit) {
            return Err(Error::TooLarge);
        }
        let h2 = res.is_h2();
        let mut reader = res.reader(limit);
        let mut buf = vec![0u8; 32 * 1024];
        loop {
            let n = reader.read(&mut buf).map_err(|e| read_error(h2, e))?;
            if n == 0 {
                break;
            }
            keep = keep.filter(|kept| kept.body.len() + n <= MAX_STREAM_KEPT);
            if let Some(kept) = &mut keep {
                kept.body.extend_from_slice(&buf[..n]);
            }
            if !out.chunk(&buf[..n]) {
                return Ok(());
            }
        }
        if let Some(kept) = keep {
            self.remember(&key, Cow::Owned(kept), (&sent, asked), renewed);
        }
        Ok(())
    }
}

impl Fetcher for NetFetcher {
    fn rtc(&self) -> Option<&dyn lumen_common::rtc::RtcService> {
        Some(&self.rtc)
    }

    fn fetch(&self, request: &Request) -> Result<Response> {
        let walk = Walk::new(request)?;
        let tainting = walk.tainting;
        let mut response = match request.url.scheme() {
            "http" | "https" => {
                if let Some(response) = self.stand_in(request, &walk)? {
                    return Ok(response);
                }
                let mut response = self.fetch_http(request, walk)?;
                if let Some(shield) = &self.shield {
                    shield.add_policies(request, &mut response);
                }
                return Ok(response);
            }
            "blob" => self.fetch_blob(request),
            "data" => local::fetch_data(request),
            "file" => local::fetch_file(request),
            "about" => local::fetch_about(request),
            other => Err(Error::UnsupportedScheme(other.to_owned())),
        }?;
        response.tainting = tainting;
        Ok(response)
    }

    fn timing(&self, request: &Request) -> Option<FetchTiming> {
        let key = timing_key(request);
        let timings = self.timings.lock().unwrap_or_else(PoisonError::into_inner);
        timings
            .iter()
            .rfind(|(k, _)| *k == key)
            .map(|(_, t)| t.clone())
    }

    fn fetch_stream(&self, request: &Request, out: &mut dyn FetchStream) -> Result<()> {
        match request.url.scheme() {
            "http" | "https" => {
                let walk = Walk::new(request)?;
                match self.stand_in(request, &walk)? {
                    Some(response) => stream_buffered(response, out),
                    None => self.fetch_http_stream(request, walk, out),
                }
            }
            _ => stream_buffered(self.fetch(request)?, out),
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

    fn hidden(&self, page: &Url, top: &Url) -> Option<lumen_common::blocking::Hidden> {
        self.shield.as_ref()?.hidden(page, top)
    }

    fn hidden_by_name(&self, page: &Url, top: &Url, names: &[u32]) -> String {
        let shield = self.shield.as_ref();
        shield.map_or_else(String::new, |s| s.hidden_by_name(page, top, names))
    }

    fn websocket(&self, request: WebSocketRequest) -> Result<WebSocketConn> {
        if let Some(shield) = &self.shield {
            shield.check_socket(&request.client, &request.url)?;
        }
        let profile = socket::Profile {
            jar: Arc::clone(&self.jar),
            prefs: Arc::clone(&self.prefs),
            tcp: Arc::clone(&self.tcp),
            routes: Arc::clone(&self.routes),
        };
        Ok(socket::websocket(request, profile))
    }

    fn event_source(self: Arc<Self>, request: EventSourceRequest) -> Result<EventSourceConn> {
        Ok(socket::event_source(self, request))
    }

    /// The non-`HttpOnly` cookies a request from `client` to its own URL
    /// would carry, longest path first, as `name=value; name=value`.
    fn document_cookies(&self, client: &Client) -> String {
        if blocks_cookies(self.prefs.get(), client, &client.url) {
            return String::new();
        }
        let context = client.site_context(&client.url);
        self.jar().header(&client.url, context, false)
    }

    /// Store one script-written cookie (`document.cookie = "a=b; Path=/"`)
    /// as if it came in a `Set-Cookie` from the document's URL
    /// (`Max-Age`/`Expires` honoured; an expired one deletes). Refused when
    /// it is `HttpOnly` or would replace an `HttpOnly` cookie.
    fn set_document_cookie(&self, client: &Client, cookie: &str) {
        let url = &client.url;
        if !matches!(url.scheme(), "http" | "https")
            || blocks_cookies(self.prefs.get(), client, url)
        {
            return;
        }
        self.jar()
            .set_from_script(cookie, url, client.site_context(url));
    }
}

/// Third-party cookies are blocked and requests from `client` to `url` are
/// third-party.
pub(crate) fn blocks_cookies(prefs: Prefs, client: &Client, url: &Url) -> bool {
    prefs.block_third_party_cookies && site::is_third_party(url, &client.top_level)
}

/// A ureq agent with the fetcher's configuration (own pool and jar; TLS
/// connections through `tcp`, see `tcp.rs`).
fn run(
    agent: &ureq::Agent,
    request: ureq::http::Request<impl ureq::AsSendBody>,
    by: Option<&ureq::Proxy>,
) -> std::result::Result<ureq::http::Response<ureq::Body>, ureq::Error> {
    match by {
        Some(proxy) => {
            let request = agent.configure_request(request);
            agent.run(request.proxy(Some(proxy.clone())).build())
        }
        None => agent.run(request),
    }
}

fn new_agent(tcp: &Arc<tcp::Tcp>, anonymous: bool) -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        // (Each request says which.)
        .proxy(None)
        .http_status_as_error(false)
        .allow_non_standard_methods(true)
        // Redirects are followed by `NetFetcher::follow`.
        .max_redirects(0)
        .timeout_resolve(Some(TIMEOUT))
        .timeout_connect(Some(TIMEOUT))
        .timeout_send_request(Some(TIMEOUT))
        .timeout_send_body(Some(TIMEOUT))
        .timeout_recv_response(Some(TIMEOUT))
        .timeout_per_read(Some(TIMEOUT))
        .max_idle_connections_per_host(tcp::H1_PER_HOST)
        .max_idle_connections(32)
        .build();
    ureq::Agent::with_parts(
        config,
        tcp::Connector::new(Arc::clone(tcp), anonymous),
        tcp::Resolver,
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

/// Chrome's `Accept-Encoding`: brotli and zstd only where the transfer is
/// opaque to proxies (HTTPS) or local, like Chromium's
/// `URLRequestHttpJob::AddExtraHeaders`.
fn accept_encoding(url: &Url) -> &'static str {
    if url.scheme() == "https" || lumen_common::net::on_this_computer(url) {
        "gzip, deflate, br, zstd"
    } else {
        "gzip, deflate"
    }
}

/// Remove the header `name` (lowercase) from `headers`, returning its value.
fn take_header(headers: &mut Vec<(String, String)>, name: &str) -> Option<String> {
    let i = headers.iter().position(|(k, _)| k == name)?;
    Some(headers.remove(i).1)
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
    walk: &Walk<'_>,
    preflight: Option<&[String]>,
) -> Vec<(String, String)> {
    let url = &walk.url;
    let mut own: Vec<(String, String)> = match preflight {
        None => request
            .headers
            .iter()
            .map(|(name, value)| (name.to_ascii_lowercase(), value.clone()))
            .filter(|(name, _)| walk.carries(name))
            .collect(),
        Some(names) => {
            let mut own = vec![(
                "access-control-request-method".to_owned(),
                method_name(walk.method).to_owned(),
            )];
            if !names.is_empty() {
                own.push(("access-control-request-headers".to_owned(), names.join(",")));
            }
            own
        }
    };
    // Per hop: a redirect to or from a site intervention host switches it.
    // A Chrome-shaped UA without Chrome's client hints and Fetch Metadata is
    // itself a bot signal (Google's anti-abuse checks look at both).
    let chrome = uses_chrome_ua(url);
    // Fetch Metadata: every browser sends it to secure servers, and some
    // refuse scripts without it (fandom.com).
    let metadata = chrome || cookie::trustworthy(url);
    let destination = request.destination;
    let navigation = destination.is_navigation();
    let top_level_navigation = destination == Destination::Document;

    let accept = take_header(&mut own, "accept")
        .unwrap_or_else(|| lumen_common::net::accept_for(destination, url).to_owned());
    let accept_language =
        take_header(&mut own, "accept-language").unwrap_or_else(|| ACCEPT_LANGUAGE.to_owned());
    // (A part of a compressed file is of no use: Fetch, "HTTP-network-or-cache
    // fetch".)
    let part = own.iter().any(|(name, _)| name == "range");
    let encoding = take_header(&mut own, "accept-encoding").unwrap_or_else(|| {
        let encoding = if part {
            "identity"
        } else {
            accept_encoding(url)
        };
        encoding.to_owned()
    });
    let referer = take_header(&mut own, "referer").or_else(|| {
        request
            .referrer
            .as_ref()
            .and_then(|r| request.referrer_policy.referrer(r, url))
    });
    let origin = walk.origin_header();
    let site = walk.site.as_str();
    let mode = match request.mode {
        Mode::Navigate => "navigate",
        Mode::SameOrigin => "same-origin",
        Mode::NoCors => "no-cors",
        Mode::Cors => "cors",
    };
    let dest = match destination {
        Destination::Document => "document",
        Destination::Frame => "iframe",
        Destination::Style => "style",
        Destination::Image => "image",
        Destination::Script => "script",
        Destination::Font => "font",
        Destination::Track => "track",
        Destination::Other => "empty",
    };

    let mut headers: Vec<(String, String)> = Vec::with_capacity(own.len() + 16);
    let mut push = |name: &str, value: &str| headers.push((name.to_owned(), value.to_owned()));
    // `prefs` is one snapshot per request, so every hop agrees.
    let privacy = [
        (prefs.do_not_track, "dnt"),
        (prefs.global_privacy_control, "sec-gpc"),
    ];
    let user_agent = user_agent_for(url);
    if preflight.is_some() {
        push("accept", &accept);
        for (name, value) in &own {
            push(name, value);
        }
        if let Some(origin) = &origin {
            push("origin", origin);
        }
        push("user-agent", user_agent);
        if metadata {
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
        if metadata {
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
        if metadata {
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
    // The caches on the way are to ask, too (first, as in Chrome).
    let asks: &[(&str, &str)] = match request.cache {
        _ if preflight.is_some() || headers.iter().any(|(k, _)| k == "cache-control") => &[],
        CacheMode::Validate => &[("cache-control", "max-age=0")],
        CacheMode::Reload => &[("pragma", "no-cache"), ("cache-control", "no-cache")],
        _ => &[],
    };
    headers.splice(
        0..0,
        (asks.iter()).map(|(name, value)| ((*name).to_owned(), (*value).to_owned())),
    );
    headers
}

/// Decompress an HTTP/3 response body like the other protocols' paths do.
/// A header value as it is sent: script gives bytes, each as a character.
fn wire(value: &str) -> std::borrow::Cow<'_, [u8]> {
    if value.is_ascii() || value.chars().any(|c| u32::from(c) > 0xFF) {
        return value.as_bytes().into();
    }
    value.chars().map(|c| c as u8).collect::<Vec<u8>>().into()
}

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

/// This computer has no route to the internet. (Nothing is sent.)
fn offline() -> bool {
    let reaches = |own: &str, there: &str| {
        std::net::UdpSocket::bind(own).is_ok_and(|s| s.connect(there).is_ok())
    };
    !reaches("0.0.0.0:0", "192.0.2.1:9") && !reaches("[::]:0", "[2001:db8::1]:9")
}

/// What a failed connection means.
fn code_of(error: &(dyn std::error::Error + 'static)) -> Option<NetCode> {
    use std::io::ErrorKind as K;
    let mut at = Some(error);
    while let Some(e) = at {
        if let Some(tls) = e.downcast_ref::<rustls::Error>() {
            return Some(match tls {
                rustls::Error::InvalidCertificate(_) => NetCode::CertInvalid,
                _ => NetCode::SslProtocolError,
            });
        }
        if let Some(io) = e.downcast_ref::<std::io::Error>() {
            if let Some(inner) = io.get_ref()
                && let Some(code) = code_of(inner)
            {
                return Some(code);
            }
            // (WSAHOST_NOT_FOUND, WSATRY_AGAIN, WSANO_RECOVERY, WSANO_DATA.)
            if matches!(io.raw_os_error(), Some(11001..=11004)) {
                return Some(NetCode::NameNotResolved);
            }
            return match io.kind() {
                K::ConnectionRefused => Some(NetCode::ConnectionRefused),
                K::ConnectionReset => Some(NetCode::ConnectionReset),
                K::ConnectionAborted | K::BrokenPipe => Some(NetCode::ConnectionClosed),
                K::UnexpectedEof => Some(NetCode::EmptyResponse),
                K::HostUnreachable | K::NetworkUnreachable | K::NetworkDown => {
                    Some(NetCode::AddressUnreachable)
                }
                _ => None,
            };
        }
        at = e.source();
    }
    None
}

fn map_ureq_error(error: ureq::Error) -> Error {
    use std::io::ErrorKind;
    let code = match &error {
        ureq::Error::HostNotFound => Some(NetCode::NameNotResolved),
        ureq::Error::Rustls(e) => code_of(e),
        ureq::Error::ConnectProxyFailed(_) => Some(NetCode::TunnelConnectionFailed),
        ureq::Error::Io(e) if !matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => {
            code_of(e)
        }
        _ => None,
    };
    if let Some(code) = code {
        return Error::Connection(code);
    }
    match error {
        ureq::Error::Timeout(_) => Error::Timeout,
        ureq::Error::BodyExceedsLimit(_) => Error::TooLarge,
        ureq::Error::BadUri(uri) => Error::InvalidUrl(uri),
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
    fn learn_alt_svc<'a>(
        &self,
        partition: &str,
        url: &Url,
        headers: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) {
        let now = Instant::now();
        let changed = self.alt_svc().learn(partition, url, headers, now);
        if changed && let Some(path) = &self.alt_svc_file {
            self.alt_svc().save(path, now);
        }
    }

    /// One exchange over HTTP/3 when the origin advertised an `h3`
    /// alternative service. `None` when it is not eligible or the QUIC
    /// attempt failed (the caller then uses TCP, which is safe: only GET and
    /// HEAD come here); a failure also clears the alternative service so the
    /// next request does not pay the timeout again.
    fn try_h3(&self, x: &Exchange<'_>) -> Option<Result<Hop>> {
        if !matches!(x.method, Method::Get | Method::Head) || x.url.scheme() != "https" {
            return None;
        }
        let alt = self.alt_svc().get(x.partition, x.url, Instant::now())?;
        let started = Instant::now();
        let tls = self.tcp.quic_config(x.anonymous);
        // (A server that says nothing at all gets half the time.)
        let deadlines = [started + self.h3_timeout / 2, started + self.h3_timeout];
        match h3_exchange(x, &alt, &self.tcp.quic, tls, deadlines) {
            Ok(hop) => {
                self.alt_svc().worked(Instant::now());
                log_http3(x.url, "h3", started.elapsed());
                Some(Ok(hop))
            }
            Err(Error::TooLarge) => Some(Err(Error::TooLarge)),
            Err(error) => {
                let now = Instant::now();
                if matches!(error, Error::Timeout) {
                    // No packet came back at all: the UDP path is probably
                    // blocked, so stop paying the timeout for every origin.
                    self.alt_svc().fail_all(now, now + Duration::from_secs(300));
                }
                self.alt_svc().fail(x.url, now + Duration::from_secs(300));
                if let Some(path) = &self.alt_svc_file {
                    self.alt_svc().save(path, now);
                }
                log_http3(
                    x.url,
                    &format!("h3 failed ({error}); falling back to http/1.1"),
                    started.elapsed(),
                );
                None
            }
        }
    }
}

/// One HTTP/3 request/response, body included.
fn h3_exchange(
    x: &Exchange<'_>,
    alt: &alt_svc::AltSvc,
    pool: &quic::Pool,
    tls: Arc<rustls::ClientConfig>,
    [answer_by, deadline]: [Instant; 2],
) -> Result<Hop> {
    let url = x.url;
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
    let mut headers = x.headers.clone();
    headers.retain(|(name, _)| !matches!(name.as_str(), "host" | "connection"));
    headers.push(("priority".to_owned(), priority_of(x.destination).to_owned()));
    let method = method_name(x.method);
    let target = format!("{authority}{path}");
    if *LOG_REQUESTS {
        eprintln!("net h3 {method} {target}");
    }
    let response = pool.fetch(&quic::H3Request {
        connect_host: alt.connect_host(url).to_owned(),
        sni: origin_host,
        port: alt.port,
        authority,
        method: method.to_owned(),
        path,
        headers,
        anonymous: x.anonymous,
        answer_by,
        deadline,
        tls,
    })?;
    if *LOG_REQUESTS {
        eprintln!("net h3 <- {} {target}", response.status);
    }
    let status = response.status;
    let mut headers = response.headers;
    let mut body = response.body;
    if x.method != Method::Head && !matches!(status, 204 | 304) {
        body = decompress(&mut headers, body)?;
    }
    Ok(Hop {
        status,
        headers,
        body: HopBody::H3(std::io::Cursor::new(body)),
    })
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

    /// Header lines of a request as `name: value`.
    fn lines(request: &Request, at: &Url) -> Vec<String> {
        {
            let walk = Walk::new(request).unwrap();
            assert_eq!(walk.url, *at);
            request_headers(Prefs::default(), request, &walk, None)
        }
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
        let request = Request::from_browser(target.clone(), Destination::Document);
        let page = Client::top(target.clone());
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
        let iframe = Request::from_client(frame.clone(), Destination::Frame, &page);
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
        let style = Request::from_client(css.clone(), Destination::Style, &page);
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
        let mut post = Request::from_client(api.clone(), Destination::Other, &page);
        post.method = Method::Post;
        post.mode = Mode::Cors;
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

        // A part of a file comes as it is: jwplayer's server else counts the
        // bytes of the compressed one.
        post.method = Method::Get;
        post.headers = vec![("Range".into(), "bytes=0-1023".into())];
        let got = lines(&post, &api);
        assert!(got.contains(&"accept-encoding: identity".to_owned()));

        // Fonts are CORS requests with `Origin` first, even same-origin.
        let font = url("https://www.google.com/f.woff2");
        let woff = Request::from_client(font.clone(), Destination::Font, &page);
        let got = lines(&woff, &font);
        assert_eq!(got[0], "origin: https://www.google.com");
        assert_eq!(
            got[6..9],
            [
                "sec-fetch-site: same-origin",
                "sec-fetch-mode: cors",
                "sec-fetch-dest: font",
            ]
        );

        // Other hosts keep Lumen's UA and get no client hints, but Fetch
        // Metadata when they are secure.
        let other = url("https://example.com/");
        let request = Request::from_browser(other.clone(), Destination::Document);
        let headers = request_headers(
            Prefs::default(),
            &request,
            &Walk::new(&request).unwrap(),
            None,
        );
        let names: Vec<&str> = headers.iter().map(|(k, _)| k.as_str()).collect();
        assert!(!names.contains(&"sec-ch-ua"));
        assert!(names.contains(&"sec-fetch-dest"));
        let plain = url("http://example.com/");
        let request = Request::from_browser(plain, Destination::Document);
        let walk = Walk::new(&request).unwrap();
        let sent = request_headers(Prefs::default(), &request, &walk, None);
        assert!(!sent.iter().any(|(n, _)| n.starts_with("sec-fetch-")));
        assert_eq!(
            headers
                .iter()
                .find(|(k, _)| k == "user-agent")
                .map(|(_, v)| v.as_str()),
            Some(lumen_common::net::LUMEN_USER_AGENT)
        );
    }

    /// The decoded body of a response in `coding`.
    fn decoded(coding: &str, body: Vec<u8>) -> Result<Vec<u8>> {
        let mut headers = vec![("content-encoding".to_owned(), coding.to_owned())];
        decompress(&mut headers, body)
    }

    /// Bodies that would make a decoder reserve or fill far more memory than
    /// the body limit are errors, before it does.
    #[test]
    fn decoder_memory_is_bounded() {
        // Brotli "large window" with 30 window bits (marker 0x11, WBITS),
        // then an empty last block: valid but for the extension.
        assert!(matches!(
            decoded("br", vec![0x11, 0xde]),
            Err(Error::Decode(_))
        ));
        // The largest standard window (24 bits), then an empty last block.
        assert_eq!(decoded("br", vec![0x3f]), Ok(Vec::new()));

        let zstd = |window: &[u8], blocks: &[&[u8]]| {
            let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd];
            frame.extend_from_slice(window);
            for block in blocks {
                frame.extend_from_slice(block);
            }
            decoded("zstd", frame)
        };
        // One last RLE block of 100 bytes.
        let rle: &[u8] = &[0x23, 0x03, 0, b'a'];
        assert_eq!(zstd(&[0, 13 << 3], &[rle]), Ok(vec![b'a'; 100]));
        // Frames follow each other, also ones to skip (Spotify's search
        // results come so). What is no frame is an error.
        let mut body = [0x28, 0xb5, 0x2f, 0xfd, 0, 13 << 3, 0x23, 0x03, 0, b'a'].to_vec();
        body.extend_from_slice(&[0x50, 0x2a, 0x4d, 0x18, 2, 0, 0, 0, 7, 7]);
        body.extend_from_slice(&[0x28, 0xb5, 0x2f, 0xfd, 0, 13 << 3, 0x23, 0x03, 0, b'b']);
        let both = [[b'a'; 100], [b'b'; 100]].concat();
        assert_eq!(decoded("zstd", body.clone()), Ok(both));
        for rest in [&body[10..15], b"junk"] {
            let body = [&body[..10], rest].concat();
            let read = content_decoder("zstd", &body[..]).read_to_end(&mut Vec::new());
            assert!(read.is_err());
        }
        // 8 MiB is the limit; the largest one, and a single segment that
        // says it holds 2^40 bytes.
        for window in [
            &[0, 13 << 3 | 1][..],
            &[0, 0xff],
            &[0xe0, 0, 0, 0, 0, 0, 1, 0, 0],
        ] {
            assert!(matches!(zstd(window, &[rle]), Err(Error::Decode(_))));
        }
        // A compressed block of `n` sequences without literals, each
        // repeating 65,539 bytes of the block before it.
        let sequences = |n: u8| {
            let len = 1 + 1 + 1 + 3 + 2 * usize::from(n) + 1;
            let mut block = vec![(len << 3) as u8 | 0b101, (len >> 5) as u8, 0];
            // No literals; `n` sequences, all codes run-length coded.
            block.extend_from_slice(&[0, n, 0x54, 0, 0, 52]);
            block.resize(block.len() + 2 * usize::from(n), 0);
            block.push(1);
            block
        };
        let first: &[u8] = &[0x22, 0x03, 0, b'a'];
        assert_eq!(
            zstd(&[0, 13 << 3], &[first, &sequences(1)]).map(|b| b.len()),
            Ok(100 + 65_539)
        );
        assert!(matches!(
            zstd(&[0, 13 << 3], &[first, &sequences(2)]),
            Err(Error::Decode(_))
        ));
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
