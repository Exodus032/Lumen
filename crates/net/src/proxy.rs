//! Connections for what does not go through ureq (WebSockets), tunnelled
//! through the proxy ureq uses when there is one: `CONNECT` over HTTP and
//! HTTPS proxies, SOCKS 4, 4a and 5.

use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::Instant;

use lumen_common::Url;
use lumen_rtc::Connection;
use rustls::pki_types::ServerName;
use rustls::{ClientConnection, StreamOwned};
use ureq::{Proxy, ProxyProtocol};

use crate::route::Routes;
use crate::{TIMEOUT, tcp};

/// Longest response head of a proxy.
const MAX_HEAD: usize = 16 * 1024;

/// A connection to a server, perhaps through a proxy reached over TLS.
pub(crate) enum Stream {
    Tcp(TcpStream),
    Tls(Box<StreamOwned<ClientConnection, TcpStream>>),
}

impl Stream {
    /// The socket below, for timeouts and shutdown.
    pub(crate) fn socket(&self) -> &TcpStream {
        match self {
            Stream::Tcp(sock) => sock,
            Stream::Tls(tls) => &tls.sock,
        }
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Stream::Tcp(sock) => sock.read(buf),
            Stream::Tls(tls) => tls.read(buf),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Stream::Tcp(sock) => sock.write(buf),
            Stream::Tls(tls) => tls.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Stream::Tcp(sock) => sock.flush(),
            Stream::Tls(tls) => tls.flush(),
        }
    }
}

fn dial(host: &str, port: u16) -> io::Result<TcpStream> {
    let sock = tcp::resolve(host, port)
        .and_then(|addrs| tcp::connect_tcp(&addrs))
        .map_err(|e| match e {
            ureq::Error::Io(e) => e,
            other => io::Error::other(other.to_string()),
        })?;
    let _ = sock.set_nodelay(true);
    sock.set_read_timeout(Some(TIMEOUT))?;
    sock.set_write_timeout(Some(TIMEOUT))?;
    Ok(sock)
}

/// Connect to `host` (no IPv6 brackets) and `port`, through `proxy` if there
/// is one; `tcp` knows how to speak TLS to it.
pub(crate) fn connect(
    proxy: Option<&Proxy>,
    tcp: &tcp::Tcp,
    host: &str,
    port: u16,
) -> io::Result<Stream> {
    let bypassed = |proxy: &&Proxy| {
        format!("http://{host}/")
            .parse()
            .is_ok_and(|uri| proxy.is_no_proxy(&uri))
    };
    let Some(proxy) = proxy.filter(|p| !bypassed(p)) else {
        return dial(host, port).map(Stream::Tcp);
    };
    let proxy_host = proxy.host().trim_matches(['[', ']']);
    let mut sock = dial(proxy_host, proxy.port())?;
    let resolved = if proxy.resolve_target() {
        let addrs = tcp::resolve(host, port).map_err(|e| io::Error::other(e.to_string()))?;
        addrs.first().map(SocketAddr::ip)
    } else {
        host.parse().ok()
    };
    match proxy.protocol() {
        ProxyProtocol::Http => {
            connect_http(&mut sock, proxy, host, resolved, port)?;
            Ok(Stream::Tcp(sock))
        }
        ProxyProtocol::Https => {
            let name = ServerName::try_from(proxy_host.to_owned()).map_err(io::Error::other)?;
            let tls = ClientConnection::new(tcp.proxy_config(), name).map_err(io::Error::other)?;
            let mut stream = StreamOwned::new(tls, sock);
            connect_http(&mut stream, proxy, host, resolved, port)?;
            Ok(Stream::Tls(Box::new(stream)))
        }
        ProxyProtocol::Socks4 | ProxyProtocol::Socks4A => {
            connect_socks4(&mut sock, proxy, host, resolved, port)?;
            Ok(Stream::Tcp(sock))
        }
        ProxyProtocol::Socks5 | ProxyProtocol::Socks5h => {
            connect_socks5(&mut sock, proxy, host, resolved, port)?;
            Ok(Stream::Tcp(sock))
        }
        other => Err(refused(&format!("unsupported proxy type {other}"))),
    }
}

/// The way of WebRTC where proxies are in use.
pub(crate) fn tunnel(routes: Arc<Routes>, tcp: Arc<tcp::Tcp>) -> lumen_rtc::Tunnel {
    Arc::new(move |host, port| {
        let server = match host.contains(':') {
            true => format!("https://[{host}]:{port}/"),
            false => format!("https://{host}:{port}/"),
        };
        let proxy = Url::parse(&server).ok().and_then(|s| routes.first(&s));
        Ok(match connect(proxy.as_ref(), &tcp, host, port)? {
            Stream::Tcp(socket) => Connection { socket, tls: None },
            Stream::Tls(stream) => Connection {
                socket: stream.sock,
                tls: Some(stream.conn),
            },
        })
    })
}

fn refused(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::ConnectionRefused, format!("proxy: {why}"))
}

/// The header that tells `proxy` who we are, if it wants to know.
fn login(proxy: &Proxy) -> String {
    if proxy.username().is_none() && proxy.password().is_none() {
        return String::new();
    }
    let pair = format!(
        "{}:{}",
        proxy.username().unwrap_or_default(),
        proxy.password().unwrap_or_default()
    );
    format!("Proxy-Authorization: Basic {}\r\n", base64(pair.as_bytes()))
}

/// Requests for an `http` server go to an HTTP proxy with the whole address
/// (RFC 9112 §3.2.2).
pub(crate) struct AbsoluteForm {
    /// `http://host:port`
    server: String,
    /// See [`login`].
    login: String,
    /// The next bytes start a request.
    at_start: bool,
}

impl AbsoluteForm {
    pub(crate) fn new(proxy: &Proxy, authority: &str) -> AbsoluteForm {
        AbsoluteForm {
            server: format!("http://{authority}"),
            login: login(proxy),
            at_start: true,
        }
    }

    /// Something came back: the request is over.
    pub(crate) fn answered(&mut self) {
        self.at_start = true;
    }

    /// `output` as the proxy wants it; `None`: as it is.
    pub(crate) fn rewrite(&mut self, output: &[u8]) -> Option<Vec<u8>> {
        if !std::mem::take(&mut self.at_start) {
            return None;
        }
        let target = output.iter().position(|&b| b == b' ')? + 1;
        let mut out = Vec::with_capacity(output.len() + self.server.len() + self.login.len());
        out.extend_from_slice(&output[..target]);
        out.extend_from_slice(self.server.as_bytes());
        let rest = &output[target..];
        match rest.windows(2).position(|w| w == b"\r\n") {
            Some(end) => {
                out.extend_from_slice(&rest[..end + 2]);
                out.extend_from_slice(self.login.as_bytes());
                out.extend_from_slice(&rest[end + 2..]);
            }
            None => out.extend_from_slice(rest),
        }
        Some(out)
    }
}

/// A connection to `proxy` for [`AbsoluteForm`] requests.
pub(crate) fn connect_plain(proxy: &Proxy, tcp: &tcp::Tcp) -> io::Result<Stream> {
    let host = proxy.host().trim_matches(['[', ']']);
    let sock = dial(host, proxy.port())?;
    if proxy.protocol() != ProxyProtocol::Https {
        return Ok(Stream::Tcp(sock));
    }
    let name = ServerName::try_from(host.to_owned()).map_err(io::Error::other)?;
    let tls = ClientConnection::new(tcp.proxy_config(), name).map_err(io::Error::other)?;
    Ok(Stream::Tls(Box::new(StreamOwned::new(tls, sock))))
}

/// `CONNECT` (RFC 9110 §9.3.6).
fn connect_http(
    stream: &mut (impl Read + Write),
    proxy: &Proxy,
    host: &str,
    resolved: Option<IpAddr>,
    port: u16,
) -> io::Result<()> {
    let target = match resolved {
        Some(ip) => SocketAddr::new(ip, port).to_string(),
        None => format!("{host}:{port}"),
    };
    let mut head = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n");
    head.push_str(&login(proxy));
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    stream.flush()?;

    // Byte by byte: what follows the head belongs to the server.
    let deadline = Instant::now() + TIMEOUT;
    let mut answer = Vec::new();
    while !answer.ends_with(b"\r\n\r\n") {
        if answer.len() >= MAX_HEAD || Instant::now() >= deadline {
            return Err(refused("no answer to CONNECT"));
        }
        let mut byte = [0];
        stream.read_exact(&mut byte)?;
        answer.push(byte[0]);
    }
    let line = String::from_utf8_lossy(&answer);
    let line = line.lines().next().unwrap_or_default();
    let status = line
        .strip_prefix("HTTP/1.")
        .and_then(|rest| rest.split(' ').nth(1))
        .and_then(|code| code.parse::<u16>().ok());
    match status {
        Some(200..=299) => Ok(()),
        _ => Err(refused(&format!("answered '{line}'"))),
    }
}

/// SOCKS 4, and 4a when the proxy is to resolve the name.
fn connect_socks4(
    stream: &mut (impl Read + Write),
    proxy: &Proxy,
    host: &str,
    resolved: Option<IpAddr>,
    port: u16,
) -> io::Result<()> {
    let ip = match resolved {
        Some(IpAddr::V4(ip)) => Some(ip),
        Some(IpAddr::V6(_)) => return Err(refused("SOCKS 4 has no IPv6")),
        None => None,
    };
    let mut request = vec![4, 1];
    request.extend_from_slice(&port.to_be_bytes());
    request.extend_from_slice(&ip.map_or([0, 0, 0, 1], |ip| ip.octets()));
    request.extend_from_slice(proxy.username().unwrap_or_default().as_bytes());
    request.push(0);
    if ip.is_none() {
        request.extend_from_slice(host.as_bytes());
        request.push(0);
    }
    stream.write_all(&request)?;
    let mut reply = [0; 8];
    stream.read_exact(&mut reply)?;
    match reply[1] {
        0x5a => Ok(()),
        code => Err(refused(&format!("SOCKS error {code}"))),
    }
}

/// SOCKS 5 (RFC 1928) with user name and password (RFC 1929) if configured.
fn connect_socks5(
    stream: &mut (impl Read + Write),
    proxy: &Proxy,
    host: &str,
    resolved: Option<IpAddr>,
    port: u16,
) -> io::Result<()> {
    /// `bytes` behind its length.
    fn push(out: &mut Vec<u8>, bytes: &[u8]) -> io::Result<()> {
        out.push(u8::try_from(bytes.len()).map_err(|_| refused("name too long"))?);
        out.extend_from_slice(bytes);
        Ok(())
    }
    let login = proxy.username().is_some() || proxy.password().is_some();
    stream.write_all(if login { &[5, 2, 0, 2] } else { &[5, 1, 0] })?;
    let mut choice = [0; 2];
    stream.read_exact(&mut choice)?;
    match choice[1] {
        0 => {}
        2 if login => {
            let mut request = vec![1];
            push(
                &mut request,
                proxy.username().unwrap_or_default().as_bytes(),
            )?;
            push(
                &mut request,
                proxy.password().unwrap_or_default().as_bytes(),
            )?;
            stream.write_all(&request)?;
            let mut reply = [0; 2];
            stream.read_exact(&mut reply)?;
            if reply[1] != 0 {
                return Err(refused("wrong user name or password"));
            }
        }
        _ => return Err(refused("no common SOCKS login method")),
    }
    let mut request = vec![5, 1, 0];
    match resolved {
        Some(IpAddr::V4(ip)) => {
            request.push(1);
            request.extend_from_slice(&ip.octets());
        }
        Some(IpAddr::V6(ip)) => {
            request.push(4);
            request.extend_from_slice(&ip.octets());
        }
        None => {
            request.push(3);
            push(&mut request, host.as_bytes())?;
        }
    }
    request.extend_from_slice(&port.to_be_bytes());
    stream.write_all(&request)?;
    let mut reply = [0; 4];
    stream.read_exact(&mut reply)?;
    if reply[1] != 0 {
        return Err(refused(&format!("SOCKS error {}", reply[1])));
    }
    // The bound address and port, which nobody needs.
    let len = match reply[3] {
        1 => 4,
        4 => 16,
        3 => {
            let mut len = [0];
            stream.read_exact(&mut len)?;
            usize::from(len[0])
        }
        _ => return Err(refused("bad SOCKS reply")),
    };
    stream.read_exact(&mut vec![0; len + 2])
}

fn base64(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let at = |i: usize| u32::from(chunk.get(i).copied().unwrap_or(0));
        let bits = at(0) << 16 | at(1) << 8 | at(2);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(DIGITS[(bits >> (18 - 6 * i)) as usize & 63] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::mpsc;

    #[test]
    fn base64_padding() {
        for (plain, coded) in [
            ("", ""),
            ("u", "dQ=="),
            ("u:", "dTo="),
            ("u:p", "dTpw"),
            ("user:p\u{e4}ss", "dXNlcjpww6Rzcw=="),
        ] {
            assert_eq!(base64(plain.as_bytes()), coded);
        }
    }

    /// A proxy that expects `script`'s messages, answers each, then sends
    /// "hi" for the server behind it.
    fn scripted(script: Vec<(Vec<u8>, Vec<u8>)>) -> (u16, mpsc::Receiver<Vec<Vec<u8>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut seen = Vec::new();
            for (expected, answer) in script {
                let mut got = vec![0; expected.len()];
                sock.read_exact(&mut got).unwrap();
                seen.push(got);
                sock.write_all(&answer).unwrap();
            }
            sock.write_all(b"hi").unwrap();
            let _ = tx.send(seen);
        });
        (port, rx)
    }

    /// Every kind of proxy is told the name (never resolved here), and the
    /// stream then starts with the server's first byte.
    #[test]
    fn tunnels_send_the_name_to_the_proxy() {
        let host = "server.invalid";
        let named = |mut head: Vec<u8>| {
            head.push(host.len() as u8);
            head.extend_from_slice(host.as_bytes());
            head.extend_from_slice(&[0x01, 0xbb]);
            head
        };
        let http = format!(
            "CONNECT {host}:443 HTTP/1.1\r\nHost: {host}:443\r\n\
             Proxy-Authorization: Basic dTpw\r\n\r\n"
        );
        let mut socks4 = vec![4, 1, 0x01, 0xbb, 0, 0, 0, 1, b'u', 0];
        socks4.extend_from_slice(host.as_bytes());
        socks4.push(0);
        let cases = [
            (
                "http",
                vec![(
                    http.into_bytes(),
                    b"HTTP/1.1 200 OK\r\nA: b\r\n\r\n".to_vec(),
                )],
            ),
            ("socks4a", vec![(socks4, vec![0, 0x5a, 0, 0, 0, 0, 0, 0])]),
            (
                "socks5h",
                vec![
                    (vec![5, 2, 0, 2], vec![5, 2]),
                    (vec![1, 1, b'u', 1, b'p'], vec![1, 0]),
                    (
                        named(vec![5, 1, 0, 3]),
                        vec![5, 0, 0, 3, 2, b'x', b'y', 0, 0],
                    ),
                ],
            ),
        ];
        let tcp = tcp::Tcp::new();
        for (scheme, script) in cases {
            let expected: Vec<Vec<u8>> = script.iter().map(|(e, _)| e.clone()).collect();
            let (port, seen) = scripted(script);
            let proxy = Proxy::new(&format!("{scheme}://u:p@127.0.0.1:{port}")).unwrap();
            let mut stream = connect(Some(&proxy), &tcp, host, 443).unwrap();
            let mut hi = [0; 2];
            stream.read_exact(&mut hi).unwrap();
            assert_eq!(&hi, b"hi", "{scheme}");
            assert_eq!(seen.recv().unwrap(), expected, "{scheme}");
        }
    }

    /// So do relays of WebRTC, the one thing it may use then.
    #[test]
    fn webrtc_uses_the_proxy() {
        use lumen_common::net::Fetcher;
        use lumen_common::rtc::{ChannelInit, Configuration, Event, IceServer, Shown};
        let connect = b"CONNECT relay.invalid:443 HTTP/1.1\r\nHost: relay.invalid:443\r\n\r\n";
        let refusal = b"HTTP/1.1 403 No\r\n\r\n";
        let (port, seen) = scripted(vec![(connect.to_vec(), refusal.to_vec())]);
        let proxy = Proxy::new(&format!("http://127.0.0.1:{port}")).unwrap();
        let fetcher = crate::NetFetcher::with_tcp(Arc::new(tcp::Tcp::new()), Some(proxy));
        let server = |url: &str| IceServer {
            url: url.to_owned(),
            username: String::new(),
            credential: String::new(),
        };
        let config = Configuration {
            servers: vec![
                server("stun:stun.invalid"),
                server("turns:relay.invalid:443"),
            ],
            ..Configuration::default()
        };
        let (tx, wake) = mpsc::channel();
        let waker = Arc::new(move || {
            let _ = tx.send(());
        });
        let mut peer = fetcher.rtc().unwrap().open(config, None, Some(waker));
        peer.create_channel(ChannelInit::default()).unwrap();
        peer.set_local(None, "", Shown { addresses: false })
            .unwrap();
        let mut done = false;
        while !done {
            while let Some(event) = peer.next_event() {
                assert!(!matches!(event, Event::Candidate(_)), "{event:?}");
                done |= event == Event::Gathering("complete");
            }
            let _ = wake.recv_timeout(std::time::Duration::from_millis(50));
        }
        assert_eq!(seen.recv().unwrap(), [connect.to_vec()]);
    }

    /// `new WebSocket` goes through the fetcher's proxy, names unresolved.
    #[test]
    fn websockets_use_the_proxy() {
        use lumen_common::Url;
        use lumen_common::net::{Client, Fetcher, WebSocketEvent, WebSocketRequest};
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                sock.read_exact(&mut byte).unwrap();
                head.push(byte[0]);
            }
            tx.send(String::from_utf8(head).unwrap()).unwrap();
            sock.write_all(b"HTTP/1.1 200 OK\r\n\r\n").unwrap();
            let mut ws = tungstenite::accept(sock).unwrap();
            let _ = ws.send(tungstenite::Message::Text("tunnelled".into()));
            let _ = ws.read();
        });
        let proxy = Proxy::new(&format!("http://127.0.0.1:{port}")).unwrap();
        let fetcher =
            crate::NetFetcher::with_tcp(std::sync::Arc::new(tcp::Tcp::new()), Some(proxy));
        let conn = fetcher
            .websocket(WebSocketRequest {
                url: Url::parse("ws://server.invalid/chat").unwrap(),
                protocols: Vec::new(),
                client: Client::top(Url::parse("http://server.invalid/").unwrap()),
                waker: None,
            })
            .unwrap();
        let next = || conn.events.recv_timeout(TIMEOUT * 4).unwrap();
        assert!(matches!(next(), WebSocketEvent::Open { .. }));
        let head = rx.recv().unwrap();
        assert!(
            head.starts_with("CONNECT server.invalid:80 HTTP/1.1\r\n"),
            "{head}"
        );
        assert!(matches!(next(), WebSocketEvent::Text(text) if text == "tunnelled"));
    }

    #[test]
    fn a_refusing_proxy_is_an_error() {
        let request = b"CONNECT a.invalid:80 HTTP/1.1\r\nHost: a.invalid:80\r\n\r\n";
        let (port, _seen) = scripted(vec![(
            request.to_vec(),
            b"HTTP/1.1 403 Forbidden\r\n\r\n".to_vec(),
        )]);
        let proxy = Proxy::new(&format!("http://127.0.0.1:{port}")).unwrap();
        let error = connect(Some(&proxy), &tcp::Tcp::new(), "a.invalid", 80)
            .err()
            .unwrap();
        assert!(error.to_string().contains("403"), "{error}");
    }

    /// An HTTP proxy that answers each request with its head (as the body);
    /// how many connections it had.
    fn echo() -> (u16, Arc<std::sync::atomic::AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = Arc::clone(&count);
        std::thread::spawn(move || {
            for sock in listener.incoming() {
                seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                std::thread::spawn(move || {
                    let mut sock = sock.unwrap();
                    loop {
                        let mut head = Vec::new();
                        let mut byte = [0];
                        while !head.ends_with(b"\r\n\r\n") {
                            if sock.read_exact(&mut byte).is_err() {
                                return;
                            }
                            head.push(byte[0]);
                        }
                        let text = String::from_utf8(head).unwrap();
                        let length = text.lines().find_map(|l| {
                            let (name, value) = l.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().unwrap())
                        });
                        let mut body = vec![0; length.unwrap_or(0)];
                        sock.read_exact(&mut body).unwrap();
                        let answer = text + &String::from_utf8(body).unwrap();
                        let head = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nCache-Control: no-store\r\nContent-Length: {}\r\n\r\n",
                            answer.len()
                        );
                        sock.write_all((head + &answer).as_bytes()).unwrap();
                    }
                });
            }
        });
        (port, count)
    }

    fn get(fetcher: &crate::NetFetcher, url: &str) -> lumen_common::Result<String> {
        use lumen_common::net::{Destination, Fetcher, Request};
        let request = Request::from_browser(Url::parse(url).unwrap(), Destination::Document);
        fetcher
            .fetch(&request)
            .map(|r| String::from_utf8(r.body).unwrap())
    }

    #[test]
    fn plain_requests_go_to_the_proxy_with_the_whole_address() {
        let (port, connections) = echo();
        let routes = Routes::fixed(&format!("http://u:p@127.0.0.1:{port}"), "").unwrap();
        let fetcher = crate::NetFetcher::with_tcp(Arc::new(tcp::Tcp::new()), routes);
        for path in ["/x?y=1", "/second"] {
            let got = get(&fetcher, &format!("http://a.invalid{path}")).unwrap();
            let expected = format!(
                "GET http://a.invalid{path} HTTP/1.1\r\nProxy-Authorization: Basic dTpw\r\n"
            );
            assert!(got.starts_with(&expected), "{got}");
            assert!(got.to_ascii_lowercase().contains("\r\nhost: a.invalid\r\n"));
        }
        assert_eq!(connections.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn a_setup_script_names_proxies_and_dead_ones_are_passed_over() {
        use lumen_common::proxy_script::ProxyScript;
        struct Fixed(String);
        impl ProxyScript for Fixed {
            fn find(&self, _: &str, host: &str) -> Option<String> {
                Some(self.0.replace("HOST", host))
            }
        }
        let (port, _) = echo();
        let dead = {
            let free = TcpListener::bind("127.0.0.1:0").unwrap();
            free.local_addr().unwrap().port()
        };
        let file = std::env::temp_dir().join(format!("lumen-pac-{}.pac", std::process::id()));
        std::fs::write(
            &file,
            format!("PROXY 127.0.0.1:{dead}; PROXY 127.0.0.1:{port}"),
        )
        .unwrap();
        let routes = Routes::script(Url::from_file_path(&file).unwrap(), |source| {
            Some(Arc::new(Fixed(source.to_owned())))
        });
        let fetcher = crate::NetFetcher::with_tcp(Arc::new(tcp::Tcp::new()), routes);
        assert!(
            get(&fetcher, "http://b.invalid/z")
                .unwrap()
                .starts_with("GET http://b.invalid/z HTTP/1.1\r\n")
        );
        // The dead one is tried last from now on.
        let first = fetcher
            .routes
            .first(&Url::parse("http://c.invalid/").unwrap());
        assert_eq!(first.unwrap().port(), port);
        let _ = std::fs::remove_file(&file);
    }
}
