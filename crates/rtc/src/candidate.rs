//! ICE candidates and their text form (RFC 8839 §5.1), written like Chrome.

use std::fmt::Write;
use std::net::{IpAddr, SocketAddr};

use ring::hmac;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Host,
    ServerReflexive,
    PeerReflexive,
    Relay,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Host => "host",
            Kind::ServerReflexive => "srflx",
            Kind::PeerReflexive => "prflx",
            Kind::Relay => "relay",
        }
    }
}

/// How a TURN client reaches its server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RelayProtocol {
    Udp,
    Tcp,
    Tls,
}

impl RelayProtocol {
    pub fn as_str(self) -> &'static str {
        match self {
            RelayProtocol::Udp => "udp",
            RelayProtocol::Tcp => "tcp",
            RelayProtocol::Tls => "tls",
        }
    }
}

/// `type preference << 24 | local preference << 8 | 256 - component`, with
/// libwebrtc's preferences.
pub(crate) fn priority(kind: Kind, ip: IpAddr, relay: Option<RelayProtocol>) -> u32 {
    let kind = match (kind, relay) {
        (Kind::Host, _) => 126,
        (Kind::PeerReflexive, _) => 110,
        (Kind::ServerReflexive, _) => 100,
        (Kind::Relay, Some(RelayProtocol::Udp) | None) => 2,
        (Kind::Relay, Some(RelayProtocol::Tcp)) => 1,
        (Kind::Relay, Some(RelayProtocol::Tls)) => 0,
    };
    let local = if ip.is_ipv4() { 30 } else { 40 };
    kind << 24 | local << 8 | 255
}

/// The same for candidates of one kind, base and protocol, within one
/// connection (RFC 8445 §5.1.1.3). `secret` is the connection's alone: the
/// page and the peer see foundations, and there are few enough addresses to
/// try them all against an open hash.
pub(crate) fn foundation(
    secret: &hmac::Key,
    kind: Kind,
    base: IpAddr,
    relay: Option<RelayProtocol>,
) -> String {
    let relay = relay.map_or("", RelayProtocol::as_str);
    let text = format!("{}{base}udp{relay}", kind.as_str());
    let tag = hmac::sign(secret, text.as_bytes());
    let short = tag.as_ref().iter().take(4);
    short.fold(0u32, |n, b| n << 8 | u32::from(*b)).to_string()
}

/// A candidate of this side as the page sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Local {
    pub kind: Kind,
    /// The address shown: an mDNS name while the page may not know it.
    pub address: String,
    pub port: u16,
    pub priority: u32,
    pub foundation: String,
    pub related: Option<(String, u16)>,
    pub relay: Option<RelayProtocol>,
    /// The STUN or TURN server it came from.
    pub url: String,
}

impl Local {
    /// The value of the `candidate` attribute, `candidate:` included.
    pub fn line(&self, ufrag: Option<&str>) -> String {
        let mut s = format!(
            "candidate:{} 1 udp {} {} {} typ {}",
            self.foundation,
            self.priority,
            self.address,
            self.port,
            self.kind.as_str()
        );
        if let Some((address, port)) = &self.related {
            let _ = write!(s, " raddr {address} rport {port}");
        }
        s.push_str(" generation 0");
        if let Some(ufrag) = ufrag {
            let _ = write!(s, " ufrag {ufrag}");
        }
        s.push_str(" network-cost 999");
        s
    }
}

/// What a remote candidate line says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Remote {
    pub foundation: String,
    pub component: u16,
    /// `false`: TCP (parsed, but never used).
    pub udp: bool,
    pub priority: u32,
    /// An IP address or a host name.
    pub address: String,
    pub port: u16,
    pub kind: &'static str,
    pub tcp_type: Option<String>,
    pub related: Option<(String, u16)>,
    pub ufrag: Option<String>,
}

impl Remote {
    /// Parse `candidate:…` or `a=candidate:…`.
    pub fn parse(line: &str) -> Option<Remote> {
        let line = line.trim();
        let line = line.strip_prefix("a=").unwrap_or(line);
        let line = line.strip_prefix("candidate:")?;
        if line.len() > 1000 {
            return None;
        }
        let mut words = line.split_ascii_whitespace();
        let foundation = words.next().filter(|f| f.len() <= 32)?.to_owned();
        let component = words.next()?.parse().ok()?;
        let udp = match words.next()?.to_ascii_lowercase().as_str() {
            "udp" => true,
            "tcp" => false,
            _ => return None,
        };
        let priority = words.next()?.parse().ok()?;
        let address = words.next().filter(|a| a.len() <= 253)?.to_owned();
        let port = words.next()?.parse().ok()?;
        if words.next()? != "typ" {
            return None;
        }
        let kind = match words.next()? {
            "host" => "host",
            "srflx" => "srflx",
            "prflx" => "prflx",
            "relay" => "relay",
            _ => return None,
        };
        let mut out = Remote {
            foundation,
            component,
            udp,
            priority,
            address,
            port,
            kind,
            tcp_type: None,
            related: None,
            ufrag: None,
        };
        let mut related = None;
        // Extensions are name and value; unknown ones are skipped.
        while let (Some(name), Some(value)) = (words.next(), words.next()) {
            match name {
                "raddr" => related = Some(value.to_owned()),
                "rport" => {
                    if let (Some(address), Ok(port)) = (related.take(), value.parse()) {
                        out.related = Some((address, port));
                    }
                }
                "tcptype" => out.tcp_type = Some(value.to_owned()),
                "ufrag" => out.ufrag = Some(value.to_owned()),
                _ => {}
            }
        }
        Some(out)
    }

    /// The address if it is one (not a name).
    pub fn socket_address(&self) -> Option<SocketAddr> {
        Some(SocketAddr::new(self.address.parse().ok()?, self.port))
    }
}

/// Addresses only hosts of the same network can have.
pub(crate) fn is_private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let o = ip.octets();
            ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || ip.is_unspecified()
                || (o[0] == 100 && o[1] & 0xc0 == 64)
        }
        IpAddr::V6(ip) => match ip.to_ipv4_mapped() {
            Some(v4) => is_private(v4.into()),
            None => {
                let first = ip.segments()[0];
                ip.is_loopback()
                    || ip.is_unspecified()
                    || first & 0xfe00 == 0xfc00
                    || first & 0xffc0 == 0xfe80
            }
        },
    }
}

/// May checks be sent there? (libwebrtc's rules: no system ports of the
/// local network, nothing that is not one host.)
pub(crate) fn may_contact(to: SocketAddr) -> bool {
    let ip = to.ip();
    let group = match ip {
        IpAddr::V4(ip) => ip.is_multicast() || ip.is_broadcast() || ip.is_unspecified(),
        IpAddr::V6(ip) => ip.is_multicast() || ip.is_unspecified(),
    };
    !group && to.port() != 0 && (to.port() >= 1024 || !is_private(ip))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chrome_candidate_lines_round_trip() {
        let ip: IpAddr = "192.168.0.53".parse().unwrap();
        assert_eq!(priority(Kind::Host, ip, None), 2_113_937_151);
        let local = Local {
            kind: Kind::ServerReflexive,
            address: "203.0.113.7".into(),
            port: 5000,
            priority: 7,
            foundation: "12".into(),
            related: Some(("0.0.0.0".into(), 0)),
            relay: None,
            url: String::new(),
        };
        let line = local.line(Some("6lt2"));
        assert_eq!(
            line,
            "candidate:12 1 udp 7 203.0.113.7 5000 typ srflx raddr 0.0.0.0 rport 0 \
             generation 0 ufrag 6lt2 network-cost 999"
        );
        let remote = Remote::parse(&line).unwrap();
        assert_eq!(remote.socket_address(), "203.0.113.7:5000".parse().ok());
        assert_eq!(remote.ufrag.as_deref(), Some("6lt2"));
        assert_eq!(remote.related, local.related);
        for bad in [
            "",
            "candidate:",
            "candidate:1 1 udp 1 1.2.3.4 99999 typ host",
            "candidate:1 1 udp 1 1.2.3.4 5 host",
            "candidate:1 1 sctp 1 1.2.3.4 5 typ host",
        ] {
            assert!(Remote::parse(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn local_services_are_not_contacted() {
        let ok = |s: &str| may_contact(s.parse().unwrap());
        assert!(ok("192.168.0.1:5000") && ok("8.8.8.8:443") && ok("[2001:db8::1]:53"));
        for bad in [
            "192.168.0.1:53",
            "127.0.0.1:80",
            "[::ffff:10.0.0.1]:25",
            "224.0.0.251:5353",
            "255.255.255.255:5000",
            "0.0.0.0:5000",
            "1.2.3.4:0",
        ] {
            assert!(!ok(bad), "{bad}");
        }
    }
}
