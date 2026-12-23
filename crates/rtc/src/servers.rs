//! STUN and TURN servers: their URLs, names and TCP/TLS connections.

use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Duration;

use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore};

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

/// The writing half of a relay connection.
pub(crate) struct Writer {
    socket: TcpStream,
    tls: Option<Arc<Mutex<ClientConnection>>>,
}

impl Writer {
    pub fn send(&mut self, data: &[u8]) -> std::io::Result<()> {
        match &self.tls {
            None => self.socket.write_all(data),
            Some(tls) => {
                let mut tls = tls.lock().unwrap_or_else(PoisonError::into_inner);
                tls.writer().write_all(data)?;
                flush(&mut tls, &mut self.socket)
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

fn flush(tls: &mut ClientConnection, socket: &mut TcpStream) -> std::io::Result<()> {
    while tls.wants_write() {
        tls.write_tls(socket)?;
    }
    Ok(())
}

/// Connect (with TLS for `host`), hand the writer to `up` and then every
/// piece of data to `data` until either says no or the connection ends.
pub(crate) fn run_stream(
    addrs: &[SocketAddr],
    host: Option<&str>,
    up: impl FnOnce(SocketAddr, Writer) -> bool,
    mut data: impl FnMut(&[u8]) -> bool,
) -> std::io::Result<()> {
    let mut last = std::io::Error::from(std::io::ErrorKind::HostUnreachable);
    let mut connected = None;
    for addr in addrs {
        match TcpStream::connect_timeout(addr, CONNECT) {
            Ok(s) => {
                connected = Some((*addr, s));
                break;
            }
            Err(e) => last = e,
        }
    }
    let Some((addr, mut socket)) = connected else {
        return Err(last);
    };
    socket.set_nodelay(true)?;
    socket.set_write_timeout(Some(WRITE))?;
    let tls = match host {
        None => None,
        Some(host) => {
            let name = match host.parse::<IpAddr>() {
                Ok(ip) => ServerName::IpAddress(ip.into()),
                Err(_) => ServerName::try_from(host.to_owned()).map_err(std::io::Error::other)?,
            };
            let mut tls =
                ClientConnection::new(Arc::clone(&TLS), name).map_err(std::io::Error::other)?;
            socket.set_read_timeout(Some(CONNECT))?;
            while tls.is_handshaking() {
                tls.complete_io(&mut socket)?;
            }
            flush(&mut tls, &mut socket)?;
            socket.set_read_timeout(None)?;
            Some(Arc::new(Mutex::new(tls)))
        }
    };
    let writer = Writer {
        socket: socket.try_clone()?,
        tls: tls.clone(),
    };
    if !up(addr, writer) {
        return Ok(());
    }
    let mut buf = vec![0; 16 * 1024];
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
        let mut input = &buf[..n];
        let mut plain = Vec::new();
        {
            let mut tls = tls.lock().unwrap_or_else(PoisonError::into_inner);
            while !input.is_empty() {
                tls.read_tls(&mut input)?;
                let state = tls.process_new_packets().map_err(std::io::Error::other)?;
                let mut part = vec![0; state.plaintext_bytes_to_read()];
                tls.reader().read_exact(&mut part)?;
                plain.append(&mut part);
            }
            flush(&mut tls, &mut socket)?;
        }
        if !plain.is_empty() && !data(&plain) {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
