//! DTLS 1.2 (RFC 6347) without IO: datagrams and the time go in, datagrams
//! and events come out.
//!
//! One key exchange (ECDHE on X25519 or P-256), one cipher
//! (AES-128-GCM-SHA256) and the extended master secret when the peer knows
//! it; every WebRTC implementation has these (RFC 8827 §6.5). Both sides
//! present certificates, and the peer's must match the signalled
//! fingerprints before anything it sent is used.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ring::rand::SystemRandom;
use ring::{aead, agreement, digest, hmac};

use crate::cert::{Certificate, Fingerprint, PeerKey, certificate_matches};
use crate::wire::{Reader, put16, put24, random_array};

const ALERT: u8 = 21;
const HANDSHAKE: u8 = 22;
const APPLICATION: u8 = 23;
const CHANGE_CIPHER: u8 = 20;
const DTLS12: u16 = 0xfefd;
const DTLS10: u16 = 0xfeff;

const CLIENT_HELLO: u8 = 1;
const SERVER_HELLO: u8 = 2;
const VERIFY_REQUEST: u8 = 3;
const NEW_TICKET: u8 = 4;
const CERTIFICATE: u8 = 11;
const SERVER_KEY: u8 = 12;
const CERTIFICATE_REQUEST: u8 = 13;
const HELLO_DONE: u8 = 14;
const CERTIFICATE_VERIFY: u8 = 15;
const CLIENT_KEY: u8 = 16;
const FINISHED: u8 = 20;

const ECDHE_ECDSA_AES128: u16 = 0xc02b;
const ECDHE_RSA_AES128: u16 = 0xc02f;
const X25519: u16 = 29;
const P256: u16 = 23;
/// Signature schemes accepted from the peer.
const SCHEMES: [u16; 7] = [0x0403, 0x0503, 0x0804, 0x0401, 0x0501, 0x0601, 0x0806];

/// Largest datagram sent.
const MTU: usize = 1200;
/// Largest handshake message (a long certificate chain) and how far ahead of
/// the next expected one messages are kept.
const MAX_MESSAGE: usize = 32 * 1024;
const MAX_AHEAD: u16 = 8;
/// All messages of a handshake, both sides' (ours take a few KiB).
const MAX_TRANSCRIPT: usize = 128 * 1024;
/// How long a handshake may take from the peer's first message on. (Until
/// then the peer may still wait for our description.)
const HANDSHAKE_TIME: Duration = Duration::from_secs(30);
const FIRST_RETRY: Duration = Duration::from_millis(250);
const LAST_RETRY: Duration = Duration::from_secs(4);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    Client,
    Server,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Event {
    Connected,
    Data(Vec<u8>),
    /// The peer said goodbye.
    Closed,
    /// The handshake cannot succeed.
    Failed(&'static str),
}

/// What comes next in the handshake.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Step {
    ClientHello,
    ServerHello,
    Certificate,
    ServerKey,
    /// Also the message after an absent certificate request.
    HelloDone,
    ClientKey,
    Verify,
    Finished,
    Done,
    Dead,
}

/// A record of the current flight, encrypted anew for each transmission.
struct Item {
    epoch: u16,
    kind: u8,
    /// A whole handshake message with its header, or a small record.
    body: Vec<u8>,
}

/// A handshake message whose fragments are arriving.
struct Partial {
    kind: u8,
    data: Vec<u8>,
    /// Received byte ranges, sorted and disjoint.
    have: Vec<(usize, usize)>,
    epoch: u16,
}

struct Keys {
    write: aead::LessSafeKey,
    write_iv: [u8; 4],
    read: aead::LessSafeKey,
    read_iv: [u8; 4],
}

/// Which records of an epoch were seen (RFC 6347 §4.1.2.6).
#[derive(Default)]
struct Replay {
    /// One more than the highest number accepted.
    next: u64,
    /// Bit `i`: `next - 1 - i` was seen.
    seen: u64,
}

impl Replay {
    fn fresh(&self, seq: u64) -> bool {
        seq >= self.next
            || (self.next - 1 - seq < 64 && self.seen >> (self.next - 1 - seq) & 1 == 0)
    }

    fn mark(&mut self, seq: u64) {
        if seq >= self.next {
            let by = seq + 1 - self.next;
            self.seen = if by < 64 { self.seen << by } else { 0 } | 1;
            self.next = seq + 1;
        } else {
            self.seen |= 1 << (self.next - 1 - seq);
        }
    }
}

/// Keys for SRTP (RFC 5764 §4.2).
#[derive(Clone)]
pub(crate) struct SrtpKeys {
    pub profile: u16,
    /// Key and salt this side encrypts with.
    pub local: Vec<u8>,
    pub remote: Vec<u8>,
}

pub(crate) struct Dtls {
    role: Role,
    cert: Arc<Certificate>,
    fingerprints: Vec<Fingerprint>,
    /// SRTP profiles offered or accepted, best first; empty without media.
    srtp: &'static [u16],
    srtp_profile: Option<u16>,
    step: Step,
    transcript: Vec<u8>,
    client_random: [u8; 32],
    server_random: [u8; 32],
    cookie: Vec<u8>,
    extended: bool,
    peer_key: Option<PeerKey>,
    peer_der: Vec<u8>,
    ephemeral: Option<(u16, agreement::EphemeralPrivateKey, Vec<u8>)>,
    peer_share: Option<(u16, Vec<u8>)>,
    wants_certificate: bool,
    ticket: bool,
    master: Option<[u8; 48]>,
    keys: Option<Keys>,
    /// The next record number by epoch.
    out_seq: [u64; 2],
    replay: Replay,
    message_out: u16,
    message_in: u16,
    partial: BTreeMap<u16, Partial>,
    flight: Vec<Item>,
    retry_at: Option<Instant>,
    retry: Duration,
    sent_at: Option<Instant>,
    /// When the handshake is given up.
    deadline: Option<Instant>,
    out: VecDeque<Vec<u8>>,
    events: VecDeque<Event>,
}

fn prf(secret: &[u8], label: &[u8], seed: &[&[u8]], out: &mut [u8]) {
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret);
    let sign = |parts: &[&[u8]]| {
        let mut ctx = hmac::Context::with_key(&key);
        parts.iter().for_each(|p| ctx.update(p));
        ctx.sign()
    };
    let mut full = vec![label];
    full.extend(seed);
    let mut a = sign(&full);
    for chunk in out.chunks_mut(32) {
        let mut parts = vec![a.as_ref()];
        parts.extend(&full);
        chunk.copy_from_slice(&sign(&parts).as_ref()[..chunk.len()]);
        a = sign(&[a.as_ref()]);
    }
}

fn aes(key: &[u8]) -> aead::LessSafeKey {
    aead::LessSafeKey::new(
        aead::UnboundKey::new(&aead::AES_128_GCM, key).expect("the key has 16 bytes"),
    )
}

fn nonce(iv: &[u8; 4], explicit: [u8; 8]) -> aead::Nonce {
    let mut n = [0; 12];
    n[..4].copy_from_slice(iv);
    n[4..].copy_from_slice(&explicit);
    aead::Nonce::assume_unique_for_key(n)
}

fn aad(number: [u8; 8], kind: u8, len: usize) -> aead::Aad<[u8; 13]> {
    let mut a = [0; 13];
    a[..8].copy_from_slice(&number);
    a[8] = kind;
    a[9..11].copy_from_slice(&DTLS12.to_be_bytes());
    a[11..].copy_from_slice(&(len as u16).to_be_bytes());
    aead::Aad::from(a)
}

fn put_vec16(out: &mut Vec<u8>, body: &[u8]) {
    put16(out, body.len() as u16);
    out.extend_from_slice(body);
}

/// What a hello says beyond the fixed fields.
#[derive(Default)]
struct Extensions {
    extended: bool,
    groups: Vec<u16>,
    schemes: Vec<u16>,
    srtp: Vec<u16>,
    renegotiation: bool,
}

fn u16s(body: &[u8]) -> Vec<u16> {
    body.chunks_exact(2)
        .map(|b| u16::from_be_bytes([b[0], b[1]]))
        .collect()
}

impl Extensions {
    fn parse(mut r: Reader<'_>) -> Option<Extensions> {
        let mut out = Extensions::default();
        if r.is_empty() {
            return Some(out);
        }
        let mut list = Reader::new(r.vec16()?);
        while !list.is_empty() {
            let kind = list.u16()?;
            let mut body = Reader::new(list.vec16()?);
            match kind {
                10 => out.groups = u16s(body.vec16()?),
                13 => out.schemes = u16s(body.vec16()?),
                14 => out.srtp = u16s(body.vec16()?),
                23 => out.extended = true,
                0xff01 => out.renegotiation = true,
                _ => {}
            }
        }
        Some(out)
    }
}

type Outcome = Result<(), &'static str>;
const BROKEN: &str = "malformed handshake message";

impl Dtls {
    /// The client sends its hello at once; the server waits.
    pub fn new(
        role: Role,
        cert: Arc<Certificate>,
        fingerprints: Vec<Fingerprint>,
        srtp: &'static [u16],
        now: Instant,
    ) -> Dtls {
        let mut dtls = Dtls {
            role,
            cert,
            fingerprints,
            srtp,
            srtp_profile: None,
            step: match role {
                Role::Client => Step::ServerHello,
                Role::Server => Step::ClientHello,
            },
            transcript: Vec::new(),
            client_random: random_array(),
            server_random: random_array(),
            cookie: Vec::new(),
            extended: false,
            peer_key: None,
            peer_der: Vec::new(),
            ephemeral: None,
            peer_share: None,
            wants_certificate: false,
            ticket: false,
            master: None,
            keys: None,
            out_seq: [0; 2],
            replay: Replay::default(),
            message_out: 0,
            message_in: 0,
            partial: BTreeMap::new(),
            flight: Vec::new(),
            retry_at: None,
            retry: FIRST_RETRY,
            sent_at: None,
            deadline: None,
            out: VecDeque::new(),
            events: VecDeque::new(),
        };
        if role == Role::Client {
            dtls.client_hello();
            dtls.start_flight(now);
        }
        dtls
    }

    pub fn role(&self) -> Role {
        self.role
    }

    pub fn connected(&self) -> bool {
        self.step == Step::Done
    }

    /// The peer's certificate, once it proved to own it.
    pub fn peer_certificate(&self) -> &[u8] {
        if self.connected() {
            &self.peer_der
        } else {
            &[]
        }
    }

    pub fn poll_out(&mut self) -> Option<Vec<u8>> {
        self.out.pop_front()
    }

    pub fn poll_event(&mut self) -> Option<Event> {
        self.events.pop_front()
    }

    pub fn timeout(&self) -> Option<Instant> {
        self.retry_at.into_iter().chain(self.deadline).min()
    }

    pub fn on_timeout(&mut self, now: Instant) {
        if self.deadline.is_some_and(|at| at <= now) {
            self.fail("the handshake takes too long", None);
            return;
        }
        if self.retry_at.is_some_and(|at| at <= now) {
            self.retry = (self.retry * 2).min(LAST_RETRY);
            self.retry_at = Some(now + self.retry);
            self.send_flight(now);
        }
    }

    /// The keys both sides derive for SRTP, when a profile was agreed on.
    pub fn srtp_keys(&self) -> Option<SrtpKeys> {
        let (profile, master) = (self.srtp_profile?, self.master.as_ref()?);
        let (key, salt) = match profile {
            0x0001 => (16, 14),
            0x0007 => (16, 12),
            0x0008 => (32, 12),
            _ => return None,
        };
        let mut block = vec![0; 2 * (key + salt)];
        let seed: [&[u8]; 2] = [&self.client_random, &self.server_random];
        prf(master, b"EXTRACTOR-dtls_srtp", &seed, &mut block);
        let (keys, salts) = block.split_at(2 * key);
        let client = [&keys[..key], &salts[..salt]].concat();
        let server = [&keys[key..], &salts[salt..]].concat();
        let (local, remote) = match self.role {
            Role::Client => (client, server),
            Role::Server => (server, client),
        };
        Some(SrtpKeys {
            profile,
            local,
            remote,
        })
    }

    /// Encrypt application data; dropped before the handshake is done.
    pub fn send(&mut self, data: &[u8]) {
        if self.connected() {
            let record = self.record(1, APPLICATION, data);
            self.out.push_back(record);
        }
    }

    pub fn close(&mut self) {
        if self.connected() {
            let record = self.record(1, ALERT, &[1, 0]);
            self.out.push_back(record);
        }
        self.die();
    }

    fn die(&mut self) {
        self.step = Step::Dead;
        self.retry_at = None;
        self.deadline = None;
    }

    // ------------------------------------------------------------ records

    fn record(&mut self, epoch: u16, kind: u8, body: &[u8]) -> Vec<u8> {
        let seq = &mut self.out_seq[usize::from(epoch)];
        let number = (u64::from(epoch) << 48 | *seq).to_be_bytes();
        *seq += 1;
        let mut out = Vec::with_capacity(body.len() + 37);
        out.push(kind);
        put16(&mut out, DTLS12);
        out.extend(number);
        match &self.keys {
            Some(keys) if epoch == 1 => {
                put16(&mut out, (body.len() + 24) as u16);
                out.extend(number);
                let at = out.len();
                out.extend_from_slice(body);
                let tag = keys
                    .write
                    .seal_in_place_separate_tag(
                        nonce(&keys.write_iv, number),
                        aad(number, kind, body.len()),
                        &mut out[at..],
                    )
                    .expect("records are far below the cipher's limit");
                out.extend_from_slice(tag.as_ref());
            }
            _ => put_vec16(&mut out, body),
        }
        out
    }

    pub fn handle(&mut self, datagram: &[u8], now: Instant) {
        let mut r = Reader::new(datagram);
        while self.step != Step::Dead && !r.is_empty() {
            let header = (|| Some((r.u8()?, r.u16()?, r.array::<8>()?, r.vec16()?)))();
            // The rest of a damaged datagram is worthless.
            let Some((kind, version, number, body)) = header else {
                return;
            };
            if version >> 8 != 0xfe {
                return;
            }
            let epoch = u16::from_be_bytes([number[0], number[1]]);
            let plain;
            let body = match epoch {
                0 => body,
                1 => match self.decrypt(kind, number, body) {
                    Some(data) => {
                        plain = data;
                        &plain
                    }
                    None => continue,
                },
                _ => continue,
            };
            self.dispatch(epoch, kind, body, now);
        }
    }

    fn decrypt(&mut self, kind: u8, number: [u8; 8], body: &[u8]) -> Option<Vec<u8>> {
        let keys = self.keys.as_ref()?;
        let seq = u64::from_be_bytes(number) & 0xffff_ffff_ffff;
        let (explicit, sealed) = body.split_first_chunk::<8>()?;
        let len = sealed.len().checked_sub(16)?;
        if !self.replay.fresh(seq) {
            return None;
        }
        let mut plain = sealed.to_vec();
        keys.read
            .open_in_place(
                nonce(&keys.read_iv, *explicit),
                aad(number, kind, len),
                &mut plain,
            )
            .ok()?;
        plain.truncate(len);
        self.replay.mark(seq);
        Some(plain)
    }

    fn dispatch(&mut self, epoch: u16, kind: u8, body: &[u8], now: Instant) {
        match kind {
            HANDSHAKE => {
                let mut r = Reader::new(body);
                while !r.is_empty() && self.step != Step::Dead {
                    if self.fragment(epoch, &mut r, now).is_none() {
                        return;
                    }
                }
            }
            APPLICATION if epoch == 1 && self.connected() => {
                self.events.push_back(Event::Data(body.to_vec()));
            }
            ALERT => {
                let &[level, code] = body else { return };
                // Anyone could have sent a plaintext alert.
                if epoch == 0 && self.connected() {
                    return;
                }
                if code == 0 || self.connected() && level == 2 {
                    self.die();
                    self.events.push_back(Event::Closed);
                } else if level == 2 {
                    self.fail("the peer refused the handshake", None);
                }
            }
            _ => {}
        }
    }

    fn fail(&mut self, why: &'static str, alert: Option<u8>) {
        if let Some(code) = alert {
            let epoch = u16::from(self.keys.is_some() && self.step == Step::Done);
            let record = self.record(epoch, ALERT, &[2, code]);
            self.out.push_back(record);
        }
        self.die();
        self.events.push_back(Event::Failed(why));
    }

    // -------------------------------------------------- handshake messages

    /// One fragment; whole messages run in order.
    fn fragment(&mut self, epoch: u16, r: &mut Reader<'_>, now: Instant) -> Option<()> {
        let kind = r.u8()?;
        let len = r.u24()? as usize;
        let seq = r.u16()?;
        let from = r.u24()? as usize;
        let data = r.vec24()?;
        let to = from + data.len();
        if len > MAX_MESSAGE || to > len {
            return None;
        }
        if seq < self.message_in {
            // The peer repeats its flight because ours was lost.
            let due = self
                .sent_at
                .is_none_or(|at| now.saturating_duration_since(at) >= FIRST_RETRY / 2);
            if to == len && due && !self.flight.is_empty() {
                self.send_flight(now);
            }
            return Some(());
        }
        if self.step == Step::Done || seq - self.message_in >= MAX_AHEAD {
            return Some(());
        }
        let partial = self.partial.entry(seq).or_insert_with(|| Partial {
            kind,
            data: vec![0; len],
            have: Vec::new(),
            epoch,
        });
        if partial.kind != kind || partial.data.len() != len || partial.epoch != epoch {
            return None;
        }
        partial.data[from..to].copy_from_slice(data);
        if partial.have.len() >= 64 {
            return None; // absurdly fragmented; the peer will repeat it
        }
        partial.have.push((from, to));
        partial.have.sort_unstable();
        partial.have.dedup_by(|next, last| {
            let joined = next.0 <= last.1;
            if joined {
                last.1 = last.1.max(next.1);
            }
            joined
        });
        while let Some(partial) = self.partial.get(&self.message_in) {
            if partial.have != [(0, partial.data.len())] {
                break;
            }
            let message = self.partial.remove(&self.message_in)?;
            let seq = self.message_in;
            self.message_in += 1;
            if let Err(why) = self.message(seq, &message, now) {
                let alert = match why {
                    BROKEN => 50,
                    BAD_CERTIFICATE => 42,
                    _ => 40,
                };
                self.fail(why, Some(alert));
                break;
            }
        }
        Some(())
    }

    fn header(kind: u8, len: usize, seq: u16, from: usize, part: usize) -> [u8; 12] {
        let mut h = Vec::with_capacity(12);
        h.push(kind);
        put24(&mut h, len);
        put16(&mut h, seq);
        put24(&mut h, from);
        put24(&mut h, part);
        h.try_into().expect("the header has 12 bytes")
    }

    fn message(&mut self, seq: u16, m: &Partial, now: Instant) -> Outcome {
        // Everything before the Finished message is plaintext, and only that
        // one proves the keys.
        if (m.kind == FINISHED) != (m.epoch == 1) {
            return Err("handshake message in the wrong epoch");
        }
        self.deadline.get_or_insert(now + HANDSHAKE_TIME);
        let before = self.transcript.len();
        if before + m.data.len() > MAX_TRANSCRIPT {
            return Err("the peer's handshake is too long");
        }
        self.transcript
            .extend(Self::header(m.kind, m.data.len(), seq, 0, m.data.len()));
        self.transcript.extend_from_slice(&m.data);
        let r = Reader::new(&m.data);
        match (self.step, m.kind) {
            (Step::ClientHello, CLIENT_HELLO) => {
                self.on_client_hello(r)?;
                self.start_flight(now);
            }
            (Step::ServerHello, VERIFY_REQUEST) if self.cookie.is_empty() => {
                self.cookie = on_verify_request(r).ok_or(BROKEN)?;
                self.transcript.clear();
                self.client_hello();
                self.start_flight(now);
            }
            (Step::ServerHello, SERVER_HELLO) => self.on_server_hello(r)?,
            (Step::Certificate, CERTIFICATE) => self.on_certificate(r)?,
            (Step::ServerKey, SERVER_KEY) => self.on_server_key(&m.data)?,
            (Step::HelloDone, CERTIFICATE_REQUEST) if !self.wants_certificate => {
                on_certificate_request(r).ok_or(BROKEN)?;
                self.wants_certificate = true;
            }
            (Step::HelloDone, HELLO_DONE) => {
                self.client_flight()?;
                self.start_flight(now);
            }
            (Step::ClientKey, CLIENT_KEY) => {
                let mut r = r;
                let share = r.vec8().ok_or(BROKEN)?;
                self.agree(share)?;
                self.step = Step::Verify;
            }
            (Step::Verify, CERTIFICATE_VERIFY) => {
                let mut r = r;
                let (scheme, sig) = (|| Some((r.u16()?, r.vec16()?)))().ok_or(BROKEN)?;
                let key = self.peer_key.as_ref().ok_or(BROKEN)?;
                if !SCHEMES.contains(&scheme)
                    || !key.verify(scheme, &self.transcript[..before], sig)
                {
                    return Err("the peer's signature is wrong");
                }
                self.step = Step::Finished;
            }
            (Step::Finished, NEW_TICKET) if self.role == Role::Client && !self.ticket => {
                self.ticket = true;
            }
            (Step::Finished, FINISHED) => self.on_finished(before, &m.data, now)?,
            _ => return Err("unexpected handshake message"),
        }
        Ok(())
    }

    /// Append a handshake message to the flight and the transcript.
    fn push(&mut self, epoch: u16, kind: u8, body: &[u8]) {
        let mut whole = Vec::with_capacity(body.len() + 12);
        whole.extend(Self::header(
            kind,
            body.len(),
            self.message_out,
            0,
            body.len(),
        ));
        whole.extend_from_slice(body);
        self.message_out += 1;
        self.transcript.extend_from_slice(&whole);
        self.flight.push(Item {
            epoch,
            kind: HANDSHAKE,
            body: whole,
        });
    }

    fn start_flight(&mut self, now: Instant) {
        self.retry = FIRST_RETRY;
        // The last flight is only repeated when the peer asks for it.
        self.retry_at = (self.step != Step::Done).then(|| now + self.retry);
        self.send_flight(now);
    }

    fn send_flight(&mut self, now: Instant) {
        self.sent_at = Some(now);
        let flight = std::mem::take(&mut self.flight);
        let mut datagram: Vec<u8> = Vec::new();
        let mut put = |record: Vec<u8>, out: &mut VecDeque<Vec<u8>>| {
            if datagram.len() + record.len() > MTU {
                out.push_back(std::mem::take(&mut datagram));
            }
            datagram.extend(record);
        };
        for item in &flight {
            if item.kind != HANDSHAKE {
                let record = self.record(item.epoch, item.kind, &item.body);
                put(record, &mut self.out);
                continue;
            }
            let (head, body) = item.body.split_at(12);
            let seq = u16::from_be_bytes([head[4], head[5]]);
            let mut from = 0;
            loop {
                let part = (body.len() - from).min(MTU - 64);
                let mut piece = Self::header(head[0], body.len(), seq, from, part).to_vec();
                piece.extend_from_slice(&body[from..from + part]);
                let record = self.record(item.epoch, HANDSHAKE, &piece);
                put(record, &mut self.out);
                from += part;
                if from == body.len() {
                    break;
                }
            }
        }
        if !datagram.is_empty() {
            self.out.push_back(datagram);
        }
        self.flight = flight;
    }

    fn client_hello(&mut self) {
        let mut b = Vec::with_capacity(160);
        put16(&mut b, DTLS12);
        b.extend(self.client_random);
        b.push(0); // no session
        b.push(self.cookie.len() as u8);
        b.extend_from_slice(&self.cookie);
        put16(&mut b, 4);
        put16(&mut b, ECDHE_ECDSA_AES128);
        put16(&mut b, ECDHE_RSA_AES128);
        b.extend([1, 0]); // no compression
        let mut ext = Vec::new();
        put16(&mut ext, 23); // extended_master_secret
        put16(&mut ext, 0);
        put16(&mut ext, 0xff01); // renegotiation_info
        put_vec16(&mut ext, &[0]);
        put16(&mut ext, 10); // supported_groups
        put_vec16(&mut ext, &[0, 4, 0, X25519 as u8, 0, P256 as u8]);
        put16(&mut ext, 11); // ec_point_formats
        put_vec16(&mut ext, &[1, 0]);
        put16(&mut ext, 13); // signature_algorithms
        let mut schemes = Vec::new();
        for s in &SCHEMES[..6] {
            put16(&mut schemes, *s);
        }
        put16(&mut ext, schemes.len() as u16 + 2);
        put_vec16(&mut ext, &schemes);
        if !self.srtp.is_empty() {
            put16(&mut ext, 14); // use_srtp
            put16(&mut ext, self.srtp.len() as u16 * 2 + 3);
            put16(&mut ext, self.srtp.len() as u16 * 2);
            for p in self.srtp {
                put16(&mut ext, *p);
            }
            ext.push(0);
        }
        put_vec16(&mut b, &ext);
        self.flight.clear();
        self.push(0, CLIENT_HELLO, &b);
    }

    fn new_share(&mut self, group: u16) -> Result<Vec<u8>, &'static str> {
        const NO_KEY: &str = "no ephemeral key";
        let algorithm = if group == X25519 {
            &agreement::X25519
        } else {
            &agreement::ECDH_P256
        };
        let key = agreement::EphemeralPrivateKey::generate(algorithm, &SystemRandom::new())
            .map_err(|_| NO_KEY)?;
        let public = key
            .compute_public_key()
            .map_err(|_| NO_KEY)?
            .as_ref()
            .to_vec();
        self.ephemeral = Some((group, key, public.clone()));
        Ok(public)
    }

    fn on_client_hello(&mut self, mut r: Reader<'_>) -> Outcome {
        let (random, ciphers, ext) = (|| {
            let version = r.u16()?;
            if version > DTLS10 {
                return None;
            }
            let random = r.array::<32>()?;
            r.vec8()?; // session
            r.vec8()?; // cookie
            let ciphers = u16s(r.vec16()?);
            r.vec8()?; // compression
            Some((random, ciphers, Extensions::parse(r)?))
        })()
        .ok_or(BROKEN)?;
        self.client_random = random;
        if !ciphers.contains(&ECDHE_ECDSA_AES128) {
            return Err("no common cipher");
        }
        let group = *[X25519, P256]
            .iter()
            .find(|g| ext.groups.contains(g))
            .ok_or("no common curve")?;
        if !ext.schemes.contains(&0x0403) {
            return Err("no common signature algorithm");
        }
        self.extended = ext.extended;
        self.srtp_profile = self.srtp.iter().copied().find(|p| ext.srtp.contains(p));

        let mut b = Vec::with_capacity(96);
        put16(&mut b, DTLS12);
        b.extend(self.server_random);
        b.push(0);
        put16(&mut b, ECDHE_ECDSA_AES128);
        b.push(0);
        let mut list = Vec::new();
        if ext.extended {
            put16(&mut list, 23);
            put16(&mut list, 0);
        }
        if ext.renegotiation || ciphers.contains(&0x00ff) {
            put16(&mut list, 0xff01);
            put_vec16(&mut list, &[0]);
        }
        put16(&mut list, 11);
        put_vec16(&mut list, &[1, 0]);
        if let Some(profile) = self.srtp_profile {
            put16(&mut list, 14);
            put_vec16(&mut list, &[0, 2, (profile >> 8) as u8, profile as u8, 0]);
        }
        put_vec16(&mut b, &list);
        self.flight.clear();
        self.push(0, SERVER_HELLO, &b);
        self.push_certificate();

        let public = self.new_share(group)?;
        let mut params = vec![3];
        put16(&mut params, group);
        params.push(public.len() as u8);
        params.extend_from_slice(&public);
        let signed = [&self.client_random[..], &self.server_random, &params].concat();
        put16(&mut params, 0x0403);
        put_vec16(&mut params, &self.cert.sign(&signed));
        self.push(0, SERVER_KEY, &params);

        let mut request = vec![2, 64, 1]; // ecdsa_sign, rsa_sign
        let schemes: Vec<u8> = SCHEMES[..6].iter().flat_map(|s| s.to_be_bytes()).collect();
        put_vec16(&mut request, &schemes);
        put16(&mut request, 0);
        self.push(0, CERTIFICATE_REQUEST, &request);
        self.push(0, HELLO_DONE, &[]);
        self.step = Step::Certificate;
        Ok(())
    }

    fn push_certificate(&mut self) {
        let mut b = Vec::with_capacity(self.cert.der.len() + 6);
        put24(&mut b, self.cert.der.len() + 3);
        put24(&mut b, self.cert.der.len());
        b.extend_from_slice(&self.cert.der);
        self.push(0, CERTIFICATE, &b);
    }

    fn on_server_hello(&mut self, mut r: Reader<'_>) -> Outcome {
        let (version, random, cipher, compression, ext) = (|| {
            let version = r.u16()?;
            let random = r.array::<32>()?;
            r.vec8()?;
            Some((version, random, r.u16()?, r.u8()?, Extensions::parse(r)?))
        })()
        .ok_or(BROKEN)?;
        if version != DTLS12 {
            return Err("the peer does not speak DTLS 1.2");
        }
        if !matches!(cipher, ECDHE_ECDSA_AES128 | ECDHE_RSA_AES128) || compression != 0 {
            return Err("no common cipher");
        }
        self.server_random = random;
        self.extended = ext.extended;
        if let Some(&profile) = ext.srtp.first() {
            if ext.srtp.len() != 1 || !self.srtp.contains(&profile) {
                return Err("the peer chose an SRTP profile that was not offered");
            }
            self.srtp_profile = Some(profile);
        }
        self.step = Step::Certificate;
        Ok(())
    }

    fn on_certificate(&mut self, mut r: Reader<'_>) -> Outcome {
        let der = (|| Reader::new(r.vec24()?).vec24())().ok_or(BAD_CERTIFICATE)?;
        if !certificate_matches(der, &self.fingerprints) {
            return Err(BAD_CERTIFICATE);
        }
        self.peer_key = Some(PeerKey::from_certificate(der).ok_or(BAD_CERTIFICATE)?);
        self.peer_der = der.to_vec();
        self.step = match self.role {
            Role::Client => Step::ServerKey,
            Role::Server => Step::ClientKey,
        };
        Ok(())
    }

    fn on_server_key(&mut self, body: &[u8]) -> Outcome {
        let mut r = Reader::new(body);
        let (group, share, signed, scheme, sig) = (|| {
            if r.u8()? != 3 {
                return None;
            }
            let group = r.u16()?;
            let share = r.vec8()?;
            let signed = &body[..body.len() - r.len()];
            Some((group, share, signed, r.u16()?, r.vec16()?))
        })()
        .ok_or(BROKEN)?;
        if !matches!(group, X25519 | P256) {
            return Err("no common curve");
        }
        let signed = [&self.client_random[..], &self.server_random, signed].concat();
        let key = self.peer_key.as_ref().ok_or(BROKEN)?;
        if !SCHEMES.contains(&scheme) || !key.verify(scheme, &signed, sig) {
            return Err("the peer's signature is wrong");
        }
        self.peer_share = Some((group, share.to_vec()));
        self.step = Step::HelloDone;
        Ok(())
    }

    /// Certificate, key exchange, signature and Finished.
    fn client_flight(&mut self) -> Outcome {
        self.flight.clear();
        if self.wants_certificate {
            self.push_certificate();
        }
        let (group, share) = self.peer_share.take().ok_or(BROKEN)?;
        let public = self.new_share(group)?;
        let mut body = vec![public.len() as u8];
        body.extend_from_slice(&public);
        self.push(0, CLIENT_KEY, &body);
        self.agree(&share)?;
        if self.wants_certificate {
            let sig = self.cert.sign(&self.transcript);
            let mut body = Vec::with_capacity(sig.len() + 4);
            put16(&mut body, 0x0403);
            put_vec16(&mut body, &sig);
            self.push(0, CERTIFICATE_VERIFY, &body);
        }
        self.push_finished();
        self.step = Step::Finished;
        Ok(())
    }

    /// Derive the master secret and the record keys. The transcript ends
    /// with the client key exchange here.
    fn agree(&mut self, share: &[u8]) -> Outcome {
        let (_, key, _) = self.ephemeral.take().ok_or(BROKEN)?;
        let peer = agreement::UnparsedPublicKey::new(key.algorithm(), share);
        let mut master = [0; 48];
        agreement::agree_ephemeral(key, &peer, |secret| {
            if self.extended {
                let hash = digest::digest(&digest::SHA256, &self.transcript);
                prf(
                    secret,
                    b"extended master secret",
                    &[hash.as_ref()],
                    &mut master,
                );
            } else {
                let seed: [&[u8]; 2] = [&self.client_random, &self.server_random];
                prf(secret, b"master secret", &seed, &mut master);
            }
        })
        .map_err(|_| "the peer's key share is invalid")?;
        let mut block = [0; 40];
        let seed: [&[u8]; 2] = [&self.server_random, &self.client_random];
        prf(&master, b"key expansion", &seed, &mut block);
        let iv = |at: usize| [block[at], block[at + 1], block[at + 2], block[at + 3]];
        let client = (aes(&block[..16]), iv(32));
        let server = (aes(&block[16..32]), iv(36));
        let ((write, write_iv), (read, read_iv)) = match self.role {
            Role::Client => (client, server),
            Role::Server => (server, client),
        };
        self.keys = Some(Keys {
            write,
            write_iv,
            read,
            read_iv,
        });
        self.master = Some(master);
        Ok(())
    }

    fn verify_data(&self, client: bool, transcript: &[u8]) -> [u8; 12] {
        let label: &[u8] = if client {
            b"client finished"
        } else {
            b"server finished"
        };
        let hash = digest::digest(&digest::SHA256, transcript);
        let mut out = [0; 12];
        let master = self.master.as_ref().map_or(&[][..], |m| m);
        prf(master, label, &[hash.as_ref()], &mut out);
        out
    }

    fn push_finished(&mut self) {
        self.flight.push(Item {
            epoch: 0,
            kind: CHANGE_CIPHER,
            body: vec![1],
        });
        let data = self.verify_data(self.role == Role::Client, &self.transcript);
        self.push(1, FINISHED, &data);
    }

    fn on_finished(&mut self, before: usize, body: &[u8], now: Instant) -> Outcome {
        let want = self.verify_data(self.role == Role::Server, &self.transcript[..before]);
        // (Both values come from an authenticated record; no secret leaks.)
        if self.master.is_none() || body != want {
            return Err("the peer's handshake does not match");
        }
        self.step = Step::Done;
        self.retry_at = None;
        self.deadline = None;
        match self.role {
            Role::Client => self.flight.clear(),
            Role::Server => {
                self.flight.clear();
                self.push_finished();
                self.start_flight(now);
            }
        }
        self.transcript = Vec::new();
        self.partial.clear();
        self.events.push_back(Event::Connected);
        Ok(())
    }
}

const BAD_CERTIFICATE: &str = "the peer's certificate does not match its fingerprint";

fn on_verify_request(mut r: Reader<'_>) -> Option<Vec<u8>> {
    r.u16()?;
    r.vec8().filter(|c| !c.is_empty()).map(<[u8]>::to_vec)
}

/// Our ECDSA P-256 certificate is all there is; the peer must take it.
fn on_certificate_request(mut r: Reader<'_>) -> Option<()> {
    r.vec8()?;
    let schemes = u16s(r.vec16()?);
    r.vec16()?;
    schemes.contains(&0x0403).then_some(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::cert::DEFAULT_LIFETIME;

    /// For `crate::damaged`: the datagrams of a handshake and some data.
    pub(crate) fn datagrams() -> Vec<Vec<u8>> {
        let now = Instant::now();
        let (mut a, mut b) = pair(now);
        let mut out = Vec::new();
        loop {
            let before = out.len();
            while let Some(d) = a.poll_out() {
                b.handle(&d, now);
                out.push(d);
            }
            while let Some(d) = b.poll_out() {
                a.handle(&d, now);
                out.push(d);
            }
            if out.len() == before {
                break;
            }
        }
        a.send(b"ping");
        out.extend(a.poll_out());
        out
    }

    /// Both sides at the start get a datagram; then the server, once it has
    /// answered a good first one.
    pub(crate) fn read(datagram: &[u8]) {
        let now = Instant::now();
        let (mut a, mut b) = pair(now);
        while let Some(d) = a.poll_out() {
            b.handle(&d, now);
        }
        a.handle(datagram, now);
        b.handle(datagram, now);
        let (_, mut fresh) = pair(now);
        for _ in 0..2 {
            fresh.handle(datagram, now);
        }
        for side in [&mut a, &mut b, &mut fresh] {
            while side.poll_out().is_some() || side.poll_event().is_some() {}
        }
    }

    fn finger(c: &Certificate) -> Vec<Fingerprint> {
        vec![Fingerprint::parse(&format!("sha-256 {}", c.fingerprint())).unwrap()]
    }

    fn pair(now: Instant) -> (Dtls, Dtls) {
        static KEYS: std::sync::LazyLock<[Arc<Certificate>; 2]> =
            std::sync::LazyLock::new(|| {
                [(); 2].map(|()| Arc::new(Certificate::generate(DEFAULT_LIFETIME)))
            });
        let [a, b] = KEYS.clone();
        let (fa, fb) = (finger(&a), finger(&b));
        (
            Dtls::new(Role::Client, a, fb, &[7, 1], now),
            Dtls::new(Role::Server, b, fa, &[7, 1], now),
        )
    }

    /// Exchange datagrams, dropping those `lost` picks by number.
    fn run(a: &mut Dtls, b: &mut Dtls, now: &mut Instant, mut lost: impl FnMut(usize) -> bool) {
        let mut n = 0;
        for _ in 0..200 {
            let mut moved = false;
            while let Some(d) = a.poll_out() {
                moved = true;
                n += 1;
                assert!(d.len() <= MTU);
                if !lost(n) {
                    b.handle(&d, *now);
                }
            }
            while let Some(d) = b.poll_out() {
                moved = true;
                n += 1;
                if !lost(n) {
                    a.handle(&d, *now);
                }
            }
            if !moved {
                let Some(at) = a.timeout().into_iter().chain(b.timeout()).min() else {
                    return;
                };
                *now = at;
                a.on_timeout(at);
                b.on_timeout(at);
            }
        }
    }

    #[test]
    fn handshake_data_and_srtp_keys() {
        let mut now = Instant::now();
        let (mut a, mut b) = pair(now);
        run(&mut a, &mut b, &mut now, |_| false);
        assert_eq!(a.poll_event(), Some(Event::Connected));
        assert_eq!(b.poll_event(), Some(Event::Connected));
        let (ka, kb) = (a.srtp_keys().unwrap(), b.srtp_keys().unwrap());
        assert_eq!(
            (ka.profile, &ka.local, &ka.remote),
            (7, &kb.remote, &kb.local)
        );
        assert_ne!(ka.local, ka.remote);
        a.send(b"ping");
        let d = a.poll_out().unwrap();
        b.handle(&d, now);
        b.handle(&d, now); // a replay is dropped
        assert_eq!(b.poll_event(), Some(Event::Data(b"ping".to_vec())));
        assert_eq!(b.poll_event(), None);
        // Plaintext neither closes nor speaks on a finished connection.
        a.handle(
            &[ALERT, 0xfe, 0xfd, 0, 0, 0, 0, 0, 0, 0, 99, 0, 2, 2, 0],
            now,
        );
        a.handle(
            &[APPLICATION, 0xfe, 0xfd, 0, 0, 0, 0, 0, 0, 0, 99, 0, 1, 7],
            now,
        );
        assert_eq!(a.poll_event(), None);
        b.close();
        a.handle(&b.poll_out().unwrap(), now);
        assert_eq!(a.poll_event(), Some(Event::Closed));
    }

    #[test]
    fn every_lost_datagram_is_repaired() {
        for drop in 1..=8 {
            let mut now = Instant::now();
            let (mut a, mut b) = pair(now);
            run(&mut a, &mut b, &mut now, |n| n == drop || n % 7 == 0);
            assert!(a.connected() && b.connected(), "datagram {drop}");
        }
    }

    #[test]
    fn a_wrong_certificate_fails_the_handshake() {
        for client in [true, false] {
            let mut now = Instant::now();
            let (mut a, mut b) = pair(now);
            let other = finger(&Certificate::generate(DEFAULT_LIFETIME));
            if client {
                a.fingerprints = other;
            } else {
                b.fingerprints = other;
            }
            run(&mut a, &mut b, &mut now, |_| false);
            assert!(!a.connected() && !b.connected());
            let (x, y) = if client {
                (&mut a, &mut b)
            } else {
                (&mut b, &mut a)
            };
            assert_eq!(x.poll_event(), Some(Event::Failed(BAD_CERTIFICATE)));
            assert_eq!(
                y.poll_event(),
                Some(Event::Failed("the peer refused the handshake"))
            );
        }
    }

    /// A plaintext handshake message as a record of its own.
    fn plain(kind: u8, seq: u16, body: &[u8]) -> Vec<u8> {
        let mut d = vec![HANDSHAKE, 0xfe, 0xfd, 0, 0, 0, 0, 0, 0];
        put16(&mut d, seq);
        let head = Dtls::header(kind, body.len(), seq, 0, body.len());
        put_vec16(&mut d, &[&head, body].concat());
        d
    }

    #[test]
    fn a_peer_cannot_repeat_messages_or_stall_the_handshake() {
        // Certificate requests until the hello is done, tickets before the
        // server's Finished.
        for (step, kind, body) in [
            (
                Step::HelloDone,
                CERTIFICATE_REQUEST,
                vec![1, 64, 0, 2, 4, 3, 0, 0],
            ),
            (Step::Finished, NEW_TICKET, vec![0; 8000]),
        ] {
            let now = Instant::now();
            let (mut a, _) = pair(now);
            a.step = step;
            for seq in 0..2 {
                assert_eq!(a.poll_event(), None, "{kind}");
                a.handle(&plain(kind, seq, &body), now);
            }
            assert!(matches!(a.poll_event(), Some(Event::Failed(_))), "{kind}");
        }
        // Silence is no handshake; one that began has to end.
        let mut now = Instant::now();
        let (mut a, mut b) = pair(now);
        for _ in 0..100 {
            now += LAST_RETRY;
            a.on_timeout(now);
            b.on_timeout(now);
        }
        assert_eq!((a.poll_event(), b.poll_event()), (None, None));
        while let Some(d) = a.poll_out() {
            b.handle(&d, now);
        }
        let end = now + HANDSHAKE_TIME;
        while let Some(at) = b.timeout().filter(|at| *at <= end) {
            assert_eq!(b.poll_event(), None);
            b.on_timeout(at);
        }
        assert!(matches!(b.poll_event(), Some(Event::Failed(_))));
        assert_eq!(b.timeout(), None);
    }

    #[test]
    fn damaged_datagrams_never_panic_or_connect_wrongly() {
        for seed in 0..300u32 {
            let mut now = Instant::now();
            let (mut a, mut b) = pair(now);
            let mut x = seed.wrapping_mul(2_654_435_761) | 1;
            for _ in 0..12 {
                for turn in 0..2 {
                    let (from, to) = if turn == 0 {
                        (&mut a, &mut b)
                    } else {
                        (&mut b, &mut a)
                    };
                    while let Some(mut d) = from.poll_out() {
                        to.handle(&d[..d.len() / 2], now);
                        for _ in 0..3 {
                            x ^= x << 13;
                            x ^= x >> 17;
                            x ^= x << 5;
                            let at = x as usize % d.len();
                            d[at] ^= (x >> 24) as u8;
                        }
                        to.handle(&d, now);
                    }
                }
                now += LAST_RETRY;
                a.on_timeout(now);
                b.on_timeout(now);
            }
            if a.connected() && b.connected() {
                assert_eq!(a.master, b.master);
            }
        }
    }
}
