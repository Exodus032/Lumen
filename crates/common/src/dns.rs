//! Looking up host names: Windows does it unless somebody else is in charge
//! (secure DNS).

use std::io;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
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

/// The addresses of `host` (a name or an address without brackets).
pub fn resolve(host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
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
