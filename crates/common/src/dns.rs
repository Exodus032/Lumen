//! Looking up host names: Windows does it unless somebody else is in charge
//! (secure DNS).

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::sync::{Arc, PoisonError, RwLock};

pub trait Lookup: Send + Sync {
    /// The addresses of `host`, the best first; [`not_found`]: it has none.
    fn lookup(&self, host: &str) -> io::Result<Vec<IpAddr>>;
}

static IN_CHARGE: RwLock<Option<Arc<dyn Lookup>>> = RwLock::new(None);

pub fn install(who: Option<Arc<dyn Lookup>>) {
    *IN_CHARGE.write().unwrap_or_else(PoisonError::into_inner) = who;
}

/// There is no such host (WSAHOST_NOT_FOUND).
pub fn not_found() -> io::Error {
    io::Error::from_raw_os_error(11001)
}

/// The addresses of `localhost` and the names below it: this computer,
/// whatever Windows or a name server would say (RFC 6761).
fn this_computer(host: &str, port: u16) -> Option<[SocketAddr; 2]> {
    let name = host.strip_suffix('.').unwrap_or(host).as_bytes();
    let (above, last) = name.split_at(name.len().checked_sub(b"localhost".len())?);
    let own = last.eq_ignore_ascii_case(b"localhost") && above.last().is_none_or(|c| *c == b'.');
    own.then(|| {
        [
            (Ipv4Addr::LOCALHOST, port).into(),
            (Ipv6Addr::LOCALHOST, port).into(),
        ]
    })
}

/// The addresses of `host` (a name or an address without brackets).
pub fn resolve(host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
    if let Some(own) = this_computer(host, port) {
        return Ok(own.to_vec());
    }
    let who = IN_CHARGE
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    match who {
        Some(who) if host.parse::<IpAddr>().is_err() => {
            let all = who.lookup(host)?.into_iter();
            Ok(all.map(|ip| SocketAddr::new(ip, port)).collect())
        }
        _ => system(host, port),
    }
}

/// ... as Windows knows them.
pub fn system(host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
    Ok((host, port).to_socket_addrs()?.collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (Whoever is in charge would say so if asked. No other test here looks
    /// names up.)
    #[test]
    fn nobody_is_asked_for_this_computer() {
        struct Elsewhere;
        impl Lookup for Elsewhere {
            fn lookup(&self, _: &str) -> io::Result<Vec<IpAddr>> {
                Ok(vec![IpAddr::from([192, 0, 2, 1])])
            }
        }
        install(Some(Arc::new(Elsewhere)));
        let own = ["127.0.0.1:81", "[::1]:81"].map(|a| a.parse().unwrap());
        for host in [
            "localhost",
            "localhost.",
            "LOCALHOST",
            "a.localhost",
            "a.b.LocalHost.",
        ] {
            assert_eq!(resolve(host, 81).unwrap(), own, "{host}");
        }
        for host in ["notlocalhost", "a.localhost.example", "host", "localhost.."] {
            let other = ["192.0.2.1:81".parse().unwrap()];
            assert_eq!(resolve(host, 81).unwrap(), other, "{host}");
        }
        install(None);
    }
}
