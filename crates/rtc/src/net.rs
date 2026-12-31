//! The network of this process ([`Net`]).

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use lumen_common::rtc::{Alias, Datagrams, Got, Net, StreamWriter};

use crate::{Tunnel, mdns, servers};

const SMALL_STACK: usize = 128 * 1024;

#[derive(Default)]
pub(crate) struct Own {
    /// The way through a proxy, when there is one: then nothing else is
    /// used, and nothing but relays over TCP and TLS works.
    pub tunnel: Option<Tunnel>,
}

impl Net for Own {
    fn streams_only(&self) -> bool {
        self.tunnel.is_some()
    }

    fn addresses(&self) -> Vec<IpAddr> {
        if std::env::var_os("LUMEN_RTC_LOOPBACK").is_some() {
            return vec![Ipv4Addr::LOCALHOST.into()];
        }
        // Connecting a UDP socket sends nothing; it asks for the route.
        let route = |bind: &str, to: &str| -> Option<IpAddr> {
            let s = UdpSocket::bind(bind).ok()?;
            s.connect(to).ok()?;
            let ip = s.local_addr().ok()?.ip();
            (!ip.is_unspecified() && !ip.is_loopback()).then_some(ip)
        };
        let mut out: Vec<IpAddr> = [
            route("0.0.0.0:0", "8.8.8.8:53"),
            route("[::]:0", "[2001:4860:4860::8888]:53"),
        ]
        .into_iter()
        .flatten()
        .collect();
        if out.is_empty() {
            out.push(Ipv4Addr::LOCALHOST.into());
        }
        out
    }

    fn bind(&self, at: IpAddr, got: Got) -> Option<(Box<dyn Datagrams>, u16)> {
        // Bound to every interface, like Chrome's: the candidate names
        // the default route's address, but a peer on another network
        // (beside a VPN, say) is still reached from there.
        let any: IpAddr = match at {
            _ if at.is_loopback() => at,
            IpAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
            IpAddr::V6(_) => Ipv6Addr::UNSPECIFIED.into(),
        };
        let udp = Arc::new(UdpSocket::bind((any, 0)).ok()?);
        let port = udp.local_addr().ok()?.port();
        let stop = Arc::new(AtomicBool::new(false));
        let reader = {
            let (udp, stop) = (Arc::clone(&udp), Arc::clone(&stop));
            std::thread::Builder::new()
                .name("lumen-rtc-udp".into())
                .stack_size(SMALL_STACK)
                .spawn(move || read_socket(&udp, &stop, got))
        };
        reader.ok()?;
        let local = SocketAddr::new(at, port);
        Some((Box::new(Socket { udp, local, stop }), port))
    }

    fn name(&self, at: IpAddr) -> Option<Box<dyn Alias>> {
        Some(Box::new(mdns::Name::new(at)))
    }

    fn find(&self, name: &str) -> Vec<IpAddr> {
        match mdns::is_name(name) {
            true => mdns::resolve(name),
            false => Vec::new(),
        }
    }

    fn resolve(&self, host: &str, port: u16) -> Vec<SocketAddr> {
        let mut all = lumen_common::dns::resolve(host, port).unwrap_or_default();
        all.truncate(4);
        all
    }

    fn stream(
        &self,
        (host, port): (&str, u16),
        secure: bool,
        up: &mut dyn FnMut(SocketAddr, Box<dyn StreamWriter>) -> bool,
        data: &mut dyn FnMut(&[u8]) -> bool,
    ) -> io::Result<()> {
        let connection = match &self.tunnel {
            Some(dial) => dial(host, port),
            None => servers::connect(&self.resolve(host, port)),
        }?;
        let tls = secure.then(|| servers::tls_to(host)).transpose()?;
        servers::run_stream(connection, tls, |at, w| up(at, Box::new(w)), data)
    }
}

struct Socket {
    udp: Arc<UdpSocket>,
    local: SocketAddr,
    stop: Arc<AtomicBool>,
}

impl Datagrams for Socket {
    fn send_to(&self, data: &[u8], to: SocketAddr) {
        let _ = self.udp.send_to(data, to);
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // Wakes the reader.
        let own: IpAddr = if self.local.is_ipv4() {
            Ipv4Addr::LOCALHOST.into()
        } else {
            Ipv6Addr::LOCALHOST.into()
        };
        let _ = self.udp.send_to(&[], (own, self.local.port()));
    }
}

fn read_socket(udp: &UdpSocket, stop: &AtomicBool, mut take: Got) {
    let mut buf = [0; 2048];
    let mut errors = 0;
    loop {
        let got = udp.recv_from(&mut buf);
        if stop.load(Ordering::Acquire) {
            return;
        }
        match got {
            Ok((0, _)) => {}
            Ok((n, from)) => {
                errors = 0;
                if !take(from, &buf[..n]) {
                    return;
                }
            }
            // An unreachable peer or an oversized datagram shows up here;
            // only a socket that never works again ends the thread.
            Err(_) => {
                errors += 1;
                if errors > 1000 {
                    return;
                }
                if errors > 10 {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        }
    }
}
