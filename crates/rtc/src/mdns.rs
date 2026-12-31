//! mDNS names that stand for local addresses (draft-ietf-mmusic-mdns-ice-
//! candidates): made up for our candidates, looked up for the peer's.
//!
//! Lumen does not answer mDNS queries of other machines: that takes a socket
//! on port 5353, for which Windows would ask the user to open the firewall.
//! A peer that cannot resolve our name still finds us, because we send checks
//! to its candidates (peer-reflexive discovery). Connections inside this
//! process resolve each other's names here.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{LazyLock, Mutex, PoisonError};

use crate::wire::random_array;

static NAMES: LazyLock<Mutex<HashMap<String, IpAddr>>> = LazyLock::new(Mutex::default);

/// A name for `ip`, valid until dropped.
pub(crate) struct Name(pub String);

impl Name {
    pub fn new(ip: IpAddr) -> Name {
        let mut b: [u8; 16] = random_array();
        b[6] = b[6] & 0x0f | 0x40;
        b[8] = b[8] & 0x3f | 0x80;
        let h = u128::from_be_bytes(b);
        let name = format!(
            "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}.local",
            h >> 96,
            h >> 80 & 0xffff,
            h >> 64 & 0xffff,
            h >> 48 & 0xffff,
            h & 0xffff_ffff_ffff
        );
        NAMES
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(name.clone(), ip);
        Name(name)
    }
}

impl lumen_common::rtc::Alias for Name {
    fn as_str(&self) -> &str {
        &self.0
    }
}

impl Drop for Name {
    fn drop(&mut self) {
        NAMES
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.0);
    }
}

/// Names a candidate may carry: one label below `.local`.
pub(crate) fn is_name(name: &str) -> bool {
    name.strip_suffix(".local").is_some_and(|label| {
        !label.is_empty()
            && label.len() <= 63
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

/// Resolve `name`; blocks for about a second when nobody answers.
pub(crate) fn resolve(name: &str) -> Vec<IpAddr> {
    if let Some(ip) = NAMES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(name)
    {
        return vec![*ip];
    }
    #[cfg(windows)]
    return crate::sys::multicast_lookup(name);
    #[cfg(not(windows))]
    Vec::new()
}
