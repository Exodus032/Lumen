//! SRTP and SRTCP (RFC 3711, RFC 7714): AES-128-GCM, and AES-128 in counter
//! mode with HMAC-SHA1-80, which every WebRTC endpoint has to know.
//!
//! ring offers no plain AES, which key derivation and the older profile
//! need, so a small one is here. It is only used on the outgoing side of a
//! block cipher in counter mode; packets of the preferred profile go through
//! ring.

use std::collections::HashMap;

use ring::{aead, hmac};

use crate::dtls::SrtpKeys;

pub(crate) const GCM_128: u16 = 0x0007;
pub(crate) const CM_SHA1_80: u16 = 0x0001;
/// Offered profiles, best first.
pub(crate) const PROFILES: &[u16] = &[GCM_128, CM_SHA1_80];
/// Senders remembered per direction.
const MAX_STREAMS: usize = 256;

// --------------------------------------------------------------------- AES

const fn sbox() -> [u8; 256] {
    // Inverses in GF(2^8) by walking the powers of the generator 3.
    let mut out = [0u8; 256];
    let (mut p, mut q) = (1u8, 1u8);
    loop {
        p = p ^ (p << 1) ^ if p & 0x80 != 0 { 0x1b } else { 0 };
        q ^= q << 1;
        q ^= q << 2;
        q ^= q << 4;
        if q & 0x80 != 0 {
            q ^= 0x09;
        }
        out[p as usize] =
            q ^ q.rotate_left(1) ^ q.rotate_left(2) ^ q.rotate_left(3) ^ q.rotate_left(4) ^ 0x63;
        if p == 1 {
            break;
        }
    }
    out[0] = 0x63;
    out
}

static SBOX: [u8; 256] = sbox();

struct Aes128 {
    round: [[u8; 16]; 11],
}

impl Aes128 {
    fn new(key: &[u8; 16]) -> Aes128 {
        let mut round = [[0; 16]; 11];
        round[0] = *key;
        let mut constant = 1u8;
        for r in 1..11 {
            let last = round[r - 1];
            let mut next = last;
            for i in 0..4 {
                next[i] ^= SBOX[usize::from(last[12 + (i + 1) % 4])];
            }
            next[0] ^= constant;
            constant = constant << 1 ^ if constant & 0x80 != 0 { 0x1b } else { 0 };
            for i in 4..16 {
                next[i] ^= next[i - 4];
            }
            round[r] = next;
        }
        Aes128 { round }
    }

    fn encrypt(&self, mut s: [u8; 16]) -> [u8; 16] {
        let add = |s: &mut [u8; 16], k: &[u8; 16]| s.iter_mut().zip(k).for_each(|(s, k)| *s ^= k);
        add(&mut s, &self.round[0]);
        for r in 1..11 {
            // SubBytes and ShiftRows.
            let mut t: [u8; 16] =
                std::array::from_fn(|i| SBOX[usize::from(s[(i + 4 * (i % 4)) % 16])]);
            if r < 10 {
                for c in t.chunks_exact_mut(4) {
                    let [a0, a1, a2, a3] = [c[0], c[1], c[2], c[3]];
                    let all = a0 ^ a1 ^ a2 ^ a3;
                    let twice = |x: u8| (x << 1) ^ ((x >> 7) * 0x1b);
                    c[0] ^= all ^ twice(a0 ^ a1);
                    c[1] ^= all ^ twice(a1 ^ a2);
                    c[2] ^= all ^ twice(a2 ^ a3);
                    c[3] ^= all ^ twice(a3 ^ a0);
                }
            }
            add(&mut t, &self.round[r]);
            s = t;
        }
        s
    }

    /// XOR `data` with the key stream that starts at counter block `iv`.
    fn counter(&self, iv: [u8; 16], data: &mut [u8]) {
        let mut n = u128::from_be_bytes(iv);
        for block in data.chunks_mut(16) {
            let stream = self.encrypt(n.to_be_bytes());
            block.iter_mut().zip(stream).for_each(|(d, k)| *d ^= k);
            n = n.wrapping_add(1);
        }
    }
}

// -------------------------------------------------------------------- keys

enum Cipher {
    Gcm {
        key: aead::LessSafeKey,
        salt: [u8; 12],
    },
    Counter {
        key: Aes128,
        auth: hmac::Key,
        salt: [u8; 14],
    },
}

/// Session keys (RFC 3711 §4.3): `first` is 0 for RTP and 3 for RTCP.
fn derive(profile: u16, master: &[u8], first: u8) -> Option<Cipher> {
    let (key, salt) = master.split_first_chunk::<16>()?;
    let aes = Aes128::new(key);
    let expand = |label: u8, out: &mut [u8]| {
        let mut iv = [0; 16];
        iv[..salt.len()].copy_from_slice(salt);
        iv[7] ^= first + label;
        aes.counter(iv, out);
    };
    let mut session = [0; 16];
    expand(0, &mut session);
    match profile {
        GCM_128 if salt.len() == 12 => {
            let mut s = [0; 12];
            expand(2, &mut s);
            let key = aead::UnboundKey::new(&aead::AES_128_GCM, &session).ok()?;
            Some(Cipher::Gcm {
                key: aead::LessSafeKey::new(key),
                salt: s,
            })
        }
        CM_SHA1_80 if salt.len() == 14 => {
            let (mut s, mut a) = ([0; 14], [0; 20]);
            expand(2, &mut s);
            expand(1, &mut a);
            Some(Cipher::Counter {
                key: Aes128::new(&session),
                auth: hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, &a),
                salt: s,
            })
        }
        _ => None,
    }
}

fn gcm_nonce(salt: &[u8; 12], ssrc: u32, high: u32, low: u16) -> aead::Nonce {
    let mut n = *salt;
    let ssrc = ssrc.to_be_bytes();
    let high = high.to_be_bytes();
    let low = low.to_be_bytes();
    for i in 0..4 {
        n[2 + i] ^= ssrc[i];
        n[6 + i] ^= high[i];
    }
    n[10] ^= low[0];
    n[11] ^= low[1];
    aead::Nonce::assume_unique_for_key(n)
}

fn counter_iv(salt: &[u8; 14], ssrc: u32, index: u64) -> [u8; 16] {
    let mut iv = [0; 16];
    iv[..14].copy_from_slice(salt);
    for (v, b) in iv[4..8].iter_mut().zip(ssrc.to_be_bytes()) {
        *v ^= b;
    }
    for (v, b) in iv[6..14].iter_mut().zip(index.to_be_bytes()) {
        *v ^= b;
    }
    iv
}

/// Packets seen of one sender.
#[derive(Default)]
struct Window {
    next: u64,
    seen: u128,
}

impl Window {
    fn fresh(&self, index: u64) -> bool {
        index >= self.next
            || (self.next - 1 - index < 128 && self.seen >> (self.next - 1 - index) & 1 == 0)
    }

    fn mark(&mut self, index: u64) {
        if index >= self.next {
            let by = index + 1 - self.next;
            self.seen = if by < 128 { self.seen << by } else { 0 } | 1;
            self.next = index + 1;
        } else {
            self.seen |= 1 << (self.next - 1 - index);
        }
    }

    /// The 48-bit packet index of `seq` (RFC 3711 §3.3.1).
    fn index(&self, seq: u16) -> u64 {
        if self.next == 0 {
            return seq.into();
        }
        let last = self.next - 1;
        let near = last & !0xffff | u64::from(seq);
        if near + 0x8000 < last {
            near + 0x1_0000
        } else if near > last + 0x8000 && near >= 0x1_0000 {
            near - 0x1_0000
        } else {
            near
        }
    }
}

/// Length of the RTP header with its CSRCs and extensions.
fn header_len(p: &[u8]) -> Option<usize> {
    if p.len() < 12 || p[0] >> 6 != 2 {
        return None;
    }
    let mut len = 12 + 4 * usize::from(p[0] & 15);
    if p[0] & 0x10 != 0 {
        let words = p.get(len + 2..len + 4)?;
        len += 4 + 4 * usize::from(u16::from_be_bytes([words[0], words[1]]));
    }
    (p.len() >= len).then_some(len)
}

fn ssrc_of(p: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([p[at], p[at + 1], p[at + 2], p[at + 3]])
}

pub(crate) struct Srtp {
    out_rtp: Cipher,
    out_rtcp: Cipher,
    in_rtp: Cipher,
    in_rtcp: Cipher,
    sent: HashMap<u32, Window>,
    received: HashMap<u32, Window>,
    rtcp_sent: u32,
    rtcp_received: HashMap<u32, Window>,
}

const TAG: usize = 16;
const SHORT_TAG: usize = 10;

impl Srtp {
    pub fn new(keys: &SrtpKeys) -> Option<Srtp> {
        Some(Srtp {
            out_rtp: derive(keys.profile, &keys.local, 0)?,
            out_rtcp: derive(keys.profile, &keys.local, 3)?,
            in_rtp: derive(keys.profile, &keys.remote, 0)?,
            in_rtcp: derive(keys.profile, &keys.remote, 3)?,
            sent: HashMap::new(),
            received: HashMap::new(),
            rtcp_sent: 0,
            rtcp_received: HashMap::new(),
        })
    }

    /// Protect an RTP packet in place. Sequence numbers must not repeat,
    /// unless `again`: the very same packet once more.
    pub fn protect(&mut self, p: &mut Vec<u8>, again: bool) -> Option<()> {
        let at = header_len(p)?;
        let seq = u16::from_be_bytes([p[2], p[3]]);
        let ssrc = ssrc_of(p, 8);
        let window = self.sent.entry(ssrc).or_default();
        let index = window.index(seq);
        // The same nonce must never protect two packets.
        if window.fresh(index) == again {
            return None;
        }
        if !again {
            window.mark(index);
        }
        let roc = (index >> 16) as u32;
        match &self.out_rtp {
            Cipher::Gcm { key, salt } => {
                let (head, body) = p.split_at_mut(at);
                let nonce = gcm_nonce(salt, ssrc, roc, seq);
                let tag = key
                    .seal_in_place_separate_tag(nonce, aead::Aad::from(&*head), body)
                    .ok()?;
                p.extend_from_slice(tag.as_ref());
            }
            Cipher::Counter { key, auth, salt } => {
                key.counter(counter_iv(salt, ssrc, index), &mut p[at..]);
                let mut mac = hmac::Context::with_key(auth);
                mac.update(p);
                mac.update(&roc.to_be_bytes());
                p.extend_from_slice(&mac.sign().as_ref()[..SHORT_TAG]);
            }
        }
        Some(())
    }

    /// Check and decrypt an RTP packet.
    pub fn unprotect(&mut self, packet: &[u8]) -> Option<Vec<u8>> {
        let at = header_len(packet)?;
        let seq = u16::from_be_bytes([packet[2], packet[3]]);
        let ssrc = ssrc_of(packet, 8);
        let fresh = Window::default();
        let window = self.received.get(&ssrc).unwrap_or(&fresh);
        let index = window.index(seq);
        if !window.fresh(index) {
            return None;
        }
        let roc = (index >> 16) as u32;
        let mut p = packet.to_vec();
        match &self.in_rtp {
            Cipher::Gcm { key, salt } => {
                let len = p.len().checked_sub(TAG).filter(|n| *n >= at)?;
                let (head, body) = p.split_at_mut(at);
                let nonce = gcm_nonce(salt, ssrc, roc, seq);
                key.open_in_place(nonce, aead::Aad::from(&*head), body)
                    .ok()?;
                p.truncate(len);
            }
            Cipher::Counter { key, auth, salt } => {
                let len = p.len().checked_sub(SHORT_TAG).filter(|n| *n >= at)?;
                let mut mac = hmac::Context::with_key(auth);
                mac.update(&p[..len]);
                mac.update(&roc.to_be_bytes());
                if !same(&mac.sign().as_ref()[..SHORT_TAG], &p[len..]) {
                    return None;
                }
                p.truncate(len);
                key.counter(counter_iv(salt, ssrc, index), &mut p[at..]);
            }
        }
        if self.received.len() >= MAX_STREAMS && !self.received.contains_key(&ssrc) {
            return None;
        }
        self.received.entry(ssrc).or_default().mark(index);
        Some(p)
    }

    /// Protect a compound RTCP packet in place.
    pub fn protect_rtcp(&mut self, p: &mut Vec<u8>) -> Option<()> {
        if p.len() < 8 {
            return None;
        }
        let ssrc = ssrc_of(p, 4);
        self.rtcp_sent = (self.rtcp_sent + 1) & 0x7fff_ffff;
        let index = self.rtcp_sent;
        let word = (index | 1 << 31).to_be_bytes();
        match &self.out_rtcp {
            Cipher::Gcm { key, salt } => {
                let (head, body) = p.split_at_mut(8);
                let aad = [&*head, &word].concat();
                let nonce = gcm_nonce(salt, ssrc, index >> 16, index as u16);
                let tag = key
                    .seal_in_place_separate_tag(nonce, aead::Aad::from(&aad), body)
                    .ok()?;
                p.extend_from_slice(tag.as_ref());
                p.extend(word);
            }
            Cipher::Counter { key, auth, salt } => {
                key.counter(counter_iv(salt, ssrc, index.into()), &mut p[8..]);
                p.extend(word);
                let tag = hmac::sign(auth, p);
                p.extend_from_slice(&tag.as_ref()[..SHORT_TAG]);
            }
        }
        Some(())
    }

    pub fn unprotect_rtcp(&mut self, packet: &[u8]) -> Option<Vec<u8>> {
        if packet.len() < 8 {
            return None;
        }
        let ssrc = ssrc_of(packet, 4);
        let mut p = packet.to_vec();
        let word_at = match &self.in_rtcp {
            Cipher::Gcm { .. } => p.len() - 4,
            Cipher::Counter { .. } => p.len().checked_sub(4 + SHORT_TAG)?,
        };
        let word: [u8; 4] = p.get(word_at..word_at + 4)?.try_into().ok()?;
        let encrypted = word[0] & 0x80 != 0;
        let index = u32::from_be_bytes(word) & 0x7fff_ffff;
        let known = self.rtcp_received.get(&ssrc);
        if known.is_some_and(|w| !w.fresh(index.into())) {
            return None;
        }
        match &self.in_rtcp {
            Cipher::Gcm { key, salt } => {
                let len = word_at.checked_sub(TAG).filter(|n| *n >= 8)?;
                // (Unencrypted SRTCP is legal but no WebRTC peer sends it.)
                if !encrypted {
                    return None;
                }
                let (head, body) = p.split_at_mut(8);
                let aad = [&*head, &word].concat();
                let nonce = gcm_nonce(salt, ssrc, index >> 16, index as u16);
                key.open_in_place(nonce, aead::Aad::from(&aad), &mut body[..word_at - 8])
                    .ok()?;
                p.truncate(len);
            }
            Cipher::Counter { key, auth, salt } => {
                let tag = hmac::sign(auth, &p[..word_at + 4]);
                if word_at < 8 || !same(&tag.as_ref()[..SHORT_TAG], &p[word_at + 4..]) {
                    return None;
                }
                p.truncate(word_at);
                if encrypted {
                    key.counter(counter_iv(salt, ssrc, index.into()), &mut p[8..]);
                }
            }
        }
        if self.rtcp_received.len() >= MAX_STREAMS && known.is_none() {
            return None;
        }
        self.rtcp_received
            .entry(ssrc)
            .or_default()
            .mark(index.into());
        Some(p)
    }
}

/// Equality in time that does not depend on the content.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |d, (a, b)| d | (a ^ b)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len() / 2)
            .map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn aes_and_key_derivation_match_the_standards() {
        // FIPS 197, appendix C.1.
        let key: [u8; 16] = std::array::from_fn(|i| i as u8);
        let plain: [u8; 16] = std::array::from_fn(|i| (i * 0x11) as u8);
        assert_eq!(
            Aes128::new(&key).encrypt(plain).to_vec(),
            unhex("69c4e0d86a7b0430d8cdb78070b4c55a")
        );
        // RFC 3711, appendix B.3.
        let master = unhex("E1F97A0D3E018BE0D64FA32C06DE41390EC675AD498AFEEBB6960B3AABE6");
        let Some(Cipher::Counter { key, salt, .. }) = derive(CM_SHA1_80, &master, 0) else {
            panic!()
        };
        assert_eq!(
            key.round[0].to_vec(),
            unhex("C61E7A93744F39EE10734AFE3FF7A087")
        );
        assert_eq!(salt.to_vec(), unhex("30CBBC08863D8C85D49DB34A9AE1"));
        // RFC 3711, appendix B.2.
        let aes = Aes128::new(
            &unhex("2B7E151628AED2A6ABF7158809CF4F3C")
                .try_into()
                .unwrap(),
        );
        let salt: [u8; 14] = unhex("F0F1F2F3F4F5F6F7F8F9FAFBFCFD").try_into().unwrap();
        let mut stream = [0; 32];
        aes.counter(counter_iv(&salt, 0, 0), &mut stream);
        assert_eq!(
            stream.to_vec(),
            unhex("E03EAD0935C95E80E166B16DD92B4EB4D23513162B02D0F72A43A2FE4A5F97AB")
        );
    }

    fn pair(profile: u16) -> (Srtp, Srtp) {
        let len = if profile == GCM_128 { 28 } else { 30 };
        let a: Vec<u8> = (0..len).collect();
        let b: Vec<u8> = (100..100 + len).collect();
        let keys = |local: &[u8], remote: &[u8]| SrtpKeys {
            profile,
            local: local.to_vec(),
            remote: remote.to_vec(),
        };
        (
            Srtp::new(&keys(&a, &b)).unwrap(),
            Srtp::new(&keys(&b, &a)).unwrap(),
        )
    }

    fn packet(seq: u16) -> Vec<u8> {
        let mut p = vec![0x90, 96];
        p.extend(seq.to_be_bytes());
        p.extend([0, 0, 1, 0, 1, 2, 3, 4, 0xbe, 0xde, 0, 1, 0x10, 7, 0, 0]);
        p.extend(b"some media data that is longer than a block");
        p
    }

    #[test]
    fn packets_round_trip_over_the_rollover_and_replays_are_dropped() {
        for profile in [GCM_128, CM_SHA1_80] {
            let (mut a, mut b) = pair(profile);
            let mut late = None;
            for n in 0..70_000u32 {
                let seq = (n + 65_000) as u16;
                if n > 1200 && n % 997 != 0 {
                    continue; // (long gaps, as after loss)
                }
                let clear = packet(seq);
                let mut p = clear.clone();
                a.protect(&mut p, false).unwrap();
                assert_ne!(p[20..40], clear[20..40]);
                assert!(
                    a.protect(&mut clear.clone(), false).is_none(),
                    "reused number"
                );
                if n == 535 {
                    late = Some((p, clear)); // from before the rollover
                    continue;
                }
                assert_eq!(b.unprotect(&p).as_ref(), Some(&clear), "{n}");
                assert_eq!(b.unprotect(&p), None);
                if n == 540 {
                    let (p, clear) = late.take().unwrap();
                    assert_eq!(b.unprotect(&p), Some(clear));
                }
            }
            for i in 0..3u8 {
                let clear = [&[0x81, 201, 0, 1, 9, 9, 9, 9][..], &[i; 24]].concat();
                let mut p = clear.clone();
                a.protect_rtcp(&mut p).unwrap();
                assert_eq!(b.unprotect_rtcp(&p), Some(clear));
                assert_eq!(b.unprotect_rtcp(&p), None);
            }
        }
    }

    #[test]
    fn damaged_packets_are_refused() {
        for profile in [GCM_128, CM_SHA1_80] {
            let (mut a, mut b) = pair(profile);
            let mut p = packet(7);
            a.protect(&mut p, false).unwrap();
            let mut c = vec![0x80, 200, 0, 1, 1, 2, 3, 4, 5, 6, 7, 8];
            a.protect_rtcp(&mut c).unwrap();
            for i in 0..p.len() {
                let mut bad = p.clone();
                bad[i] ^= 1;
                assert_eq!(b.unprotect(&bad), None, "{i}");
                assert_eq!(b.unprotect(&p[..i]), None);
            }
            for i in 0..c.len() {
                let mut bad = c.clone();
                bad[i] ^= 1;
                assert_eq!(b.unprotect_rtcp(&bad), None, "{i}");
                assert_eq!(b.unprotect_rtcp(&c[..i]), None);
            }
            assert!(b.unprotect(&p).is_some() && b.unprotect_rtcp(&c).is_some());
        }
    }
}
