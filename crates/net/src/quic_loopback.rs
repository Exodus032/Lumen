//! In-process loopback tests of the HTTP/3 path: a small QUIC server (rustls'
//! server half, the packet and frame code of `quic.rs`) on 127.0.0.1 with the
//! certificate of `h2_loopback.rs`. It acknowledges what it takes, never
//! retransmits and sends no more than fits a socket buffer.

use std::collections::{HashMap, HashSet};
use std::net::{SocketAddr, UdpSocket};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lumen_common::Url;
use lumen_common::net::{CacheMode, Client, Destination, Fetcher, Request};
use rustls::quic::{self, KeyChange, Keys, Secrets, ServerConnection};
use rustls::{HandshakeKind, Side};

use crate::h2_loopback::{answering, fetcher, finishes, server_config};
use crate::h3;
use crate::quic::{
    AckFrame, Connection, Frame, H3Request, Pool, QUIC_VERSION, Reasm, quic_suite, read_varint,
    retry_tag, write_varint,
};

const SERVER_CID: &[u8] = b"server01";
const RETRY_CID: &[u8] = b"retry-01";
const TOKEN: &[u8] = b"token";
const RESET: [u8; 16] = *b"I do not know it";

/// How the server behaves.
#[derive(Clone, Copy, Default)]
struct Behaviour {
    /// Ask for address validation first.
    retry: bool,
    /// Lie about `original_destination_connection_id`,
    /// `initial_source_connection_id`, `retry_source_connection_id`.
    wrong_ids: [bool; 3],
    /// Send the HEADERS before the QPACK entry they reference.
    blocked_headers: bool,
    /// Lose the first datagram of every connection and the first packet of
    /// every request; answer in pieces, the last one first, one twice.
    lossy: bool,
    /// Change the keys before every answer.
    updates_keys: bool,
    /// Close the connection instead of answering the request with this
    /// number (of all requests, from 0).
    closes: Option<fn(usize) -> bool>,
    /// Know nothing of a connection after its first answer.
    forgets: bool,
}

#[derive(Default)]
struct Log {
    datagrams: usize,
    retries: usize,
    connections: usize,
    /// The handshake kind of each connection that sent a request, and
    /// whether the request had cookies.
    requests: Vec<(HandshakeKind, bool)>,
}

struct Server {
    port: u16,
    log: Arc<Mutex<Log>>,
}

struct ServerConn {
    tls: ServerConnection,
    keys: [Option<Keys>; 3],
    next_pn: [u64; 3],
    largest: [Option<u64>; 3],
    crypto_in: [Reasm; 3],
    crypto_out: [u64; 3],
    level: usize,
    /// By stream; `None` once answered.
    requests: HashMap<u64, Option<Reasm>>,
    encoded: bool,
    client: Vec<u8>,
    peer: SocketAddr,
    secrets: Option<Secrets>,
    phase: bool,
    /// Streams whose first packet was lost.
    lost: HashSet<u64>,
    forgotten: bool,
}

impl ServerConn {
    fn send(&mut self, sock: &UdpSocket, level: usize, frames: &[Frame]) {
        let Some(keys) = &self.keys[level] else {
            return;
        };
        let packet = Connection::build_packet(
            keys,
            level,
            self.next_pn[level],
            SERVER_CID,
            &self.client,
            &[],
            None,
            frames,
            level == 0,
            level == 2 && self.phase,
        )
        .unwrap();
        self.next_pn[level] += 1;
        let _ = sock.send_to(&packet, self.peer);
    }

    /// Send what TLS has to say, each level under its keys.
    fn flush_tls(&mut self, sock: &UdpSocket) {
        loop {
            let mut out = Vec::new();
            let change = self.tls.write_hs(&mut out);
            let level = self.level;
            for chunk in out.chunks(1000) {
                let frame = Frame::Crypto {
                    offset: self.crypto_out[level],
                    data: chunk.to_vec(),
                };
                self.crypto_out[level] += chunk.len() as u64;
                self.send(sock, level, &[frame]);
            }
            match change {
                Some(KeyChange::Handshake { keys }) => {
                    self.keys[1] = Some(keys);
                    self.level = 1;
                }
                Some(KeyChange::OneRtt { keys, next }) => {
                    self.secrets = Some(next);
                    self.keys[2] = Some(keys);
                    self.level = 2;
                }
                None => return,
            }
        }
    }
}

fn transport_params(behaviour: Behaviour, original: &[u8], retried: bool) -> Vec<u8> {
    let mut out = Vec::new();
    let mut param = |id: u64, value: &[u8]| {
        write_varint(id, &mut out);
        write_varint(value.len() as u64, &mut out);
        out.extend_from_slice(value);
    };
    let ids = [(0x00, original), (0x0f, SERVER_CID), (0x10, RETRY_CID)];
    for (i, (kind, value)) in ids.into_iter().enumerate() {
        if behaviour.wrong_ids[i] {
            param(kind, b"somebody");
        } else if kind != 0x10 || retried {
            param(kind, value);
        }
    }
    param(0x02, &RESET);
    for (kind, value) in [
        (0x04, 1 << 20),
        (0x06, 1 << 20),
        (0x07, 1 << 20),
        (0x08, 8),
        (0x09, 8),
    ] {
        let mut number = Vec::new();
        write_varint(value, &mut number);
        param(kind, &number);
    }
    out
}

impl Server {
    fn start(behaviour: Behaviour) -> Server {
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = sock.local_addr().unwrap().port();
        let log = Arc::new(Mutex::new(Log::default()));
        let shared = Arc::clone(&log);
        std::thread::spawn(move || serve(&sock, behaviour, &shared));
        Server { port, log }
    }

    fn url(&self, path: &str) -> Url {
        Url::parse(&format!("https://127.0.0.1:{}{path}", self.port)).unwrap()
    }

    /// A fetcher that knows of this server for `url`.
    fn client(&self, url: &Url) -> crate::NetFetcher {
        fetcher_with(url, self.port)
    }

    fn connections(&self) -> usize {
        self.log.lock().unwrap().connections
    }

    fn requests(&self) -> Vec<(HandshakeKind, bool)> {
        self.log.lock().unwrap().requests.clone()
    }

    /// A request made with the transport alone.
    fn fetch(&self) -> lumen_common::Result<crate::quic::H3Response> {
        let request = H3Request {
            connect_host: "127.0.0.1".into(),
            sni: "127.0.0.1".into(),
            port: self.port,
            authority: format!("127.0.0.1:{}", self.port),
            method: "GET".into(),
            path: "/".into(),
            headers: Vec::new(),
            anonymous: false,
            answer_by: Instant::now() + Duration::from_secs(100),
            deadline: Instant::now() + Duration::from_secs(100),
            tls: fetcher().tcp.quic_config(false),
        };
        finishes(move || Pool::default().fetch(&request))
    }
}

fn advertise(fetcher: &crate::NetFetcher, url: &Url, port: u16) {
    let site = lumen_common::site::site_key(&url.origin());
    let header = format!("h3=\":{port}\"; ma=600");
    fetcher.learn_alt_svc(&site, url, [("alt-svc", &*header)]);
}

fn serve(sock: &UdpSocket, behaviour: Behaviour, log: &Mutex<Log>) {
    let config = server_config(b"h3");
    // By the client's connection ID.
    let mut conns: HashMap<Vec<u8>, ServerConn> = HashMap::new();
    // The first destination connection ID of clients told to retry.
    let mut retried: HashMap<Vec<u8>, Vec<u8>> = HashMap::new();
    let mut lost: HashSet<Vec<u8>> = HashSet::new();
    let mut buf = [0; 2048];
    while let Ok((n, peer)) = sock.recv_from(&mut buf) {
        log.lock().unwrap().datagrams += 1;
        let data = &buf[..n];
        let mut pos = 0;
        while pos < data.len() {
            let long = data[pos] & 0x80 != 0;
            let (client, level, pn_offset, end) = if long {
                let level = usize::from((data[pos] >> 4) & 3).div_ceil(2);
                let mut at = pos + 5;
                let mut cid = || {
                    let len = usize::from(data[at]);
                    at += 1 + len;
                    data[at - len..at].to_vec()
                };
                let (dcid, scid) = (cid(), cid());
                let mut token = &[][..];
                if level == 0 {
                    let len = read_varint(data, &mut at).unwrap() as usize;
                    token = &data[at..at + len];
                    at += len;
                }
                let len = read_varint(data, &mut at).unwrap() as usize;
                if behaviour.lossy && lost.insert(scid.clone()) {
                    break;
                }
                if level == 0 && !conns.contains_key(&scid) {
                    if behaviour.retry && token != TOKEN {
                        retried.insert(scid.clone(), dcid.clone());
                        log.lock().unwrap().retries += 1;
                        let _ = sock.send_to(&retry_packet(&scid, &dcid), peer);
                        break;
                    }
                    let original = retried.get(&scid).unwrap_or(&dcid);
                    let params = transport_params(behaviour, original, behaviour.retry);
                    let config = Arc::clone(&config);
                    let tls = ServerConnection::new(config, quic::Version::V1, params).unwrap();
                    let keys = quic_suite().keys(&dcid, Side::Server, quic::Version::V1);
                    log.lock().unwrap().connections += 1;
                    conns.insert(
                        scid.clone(),
                        ServerConn {
                            tls,
                            keys: [Some(keys), None, None],
                            next_pn: [0; 3],
                            largest: [None; 3],
                            crypto_in: Default::default(),
                            crypto_out: [0; 3],
                            level: 0,
                            requests: HashMap::new(),
                            encoded: false,
                            client: scid.clone(),
                            peer,
                            secrets: None,
                            phase: false,
                            lost: HashSet::new(),
                            forgotten: false,
                        },
                    );
                }
                (scid, level, at - pos, at + len)
            } else {
                let Some(conn) = conns.values().find(|c| c.peer == peer) else {
                    break;
                };
                if conn.forgotten {
                    let packet = [&[0x40; 30][..], &RESET].concat();
                    let _ = sock.send_to(&packet, peer);
                    break;
                }
                (conn.client.clone(), 2, 1 + SERVER_CID.len(), data.len())
            };
            let mut packet = data[pos..end].to_vec();
            pos = end;
            let Some(conn) = conns.get_mut(&client) else {
                continue;
            };
            let Some((pn, plain)) = conn.keys[level].as_ref().and_then(|keys| {
                Connection::open_packet(keys, &mut packet, pn_offset, conn.largest[level])
            }) else {
                continue;
            };
            conn.largest[level] = Some(conn.largest[level].map_or(pn, |l| l.max(pn)));
            on_packet(sock, behaviour, log, conn, level, pn, &plain);
        }
    }
}

fn retry_packet(client: &[u8], dcid: &[u8]) -> Vec<u8> {
    let mut packet = vec![0xf0];
    packet.extend_from_slice(&QUIC_VERSION.to_be_bytes());
    for cid in [client, RETRY_CID] {
        packet.push(cid.len() as u8);
        packet.extend_from_slice(cid);
    }
    packet.extend_from_slice(TOKEN);
    let tag = retry_tag(dcid, &packet);
    packet.extend_from_slice(&tag);
    packet
}

fn on_packet(
    sock: &UdpSocket,
    behaviour: Behaviour,
    log: &Mutex<Log>,
    conn: &mut ServerConn,
    level: usize,
    pn: u64,
    plain: &[u8],
) {
    let mut at = 0;
    let mut eliciting = false;
    let mut done = Vec::new();
    let mut frames = Vec::new();
    while at < plain.len() {
        frames.push(Frame::decode(plain, &mut at).unwrap());
    }
    if behaviour.lossy
        && frames
            .iter()
            .any(|f| matches!(f, Frame::Stream { id, .. } if conn.lost.insert(*id)))
    {
        return;
    }
    for frame in frames {
        eliciting |= frame.is_ack_eliciting();
        match frame {
            Frame::Crypto { offset, data } => {
                let fresh = conn.crypto_in[level].insert(offset, &data);
                if !fresh.is_empty() {
                    conn.tls.read_hs(&fresh).unwrap();
                }
            }
            Frame::Stream {
                id,
                offset,
                data,
                fin,
            } if id & 3 == 0 => {
                let request = conn
                    .requests
                    .entry(id)
                    .or_insert_with(|| Some(Default::default()));
                if let Some(reasm) = request {
                    reasm.insert(offset, &data);
                    // (Nothing is lost here.)
                    if fin && reasm.next == offset + data.len() as u64 {
                        done.push((id, reasm.next));
                        *request = None;
                    }
                }
            }
            _ => {}
        }
    }
    if eliciting {
        let ack = AckFrame {
            largest: pn,
            delay: 0,
            ranges: vec![(pn, pn)],
        };
        conn.send(sock, level, &[Frame::Ack(ack)]);
    }
    conn.flush_tls(sock);
    for (id, size) in done {
        answer(sock, behaviour, log, conn, id, size);
    }
}

fn answer(
    sock: &UdpSocket,
    behaviour: Behaviour,
    log: &Mutex<Log>,
    conn: &mut ServerConn,
    id: u64,
    size: u64,
) {
    let number = log.lock().unwrap().requests.len();
    let kind = conn.tls.handshake_kind().unwrap();
    conn.send(sock, 2, &[Frame::HandshakeDone]);
    let stream = |id, data: Vec<u8>, fin| Frame::Stream {
        id,
        offset: 0,
        data,
        fin,
    };
    // The request is not decoded: what matters is that it came. (Its size
    // tells whether it carries the test's long cookie.)
    log.lock().unwrap().requests.push((kind, size > 1000));
    if behaviour.closes.is_some_and(|closes| closes(number)) {
        let bye = Frame::ConnectionClose {
            app: true,
            code: 0x102,
            reason: Vec::new(),
        };
        return conn.send(sock, 2, &[bye]);
    }
    if behaviour.updates_keys {
        let next = conn.secrets.as_mut().unwrap().next_packet_keys();
        let keys = conn.keys[2].as_mut().unwrap();
        (keys.local.packet, keys.remote.packet) = (next.local, next.remote);
        conn.phase = !conn.phase;
    }
    let mut response = Vec::new();
    // `:status 200` and `x-a: 1`, from the dynamic table if it is late.
    let mut section = vec![0x00, 0x00, 0xd9];
    if behaviour.blocked_headers {
        section = vec![0x02, 0x00, 0xd9, 0x80];
    }
    h3::write_frame(h3::FRAME_HEADERS, &section, &mut response);
    h3::write_frame(0x21, b"ignored", &mut response);
    h3::write_frame(h3::FRAME_DATA, b"over ", &mut response);
    h3::write_frame(h3::FRAME_DATA, b"h3", &mut response);
    // Trailers: a literal `x-t: 1`.
    let trailers = [0x00, 0x00, 0x23, b'x', b'-', b't', 1, b'1'];
    h3::write_frame(h3::FRAME_HEADERS, &trailers, &mut response);
    if behaviour.lossy {
        let end = response.split_off(20);
        let end = Frame::Stream {
            id,
            offset: 20,
            data: end,
            fin: true,
        };
        conn.send(sock, 2, std::slice::from_ref(&end));
        conn.send(sock, 2, &[end]);
        conn.send(sock, 2, &[stream(id, response, false)]);
    } else {
        conn.send(sock, 2, &[stream(id, response, true)]);
    }
    conn.forgotten = behaviour.forgets;
    if behaviour.blocked_headers && !std::mem::replace(&mut conn.encoded, true) {
        // Encoder stream: Set Capacity 220, insert `x-a: 1`.
        let encoder = vec![0x02, 0x3f, 0xbd, 0x01, 0x43, b'x', b'-', b'a', 1, b'1'];
        conn.send(sock, 2, &[stream(3, encoder, false)]);
    }
}

#[test]
fn a_response_with_unknown_frames_and_trailers() {
    let response = Server::start(Behaviour::default()).fetch().unwrap();
    assert_eq!((response.status, &*response.body), (200, &b"over h3"[..]));
    assert!(response.headers.is_empty(), "trailers are not headers");
}

/// The header block waits for the table entry it references (it was thrown
/// away before, and the request timed out).
#[test]
fn blocked_headers_wait_for_the_encoder_stream() {
    let server = Server::start(Behaviour {
        blocked_headers: true,
        ..Behaviour::default()
    });
    let response = server.fetch().unwrap();
    assert_eq!((response.status, &*response.body), (200, &b"over h3"[..]));
    assert_eq!(response.headers, [("x-a".to_owned(), "1".to_owned())]);
}

#[test]
fn a_retry_is_followed() {
    let server = Server::start(Behaviour {
        retry: true,
        ..Behaviour::default()
    });
    assert_eq!(server.fetch().unwrap().body, b"over h3");
    assert!(server.log.lock().unwrap().retries > 0);
}

/// Connection IDs the server does not confirm end the attempt.
#[test]
fn connection_ids_are_checked_against_the_handshake() {
    for i in 0..3 {
        let mut behaviour = Behaviour {
            retry: i == 2,
            ..Behaviour::default()
        };
        behaviour.wrong_ids[i] = true;
        let error = Server::start(behaviour).fetch().err().unwrap();
        assert!(error.to_string().contains("connection IDs"), "{error}");
    }
}

fn get(url: Url) -> Request {
    Request {
        cache: CacheMode::NoStore,
        ..Request::from_browser(url, Destination::Document)
    }
}

/// Tickets are for the same profile, with and without credentials apart, and
/// go with the cookies, as do alternative services.
#[test]
fn session_tickets_identify_nobody_else() {
    let server = Server::start(Behaviour::default());
    let url = server.url("/");
    let anonymous = Request {
        credentials: lumen_common::net::Credentials::Omit,
        ..get(url.clone())
    };
    let new_profile = || {
        let fetcher = server.client(&url);
        let cookie = format!("id={}", "x".repeat(1000));
        fetcher.set_document_cookie(&Client::top(url.clone()), &cookie);
        fetcher
    };
    let ask = |fetcher: &crate::NetFetcher, request: &Request| {
        assert_eq!(fetcher.fetch(request).unwrap().body, b"over h3");
        fetcher.tcp.quic.clear();
    };
    let with_cookies = get(url.clone());
    let profile = new_profile();
    ask(&profile, &with_cookies);
    ask(&profile, &with_cookies);
    ask(&profile, &anonymous);
    ask(&profile, &anonymous);
    ask(&new_profile(), &with_cookies);
    profile.clear_cookies();
    assert!(
        profile.fetch(&with_cookies).is_err(),
        "nothing listens on TCP, and the alternative service is forgotten"
    );
    advertise(&profile, &url, server.port);
    ask(&profile, &with_cookies);
    use HandshakeKind::{Full, Resumed};
    assert_eq!(
        server.requests(),
        [
            (Full, true),
            (Resumed, true),
            (Full, false),
            (Resumed, false),
            (Full, true),
            (Full, false),
        ]
    );
}

/// A header value that would be another header is refused before it is sent,
/// as on the other protocols.
#[test]
fn header_values_are_checked() {
    let server = Server::start(Behaviour::default());
    let url = server.url("/");
    let fetcher = server.client(&url);
    let mut request = get(url);
    request.headers = vec![("Accept".into(), "x\r\nCookie: a=b".into())];
    let error = fetcher.fetch(&request).unwrap_err().to_string();
    assert!(error.contains("invalid request"), "{error}");
    assert_eq!(server.log.lock().unwrap().datagrams, 0);
    request.headers[0].1 = "x/y".into();
    assert_eq!(fetcher.fetch(&request).unwrap().body, b"over h3");
}

/// A proxy carries no UDP: with one, HTTP/3 is not tried.
#[test]
fn a_proxy_rules_out_http3() {
    let server = Server::start(Behaviour::default());
    let closed = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let proxy = ureq::Proxy::new(&format!("http://127.0.0.1:{closed}")).unwrap();
    let fetcher = crate::NetFetcher::with_tcp(fetcher().tcp, Some(proxy));
    let url = server.url("/");
    advertise(&fetcher, &url, server.port);
    assert!(fetcher.fetch(&get(url)).is_err());
    assert_eq!(server.log.lock().unwrap().datagrams, 0);
}

/// Requests to one server share a connection, also those made before it is
/// there; with and without credentials apart.
#[test]
fn requests_share_a_connection() {
    let server = Server::start(Behaviour {
        blocked_headers: true,
        ..Behaviour::default()
    });
    let url = server.url("/");
    let fetcher = server.client(&url);
    let ask = || assert_eq!(fetcher.fetch(&get(url.clone())).unwrap().body, b"over h3");
    std::thread::scope(|scope| {
        for _ in 0..5 {
            scope.spawn(ask);
        }
    });
    ask();
    assert_eq!(server.requests().len(), 6);
    assert_eq!(server.connections(), 1);
    // The server allows eight on a connection.
    ask();
    ask();
    assert_eq!(server.connections(), 1);
    ask();
    assert_eq!(server.connections(), 2);
    let anonymous = Request {
        credentials: lumen_common::net::Credentials::Omit,
        ..get(url.clone())
    };
    fetcher.fetch(&anonymous).unwrap();
    assert_eq!(server.connections(), 3);
}

#[test]
fn lost_and_reordered_packets_change_nothing() {
    let server = Server::start(Behaviour {
        lossy: true,
        ..Behaviour::default()
    });
    let url = server.url("/");
    let fetcher = server.client(&url);
    for _ in 0..3 {
        assert_eq!(fetcher.fetch(&get(url.clone())).unwrap().body, b"over h3");
    }
    assert_eq!((server.connections(), server.requests().len()), (1, 3));
}

#[test]
fn the_server_may_change_the_keys() {
    let server = Server::start(Behaviour {
        updates_keys: true,
        ..Behaviour::default()
    });
    let url = server.url("/");
    let fetcher = server.client(&url);
    for _ in 0..4 {
        assert_eq!(fetcher.fetch(&get(url.clone())).unwrap().body, b"over h3");
    }
    assert_eq!((server.connections(), server.requests().len()), (1, 4));
}

/// A request on a connection the server closes, or does not know any more,
/// is made once more on a new one.
#[test]
fn requests_survive_their_connection() {
    for behaviour in [
        Behaviour {
            closes: Some(|number| number == 1),
            ..Behaviour::default()
        },
        Behaviour {
            forgets: true,
            ..Behaviour::default()
        },
    ] {
        let server = Server::start(behaviour);
        let url = server.url("/");
        let fetcher = server.client(&url);
        for _ in 0..2 {
            assert_eq!(fetcher.fetch(&get(url.clone())).unwrap().body, b"over h3");
        }
        assert_eq!(server.connections(), 2);
    }
}

/// What HTTP/3 cannot do is done over TCP, and HTTP/3 is left alone then.
#[test]
fn http2_and_http11_take_over() {
    for alpn in [&b"h2"[..], b"http/1.1"] {
        let tcp = Url::parse(&format!(
            "https://127.0.0.1:{}/",
            answering(alpn, "over tcp")
        ))
        .unwrap();
        let ask = |fetcher: &crate::NetFetcher| fetcher.fetch(&get(tcp.clone())).unwrap().body;
        // It closes every connection but the first.
        let server = Server::start(Behaviour {
            closes: Some(|number| number > 0),
            ..Behaviour::default()
        });
        let fetcher = server.client(&tcp);
        assert_eq!(ask(&fetcher), b"over h3");
        assert_eq!(ask(&fetcher), b"over tcp");
        assert_eq!(server.requests().len(), 3, "one more try");
        assert_eq!(ask(&fetcher), b"over tcp");
        assert_eq!(server.requests().len(), 3, "none for now");
        // Nobody listens: known at once.
        let closed = {
            let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
            socket.local_addr().unwrap().port()
        };
        let started = Instant::now();
        let mut fetcher = fetcher_with(&tcp, closed);
        assert_eq!(ask(&fetcher), b"over tcp");
        assert!(started.elapsed() < Duration::from_secs(40));
        // Nobody answers.
        let silent = UdpSocket::bind("127.0.0.1:0").unwrap();
        fetcher = fetcher_with(&tcp, silent.local_addr().unwrap().port());
        fetcher.h3_timeout = Duration::from_millis(300);
        assert_eq!(ask(&fetcher), b"over tcp");
    }
}

fn fetcher_with(url: &Url, port: u16) -> crate::NetFetcher {
    let mut fetcher = fetcher();
    fetcher.h3_timeout = Duration::from_secs(100);
    advertise(&fetcher, url, port);
    fetcher
}
