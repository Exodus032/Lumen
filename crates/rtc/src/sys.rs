//! The Windows calls std has no safe equivalent for (this crate's one
//! `unsafe` island).
#![allow(unsafe_code)]

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use windows_sys::Win32::NetworkManagement::Dns::{
    DNS_QUERY_BYPASS_CACHE, DNS_QUERY_MULTICAST_ONLY, DNS_RECORDW, DnsFree, DnsFreeRecordList,
    DnsQuery_W,
};

const TYPE_A: u16 = 1;
const TYPE_AAAA: u16 = 28;

/// The addresses of a `.local` name, asked for by multicast only (the
/// ordinary resolver first tries every DNS server, which takes seconds).
pub(crate) fn multicast_lookup(name: &str) -> Vec<IpAddr> {
    let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
    let mut out = Vec::new();
    for kind in [TYPE_A, TYPE_AAAA] {
        let mut records = std::ptr::null_mut();
        // SAFETY: `wide` is NUL-terminated and outlives the call; `records`
        // receives a list this function frees below.
        let status = unsafe {
            DnsQuery_W(
                wide.as_ptr(),
                kind,
                DNS_QUERY_MULTICAST_ONLY | DNS_QUERY_BYPASS_CACHE,
                std::ptr::null_mut(),
                &mut records,
                std::ptr::null_mut(),
            )
        };
        if status != 0 {
            continue;
        }
        let mut at: *const DNS_RECORDW = records.cast();
        while !at.is_null() && out.len() < 8 {
            // SAFETY: a list from a successful `DnsQuery_W` is valid until it
            // is freed, and `wType` says which union member is set.
            let record = unsafe { &*at };
            match record.wType {
                TYPE_A => {
                    // SAFETY: see above.
                    let ip = unsafe { record.Data.A.IpAddress };
                    out.push(Ipv4Addr::from(ip.to_ne_bytes()).into());
                }
                TYPE_AAAA => {
                    // SAFETY: see above; every member is plain bytes.
                    let ip = unsafe { record.Data.AAAA.Ip6Address.IP6Byte };
                    out.push(Ipv6Addr::from(ip).into());
                }
                _ => {}
            }
            at = record.pNext;
        }
        // SAFETY: `records` came from `DnsQuery_W` and is not used again.
        unsafe { DnsFree(records.cast(), DnsFreeRecordList) };
        if !out.is_empty() {
            break;
        }
    }
    out
}
