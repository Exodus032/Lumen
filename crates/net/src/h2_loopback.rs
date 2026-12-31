//! In-process loopback tests of the HTTP/2 path through the whole fetcher:
//! a minimal HTTP/2 server (rustls with ALPN `h2`, the crate's own frame and
//! HPACK code, real flow control) on 127.0.0.1 with a test CA the fetcher
//! trusts (`testdata/`: CA + leaf for 127.0.0.1/localhost, P-256, 100 years).

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use lumen_common::net::{
    CacheMode, Client, Destination, FetchStream, Fetcher, Method, Request, ResponseHead,
};
use lumen_common::net_error::NetCode;
use lumen_common::{Error, Url};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

use crate::h2::{self, Frame, Priority};
use crate::hpack;
use crate::{NetFetcher, tcp};

const CA: &[u8] = include_bytes!("testdata/h2-ca.der");
const LEAF: &[u8] = include_bytes!("testdata/h2-leaf.der");
const LEAF_KEY: &[u8] = include_bytes!("testdata/h2-leaf-key.der");

/// One request as the server saw it.
#[derive(Clone, Debug)]
struct Seen {
    conn: usize,
    method: String,
    path: String,
    pseudo: Vec<String>,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    priority: Option<Priority>,
}

impl Seen {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

enum Action {
    Reply {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
        delay: Duration,
    },
    Reset(u32),
    GoAway,
    /// An empty 200, then a TLS close_notify with this many bytes after it.
    CloseThenJunk(usize),
}

fn ok(body: impl Into<Vec<u8>>) -> Action {
    Action::Reply {
        status: 200,
        headers: vec![("content-type".into(), "text/plain".into())],
        body: body.into(),
        delay: Duration::ZERO,
    }
}

#[derive(Default)]
struct Log {
    seen: Vec<Seen>,
    /// Per connection: frame types in arrival order (first 8).
    kinds: Vec<Vec<u8>>,
    settings: Vec<Vec<(u16, u32)>>,
    window_updates: Vec<(usize, u32, u32)>,
    active: usize,
    max_active: usize,
}

type Handler = dyn Fn(&Seen) -> Action + Send + Sync;

struct Shared {
    accepted: AtomicUsize,
    log: Mutex<Log>,
    handler: Box<Handler>,
    max_streams: Option<u32>,
}

struct Server {
    port: u16,
    shared: Arc<Shared>,
}

impl Server {
    fn start(
        alpn: &[u8],
        max_streams: Option<u32>,
        handler: impl Fn(&Seen) -> Action + Send + Sync + 'static,
    ) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let config = server_config(alpn);
        let shared = Arc::new(Shared {
            accepted: AtomicUsize::new(0),
            log: Mutex::default(),
            handler: Box::new(handler),
            max_streams,
        });
        let accept_shared = Arc::clone(&shared);
        thread::spawn(move || {
            for sock in listener.incoming() {
                let Ok(mut sock) = sock else { continue };
                let index = accept_shared.accepted.fetch_add(1, Ordering::SeqCst);
                let shared = Arc::clone(&accept_shared);
                let config = Arc::clone(&config);
                thread::spawn(move || {
                    let mut tls = rustls::ServerConnection::new(config).unwrap();
                    while tls.is_handshaking() {
                        if let Err(e) = tls.complete_io(&mut sock) {
                            eprintln!("server handshake: {e}");
                            return;
                        }
                    }
                    if tls.alpn_protocol() == Some(b"h2") {
                        serve_h2(&shared, index, tls, sock);
                    } else {
                        serve_h1(&shared, index, tls, sock);
                    }
                });
            }
        });
        Server { port, shared }
    }

    fn url(&self, path: &str) -> Url {
        Url::parse(&format!("https://127.0.0.1:{}{path}", self.port)).unwrap()
    }

    fn accepted(&self) -> usize {
        self.shared.accepted.load(Ordering::SeqCst)
    }

    fn log(&self) -> std::sync::MutexGuard<'_, Log> {
        self.shared.log.lock().unwrap()
    }
}

/// The port of a server that speaks `alpn` and always answers `body`.
pub(crate) fn answering(alpn: &[u8], body: &'static str) -> u16 {
    Server::start(alpn, None, move |_| ok(body)).port
}

/// TLS for 127.0.0.1 with the test leaf.
pub(crate) fn server_config(alpn: &[u8]) -> Arc<rustls::ServerConfig> {
    // The vendored rustls implements only the client half of
    // X25519MLKEM768, so the test server negotiates plain X25519.
    let provider = rustls::crypto::CryptoProvider {
        kx_groups: vec![rustls::crypto::ring::kx_group::X25519],
        ..rustls::crypto::ring::default_provider()
    };
    let mut config = rustls::ServerConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(LEAF.to_vec())],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(LEAF_KEY.to_vec())),
        )
        .unwrap();
    config.alpn_protocols = vec![alpn.to_vec()];
    Arc::new(config)
}

/// Run `work` on its own thread: a hang fails the test instead of stopping
/// the run (the limit only matters then).
pub(crate) fn finishes<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = std::sync::mpsc::channel();
    thread::spawn(move || tx.send(work()));
    rx.recv_timeout(Duration::from_secs(120))
        .expect("the work hangs or panicked")
}

/// The fetcher under test, trusting the test CA.
pub(crate) fn fetcher() -> NetFetcher {
    let mut roots = rustls::RootCertStore::empty();
    roots.add(CertificateDer::from(CA.to_vec())).unwrap();
    NetFetcher::with_tcp(Arc::new(tcp::Tcp::with_roots(roots)), None)
}

fn get(url: Url) -> Request {
    let mut request = Request::get(url, Destination::Document);
    request.cache = CacheMode::NoStore;
    request
}

// ------------------------------------------------------------ h2 server

struct Out {
    tls: rustls::ServerConnection,
    sock: TcpStream,
    encoder: hpack::Encoder,
}

struct Flow {
    conn: i64,
    initial: i64,
    streams: HashMap<u32, i64>,
}

struct Conn {
    out: Mutex<Out>,
    flow: Mutex<Flow>,
    changed: Condvar,
}

impl Conn {
    fn send(&self, mut bytes: &[u8]) {
        let mut out = self.out.lock().unwrap();
        while !bytes.is_empty() {
            let n = out.tls.writer().write(bytes).unwrap();
            bytes = &bytes[n..];
            let Out { tls, sock, .. } = &mut *out;
            while tls.wants_write() {
                if tls.write_tls(sock).is_err() {
                    return;
                }
            }
        }
    }

    fn respond(&self, stream: u32, status: u16, headers: &[(String, String)], body: &[u8]) {
        let mut block = Vec::new();
        let mut frames = Vec::new();
        {
            let mut out = self.out.lock().unwrap();
            let status = status.to_string();
            let fields = std::iter::once((":status", status.as_str()))
                .chain(headers.iter().map(|(k, v)| (k.as_str(), v.as_str())));
            out.encoder.encode(fields, &mut block);
            h2::write_headers(&mut frames, stream, &block, body.is_empty(), None, 16_384);
            let mut bytes = &frames[..];
            while !bytes.is_empty() {
                let n = out.tls.writer().write(bytes).unwrap();
                bytes = &bytes[n..];
                let Out { tls, sock, .. } = &mut *out;
                while tls.wants_write() {
                    if tls.write_tls(sock).is_err() {
                        return;
                    }
                }
            }
        }
        let mut sent = 0;
        while sent < body.len() {
            let n = {
                let mut flow = self.flow.lock().unwrap();
                loop {
                    let Some(&stream_window) = flow.streams.get(&stream) else {
                        return;
                    };
                    let available = flow.conn.min(stream_window);
                    if available > 0 {
                        let n = (available as usize).min(16_384).min(body.len() - sent);
                        flow.conn -= n as i64;
                        *flow.streams.get_mut(&stream).unwrap() -= n as i64;
                        break n;
                    }
                    let (guard, timeout) = self
                        .changed
                        .wait_timeout(flow, Duration::from_secs(10))
                        .unwrap();
                    assert!(!timeout.timed_out(), "client never opened the window");
                    flow = guard;
                }
            };
            let mut frame = Vec::with_capacity(9 + n);
            h2::write_data(
                &mut frame,
                stream,
                &body[sent..sent + n],
                sent + n == body.len(),
            );
            self.send(&frame);
            sent += n;
        }
    }
}

fn serve_h2(shared: &Arc<Shared>, index: usize, tls: rustls::ServerConnection, sock: TcpStream) {
    let mut reader = sock.try_clone().unwrap();
    let conn = Arc::new(Conn {
        out: Mutex::new(Out {
            tls,
            sock,
            encoder: hpack::Encoder::new(4096),
        }),
        flow: Mutex::new(Flow {
            conn: 65_535,
            initial: 65_535,
            streams: HashMap::new(),
        }),
        changed: Condvar::new(),
    });
    {
        let mut log = shared.log.lock().unwrap();
        log.kinds.push(Vec::new());
    }
    let mut settings = Vec::new();
    let params: Vec<(u16, u32)> = shared
        .max_streams
        .map(|n| (h2::SETTINGS_MAX_CONCURRENT_STREAMS, n))
        .into_iter()
        .collect();
    h2::write_settings(&mut settings, &params);
    conn.send(&settings);

    let mut decoder = hpack::Decoder::new(4096);
    let mut pending: HashMap<u32, Seen> = HashMap::new();
    let mut plain = Vec::new();
    let mut preface = false;
    let mut raw = vec![0u8; 32 * 1024];
    let mut fresh = 0;
    loop {
        {
            let mut out = conn.out.lock().unwrap();
            let mut data = &raw[..fresh];
            loop {
                let Ok(state) = out.tls.process_new_packets() else {
                    return;
                };
                let n = state.plaintext_bytes_to_read();
                let start = plain.len();
                plain.resize(start + n, 0);
                out.tls.reader().read_exact(&mut plain[start..]).unwrap();
                if data.is_empty() {
                    break;
                }
                out.tls.read_tls(&mut data).unwrap();
            }
        }
        if !preface && plain.len() >= h2::PREFACE.len() {
            assert_eq!(&plain[..h2::PREFACE.len()], h2::PREFACE);
            plain.drain(..h2::PREFACE.len());
            preface = true;
        }
        let mut used = 0;
        let mut replies = Vec::new();
        while preface && let Some((frame, len)) = h2::parse_frame(&plain[used..], 16_384).unwrap() {
            used += len;
            let kind = plain[used - len + 3];
            {
                let mut log = shared.log.lock().unwrap();
                let kinds = &mut log.kinds[index];
                if kinds.len() < 8 {
                    kinds.push(kind);
                }
            }
            match frame {
                Frame::Settings { ack: false, params } => {
                    let mut flow = conn.flow.lock().unwrap();
                    for (id, value) in &params {
                        if *id == h2::SETTINGS_INITIAL_WINDOW_SIZE {
                            let delta = *value as i64 - flow.initial;
                            flow.initial = *value as i64;
                            for w in flow.streams.values_mut() {
                                *w += delta;
                            }
                        }
                    }
                    drop(flow);
                    shared.log.lock().unwrap().settings.push(params);
                    h2::write_settings_ack(&mut replies);
                    conn.changed.notify_all();
                }
                Frame::WindowUpdate { stream, increment } => {
                    shared
                        .log
                        .lock()
                        .unwrap()
                        .window_updates
                        .push((index, stream, increment));
                    let mut flow = conn.flow.lock().unwrap();
                    if stream == 0 {
                        flow.conn += increment as i64;
                    } else if let Some(w) = flow.streams.get_mut(&stream) {
                        *w += increment as i64;
                    }
                    drop(flow);
                    conn.changed.notify_all();
                }
                Frame::Headers {
                    stream,
                    end_stream,
                    end_headers,
                    priority,
                    block,
                } => {
                    assert!(
                        end_headers,
                        "test server expects single-frame header blocks"
                    );
                    let (fields, _) = decoder.decode(block, 1 << 20).unwrap();
                    let mut seen = Seen {
                        conn: index,
                        method: String::new(),
                        path: String::new(),
                        pseudo: Vec::new(),
                        headers: Vec::new(),
                        body: Vec::new(),
                        priority,
                    };
                    for (name, value) in fields {
                        match name.as_str() {
                            ":method" => seen.method.clone_from(&value),
                            ":path" => seen.path.clone_from(&value),
                            _ => {}
                        }
                        if name.starts_with(':') {
                            seen.pseudo.push(name);
                        } else if name == "cookie"
                            && let Some((_, v)) =
                                seen.headers.iter_mut().find(|(k, _)| k == "cookie")
                        {
                            v.push_str("; ");
                            v.push_str(&value);
                        } else {
                            seen.headers.push((name, value));
                        }
                    }
                    let initial = conn.flow.lock().unwrap().initial;
                    conn.flow.lock().unwrap().streams.insert(stream, initial);
                    if end_stream {
                        dispatch(shared, &conn, stream, seen);
                    } else {
                        pending.insert(stream, seen);
                    }
                }
                Frame::Data {
                    stream,
                    end_stream,
                    data,
                    flow_len,
                } => {
                    if flow_len > 0 {
                        h2::write_window_update(&mut replies, 0, flow_len);
                        if !end_stream {
                            h2::write_window_update(&mut replies, stream, flow_len);
                        }
                    }
                    if let Some(seen) = pending.get_mut(&stream) {
                        seen.body.extend_from_slice(data);
                    }
                    if end_stream && let Some(seen) = pending.remove(&stream) {
                        dispatch(shared, &conn, stream, seen);
                    }
                }
                Frame::RstStream { stream, .. } => {
                    conn.flow.lock().unwrap().streams.remove(&stream);
                    conn.changed.notify_all();
                }
                Frame::Ping { ack: false, data } => h2::write_ping(&mut replies, true, data),
                Frame::GoAway { .. } => return,
                _ => {}
            }
        }
        plain.drain(..used);
        if !replies.is_empty() {
            conn.send(&replies);
        }
        fresh = match reader.read(&mut raw) {
            Ok(0) | Err(_) => {
                // Wake senders waiting for windows on a dead connection.
                conn.flow.lock().unwrap().streams.clear();
                conn.changed.notify_all();
                return;
            }
            Ok(n) => n,
        };
    }
}

fn dispatch(shared: &Arc<Shared>, conn: &Arc<Conn>, stream: u32, seen: Seen) {
    let shared = Arc::clone(shared);
    let conn = Arc::clone(conn);
    thread::spawn(move || {
        {
            let mut log = shared.log.lock().unwrap();
            log.seen.push(seen.clone());
            log.active += 1;
            log.max_active = log.max_active.max(log.active);
        }
        let action = (shared.handler)(&seen);
        match action {
            Action::Reply {
                status,
                headers,
                body,
                delay,
            } => {
                thread::sleep(delay);
                conn.respond(stream, status, &headers, &body);
            }
            Action::Reset(code) => {
                let mut frame = Vec::new();
                h2::write_rst_stream(&mut frame, stream, code);
                conn.send(&frame);
            }
            Action::GoAway => {
                let mut frame = Vec::new();
                h2::write_goaway(&mut frame, stream.saturating_sub(2), h2::NO_ERROR);
                conn.send(&frame);
                thread::sleep(Duration::from_millis(100));
                let _ = conn
                    .out
                    .lock()
                    .unwrap()
                    .sock
                    .shutdown(std::net::Shutdown::Both);
            }
            Action::CloseThenJunk(len) => {
                conn.respond(stream, 200, &[], &[]);
                let mut out = conn.out.lock().unwrap();
                out.tls.send_close_notify();
                let mut wire = Vec::new();
                while out.tls.wants_write() {
                    out.tls.write_tls(&mut wire).unwrap();
                }
                wire.resize(wire.len() + len, 0x17);
                let _ = out.sock.write_all(&wire);
            }
        }
        shared.log.lock().unwrap().active -= 1;
    });
}

// ------------------------------------------------------------ h1 server

fn serve_h1(shared: &Arc<Shared>, index: usize, tls: rustls::ServerConnection, sock: TcpStream) {
    let mut stream = rustls::StreamOwned::new(tls, sock);
    loop {
        let mut head = Vec::new();
        let mut byte = [0u8];
        while !head.ends_with(b"\r\n\r\n") {
            match stream.read(&mut byte) {
                Ok(1) => head.push(byte[0]),
                _ => return,
            }
        }
        let text = String::from_utf8_lossy(&head).into_owned();
        let mut lines = text.split("\r\n");
        let mut first = lines.next().unwrap().split(' ');
        let seen = Seen {
            conn: index,
            method: first.next().unwrap().to_owned(),
            path: first.next().unwrap().to_owned(),
            pseudo: Vec::new(),
            headers: lines
                .filter_map(|l| l.split_once(": "))
                .map(|(k, v)| (k.to_ascii_lowercase(), v.to_owned()))
                .collect(),
            body: Vec::new(),
            priority: None,
        };
        shared.log.lock().unwrap().seen.push(seen.clone());
        let action = (shared.handler)(&seen);
        let Action::Reply {
            status,
            headers,
            body,
            ..
        } = action
        else {
            return;
        };
        let headers: String = headers
            .iter()
            .map(|(k, v)| format!("{k}: {v}\r\n"))
            .collect();
        let reply = format!(
            "HTTP/1.1 {status} OK\r\n{headers}content-length: {}\r\n\r\n",
            body.len()
        );
        if stream.write_all(reply.as_bytes()).is_err() || stream.write_all(&body).is_err() {
            return;
        }
        let _ = stream.flush();
    }
}

// ------------------------------------------------------------ tests

#[test]
fn chrome_fingerprint_headers_and_cookies() {
    let server = Server::start(b"h2", None, |seen| match seen.path.as_str() {
        "/set" => Action::Reply {
            status: 200,
            headers: vec![
                ("set-cookie".into(), "a=1; Path=/".into()),
                ("set-cookie".into(), "b=2; Path=/".into()),
                ("x-test".into(), "yes".into()),
            ],
            body: b"set".to_vec(),
            delay: Duration::ZERO,
        },
        _ => ok(seen.header("cookie").unwrap_or("none").to_owned()),
    });
    let fetcher = fetcher();
    let response = fetcher.fetch(&get(server.url("/set"))).unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(response.body, b"set");
    let cookies: Vec<&str> = response
        .headers
        .iter()
        .filter(|(k, _)| k == "set-cookie")
        .map(|(_, v)| v.as_str())
        .collect();
    assert_eq!(cookies, ["a=1; Path=/", "b=2; Path=/"]);
    let response = fetcher.fetch(&get(server.url("/check"))).unwrap();
    let sent = String::from_utf8(response.body).unwrap();
    assert!(sent.contains("a=1") && sent.contains("b=2"), "{sent}");

    assert_eq!(server.accepted(), 1, "both requests share one connection");
    let log = server.log();
    // Preface, then SETTINGS + WINDOW_UPDATE before the first HEADERS.
    assert_eq!(
        log.kinds[0][..3],
        [h2::SETTINGS, h2::WINDOW_UPDATE, h2::HEADERS]
    );
    assert_eq!(log.settings[0], h2::CHROME_SETTINGS);
    assert_eq!(
        log.settings[0],
        [(1, 65_536), (2, 0), (4, 6_291_456), (6, 262_144)]
    );
    assert_eq!(log.window_updates[0], (0, 0, 15_663_105));
    let first = &log.seen[0];
    assert_eq!(first.pseudo, [":method", ":authority", ":scheme", ":path"]);
    assert_eq!(
        first.priority,
        Some(Priority {
            exclusive: true,
            depends_on: 0,
            weight: 256
        })
    );
    let names: Vec<&str> = first.headers.iter().map(|(k, _)| k.as_str()).collect();
    // A Lumen-UA navigation: Chrome's order without client hints, then
    // cookies.
    assert_eq!(
        names,
        [
            "upgrade-insecure-requests",
            "user-agent",
            "accept",
            "sec-fetch-site",
            "sec-fetch-mode",
            "sec-fetch-user",
            "sec-fetch-dest",
            "accept-encoding",
            "accept-language"
        ]
    );
    let names: Vec<&str> = log.seen[1]
        .headers
        .iter()
        .map(|(k, _)| k.as_str())
        .collect();
    assert_eq!(
        names,
        [
            "upgrade-insecure-requests",
            "user-agent",
            "accept",
            "sec-fetch-site",
            "sec-fetch-mode",
            "sec-fetch-user",
            "sec-fetch-dest",
            "accept-encoding",
            "accept-language",
            "cookie"
        ]
    );
}

#[test]
fn concurrent_requests_multiplex_within_max_concurrent_streams() {
    let server = Server::start(b"h2", Some(3), |seen| Action::Reply {
        status: 200,
        headers: Vec::new(),
        body: seen.path.clone().into_bytes(),
        delay: Duration::from_millis(150),
    });
    let fetcher = Arc::new(fetcher());
    // Until the server's SETTINGS arrive the client assumes 100 streams
    // (as Chrome does); the first response guarantees they were applied.
    assert_eq!(
        fetcher.fetch(&get(server.url("/warm"))).unwrap().body,
        b"/warm"
    );
    let threads: Vec<_> = (0..8)
        .map(|i| {
            let fetcher = Arc::clone(&fetcher);
            let url = server.url(&format!("/slow/{i}"));
            thread::spawn(move || fetcher.fetch(&get(url)).unwrap().body)
        })
        .collect();
    for (i, thread) in threads.into_iter().enumerate() {
        assert_eq!(thread.join().unwrap(), format!("/slow/{i}").into_bytes());
    }
    assert_eq!(server.accepted(), 1, "one connection for the origin");
    let log = server.log();
    assert_eq!(log.seen.len(), 9);
    assert_eq!(
        log.max_active, 3,
        "streams overlap up to the server's limit"
    );
}

#[test]
fn large_bodies_stream_with_window_updates() {
    const LEN: usize = 20 * 1024 * 1024;
    let big: Arc<Vec<u8>> = Arc::new((0..LEN).map(|i| (i % 251) as u8).collect());
    let reply = Arc::clone(&big);
    let server = Server::start(b"h2", None, move |seen| match seen.path.as_str() {
        "/gzip" => {
            let mut encoder =
                flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            encoder.write_all(&reply[..100_000]).unwrap();
            Action::Reply {
                status: 200,
                headers: vec![("content-encoding".into(), "gzip".into())],
                body: encoder.finish().unwrap(),
                delay: Duration::ZERO,
            }
        }
        "/zstd" => {
            // One zstd frame: single segment, content size 200, a last
            // raw block of 200 bytes.
            let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd, 0x20, 200];
            frame.extend_from_slice(&(1u32 | 200 << 3).to_le_bytes()[..3]);
            frame.extend_from_slice(&reply[..200]);
            Action::Reply {
                status: 200,
                headers: vec![("content-encoding".into(), "zstd".into())],
                body: frame,
                delay: Duration::ZERO,
            }
        }
        _ => ok(reply.to_vec()),
    });
    let fetcher = fetcher();

    struct Sink {
        len: usize,
        chunks: usize,
        matches: bool,
    }
    impl FetchStream for Sink {
        fn head(&mut self, head: ResponseHead) -> bool {
            head.status == 200
        }
        fn chunk(&mut self, chunk: &[u8]) -> bool {
            self.matches &= chunk
                .iter()
                .enumerate()
                .all(|(i, b)| *b == ((self.len + i) % 251) as u8);
            self.len += chunk.len();
            self.chunks += 1;
            true
        }
    }
    let mut sink = Sink {
        len: 0,
        chunks: 0,
        matches: true,
    };
    fetcher
        .fetch_stream(&get(server.url("/big")), &mut sink)
        .unwrap();
    assert_eq!(sink.len, LEN);
    assert!(sink.matches);
    assert!(sink.chunks > 100, "delivered incrementally");

    // Buffered, and decoded like HTTP/1.1 (encoding headers dropped).
    let response = fetcher.fetch(&get(server.url("/big"))).unwrap();
    assert!(response.body == *big);
    let response = fetcher.fetch(&get(server.url("/gzip"))).unwrap();
    assert_eq!(response.body, big[..100_000]);
    assert!(
        !response
            .headers
            .iter()
            .any(|(k, _)| k == "content-encoding" || k == "content-length")
    );
    let response = fetcher.fetch(&get(server.url("/zstd"))).unwrap();
    assert_eq!(response.body, big[..200]);

    assert_eq!(server.accepted(), 1);
    let log = server.log();
    // 2 × 20 MiB through a 15 MiB connection window and 6 MiB stream
    // windows: the client returned credit as it read.
    let returned: u64 = log
        .window_updates
        .iter()
        .skip(1)
        .map(|(_, _, inc)| *inc as u64)
        .sum();
    assert!(
        returned >= 2 * LEN as u64 - 15 * 1024 * 1024 - 6 * 1024 * 1024,
        "{returned}"
    );
    assert!(log.window_updates.iter().any(|(_, stream, _)| *stream != 0));
}

#[test]
fn post_bodies_respect_the_servers_windows() {
    let server = Server::start(b"h2", None, |seen| {
        let sum: u64 = seen.body.iter().map(|b| *b as u64).sum();
        ok(format!(
            "{} {} {} {sum}",
            seen.method,
            seen.body.len(),
            seen.header("content-length").unwrap_or("-")
        ))
    });
    let fetcher = fetcher();
    let body: Vec<u8> = (0..300_000).map(|i| (i % 7) as u8).collect();
    let sum: u64 = body.iter().map(|b| *b as u64).sum();
    let mut request = get(server.url("/echo"));
    request.method = Method::Post;
    request.body = Some(body);
    request
        .headers
        .push(("Content-Type".into(), "application/octet-stream".into()));
    let response = fetcher.fetch(&request).unwrap();
    assert_eq!(
        String::from_utf8(response.body).unwrap(),
        format!("POST 300000 300000 {sum}")
    );
    let log = server.log();
    assert_eq!(
        log.seen[0].header("content-type"),
        Some("application/octet-stream")
    );
    assert_eq!(log.seen[0].priority.map(|p| p.weight), Some(256));
}

#[test]
fn goaway_retries_unprocessed_requests_on_a_new_connection() {
    let server = Server::start(b"h2", None, |seen| {
        if seen.conn == 0 && seen.path == "/goaway" {
            Action::GoAway
        } else {
            ok(format!("conn {}", seen.conn))
        }
    });
    let fetcher = fetcher();
    let response = fetcher.fetch(&get(server.url("/goaway"))).unwrap();
    assert_eq!(response.body, b"conn 1");
    assert_eq!(server.accepted(), 2);
    // Later requests use the new connection.
    let response = fetcher.fetch(&get(server.url("/after"))).unwrap();
    assert_eq!(response.body, b"conn 1");
}

/// What follows a TLS close_notify is not read, and the connection is over.
#[test]
fn bytes_after_close_notify_end_the_connection() {
    let server = Server::start(b"h2", None, |seen| match seen.conn {
        0 => Action::CloseThenJunk(24 * 1024),
        n => ok(format!("conn {n}")),
    });
    let fetcher = Arc::new(fetcher());
    let (first, second) = (server.url("/first"), server.url("/second"));
    let body = finishes(move || {
        assert_eq!(fetcher.fetch(&get(first)).unwrap().status, 200);
        fetcher.fetch(&get(second)).unwrap().body
    });
    assert_eq!(body, b"conn 1");
}

/// A server that serves one thing at a time: it reads nothing while it
/// writes a response, which it does while the client uploads. The upload
/// must not keep the client from reading that response.
#[test]
fn a_blocked_upload_does_not_stop_reading() {
    const DOWN: usize = 5 << 20;
    const UP: usize = 12 << 20;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let config = server_config(b"h2");
    let (asked, start_upload) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let (sock, _) = listener.accept().unwrap();
        let tls = rustls::ServerConnection::new(config).unwrap();
        let mut stream = rustls::StreamOwned::new(tls, sock);
        let mut hello = Vec::new();
        h2::write_settings(
            &mut hello,
            &[(h2::SETTINGS_INITIAL_WINDOW_SIZE, i32::MAX as u32)],
        );
        h2::write_window_update(&mut hello, 0, i32::MAX as u32 - 65_535);
        stream.write_all(&hello).unwrap();
        let mut preface = [0; h2::PREFACE.len()];
        stream.read_exact(&mut preface).unwrap();
        let mut decoder = hpack::Decoder::new(4096);
        let (mut down, mut up) = (None, None);
        let (mut got, mut sent) = (0, false);
        let mut plain = Vec::new();
        let mut raw = vec![0; 64 * 1024];
        loop {
            let mut used = 0;
            while let Some((frame, len)) = h2::parse_frame(&plain[used..], 16_384).unwrap() {
                used += len;
                match frame {
                    Frame::Headers { stream, block, .. } => {
                        let (fields, _) = decoder.decode(block, 1 << 20).unwrap();
                        let get = fields.contains(&(":method".into(), "GET".into()));
                        *if get { &mut down } else { &mut up } = Some(stream);
                        if get {
                            asked.send(()).unwrap();
                        }
                    }
                    Frame::Data { data, .. } => got += data.len(),
                    _ => {}
                }
            }
            plain.drain(..used);
            let mut reply = Vec::new();
            // The static table's `:status 200`.
            let head = [0x88];
            if !sent && let (Some(down), Some(_)) = (down, up) {
                sent = true;
                h2::write_headers(&mut reply, down, &head, false, None, 16_384);
                for i in 0..DOWN / 16_384 {
                    let last = (i + 1) * 16_384 == DOWN;
                    h2::write_data(&mut reply, down, &[b'd'; 16_384], last);
                }
            }
            if got == UP {
                got = 0;
                h2::write_headers(&mut reply, up.unwrap(), &head, true, None, 16_384);
            }
            if !reply.is_empty() {
                stream.write_all(&reply).unwrap();
            }
            match stream.read(&mut raw) {
                Ok(n) if n > 0 => plain.extend_from_slice(&raw[..n]),
                _ => return,
            }
        }
    });
    let fetcher = Arc::new(fetcher());
    let url = move |path: &str| Url::parse(&format!("https://127.0.0.1:{port}/{path}")).unwrap();
    let uploader = Arc::clone(&fetcher);
    let upload = thread::spawn(move || {
        let mut request = get(url("up"));
        request.method = Method::Post;
        request.body = Some(vec![b'u'; UP]);
        // The server writes from the first frame of the upload on.
        start_upload.recv().unwrap();
        finishes(move || uploader.fetch(&request).map(|r| r.status))
    });
    let down = finishes(move || fetcher.fetch(&get(url("down"))).map(|r| r.body.len()));
    assert_eq!(down, Ok(DOWN));
    assert_eq!(upload.join().unwrap(), Ok(200));
}

#[test]
fn rst_stream_errors_map_to_network_errors_and_refused_streams_retry() {
    let refused = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&refused);
    let server = Server::start(b"h2", None, move |seen| match seen.path.as_str() {
        "/reset" => Action::Reset(h2::INTERNAL_ERROR),
        "/refused" if counter.fetch_add(1, Ordering::SeqCst) == 0 => {
            Action::Reset(h2::REFUSED_STREAM)
        }
        _ => ok("fine"),
    });
    let fetcher = fetcher();
    match fetcher.fetch(&get(server.url("/reset"))) {
        Err(Error::Network(message)) => assert!(message.contains("INTERNAL_ERROR"), "{message}"),
        other => panic!("expected a network error, got {other:?}"),
    }
    let response = fetcher.fetch(&get(server.url("/refused"))).unwrap();
    assert_eq!(response.body, b"fine");
    assert_eq!(
        refused.load(Ordering::SeqCst),
        2,
        "refused once, then retried"
    );
    // A stream error leaves the connection usable.
    assert_eq!(fetcher.fetch(&get(server.url("/x"))).unwrap().body, b"fine");
    assert_eq!(server.accepted(), 1);
}

#[test]
fn http11_servers_reuse_the_alpn_handshake() {
    let server = Server::start(b"http/1.1", None, |seen| ok(format!("h1 {}", seen.path)));
    let fetcher = fetcher();
    assert_eq!(
        fetcher.fetch(&get(server.url("/a"))).unwrap().body,
        b"h1 /a"
    );
    assert_eq!(
        fetcher.fetch(&get(server.url("/b"))).unwrap().body,
        b"h1 /b"
    );
    assert_eq!(
        server.accepted(),
        1,
        "ureq took over the probing TLS session"
    );
    assert_eq!(
        server.log().seen[0].header("host"),
        Some(&*format!("127.0.0.1:{}", server.port))
    );
}

#[test]
fn an_http11_origin_that_turns_h2_moves_to_the_pool() {
    let server = Server::start(b"h2", None, |_| ok("h2 now"));
    let fetcher = fetcher();
    fetcher.tcp.mark_h1("127.0.0.1", server.port);
    assert_eq!(
        fetcher.fetch(&get(server.url("/"))).unwrap().body,
        b"h2 now"
    );
    assert_eq!(
        fetcher.fetch(&get(server.url("/"))).unwrap().body,
        b"h2 now"
    );
    assert_eq!(server.accepted(), 1, "ureq's connection was adopted");
    assert_eq!(server.log().seen.len(), 2);
}

#[test]
fn credentials_omit_uses_its_own_connection() {
    let server = Server::start(b"h2", None, |seen| {
        ok(seen.header("cookie").unwrap_or("none").to_owned())
    });
    let fetcher = fetcher();
    fetcher.set_document_cookie(&Client::top(server.url("/")), "k=v");
    assert_eq!(fetcher.fetch(&get(server.url("/"))).unwrap().body, b"k=v");
    let mut anonymous = get(server.url("/"));
    anonymous.credentials = lumen_common::net::Credentials::Omit;
    assert_eq!(fetcher.fetch(&anonymous).unwrap().body, b"none");
    assert_eq!(server.accepted(), 2, "a separate partition");
}

#[test]
fn a_certificate_nobody_vouches_for_needs_the_users_word() {
    let server = Server::start(b"http/1.1", None, |_| ok("in"));
    let fetcher = NetFetcher::new();
    let refused = fetcher.fetch(&get(server.url("/")));
    let Err(Error::Certificate(bad)) = refused else {
        panic!("{refused:?}");
    };
    assert_eq!(bad.code, NetCode::CertAuthorityInvalid);
    assert_eq!((&*bad.host, bad.port), ("127.0.0.1", server.port));
    fetcher.allow_certificate(&bad.host, [0; 32]);
    assert!(fetcher.fetch(&get(server.url("/"))).is_err(), "another one");
    fetcher.allow_certificate(&bad.host, bad.fingerprint);
    assert_eq!(fetcher.fetch(&get(server.url("/"))).unwrap().body, b"in");
    let shown = fetcher.certificate("127.0.0.1").unwrap();
    assert_eq!(shown.problem, Some(NetCode::CertAuthorityInvalid));
    assert_eq!(shown.chain[0], LEAF);
    // The word was given until the browser closes or forgets.
    fetcher.clear_cookies();
    assert!(fetcher.fetch(&get(server.url("/"))).is_err());
}

#[test]
fn a_site_that_asks_for_https_gets_it() {
    let server = Server::start(b"http/1.1", None, |_| Action::Reply {
        status: 200,
        headers: vec![("Strict-Transport-Security".into(), "max-age=1000".into())],
        body: b"in".to_vec(),
        delay: Duration::ZERO,
    });
    let at =
        |scheme: &str| get(Url::parse(&format!("{scheme}://localhost:{}/", server.port)).unwrap());
    let trusting = fetcher();
    assert!(trusting.fetch(&at("http")).is_err(), "not known yet");
    assert!(trusting.fetch(&at("https")).is_ok());
    let response = trusting.fetch(&at("http")).unwrap();
    assert_eq!(response.url.scheme(), "https");
    // Only documents: which sites are known is nobody's business.
    let mut image = at("http");
    image.destination = Destination::Image;
    assert!(trusting.fetch(&image).is_err());
    trusting.clear_cookies();
    assert!(trusting.fetch(&at("http")).is_err(), "forgotten");
}
