//! STUN messages (RFC 8489) with the attributes of ICE (RFC 8445) and TURN
//! (RFC 8656).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use ring::hmac;

use crate::hash::crc32;
use crate::wire::{Reader, put16, put32, random_array};

const COOKIE: u32 = 0x2112_A442;
const HEADER: usize = 20;
/// Attributes a message may have (real ones have about ten).
const MAX_ATTRS: usize = 32;

pub(crate) type TxId = [u8; 12];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Class {
    Request,
    Indication,
    Success,
    Error,
}

/// Methods (RFC 8489 §18.2, RFC 8656 §17).
pub(crate) const BINDING: u16 = 0x001;
pub(crate) const ALLOCATE: u16 = 0x003;
pub(crate) const REFRESH: u16 = 0x004;
pub(crate) const SEND: u16 = 0x006;
pub(crate) const DATA: u16 = 0x007;
pub(crate) const CREATE_PERMISSION: u16 = 0x008;
pub(crate) const CHANNEL_BIND: u16 = 0x009;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Attr<'a> {
    Username(&'a [u8]),
    Error(u16, &'a [u8]),
    Realm(&'a [u8]),
    Nonce(&'a [u8]),
    XorMapped(SocketAddr),
    Mapped(SocketAddr),
    Channel(u16),
    Lifetime(u32),
    XorPeer(SocketAddr),
    Data(&'a [u8]),
    XorRelayed(SocketAddr),
    /// REQUESTED-TRANSPORT; 17 is UDP.
    Transport(u8),
    /// REQUESTED-ADDRESS-FAMILY; 2 is IPv6.
    Family(u8),
    Priority(u32),
    UseCandidate,
    Controlled(u64),
    Controlling(u64),
}

/// A checked message, borrowing the datagram.
#[derive(Debug)]
pub(crate) struct Message<'a> {
    pub class: Class,
    pub method: u16,
    pub tx: TxId,
    attrs: Vec<Attr<'a>>,
    raw: &'a [u8],
    /// Offset of the MESSAGE-INTEGRITY attribute.
    integrity: Option<usize>,
}

/// Datagrams with these first two bits are STUN on a multiplexed port
/// (RFC 7983).
pub(crate) fn is_stun(data: &[u8]) -> bool {
    data.len() >= HEADER && data[0] < 4 && data[4..8] == COOKIE.to_be_bytes()
}

fn xor_address(value: &[u8], tx: &TxId) -> Option<SocketAddr> {
    let mut r = Reader::new(value);
    let family = r.u16()? & 0xff;
    let port = r.u16()? ^ (COOKIE >> 16) as u16;
    let ip: IpAddr = match family {
        1 => Ipv4Addr::from(r.u32()? ^ COOKIE).into(),
        2 => {
            let mut b: [u8; 16] = r.array()?;
            for (b, k) in b.iter_mut().zip(COOKIE.to_be_bytes().iter().chain(tx)) {
                *b ^= k;
            }
            Ipv6Addr::from(b).into()
        }
        _ => return None,
    };
    Some(SocketAddr::new(ip, port))
}

fn plain_address(value: &[u8]) -> Option<SocketAddr> {
    let mut r = Reader::new(value);
    let family = r.u16()? & 0xff;
    let port = r.u16()?;
    let ip: IpAddr = match family {
        1 => Ipv4Addr::from(r.u32()?).into(),
        2 => Ipv6Addr::from(r.array::<16>()?).into(),
        _ => return None,
    };
    Some(SocketAddr::new(ip, port))
}

impl<'a> Message<'a> {
    /// `None` for anything that is not one whole, well-formed message with a
    /// right fingerprint (if it has one).
    pub fn parse(raw: &'a [u8]) -> Option<Message<'a>> {
        if !is_stun(raw) || !raw.len().is_multiple_of(4) {
            return None;
        }
        let mut r = Reader::new(raw);
        let kind = r.u16()?;
        if usize::from(r.u16()?) != raw.len() - HEADER {
            return None;
        }
        r.u32()?;
        let tx: TxId = r.array()?;
        let class = match (kind >> 4 & 1) | (kind >> 7 & 2) {
            0 => Class::Request,
            1 => Class::Indication,
            2 => Class::Success,
            _ => Class::Error,
        };
        let method = (kind & 0xf) | (kind >> 1 & 0x70) | (kind >> 2 & 0xf80);
        let mut attrs = Vec::new();
        let mut integrity = None;
        while !r.is_empty() {
            let at = raw.len() - r.len();
            let kind = r.u16()?;
            let value = r.vec16()?;
            r.take(value.len().wrapping_neg() & 3)?;
            if kind == 0x8028 {
                // FINGERPRINT is last.
                let sum = u32::from_be_bytes(value.try_into().ok()?);
                if !r.is_empty() || sum != crc32(&raw[..at]) ^ 0x5354_554e {
                    return None;
                }
                break;
            }
            if integrity.is_some() {
                continue; // only the fingerprint counts after the integrity
            }
            if attrs.len() == MAX_ATTRS {
                return None;
            }
            let int32 = || value.try_into().ok().map(u32::from_be_bytes);
            let int64 = || value.try_into().ok().map(u64::from_be_bytes);
            attrs.push(match kind {
                0x0001 => Attr::Mapped(plain_address(value)?),
                0x0006 => Attr::Username(value),
                0x0008 => {
                    if value.len() != 20 {
                        return None;
                    }
                    integrity = Some(at);
                    continue;
                }
                0x0009 => {
                    let (head, reason) = value.split_at_checked(4)?;
                    let code = u16::from(head[2] & 7) * 100 + u16::from(head[3] % 100);
                    Attr::Error(code, reason)
                }
                0x000c => Attr::Channel((int32()? >> 16) as u16),
                0x000d => Attr::Lifetime(int32()?),
                0x0012 => Attr::XorPeer(xor_address(value, &tx)?),
                0x0013 => Attr::Data(value),
                0x0014 => Attr::Realm(value),
                0x0015 => Attr::Nonce(value),
                0x0016 => Attr::XorRelayed(xor_address(value, &tx)?),
                0x0020 => Attr::XorMapped(xor_address(value, &tx)?),
                0x0024 => Attr::Priority(int32()?),
                0x0025 => Attr::UseCandidate,
                0x8029 => Attr::Controlled(int64()?),
                0x802a => Attr::Controlling(int64()?),
                _ => continue,
            });
        }
        Some(Message {
            class,
            method,
            tx,
            attrs,
            raw,
            integrity,
        })
    }

    pub fn find<T>(&self, pick: impl Fn(&Attr<'a>) -> Option<T>) -> Option<T> {
        self.attrs.iter().find_map(pick)
    }

    /// The message carries an integrity code made with `key`.
    pub fn verify(&self, key: &[u8]) -> bool {
        let Some(at) = self.integrity else {
            return false;
        };
        let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, key);
        // The code covers the message as if it ended after this attribute.
        let mut head = self.raw[..at].to_vec();
        let len = (at + 24 - HEADER) as u16;
        head[2..4].copy_from_slice(&len.to_be_bytes());
        hmac::verify(&key, &head, &self.raw[at + 4..at + 24]).is_ok()
    }

    pub fn error(&self) -> Option<(u16, &'a [u8])> {
        self.find(|a| match a {
            Attr::Error(code, reason) => Some((*code, *reason)),
            _ => None,
        })
    }

    /// The sender's address as the server saw it.
    pub fn mapped(&self) -> Option<SocketAddr> {
        self.find(|a| match a {
            Attr::XorMapped(at) => Some(*at),
            _ => None,
        })
        .or_else(|| {
            self.find(|a| match a {
                Attr::Mapped(at) => Some(*at),
                _ => None,
            })
        })
    }
}

fn put_xor(out: &mut Vec<u8>, at: SocketAddr, tx: &TxId) {
    let port = at.port() ^ (COOKIE >> 16) as u16;
    match at.ip() {
        IpAddr::V4(ip) => {
            put16(out, 1);
            put16(out, port);
            put32(out, u32::from(ip) ^ COOKIE);
        }
        IpAddr::V6(ip) => {
            put16(out, 2);
            put16(out, port);
            let key = COOKIE.to_be_bytes();
            out.extend(
                ip.octets()
                    .iter()
                    .zip(key.iter().chain(tx))
                    .map(|(a, k)| a ^ k),
            );
        }
    }
}

/// Encode a message; `key` adds MESSAGE-INTEGRITY.
pub(crate) fn encode(
    class: Class,
    method: u16,
    tx: &TxId,
    attrs: &[Attr<'_>],
    key: Option<&[u8]>,
    fingerprint: bool,
) -> Vec<u8> {
    let class = match class {
        Class::Request => 0,
        Class::Indication => 0x010,
        Class::Success => 0x100,
        Class::Error => 0x110,
    };
    let mut out = Vec::with_capacity(128);
    put16(
        &mut out,
        class | (method & 0xf) | (method & 0x70) << 1 | (method & 0xf80) << 2,
    );
    put16(&mut out, 0);
    put32(&mut out, COOKIE);
    out.extend_from_slice(tx);
    let mut value = Vec::new();
    for attr in attrs {
        value.clear();
        let kind = match *attr {
            Attr::Mapped(_) => continue, // never sent
            Attr::Username(v) => {
                value.extend_from_slice(v);
                0x0006
            }
            Attr::Error(code, reason) => {
                value.extend([0, 0, (code / 100) as u8, (code % 100) as u8]);
                value.extend_from_slice(reason);
                0x0009
            }
            Attr::Channel(n) => {
                put16(&mut value, n);
                put16(&mut value, 0);
                0x000c
            }
            Attr::Lifetime(secs) => {
                put32(&mut value, secs);
                0x000d
            }
            Attr::XorPeer(at) => {
                put_xor(&mut value, at, tx);
                0x0012
            }
            Attr::Data(v) => {
                value.extend_from_slice(v);
                0x0013
            }
            Attr::Realm(v) => {
                value.extend_from_slice(v);
                0x0014
            }
            Attr::Nonce(v) => {
                value.extend_from_slice(v);
                0x0015
            }
            Attr::XorRelayed(at) => {
                put_xor(&mut value, at, tx);
                0x0016
            }
            Attr::Transport(p) => {
                value.extend([p, 0, 0, 0]);
                0x0019
            }
            Attr::Family(f) => {
                value.extend([f, 0, 0, 0]);
                0x0017
            }
            Attr::XorMapped(at) => {
                put_xor(&mut value, at, tx);
                0x0020
            }
            Attr::Priority(p) => {
                put32(&mut value, p);
                0x0024
            }
            Attr::UseCandidate => 0x0025,
            Attr::Controlled(t) => {
                value.extend(t.to_be_bytes());
                0x8029
            }
            Attr::Controlling(t) => {
                value.extend(t.to_be_bytes());
                0x802a
            }
        };
        put_attr(&mut out, kind, &value);
    }
    let set_len = |out: &mut Vec<u8>, extra: usize| {
        let len = (out.len() + extra - HEADER) as u16;
        out[2..4].copy_from_slice(&len.to_be_bytes());
    };
    if let Some(key) = key {
        set_len(&mut out, 24);
        let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, key);
        let tag = hmac::sign(&key, &out);
        put_attr(&mut out, 0x0008, tag.as_ref());
    }
    if fingerprint {
        set_len(&mut out, 8);
        let sum = crc32(&out) ^ 0x5354_554e;
        put_attr(&mut out, 0x8028, &sum.to_be_bytes());
    }
    set_len(&mut out, 0);
    out
}

fn put_attr(out: &mut Vec<u8>, kind: u16, value: &[u8]) {
    put16(out, kind);
    put16(out, value.len() as u16);
    out.extend_from_slice(value);
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
}

pub(crate) fn new_tx() -> TxId {
    random_array()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The request of RFC 5769 §2.1.
    const SAMPLE: &[u8] = b"\x00\x01\x00\x58\x21\x12\xa4\x42\xb7\xe7\xa7\x01\xbc\x34\xd6\x86\
        \xfa\x87\xdf\xae\x80\x22\x00\x10STUN test client\x00\x24\x00\x04\x6e\x00\x01\xff\
        \x80\x29\x00\x08\x93\x2f\xf9\xb1\x51\x26\x3b\x36\x00\x06\x00\x09\
        \x65\x76\x74\x6a\x3a\x68\x36\x76\x59\x20\x20\x20\x00\x08\x00\x14\
        \x9a\xea\xa7\x0c\xbf\xd8\xcb\x56\x78\x1e\xf2\xb5\xb2\xd3\xf2\x49\xc1\xb5\x71\xa2\
        \x80\x28\x00\x04\xe5\x7a\x3b\xcf";

    #[test]
    fn rfc5769_sample_request() {
        let m = Message::parse(SAMPLE).unwrap();
        assert_eq!((m.class, m.method), (Class::Request, BINDING));
        assert!(m.verify(b"VOkJxbRl1RmTxUk/WvJxBt"));
        assert!(!m.verify(b"VOkJxbRl1RmTxUk/WvJxBu"));
        assert_eq!(
            m.attrs,
            [
                Attr::Priority(0x6e00_01ff),
                Attr::Controlled(0x932f_f9b1_5126_3b36),
                Attr::Username(b"evtj:h6vY"),
            ]
        );
    }

    #[test]
    fn messages_round_trip_and_damage_is_refused() {
        let v4 = "192.0.2.1:32853".parse().unwrap();
        let v6 = "[2001:db8:1234:5678:11:2233:4455:6677]:32853"
            .parse()
            .unwrap();
        let attrs = [
            Attr::XorMapped(v4),
            Attr::XorPeer(v6),
            Attr::Error(487, b"Role Conflict"),
            Attr::Data(b"abcde"),
            Attr::Channel(0x4001),
            Attr::Lifetime(600),
            Attr::UseCandidate,
        ];
        let tx = new_tx();
        let raw = encode(Class::Error, CHANNEL_BIND, &tx, &attrs, Some(b"key"), true);
        let m = Message::parse(&raw).unwrap();
        assert_eq!((m.class, m.method, m.tx), (Class::Error, CHANNEL_BIND, tx));
        assert_eq!(m.attrs, attrs);
        assert!(m.verify(b"key"));
        assert_eq!(m.mapped(), Some(v4));
        // (Damage to the fingerprint attribute itself harms nobody.)
        for i in 0..raw.len() - 8 {
            assert!(Message::parse(&raw[..i]).is_none());
            let mut bad = raw.clone();
            bad[i] ^= 0x10;
            assert!(
                Message::parse(&bad).is_none_or(|m| !m.verify(b"key")),
                "{i}"
            );
        }
    }
}
