//! STUN and TURN servers: their URLs, names and TCP/TLS connections.

use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Duration;

use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore};

use crate::Connection;
use crate::candidate::RelayProtocol;

const CONNECT: Duration = Duration::from_secs(10);
/// A relay that does not take our bytes for this long is dropped.
const WRITE: Duration = Duration::from_secs(5);

/// A parsed `stun:`, `turn:` or `turns:` URL (RFC 7064, RFC 7065).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ServerUrl {
    pub host: String,
    pub port: u16,
    /// `None`: STUN.
    pub relay: Option<RelayProtocol>,
}

impl ServerUrl {
    pub fn parse(url: &str) -> Option<ServerUrl> {
        let (scheme, rest) = url.split_once(':')?;
        let (rest, query) = rest.split_once('?').unwrap_or((rest, ""));
        let tcp = match query.to_ascii_lowercase().as_str() {
            "" => None,
            "transport=udp" => Some(false),
            "transport=tcp" => Some(true),
            _ => return None,
        };
        let (relay, port) = match (scheme.to_ascii_lowercase().as_str(), tcp) {
            ("stun", None) => (None, 3478),
            ("turn", Some(true)) => (Some(RelayProtocol::Tcp), 3478),
            ("turn", _) => (Some(RelayProtocol::Udp), 3478),
            ("turns", Some(true) | None) => (Some(RelayProtocol::Tls), 5349),
            // TURN over DTLS and STUN over TLS: like Chrome, not done.
            _ => return None,
        };
        let (host, given) = if let Some(v6) = rest.strip_prefix('[') {
            let (host, tail) = v6.split_once(']')?;
            host.parse::<std::net::Ipv6Addr>().ok()?;
            match tail.strip_prefix(':') {
                Some(p) => (host, Some(p)),
                None if tail.is_empty() => (host, None),
                None => return None,
            }
        } else {
            match rest.split_once(':') {
                Some((h, p)) => (h, Some(p)),
                None => (rest, None),
            }
        };
        let plain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b':');
        if host.is_empty() || host.len() > 253 || !host.bytes().all(plain) {
            return None;
        }
        let port = match given {
            Some(p) => p.parse().ok()?,
            None => port,
        };
        Some(ServerUrl {
            host: host.to_owned(),
            port,
            relay,
        })
    }

    /// Chrome's rule against talking to other local or system services.
    pub fn port_allowed(&self) -> bool {
        matches!(self.port, 53 | 80 | 443) || self.port >= 1024
    }

    pub fn resolve(&self) -> Vec<SocketAddr> {
        (self.host.as_str(), self.port)
            .to_socket_addrs()
            .map(|a| a.take(4).collect())
            .unwrap_or_default()
    }
}

static TLS: LazyLock<Arc<ClientConfig>> = LazyLock::new(|| {
    let roots = RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("ring supports the default protocol versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
    Arc::new(config)
});

/// The TLS sessions around a connection's data, the one next to the socket
/// first: a proxy's, then the relay's.
struct Layers(Vec<ClientConnection>);

impl Layers {
    /// What goes to the socket for `data` and whatever else is to be said.
    fn seal(&mut self, data: &[u8]) -> std::io::Result<Vec<u8>> {
        let mut data = data.to_vec();
        for tls in self.0.iter_mut().rev() {
            tls.writer().write_all(&data)?;
            data.clear();
            while tls.wants_write() {
                tls.write_tls(&mut data)?;
            }
        }
        Ok(data)
    }

    /// The data in `input` from the socket.
    fn open(&mut self, input: &[u8]) -> std::io::Result<Vec<u8>> {
        let mut data = input.to_vec();
        for tls in &mut self.0 {
            let mut plain = Vec::new();
            let mut input = &data[..];
            loop {
                let state = tls.process_new_packets().map_err(std::io::Error::other)?;
                let from = plain.len();
                plain.resize(from + state.plaintext_bytes_to_read(), 0);
                tls.reader().read_exact(&mut plain[from..])?;
                if input.is_empty() {
                    break;
                }
                // (0: the other side is done, nothing after that counts.)
                if tls.read_tls(&mut input)? == 0 {
                    break;
                }
            }
            data = plain;
        }
        Ok(data)
    }
}

/// The writing half of a relay connection.
pub(crate) struct Writer {
    socket: TcpStream,
    /// `None`: no TLS at all.
    tls: Option<Arc<Mutex<Layers>>>,
}

impl Writer {
    pub fn send(&mut self, data: &[u8]) -> std::io::Result<()> {
        match &self.tls {
            None => self.socket.write_all(data),
            Some(tls) => {
                let mut tls = tls.lock().unwrap_or_else(PoisonError::into_inner);
                let sealed = tls.seal(data)?;
                // (Under the lock: records go out in their order.)
                self.socket.write_all(&sealed)
            }
        }
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        // Wakes the reader.
        let _ = self.socket.shutdown(std::net::Shutdown::Both);
    }
}

/// Connect to the first of `addrs` that answers.
pub(crate) fn connect(addrs: &[SocketAddr]) -> std::io::Result<Connection> {
    let mut last = std::io::Error::from(std::io::ErrorKind::HostUnreachable);
    for addr in addrs {
        match TcpStream::connect_timeout(addr, CONNECT) {
            Ok(socket) => return Ok(Connection { socket, tls: None }),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// A TLS session with `host` that has not said anything yet.
pub(crate) fn tls_to(host: &str) -> std::io::Result<ClientConnection> {
    let name = match host.parse::<IpAddr>() {
        Ok(ip) => ServerName::IpAddress(ip.into()),
        Err(_) => ServerName::try_from(host.to_owned()).map_err(std::io::Error::other)?,
    };
    ClientConnection::new(Arc::clone(&TLS), name).map_err(std::io::Error::other)
}

/// Start `tls` on the connection if there is any, hand the writer to `up`
/// and then every piece of data to `data` until either says no or the
/// connection ends.
pub(crate) fn run_stream(
    connection: Connection,
    tls: Option<ClientConnection>,
    up: impl FnOnce(SocketAddr, Writer) -> bool,
    mut data: impl FnMut(&[u8]) -> bool,
) -> std::io::Result<()> {
    let mut socket = connection.socket;
    let addr = socket.peer_addr()?;
    socket.set_nodelay(true)?;
    socket.set_write_timeout(Some(WRITE))?;
    let mut layers = Layers(connection.tls.into_iter().collect());
    let mut buf = vec![0; 16 * 1024];
    let mut early = Vec::new();
    if let Some(tls) = tls {
        layers.0.push(tls);
        socket.set_read_timeout(Some(CONNECT))?;
        loop {
            let hello = layers.seal(&[])?;
            socket.write_all(&hello)?;
            if !layers.0.iter().any(|tls| tls.is_handshaking()) {
                break;
            }
            let n = socket.read(&mut buf)?;
            if n == 0 {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            }
            early.extend(layers.open(&buf[..n])?);
        }
    }
    socket.set_read_timeout(None)?;
    for tls in &mut layers.0 {
        // (What is written leaves at once.)
        tls.set_buffer_limit(None);
    }
    let tls = (!layers.0.is_empty()).then(|| Arc::new(Mutex::new(layers)));
    let writer = Writer {
        socket: socket.try_clone()?,
        tls: tls.clone(),
    };
    if !up(addr, writer) {
        return Ok(());
    }
    if !early.is_empty() && !data(&early) {
        return Ok(());
    }
    loop {
        let n = socket.read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        let Some(tls) = &tls else {
            if !data(&buf[..n]) {
                return Ok(());
            }
            continue;
        };
        let plain = {
            let mut tls = tls.lock().unwrap_or_else(PoisonError::into_inner);
            let plain = tls.open(&buf[..n])?;
            let answer = tls.seal(&[])?;
            socket.write_all(&answer)?;
            plain
        };
        if !plain.is_empty() && !data(&plain) {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Takes any certificate.
    #[derive(Debug)]
    struct Anyone(rustls::crypto::CryptoProvider);

    impl rustls::client::danger::ServerCertVerifier for Anyone {
        fn verify_server_cert(
            &self,
            _: &rustls::pki_types::CertificateDer<'_>,
            _: &[rustls::pki_types::CertificateDer<'_>],
            _: &ServerName<'_>,
            _: &[u8],
            _: rustls::pki_types::UnixTime,
        ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
            Ok(rustls::client::danger::ServerCertVerified::assertion())
        }

        fn verify_tls12_signature(
            &self,
            _: &[u8],
            _: &rustls::pki_types::CertificateDer<'_>,
            _: &rustls::DigitallySignedStruct,
        ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
            Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
        }

        fn verify_tls13_signature(
            &self,
            _: &[u8],
            _: &rustls::pki_types::CertificateDer<'_>,
            _: &rustls::DigitallySignedStruct,
        ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
            Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
        }

        fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
            self.0.signature_verification_algorithms.supported_schemes()
        }
    }

    /// The relay's TLS inside the proxy's, and each alone.
    #[test]
    fn data_goes_through_every_layer_of_tls() {
        use rustls::pki_types::PrivateKeyDer;
        use rustls::{ServerConfig, ServerConnection, StreamOwned};
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let cert = crate::cert::Certificate::generate(Duration::from_secs(3600));
        let key = PrivateKeyDer::try_from(cert.pkcs8.clone()).unwrap();
        // (The server's side knows no post-quantum exchange.)
        let mut plain = (*provider).clone();
        plain.kx_groups = vec![rustls::crypto::ring::kx_group::X25519];
        let server = ServerConfig::builder_with_provider(Arc::new(plain))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert.der.clone().into()], key)
            .unwrap();
        let server = Arc::new(server);
        let client = ClientConfig::builder_with_provider(Arc::clone(&provider))
            .with_safe_default_protocol_versions()
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(Anyone((*provider).clone())))
            .with_no_client_auth();
        let client = Arc::new(client);
        for layers in 0..4 {
            let (outer, inner) = (layers & 1 != 0, layers & 2 != 0);
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let server = Arc::clone(&server);
            let echo = std::thread::spawn(move || {
                let accept = || ServerConnection::new(Arc::clone(&server)).unwrap();
                let mut stream: Box<dyn ReadWrite> = Box::new(listener.accept().unwrap().0);
                for on in [outer, inner] {
                    if on {
                        stream = Box::new(StreamOwned::new(accept(), stream));
                    }
                }
                let mut data = vec![0; 100_000];
                stream.read_exact(&mut data).unwrap();
                stream.write_all(&data).unwrap();
                stream.flush().unwrap();
                // (Until the client is done.)
                let _ = stream.read(&mut [0]);
            });
            let session = |on: bool| {
                let name = ServerName::try_from("relay.test").unwrap();
                on.then(|| ClientConnection::new(Arc::clone(&client), name).unwrap())
            };
            let mut writer = None;
            let sent: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
            let mut got = Vec::new();
            let connection = Connection {
                socket: TcpStream::connect(addr).unwrap(),
                tls: session(outer),
            };
            run_stream(
                connection,
                session(inner),
                |_, mut w| {
                    w.send(&sent[..10]).unwrap();
                    w.send(&sent[10..]).unwrap();
                    writer = Some(w);
                    true
                },
                |data| {
                    got.extend_from_slice(data);
                    got.len() < sent.len()
                },
            )
            .unwrap();
            assert!(got == sent, "outer {outer}, inner {inner}");
            drop(writer);
            echo.join().unwrap();
        }
    }

    trait ReadWrite: Read + Write + Send {}
    impl<T: Read + Write + Send> ReadWrite for T {}

    #[test]
    fn server_urls() {
        let p = |u| ServerUrl::parse(u).map(|s| (s.host, s.port, s.relay));
        assert_eq!(p("stun:a.b"), Some(("a.b".into(), 3478, None)));
        assert_eq!(
            p("TURN:1.2.3.4:80?transport=tcp"),
            Some(("1.2.3.4".into(), 80, Some(RelayProtocol::Tcp)))
        );
        assert_eq!(
            p("turns:[2001:db8::1]"),
            Some(("2001:db8::1".into(), 5349, Some(RelayProtocol::Tls)))
        );
        for bad in [
            "stun:",
            "http:x",
            "stun:a:b",
            "turn:a?transport=x",
            "stun:a b",
            "stun:[x]",
            "turn",
        ] {
            assert_eq!(p(bad), None, "{bad}");
        }
        assert!(!ServerUrl::parse("stun:a:25").unwrap().port_allowed());
        assert!(ServerUrl::parse("stun:a:443").unwrap().port_allowed());
    }
}
