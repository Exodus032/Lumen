//! TCP + TLS for `https` origins: one rustls configuration offering ALPN
//! `h2, http/1.1` (Chrome's list, in Chrome's order) for every connection,
//! routing by what the server selects.
//!
//! * `h2`: the connection becomes the origin's multiplexed
//!   [`h2::Connection`], one per origin and partition (cookie-carrying vs
//!   anonymous requests, like the two ureq agents' pools).
//! * `http/1.1` (or no ALPN): the origin is remembered as HTTP/1.1-only and
//!   the just-handshaken TLS stream is handed to ureq through
//!   [`Connector`], so the fallback costs no second handshake. ureq's own
//!   later connections to such origins are made here too (same TLS hello);
//!   if a server then picks `h2` after all, the connection joins the HTTP/2
//!   pool and ureq's attempt reports [`UseHttp2`] so the caller re-sends
//!   over HTTP/2.

use std::collections::{HashMap, VecDeque};
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use lumen_common::{Error, Url};
use rustls::ClientConnection;
use rustls::client::Resumption;
use ureq::ProxyProtocol;
use ureq::unversioned::transport::{
    Buffers, ConnectionDetails, DefaultConnector, LazyBuffers, NextTimeout, ShutdownHandle,
    Transport,
};

use crate::certs::Verifier;
use crate::h2;
use crate::proxy::{self, AbsoluteForm};

/// How long a handshaken HTTP/1.1 stream waits for ureq to pick it up.
const HANDOFF_TTL: Duration = Duration::from_secs(10);
/// How long an origin that chose HTTP/1.1 is sent straight to ureq.
const H1_TTL: Duration = Duration::from_secs(30 * 60);
/// Pool entries kept before dead ones are pruned.
const POOL_PRUNE: usize = 64;
/// HTTP/1.1 origins remembered at once.
const MAX_H1_ORIGINS: usize = 1000;

/// An HTTP/2 connection pool key: origin plus credential partition.
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub(crate) struct PoolKey {
    /// Host without IPv6 brackets.
    pub host: String,
    pub port: u16,
    pub anonymous: bool,
}

/// A TLS session over a connected socket, handshake complete.
pub(crate) struct TlsStream {
    tls: ClientConnection,
    sock: TcpStream,
}

impl TlsStream {
    fn is_h2(&self) -> bool {
        self.tls.alpn_protocol() == Some(b"h2")
    }
}

/// The marker error ureq's connect returns when the server selected `h2`.
#[derive(Debug)]
pub(crate) struct UseHttp2;

impl std::fmt::Display for UseHttp2 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("server selected HTTP/2")
    }
}

impl std::error::Error for UseHttp2 {}

/// TLS configurations with session tickets, made on first use. Tickets let
/// a server recognize who comes back, so requests without credentials
/// (index 1) have their own, and so has every fetcher (profile, incognito).
#[derive(Default)]
struct Sessions {
    tcp: [Option<Arc<rustls::ClientConfig>>; 2],
    quic: [Option<Arc<rustls::ClientConfig>>; 2],
}

/// Server names each ticket store remembers.
const TICKET_HOSTS: [usize; 2] = [256, 64];

/// An origin's HTTP/2 connection.
#[derive(Default)]
struct Slot {
    conn: Option<h2::Connection>,
    /// When the last attempt to connect failed, and how: the requests that
    /// waited for it fail with it.
    failed: Option<(Instant, Error)>,
}

/// Most HTTP/1.1 exchanges with one server at once, as in every browser.
pub(crate) const H1_PER_HOST: usize = 6;

/// Whose HTTP/1.1 exchanges are counted together: scheme, host and port.
type H1Key = (String, String, u16);

/// The HTTP/1.1 exchanges with each server.
#[derive(Default)]
pub(crate) struct H1Slots(Mutex<HashMap<H1Key, H1Host>>);

/// A server's exchanges, and who waits for a place, first come first served:
/// scripts are asked for before pictures, and in the order they run.
#[derive(Default)]
struct H1Host {
    used: usize,
    waiting: VecDeque<Arc<Turn>>,
}

/// Tells one that waits that a place was handed over.
#[derive(Default)]
struct Turn {
    /// (Changes under the lock of [`H1Slots`].)
    come: AtomicBool,
    told: Condvar,
}

impl H1Slots {
    /// A place for an exchange with the server of `url`; waits for one until
    /// `limit` is over (then the server gets one more).
    pub(crate) fn take(self: &Arc<Self>, url: &Url, limit: Duration) -> H1Slot {
        let key = (
            url.scheme().to_owned(),
            url.host_str().unwrap_or_default().to_owned(),
            url.port_or_known_default().unwrap_or_default(),
        );
        let mut hosts = lock(&self.0);
        let host = hosts.entry(key.clone()).or_default();
        if host.used < H1_PER_HOST {
            host.used += 1;
        } else {
            let turn = Arc::<Turn>::default();
            host.waiting.push_back(turn.clone());
            let waits = |_: &mut HashMap<_, _>| !turn.come.load(Ordering::Relaxed);
            let waited = turn.told.wait_timeout_while(hosts, limit, waits);
            let (mut hosts, late) = waited.unwrap_or_else(PoisonError::into_inner);
            if late.timed_out()
                && let Some(host) = hosts.get_mut(&key)
            {
                host.waiting.retain(|w| !Arc::ptr_eq(w, &turn));
                host.used += 1;
            }
        }
        H1Slot {
            slots: self.clone(),
            key,
        }
    }
}

/// A place among a server's HTTP/1.1 exchanges, until it is dropped.
pub(crate) struct H1Slot {
    slots: Arc<H1Slots>,
    key: H1Key,
}

impl Drop for H1Slot {
    fn drop(&mut self) {
        let mut hosts = lock(&self.slots.0);
        let Some(host) = hosts.get_mut(&self.key) else {
            return;
        };
        // (More are in use after somebody waited too long.)
        if host.used <= H1_PER_HOST
            && let Some(next) = host.waiting.pop_front()
        {
            next.come.store(true, Ordering::Relaxed);
            next.told.notify_one();
            return;
        }
        host.used -= 1;
        if host.used == 0 {
            hosts.remove(&self.key);
        }
    }
}

/// Shared TCP/TLS state of a fetcher.
pub(crate) struct Tcp {
    certs: Arc<Verifier>,
    /// What every TCP session starts from ([`Sessions`] adds the tickets).
    config: rustls::ClientConfig,
    sessions: Mutex<Sessions>,
    /// One slot per key; its mutex is held while connecting so concurrent
    /// requests to a new origin share one connection.
    pool: Mutex<HashMap<PoolKey, Arc<Mutex<Slot>>>>,
    /// The HTTP/1.1 exchanges under way.
    pub(crate) h1: Arc<H1Slots>,
    /// The HTTP/3 connections.
    pub(crate) quic: crate::quic::Pool,
    /// Origins whose server selected HTTP/1.1, until when.
    h1_only: Mutex<HashMap<(String, u16), Instant>>,
    handoff: Mutex<Vec<(PoolKey, Instant, TlsStream)>>,
    /// `LUMEN_HTTP2=0` turns HTTP/2 off (comparisons, debugging).
    http2: bool,
}

impl std::fmt::Debug for Tcp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tcp")
            .field("http2", &self.http2)
            .finish_non_exhaustive()
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Tcp {
    /// Trusting the webpki roots (the store every Lumen TLS client uses).
    pub(crate) fn new() -> Tcp {
        Tcp::with_roots(rustls::RootCertStore::from_iter(
            webpki_roots::TLS_SERVER_ROOTS.iter().cloned(),
        ))
    }

    pub(crate) fn with_roots(roots: rustls::RootCertStore) -> Tcp {
        let certs = Arc::new(Verifier::new(Arc::new(roots)));
        rustls::client::set_chrome_hello_hosts(lumen_common::net::is_chrome_ua_host);
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut config = rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(rustls::ALL_VERSIONS)
            .expect("TLS 1.2 and 1.3")
            .dangerous()
            .with_custom_certificate_verifier(certs.clone())
            .with_no_client_auth();
        config.cert_decompressors = cert_decompressors();
        let http2 = std::env::var_os("LUMEN_HTTP2").is_none_or(|v| v != "0");
        config.alpn_protocols = if http2 {
            vec![b"h2".to_vec(), b"http/1.1".to_vec()]
        } else {
            vec![b"http/1.1".to_vec()]
        };
        Tcp {
            certs,
            config,
            sessions: Mutex::default(),
            pool: Mutex::default(),
            h1: Arc::default(),
            quic: Default::default(),
            h1_only: Mutex::default(),
            handoff: Mutex::default(),
            http2,
        }
    }

    pub(crate) fn http2_enabled(&self) -> bool {
        self.http2
    }

    /// The TLS configuration of TCP connections.
    fn tcp_config(&self, anonymous: bool) -> Arc<rustls::ClientConfig> {
        let i = usize::from(anonymous);
        Arc::clone(lock(&self.sessions).tcp[i].get_or_insert_with(|| {
            let mut config = self.config.clone();
            config.resumption = Resumption::in_memory_sessions(TICKET_HOSTS[i]);
            Arc::new(config)
        }))
    }

    /// The TLS configuration of QUIC connections.
    pub(crate) fn quic_config(&self, anonymous: bool) -> Arc<rustls::ClientConfig> {
        let i = usize::from(anonymous);
        Arc::clone(lock(&self.sessions).quic[i].get_or_insert_with(|| {
            let mut config = crate::quic::tls_config(self.certs.clone());
            config.resumption = Resumption::in_memory_sessions(TICKET_HOSTS[i]);
            Arc::new(config)
        }))
    }

    /// The TLS configuration of a connection to an `https:` proxy.
    pub(crate) fn proxy_config(&self) -> Arc<rustls::ClientConfig> {
        let mut config = self.config.clone();
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        config.resumption = Resumption::disabled();
        Arc::new(config)
    }

    /// The TLS configuration of one `wss:` connection (HTTP/1.1, no ALPN).
    pub(crate) fn websocket_config(&self) -> Arc<rustls::ClientConfig> {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut config = rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(rustls::ALL_VERSIONS)
            .expect("TLS 1.2 and 1.3")
            .dangerous()
            .with_custom_certificate_verifier(self.certs.clone())
            .with_no_client_auth();
        config.resumption = Resumption::in_memory_sessions(1);
        Arc::new(config)
    }

    /// Forget everything servers could recognize this client by: session
    /// tickets, open connections (requests under way finish) and how each
    /// server is reached.
    pub(crate) fn forget(&self) {
        *lock(&self.sessions) = Sessions::default();
        let slots: Vec<_> = lock(&self.pool).drain().map(|(_, slot)| slot).collect();
        for slot in slots {
            // (A slot in use is connecting, for requests already under way.)
            if let Some(conn) = slot.try_lock().ok().and_then(|mut slot| slot.conn.take()) {
                conn.retire();
            }
        }
        self.quic.clear();
        lock(&self.h1_only).clear();
        lock(&self.handoff).clear();
    }

    pub(crate) fn certs(&self) -> &Verifier {
        &self.certs
    }

    fn is_h1(&self, host: &str, port: u16) -> bool {
        let mut map = lock(&self.h1_only);
        let key = (host.to_owned(), port);
        match map.get(&key) {
            Some(until) if *until > Instant::now() => true,
            Some(_) => {
                map.remove(&key);
                false
            }
            None => false,
        }
    }

    /// Send `host:port` to HTTP/1.1 from now on (ALPN or `HTTP_1_1_REQUIRED`).
    pub(crate) fn mark_h1(&self, host: &str, port: u16) {
        let mut map = lock(&self.h1_only);
        if map.len() >= MAX_H1_ORIGINS {
            map.clear();
        }
        map.insert((host.to_owned(), port), Instant::now() + H1_TTL);
    }

    /// The origin's HTTP/2 connection, connecting if there is none;
    /// `Ok(None)` when the origin speaks HTTP/1.1 (a fresh TLS stream may
    /// then wait in the handoff list for ureq).
    pub(crate) fn h2(&self, key: &PoolKey) -> Result<Option<h2::Connection>, Error> {
        if !self.http2 || self.is_h1(&key.host, key.port) {
            return Ok(None);
        }
        let asked = Instant::now();
        let slot = {
            let mut pool = lock(&self.pool);
            if pool.len() > POOL_PRUNE {
                pool.retain(|_, slot| {
                    Arc::strong_count(slot) > 1
                        || slot.try_lock().map_or(true, |s| {
                            s.conn.as_ref().is_some_and(h2::Connection::usable)
                        })
                });
            }
            Arc::clone(pool.entry(key.clone()).or_default())
        };
        let mut slot = lock(&slot);
        if let Some(c) = slot.conn.as_ref().filter(|c| c.usable()) {
            return Ok(Some(c.clone()));
        }
        slot.conn = None;
        // Looking up a dead name or a dead server takes many seconds: not
        // once per request of the page, one after the other.
        if let Some((_, error)) = slot.failed.as_ref().filter(|(at, _)| *at >= asked) {
            return Err(error.clone());
        }
        slot.failed = None;
        // A request that waited for this slot may find the origin is
        // HTTP/1.1 after all.
        if self.is_h1(&key.host, key.port) {
            return Ok(None);
        }
        let connected = resolve(&key.host, key.port).and_then(|a| self.connect(key, &a));
        let stream = connected.map_err(|e| {
            let error = crate::map_ureq_error(e);
            slot.failed = Some((Instant::now(), error.clone()));
            error
        })?;
        if stream.is_h2() {
            let started = self
                .start(key, stream)
                .map_err(|e| crate::map_ureq_error(ureq::Error::Io(e)))?;
            slot.conn = Some(started.clone());
            Ok(Some(started))
        } else {
            self.mark_h1(&key.host, key.port);
            lock(&self.handoff).push((key.clone(), Instant::now(), stream));
            Ok(None)
        }
    }

    fn start(&self, key: &PoolKey, stream: TlsStream) -> io::Result<h2::Connection> {
        let label = format!("{}:{}", key.host, key.port);
        h2::Connection::start(stream.tls, stream.sock, label)
    }

    /// A connection ureq opened came back `h2`: make it the origin's.
    fn adopt(&self, key: &PoolKey, stream: TlsStream) {
        lock(&self.h1_only).remove(&(key.host.clone(), key.port));
        let slot = Arc::clone(lock(&self.pool).entry(key.clone()).or_default());
        let mut slot = lock(&slot);
        if slot.conn.as_ref().is_some_and(h2::Connection::usable) {
            return;
        }
        slot.conn = self.start(key, stream).ok();
    }

    /// The fresh HTTP/1.1 stream [`Tcp::h2`] left for `key`, if still recent.
    fn take_handoff(&self, key: &PoolKey) -> Option<TlsStream> {
        let mut list = lock(&self.handoff);
        let now = Instant::now();
        list.retain(|(_, at, _)| now.duration_since(*at) < HANDOFF_TTL);
        let i = list.iter().position(|(k, _, _)| k == key)?;
        Some(list.swap_remove(i).2)
    }

    /// Open TCP to the first reachable address and complete the TLS
    /// handshake.
    fn connect(&self, key: &PoolKey, addrs: &[SocketAddr]) -> Result<TlsStream, ureq::Error> {
        let PoolKey {
            host,
            port,
            anonymous,
        } = key;
        let sock = connect_tcp(addrs)?;
        sock.set_nodelay(true)?;
        sock.set_read_timeout(Some(crate::TIMEOUT))?;
        sock.set_write_timeout(Some(crate::TIMEOUT))?;
        let name = rustls::pki_types::ServerName::try_from(host.to_owned())
            .map_err(|_| ureq::Error::Tls("invalid DNS name"))?;
        let mut tls = ClientConnection::new(self.tcp_config(*anonymous), name)?;
        let mut sock = sock;
        while tls.is_handshaking() {
            tls.complete_io(&mut sock).map_err(timeout_or_io)?;
        }
        if *crate::LOG_REQUESTS {
            let alpn = tls
                .alpn_protocol()
                .map_or("-".into(), |p| String::from_utf8_lossy(p).into_owned());
            eprintln!("net tcp connect {host}:{port} alpn {alpn}");
        }
        Ok(TlsStream { tls, sock })
    }
}

/// RFC 8879 certificate decompression for brotli, the one algorithm Chrome
/// offers in `compress_certificate`: servers that support it (Google,
/// Cloudflare, …) then send their TLS 1.3 certificate chain compressed.
#[derive(Debug)]
struct BrotliCertificates;

impl rustls::compress::CertDecompressor for BrotliCertificates {
    fn decompress(
        &self,
        input: &[u8],
        output: &mut [u8],
    ) -> Result<(), rustls::compress::DecompressionFailed> {
        use brotli_decompressor::{
            BrotliDecompressStream, BrotliResult, BrotliState, StandardAlloc,
        };
        let mut state = BrotliState::new_strict(
            StandardAlloc::default(),
            StandardAlloc::default(),
            StandardAlloc::default(),
        );
        let (mut available_in, mut input_offset) = (input.len(), 0);
        let (mut available_out, mut output_offset, mut total_out) = (output.len(), 0, 0);
        // The declared length must be exact: no output left over, no input
        // left unread (rustls sized `output` from the message).
        match BrotliDecompressStream(
            &mut available_in,
            &mut input_offset,
            input,
            &mut available_out,
            &mut output_offset,
            output,
            &mut total_out,
            &mut state,
        ) {
            BrotliResult::ResultSuccess if available_out == 0 && available_in == 0 => Ok(()),
            _ => Err(rustls::compress::DecompressionFailed),
        }
    }

    fn algorithm(&self) -> rustls::CertificateCompressionAlgorithm {
        rustls::CertificateCompressionAlgorithm::Brotli
    }
}

/// The certificate decompressors of Lumen's TLS clients (TCP and QUIC).
pub(crate) fn cert_decompressors() -> Vec<&'static dyn rustls::compress::CertDecompressor> {
    vec![&BrotliCertificates]
}

fn timeout_or_io(e: io::Error) -> ureq::Error {
    if matches!(
        e.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    ) {
        ureq::Error::Timeout(ureq::Timeout::Connect)
    } else {
        ureq::Error::Io(e)
    }
}

/// How long the addresses of one family have the field to themselves (Chrome).
const FALLBACK: Duration = Duration::from_millis(300);
/// How long an address that did not answer in time comes last.
const SLOW_TTL: Duration = Duration::from_secs(10 * 60);
/// Such addresses remembered at once.
const MAX_SLOW: usize = 64;

/// Addresses another family beat ([`connect_tcp`]).
static SLOW: Mutex<Vec<(SocketAddr, Instant)>> = Mutex::new(Vec::new());

/// The addresses of a name below `localhost`: this computer, whatever a name
/// server would say (RFC 6761).
fn this_computer(host: &str, port: u16) -> Option<[SocketAddr; 2]> {
    let name = host.strip_suffix('.').unwrap_or(host).as_bytes();
    let end = name.len().checked_sub(b".localhost".len())?;
    name[end..].eq_ignore_ascii_case(b".localhost").then(|| {
        [
            (Ipv4Addr::LOCALHOST, port).into(),
            (Ipv6Addr::LOCALHOST, port).into(),
        ]
    })
}

/// The addresses of `host`, those that did not answer lately last.
pub(crate) fn resolve(host: &str, port: u16) -> Result<Vec<SocketAddr>, ureq::Error> {
    if let Some(addrs) = this_computer(host, port) {
        return Ok(addrs.to_vec());
    }
    let mut addrs = lumen_common::dns::resolve(host, port)?;
    if addrs.is_empty() {
        return Err(ureq::Error::HostNotFound);
    }
    slow_last(&mut addrs);
    Ok(addrs)
}

fn slow_last(addrs: &mut [SocketAddr]) {
    let mut slow = lock(&SLOW);
    if slow.is_empty() {
        return;
    }
    slow.retain(|(_, at)| at.elapsed() < SLOW_TTL);
    addrs.sort_by_key(|a| slow.iter().any(|(s, _)| s == a));
}

/// Connect to the first address that answers. The addresses of the family
/// that comes first are tried one after the other; if none has answered
/// after [`FALLBACK`], or all failed, those of the other family are, too, and
/// the first connection wins.
pub(crate) fn connect_tcp(addrs: &[SocketAddr]) -> Result<TcpStream, ureq::Error> {
    let Some(first) = addrs.first() else {
        return Err(ureq::Error::HostNotFound);
    };
    let (own, other): (Vec<SocketAddr>, Vec<SocketAddr>) =
        addrs.iter().partition(|a| a.is_ipv4() == first.is_ipv4());
    if other.is_empty() {
        return connect_in_turn(&own);
    }
    let (sender, results) = std::sync::mpsc::channel();
    let start = |addrs: Vec<SocketAddr>| {
        let sender = sender.clone();
        // (The loser's connection closes when it cannot be handed over.)
        std::thread::Builder::new()
            .name("net-connect".to_owned())
            .stack_size(128 << 10)
            .spawn(move || {
                let _ = sender.send(connect_in_turn(&addrs));
            })
    };
    start(own.clone())?;
    let mut last = match results.recv_timeout(FALLBACK) {
        Ok(Ok(sock)) => return Ok(sock),
        Ok(Err(e)) => Some(e),
        Err(_) => None,
    };
    start(other)?;
    drop(sender);
    while let Ok(result) = results.recv() {
        match result {
            Ok(sock) => {
                if sock
                    .peer_addr()
                    .is_ok_and(|a| a.is_ipv4() != first.is_ipv4())
                {
                    let mut slow = lock(&SLOW);
                    slow.retain(|(a, _)| !own.contains(a));
                    slow.extend(own.iter().map(|a| (*a, Instant::now())));
                    let extra = slow.len().saturating_sub(MAX_SLOW);
                    slow.drain(..extra);
                }
                return Ok(sock);
            }
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap_or(ureq::Error::HostNotFound))
}

/// Connect to the first of `addrs` that answers, splitting the connect budget
/// over the addresses geometrically (½, ¼, …) like ureq, so one blackholed
/// address does not eat all of it.
fn connect_in_turn(addrs: &[SocketAddr]) -> Result<TcpStream, ureq::Error> {
    let total = 2.0 * (1.0 - 0.5_f64.powi(addrs.len() as i32));
    let mut weight = 1.0;
    let mut last = None;
    for addr in addrs {
        let budget = crate::TIMEOUT
            .mul_f64(weight / total)
            .max(Duration::from_millis(10));
        weight /= 2.0;
        match TcpStream::connect_timeout(addr, budget) {
            Ok(sock) => return Ok(sock),
            Err(e) => last = Some(e),
        }
    }
    Err(match last {
        Some(e) => timeout_or_io(e),
        None => ureq::Error::HostNotFound,
    })
}

/// ureq's resolver.
#[derive(Debug)]
pub(crate) struct Resolver;

impl ureq::unversioned::resolver::Resolver for Resolver {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        _config: &ureq::config::Config,
        timeout: NextTimeout,
    ) -> Result<ureq::unversioned::resolver::ResolvedSocketAddrs, ureq::Error> {
        let host = uri.host().unwrap_or_default().trim_matches(['[', ']']);
        let tls = uri.scheme_str() == Some("https");
        let port = uri.port_u16().unwrap_or(if tls { 443 } else { 80 });
        let host = host.to_owned();
        let (sender, found) = std::sync::mpsc::channel();
        // (Windows may take its time.)
        std::thread::Builder::new()
            .name("lumen-resolve".to_owned())
            .stack_size(256 << 10)
            .spawn(move || {
                let _ = sender.send(resolve(&host, port));
            })?;
        let addrs = match timeout.not_zero() {
            Some(limit) => found
                .recv_timeout(*limit)
                .map_err(|_| ureq::Error::Timeout(timeout.reason))?,
            None => found.recv().map_err(|_| ureq::Error::HostNotFound)?,
        }?;
        let mut out = ureq::unversioned::resolver::Resolver::empty(self);
        for addr in addrs.into_iter().take(16) {
            out.push(addr);
        }
        Ok(out)
    }
}

/// ureq's connector: without a proxy, `https` goes through [`Tcp`] (handoff
/// or a new connection with Lumen's TLS config) and `http` through
/// [`connect_tcp`], or to an HTTP proxy with the whole address; anything else
/// through ureq's default chain.
#[derive(Debug)]
pub(crate) struct Connector {
    tcp: Arc<Tcp>,
    anonymous: bool,
    fallback: DefaultConnector,
}

impl Connector {
    pub(crate) fn new(tcp: Arc<Tcp>, anonymous: bool) -> Connector {
        Connector {
            tcp,
            anonymous,
            fallback: DefaultConnector::default(),
        }
    }
}

impl ureq::unversioned::transport::Connector for Connector {
    type Out = Box<dyn Transport>;

    fn connect(
        &self,
        details: &ConnectionDetails,
        chained: Option<()>,
    ) -> Result<Option<Self::Out>, ureq::Error> {
        let host = details
            .uri
            .host()
            .map(|h| h.trim_start_matches('[').trim_end_matches(']'));
        let sizes = (
            details.config.input_buffer_size(),
            details.config.output_buffer_size(),
        );
        let buffers = LazyBuffers::new(sizes.0, sizes.1);
        if let Some(proxy) = details.config.proxy()
            && !details.needs_tls()
            && matches!(proxy.protocol(), ProxyProtocol::Http | ProxyProtocol::Https)
            && let Some(server) = details.uri.authority()
        {
            let stream = proxy::connect_plain(proxy, &self.tcp)?;
            let shutdown = Arc::new(stream.socket().try_clone()?);
            (details.register_shutdown)(Arc::downgrade(&shutdown) as Weak<dyn ShutdownHandle>)?;
            return Ok(Some(Box::new(StreamTransport {
                sizes,
                buffers,
                stream,
                absolute: Some(AbsoluteForm::new(proxy, server.as_str())),
                _shutdown: shutdown,
            })));
        }
        let (Some(host), None, None) = (host, details.config.proxy(), chained) else {
            return self.fallback.connect(details, chained);
        };
        if !details.needs_tls() {
            let mut addrs = details.addrs.to_vec();
            slow_last(&mut addrs);
            let sock = connect_tcp(&addrs)?;
            sock.set_nodelay(true)?;
            let shutdown = Arc::new(sock.try_clone()?);
            (details.register_shutdown)(Arc::downgrade(&shutdown) as Weak<dyn ShutdownHandle>)?;
            return Ok(Some(Box::new(StreamTransport {
                sizes,
                buffers,
                stream: sock,
                absolute: None,
                _shutdown: shutdown,
            })));
        }
        let key = PoolKey {
            host: host.to_owned(),
            port: details.uri.port_u16().unwrap_or(443),
            anonymous: self.anonymous,
        };
        let stream = match self.tcp.take_handoff(&key) {
            Some(stream) => stream,
            None => {
                let stream = self.tcp.connect(&key, &details.addrs)?;
                if stream.is_h2() {
                    self.tcp.adopt(&key, stream);
                    return Err(ureq::Error::Other(Box::new(UseHttp2)));
                }
                stream
            }
        };
        let shutdown = Arc::new(stream.sock.try_clone()?);
        (details.register_shutdown)(Arc::downgrade(&shutdown) as Weak<dyn ShutdownHandle>)?;
        Ok(Some(Box::new(StreamTransport {
            sizes,
            buffers,
            stream: rustls::StreamOwned::new(stream.tls, stream.sock),
            absolute: None,
            _shutdown: shutdown,
        })))
    }
}

/// What HTTP/1.1 runs over: a socket, or a TLS session on one.
trait Stream: Read + Write + Send + Sync + 'static {
    const TLS: bool;
    fn sock(&self) -> &TcpStream;
}

impl Stream for TcpStream {
    const TLS: bool = false;
    fn sock(&self) -> &TcpStream {
        self
    }
}

impl Stream for rustls::StreamOwned<ClientConnection, TcpStream> {
    const TLS: bool = true;
    fn sock(&self) -> &TcpStream {
        &self.sock
    }
}

impl Stream for proxy::Stream {
    // (What it is to the server.)
    const TLS: bool = false;
    fn sock(&self) -> &TcpStream {
        self.socket()
    }
}

/// An HTTP/1.1 stream driven by ureq.
struct StreamTransport<S> {
    /// Of the buffers for input and output.
    sizes: (usize, usize),
    buffers: LazyBuffers,
    stream: S,
    /// It goes to a proxy that gets whole addresses.
    absolute: Option<AbsoluteForm>,
    /// Kept alive for ureq's weak shutdown registration.
    _shutdown: Arc<TcpStream>,
}

impl<S: Stream> std::fmt::Debug for StreamTransport<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamTransport")
            .field("tls", &S::TLS)
            .field("peer", &self.stream.sock().peer_addr().ok())
            .finish()
    }
}

fn io_result(result: io::Result<()>, timeout: NextTimeout) -> Result<(), ureq::Error> {
    match result {
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
            ) =>
        {
            Err(ureq::Error::Timeout(timeout.reason))
        }
        other => Ok(other?),
    }
}

impl<S: Stream> Transport for StreamTransport<S> {
    fn buffers(&mut self) -> &mut dyn Buffers {
        &mut self.buffers
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), ureq::Error> {
        let timeout = timeout.for_write();
        self.stream
            .sock()
            .set_write_timeout(timeout.not_zero().map(|t| *t))?;
        let output = &self.buffers.output()[..amount];
        let absolute = self.absolute.as_mut().and_then(|a| a.rewrite(output));
        let result = self
            .stream
            .write_all(absolute.as_deref().unwrap_or(output))
            .and_then(|()| self.stream.flush());
        io_result(result, timeout)
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
        let timeout = timeout.for_read();
        self.stream
            .sock()
            .set_read_timeout(timeout.not_zero().map(|t| *t))?;
        let input = self.buffers.input_append_buf();
        let mut amount = 0;
        let result = self.stream.read(input).map(|n| amount = n);
        io_result(result, timeout)?;
        self.buffers.input_appended(amount);
        if amount > 0
            && let Some(absolute) = &mut self.absolute
        {
            absolute.answered();
        }
        Ok(amount > 0)
    }

    fn is_open(&mut self) -> bool {
        // Like ureq's TCP probe: an idle pooled connection has nothing to
        // read; EOF, an error or unexpected bytes mean it is unusable.
        let sock = self.stream.sock();
        if sock.set_nonblocking(true).is_err() {
            return false;
        }
        let mut probe = [0u8; 1];
        let open = matches!(sock.peek(&mut probe), Err(e) if e.kind() == io::ErrorKind::WouldBlock);
        // (Asked when it goes to the pool: a quarter of a megabyte that the
        // next request, if one comes, makes again.)
        if self.buffers.input().is_empty() {
            self.buffers = LazyBuffers::new(self.sizes.0, self.sizes.1);
        }
        open && sock.set_nonblocking(false).is_ok()
    }

    fn is_tls(&self) -> bool {
        S::TLS
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use rustls::compress::{CertCompressor, CertDecompressor, CompressionFailed, CompressionLevel};
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

    use super::*;

    /// Whoever asks first for a place at an HTTP/1.1 server gets it first.
    #[test]
    fn places_go_to_who_came_first() {
        let slots = Arc::<H1Slots>::default();
        let url = Url::parse("http://a.test/").unwrap();
        let long = Duration::from_secs(30);
        let mut held: Vec<H1Slot> = (0..H1_PER_HOST).map(|_| slots.take(&url, long)).collect();
        let (tell, told) = std::sync::mpsc::channel();
        let waiting = || {
            lock(&slots.0)
                .values()
                .map(|h| h.waiting.len())
                .sum::<usize>()
        };
        for i in 0..40 {
            let (slots, url, tell) = (slots.clone(), url.clone(), tell.clone());
            std::thread::spawn(move || tell.send((i, slots.take(&url, long))));
            while waiting() <= i {
                std::thread::yield_now();
            }
        }
        for i in 0..40 {
            drop(held.pop());
            let (who, slot) = told.recv_timeout(long).unwrap();
            assert_eq!(who, i);
            held.insert(0, slot);
        }
        drop(held);
        assert!(lock(&slots.0).is_empty());
    }

    #[test]
    fn names_below_localhost_are_this_computer() {
        let own = |host| this_computer(host, 80).is_some();
        assert!(own("a.localhost") && own("a.b.LocalHost."));
        assert!(!own("localhost") && !own("notlocalhost") && !own("a.localhost.example"));
    }

    /// An IPv4 server whose host also has an IPv6 address nobody answers at:
    /// the first connection waits a moment, the next not at all.
    #[test]
    fn a_dead_address_family_costs_a_moment_once() {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let v4 = server.local_addr().unwrap();
        // (Documentation addresses: no route, or no answer.)
        let dead: SocketAddr = format!("[2001:db8::{:x}]:{}", v4.port(), v4.port())
            .parse()
            .unwrap();
        let start = Instant::now();
        let sock = connect_tcp(&[dead, v4]).unwrap();
        assert_eq!(sock.peer_addr().unwrap(), v4);
        assert!(start.elapsed() < Duration::from_secs(2));
        let mut addrs = [dead, v4];
        slow_last(&mut addrs);
        assert_eq!(addrs, [v4, dead]);
    }

    /// A valid brotli stream of uncompressed meta-blocks (RFC 7932 §9.2:
    /// WBITS 16, then `ISLAST=0, MNIBBLES=4, MLEN-1, ISUNCOMPRESSED=1` per
    /// block of at most 64 KiB, then an empty last meta-block).
    fn stored_brotli(data: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(data.len() + data.len() / 65_536 * 3 + 4);
        for (i, block) in data.chunks(65_536).enumerate() {
            // The WBITS bit (0) leads the stream; each header is then
            // padded to a byte, so later headers start with ISLAST.
            let header = if i == 0 {
                ((block.len() as u32 - 1) << 4) | 1 << 20
            } else {
                ((block.len() as u32 - 1) << 3) | 1 << 19
            };
            out.extend_from_slice(&header.to_le_bytes()[..3]);
            out.extend_from_slice(block);
        }
        // ISLAST=1, ISLASTEMPTY=1 (after the WBITS bit for an empty input).
        out.push(if data.is_empty() { 0b110 } else { 0b11 });
        out
    }

    #[test]
    fn brotli_certificates_decompress_to_the_declared_length() {
        let chain: Vec<u8> = (0..70_000u32).map(|i| (i * 7 % 251) as u8).collect();
        let compressed = stored_brotli(&chain);
        let mut out = vec![0; chain.len()];
        BrotliCertificates
            .decompress(&compressed, &mut out)
            .unwrap();
        assert_eq!(out, chain);

        // RFC 8879: a length other than the declared one, trailing bytes
        // after the stream and corrupt input are all failures.
        let mut short = vec![0; chain.len() - 1];
        assert!(
            BrotliCertificates
                .decompress(&compressed, &mut short)
                .is_err()
        );
        let mut long = vec![0; chain.len() + 1];
        assert!(
            BrotliCertificates
                .decompress(&compressed, &mut long)
                .is_err()
        );
        let mut trailing = compressed.clone();
        trailing.push(0);
        assert!(BrotliCertificates.decompress(&trailing, &mut out).is_err());
        assert!(
            BrotliCertificates
                .decompress(&compressed[..compressed.len() / 2], &mut out)
                .is_err()
        );
        assert_eq!(
            BrotliCertificates.algorithm(),
            rustls::CertificateCompressionAlgorithm::Brotli
        );
    }

    /// Requests that wait while another one connects fail with it (bilibili's
    /// asset host has no address for some networks, and finding that out
    /// takes 11 s); a later request tries again.
    #[test]
    fn requests_waiting_for_a_connection_share_its_failure() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let key = PoolKey {
            host: "127.0.0.1".into(),
            port: listener.local_addr().unwrap().port(),
            anonymous: false,
        };
        let tcp = Tcp::new();
        std::thread::scope(|scope| {
            let ask = || scope.spawn(|| tcp.h2(&key).err());
            let first = ask();
            let (connection, _) = listener.accept().unwrap();
            let waiting = [ask(), ask()];
            // Until both hold the slot too (with the first and the pool).
            while lock(&tcp.pool).get(&key).map_or(0, Arc::strong_count) < 4 {
                std::thread::yield_now();
            }
            drop(connection);
            let error = first.join().unwrap();
            assert!(error.is_some());
            for thread in waiting {
                assert_eq!(thread.join().unwrap(), error);
            }
            let later = ask();
            drop(listener.accept().unwrap());
            assert!(later.join().unwrap().is_some());
        });
    }

    static COMPRESSED: AtomicUsize = AtomicUsize::new(0);

    /// A server-side brotli "compressor" writing stored meta-blocks.
    #[derive(Debug)]
    struct StoredBrotli;

    impl CertCompressor for StoredBrotli {
        fn compress(
            &self,
            input: Vec<u8>,
            _level: CompressionLevel,
        ) -> Result<Vec<u8>, CompressionFailed> {
            COMPRESSED.fetch_add(1, Ordering::SeqCst);
            Ok(stored_brotli(&input))
        }

        fn algorithm(&self) -> rustls::CertificateCompressionAlgorithm {
            rustls::CertificateCompressionAlgorithm::Brotli
        }
    }

    const CA: &[u8] = include_bytes!("testdata/h2-ca.der");
    const LEAF: &[u8] = include_bytes!("testdata/h2-leaf.der");
    const LEAF_KEY: &[u8] = include_bytes!("testdata/h2-leaf-key.der");

    /// An in-memory TLS server with the test leaf (127.0.0.1/localhost).
    /// The vendored rustls implements only the client half of
    /// X25519MLKEM768, so it negotiates plain X25519.
    fn server_config() -> rustls::ServerConfig {
        let provider = rustls::crypto::CryptoProvider {
            kx_groups: vec![rustls::crypto::ring::kx_group::X25519],
            ..rustls::crypto::ring::default_provider()
        };
        rustls::ServerConfig::builder_with_provider(Arc::new(provider))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from(LEAF.to_vec())],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(LEAF_KEY.to_vec())),
            )
            .unwrap()
    }

    /// Exchange records until neither side is handshaking (and the
    /// server's post-handshake tickets reached the client).
    fn pump(client: &mut ClientConnection, server: &mut rustls::ServerConnection) {
        for _ in 0..10 {
            let mut wire = Vec::new();
            client.write_tls(&mut wire).unwrap();
            server.read_tls(&mut &wire[..]).unwrap();
            server.process_new_packets().unwrap();
            wire.clear();
            server.write_tls(&mut wire).unwrap();
            client.read_tls(&mut &wire[..]).unwrap();
            client.process_new_packets().unwrap();
            if !client.is_handshaking() && !server.is_handshaking() && !server.wants_write() {
                break;
            }
        }
        assert!(!client.is_handshaking(), "handshake completed");
    }

    /// Lumen's TLS client accepts a server's compressed Certificate message
    /// (RFC 8879) end to end and verifies the chain inside it.
    #[test]
    fn handshake_with_a_compressed_certificate() {
        let mut server_config = server_config();
        server_config.cert_compressors = vec![&StoredBrotli];
        server_config.cert_compression_cache =
            Arc::new(rustls::compress::CompressionCache::Disabled);
        let mut roots = rustls::RootCertStore::empty();
        roots.add(CertificateDer::from(CA.to_vec())).unwrap();
        let tcp = Tcp::with_roots(roots);

        let before = COMPRESSED.load(Ordering::SeqCst);
        let mut client =
            ClientConnection::new(tcp.tcp_config(false), "localhost".try_into().unwrap()).unwrap();
        let mut server = rustls::ServerConnection::new(Arc::new(server_config)).unwrap();
        pump(&mut client, &mut server);
        assert_eq!(
            COMPRESSED.load(Ordering::SeqCst),
            before + 1,
            "certificate sent compressed"
        );
        assert_eq!(
            client.peer_certificates().unwrap()[0].as_ref(),
            LEAF,
            "the decompressed chain was verified"
        );
    }

    /// The parts of a ClientHello record a fingerprint looks at.
    struct Hello {
        ciphers: Vec<u16>,
        /// Extension types and payloads, in order.
        extensions: Vec<(u16, Vec<u8>)>,
    }

    fn parse_hello(record: &[u8]) -> Hello {
        let mut r = &record[5 + 4 + 2 + 32..];
        let mut take = |n: usize| {
            let (head, rest) = r.split_at(n);
            r = rest;
            head
        };
        let u16_at = |b: &[u8]| usize::from(u16::from_be_bytes([b[0], b[1]]));
        let sid = usize::from(take(1)[0]);
        take(sid);
        let n = u16_at(take(2));
        let ciphers = take(n)
            .chunks(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        let n = usize::from(take(1)[0]);
        take(n);
        let n = u16_at(take(2));
        let mut exts = take(n);
        let mut extensions = Vec::new();
        while !exts.is_empty() {
            let typ = u16::from_be_bytes([exts[0], exts[1]]);
            let len = u16_at(&exts[2..]);
            extensions.push((typ, exts[4..4 + len].to_vec()));
            exts = &exts[4 + len..];
        }
        Hello {
            ciphers,
            extensions,
        }
    }

    fn is_grease(v: u16) -> bool {
        v & 0x0f0f == 0x0a0a && v >> 8 == v & 0xff
    }

    /// A list of `u16`s behind a length prefix of `prefix` bytes.
    fn u16_list(payload: &[u8], prefix: usize) -> Vec<u16> {
        payload[prefix..]
            .chunks(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect()
    }

    fn hex_list(values: impl IntoIterator<Item = u16>) -> String {
        values
            .into_iter()
            .map(|v| format!("{v:04x}"))
            .collect::<Vec<_>>()
            .join(",")
    }

    fn sha12(text: &str) -> String {
        let digest = ring::digest::digest(&ring::digest::SHA256, text.as_bytes());
        digest.as_ref()[..6]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    /// The JA4 fingerprint (FoxIO) of a TCP ClientHello.
    fn ja4(hello: &Hello) -> String {
        let ext = |t: u16| {
            hello
                .extensions
                .iter()
                .find(|(e, _)| *e == t)
                .map(|(_, p)| p)
        };
        let version = u16_list(ext(43).unwrap(), 1)
            .into_iter()
            .filter(|v| !is_grease(*v))
            .max()
            .unwrap();
        let alpn = ext(16).unwrap();
        let first = &alpn[3..3 + usize::from(alpn[2])];
        let mut ciphers: Vec<u16> = hello
            .ciphers
            .iter()
            .copied()
            .filter(|c| !is_grease(*c))
            .collect();
        let mut types: Vec<u16> = hello
            .extensions
            .iter()
            .map(|(t, _)| *t)
            .filter(|t| !is_grease(*t))
            .collect();
        let a = format!(
            "t{}{}{:02}{:02}{}{}",
            match version {
                0x0304 => "13",
                _ => "12",
            },
            if ext(0).is_some() { "d" } else { "i" },
            ciphers.len(),
            types.len(),
            first[0] as char,
            first[first.len() - 1] as char
        );
        ciphers.sort_unstable();
        types.retain(|t| *t != 0 && *t != 16);
        types.sort_unstable();
        let sigalgs = u16_list(ext(13).unwrap(), 2)
            .into_iter()
            .filter(|s| !is_grease(*s));
        let c = format!("{}_{}", hex_list(types), hex_list(sigalgs));
        format!("{a}_{}_{}", sha12(&hex_list(ciphers)), sha12(&c))
    }

    /// The hello Lumen sends a Chrome-UA host over TCP has Chrome 158/159's
    /// JA4 (measured on tls.peet.ws: `t13d1517h2_8daaf6152771_cb7bf5808d99`)
    /// and Chrome's GREASE placement, in a per-connection extension order.
    #[test]
    fn chrome_hello_has_chromes_fingerprint() {
        let tcp = Tcp::new();
        let mut orders = std::collections::HashSet::new();
        for _ in 0..8 {
            let mut conn =
                ClientConnection::new(tcp.tcp_config(false), "www.google.com".try_into().unwrap())
                    .unwrap();
            let mut record = Vec::new();
            conn.write_tls(&mut record).unwrap();
            let hello = parse_hello(&record);
            assert_eq!(ja4(&hello), "t13d1517h2_8daaf6152771_cb7bf5808d99");

            assert!(is_grease(hello.ciphers[0]));
            assert!(!hello.ciphers.contains(&0x00ff), "no renegotiation SCSV");
            let types: Vec<u16> = hello.extensions.iter().map(|(t, _)| *t).collect();
            let last = types.len() - 1;
            assert!(is_grease(types[0]) && is_grease(types[last]));
            // Never the same type twice (a decode error for servers); the
            // first empty, the second one zero byte, as BoringSSL sends.
            assert_ne!(types[0], types[last]);
            assert!(hello.extensions[0].1.is_empty());
            assert_eq!(hello.extensions[last].1, [0]);
            assert_eq!(types.iter().filter(|t| is_grease(**t)).count(), 2);
            orders.insert(types[1..last].to_vec());

            let ext = |t: u16| &hello.extensions.iter().find(|(e, _)| *e == t).unwrap().1;
            let groups = u16_list(ext(10), 2);
            assert!(is_grease(groups[0]));
            assert_eq!(groups[1..], [0x11ec, 0x001d, 0x0017, 0x0018]);
            // key_share: the GREASE group's one-byte share first.
            let shares = ext(51);
            assert_eq!(
                &shares[2..7],
                &[(groups[0] >> 8) as u8, groups[0] as u8, 0, 1, 0]
            );
            assert_eq!(
                ext(27).as_slice(),
                &[2, 0, 2],
                "compress_certificate: brotli"
            );
            assert_eq!(ext(17613).as_slice(), b"\x00\x03\x02h2", "ALPS for h2");
            assert_eq!(ext(51764).len(), 186, "Chrome's trust anchor IDs");
            let ech = ext(0xfe0d);
            // Outer, HKDF-SHA256, AES-128-GCM, config id, 32-byte enc,
            // payload of 144..=240 bytes.
            assert_eq!(&ech[..5], &[0, 0, 1, 0, 1]);
            assert_eq!(&ech[6..8], &[0, 32]);
            let payload = u16::from_be_bytes([ech[40], ech[41]]);
            assert!([144, 176, 208, 240].contains(&payload), "{payload}");
        }
        assert!(
            orders.len() > 1,
            "the extension order is permuted per connection"
        );

        // A host without the Chrome UA keeps rustls' own hello.
        let mut conn =
            ClientConnection::new(tcp.tcp_config(false), "www.w3.org".try_into().unwrap()).unwrap();
        let mut record = Vec::new();
        conn.write_tls(&mut record).unwrap();
        let hello = parse_hello(&record);
        assert!(!hello.ciphers.iter().copied().any(is_grease));
        assert!(
            !hello
                .extensions
                .iter()
                .any(|(t, _)| [17613, 51764, 0xfe0d].contains(t))
        );
    }

    /// The handshake records in `wire` (skipping the middlebox-compat CCS).
    fn handshake_record(wire: &[u8]) -> &[u8] {
        let mut at = 0;
        while wire[at] != 0x16 {
            at += 5 + usize::from(u16::from_be_bytes([wire[at + 3], wire[at + 4]]));
        }
        &wire[at..]
    }

    /// The key_share groups of a ClientHello record.
    fn key_share_groups(hello: &Hello) -> Vec<u16> {
        let shares = &hello.extensions.iter().find(|(t, _)| *t == 51).unwrap().1;
        let mut groups = Vec::new();
        let mut r = &shares[2..];
        while !r.is_empty() {
            groups.push(u16::from_be_bytes([r[0], r[1]]));
            let len = usize::from(u16::from_be_bytes([r[2], r[3]]));
            r = &r[4 + len..];
        }
        groups
    }

    /// After a HelloRetryRequest the Chrome hello's second ClientHello
    /// carries only the requested group's share, no GREASE share (OpenSSL
    /// servers answer an extra share with IllegalParameter: caniuse.com).
    #[test]
    fn hello_retry_request_answer_has_one_key_share() {
        let p256_only = rustls::crypto::CryptoProvider {
            kx_groups: vec![rustls::crypto::ring::kx_group::SECP256R1],
            ..rustls::crypto::ring::default_provider()
        };
        let server_config = rustls::ServerConfig::builder_with_provider(Arc::new(p256_only))
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from(LEAF.to_vec())],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(LEAF_KEY.to_vec())),
            )
            .unwrap();
        let tcp = Tcp::new();
        let mut client =
            ClientConnection::new(tcp.tcp_config(false), "www.google.com".try_into().unwrap())
                .unwrap();
        let mut server = rustls::ServerConnection::new(Arc::new(server_config)).unwrap();
        let mut wire = Vec::new();
        client.write_tls(&mut wire).unwrap();
        let first = parse_hello(&wire);
        let groups = key_share_groups(&first);
        assert!(is_grease(groups[0]), "{groups:04x?}");
        assert_eq!(groups[1..], [0x11ec, 0x001d]);
        server.read_tls(&mut &wire[..]).unwrap();
        server.process_new_packets().unwrap();
        wire.clear();
        server.write_tls(&mut wire).unwrap();
        client.read_tls(&mut &wire[..]).unwrap();
        client.process_new_packets().unwrap();
        wire.clear();
        client.write_tls(&mut wire).unwrap();
        let second = parse_hello(handshake_record(&wire));
        assert_eq!(key_share_groups(&second), [0x0017]);
        // The retry keeps the GREASE values and the extension order.
        assert_eq!(second.ciphers, first.ciphers);
        let order = |h: &Hello| -> Vec<u16> {
            h.extensions
                .iter()
                .map(|(t, _)| *t)
                .filter(|t| *t != 44)
                .collect()
        };
        assert_eq!(order(&second), order(&first));
    }

    /// Accepts any certificate: lets a test complete a Chrome-hello
    /// handshake (the hello only goes to Chrome-UA host names) against the
    /// localhost test leaf. Signatures are still checked.
    #[derive(Debug)]
    struct AnyCertificate;

    impl rustls::client::danger::ServerCertVerifier for AnyCertificate {
        fn verify_server_cert(
            &self,
            _end_entity: &CertificateDer<'_>,
            _intermediates: &[CertificateDer<'_>],
            _server_name: &rustls::pki_types::ServerName<'_>,
            _ocsp_response: &[u8],
            _now: rustls::pki_types::UnixTime,
        ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
            Ok(rustls::client::danger::ServerCertVerified::assertion())
        }

        fn verify_tls12_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer<'_>,
            dss: &rustls::DigitallySignedStruct,
        ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
            rustls::crypto::verify_tls12_signature(
                message,
                cert,
                dss,
                &rustls::crypto::ring::default_provider().signature_verification_algorithms,
            )
        }

        fn verify_tls13_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer<'_>,
            dss: &rustls::DigitallySignedStruct,
        ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
            rustls::crypto::verify_tls13_signature(
                message,
                cert,
                dss,
                &rustls::crypto::ring::default_provider().signature_verification_algorithms,
            )
        }

        fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
            rustls::crypto::ring::default_provider()
                .signature_verification_algorithms
                .supported_schemes()
        }
    }

    /// A resumed Chrome hello puts `pre_shared_key` last, after the
    /// trailing GREASE extension, and its binder (computed over the
    /// permuted extensions) verifies: the server resumes.
    #[test]
    fn resumed_chrome_hello_ends_with_pre_shared_key() {
        let mut config = Tcp::new().config;
        config
            .dangerous()
            .set_certificate_verifier(Arc::new(AnyCertificate));
        let config = Arc::new(config);
        let server_config = Arc::new(server_config());
        let connect = || {
            let client =
                ClientConnection::new(Arc::clone(&config), "www.google.com".try_into().unwrap())
                    .unwrap();
            (
                client,
                rustls::ServerConnection::new(Arc::clone(&server_config)).unwrap(),
            )
        };
        let (mut client, mut server) = connect();
        pump(&mut client, &mut server);
        assert_eq!(client.handshake_kind(), Some(rustls::HandshakeKind::Full));

        let (mut client, mut server) = connect();
        let mut wire = Vec::new();
        client.write_tls(&mut wire).unwrap();
        let hello = parse_hello(&wire);
        let types: Vec<u16> = hello.extensions.iter().map(|(t, _)| *t).collect();
        assert_eq!(
            types[types.len() - 1],
            41,
            "pre_shared_key last: {types:04x?}"
        );
        assert!(is_grease(types[types.len() - 2]));
        server.read_tls(&mut &wire[..]).unwrap();
        server.process_new_packets().unwrap();
        pump(&mut client, &mut server);
        assert_eq!(
            client.handshake_kind(),
            Some(rustls::HandshakeKind::Resumed)
        );
    }
}
