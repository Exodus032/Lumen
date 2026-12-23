//! Minimal QUIC v1 client (RFC 9000/9001/9002) for HTTP/3.
//!
//! The fetcher is blocking, so this is a synchronous single-connection client:
//! a connected UDP socket, rustls's `quic` API for the TLS handshake and
//! packet/header keys (the ring provider does the AEAD and header protection),
//! and our own packet spaces, ACK ranges, loss detection/PTO, NewReno
//! congestion control, flow control and stream reassembly. One request stream
//! per connection; no migration, no key update, no 0-RTT.
//!
//! Memory is bounded: the response body by [`BODY_LIMIT`], the send/receive
//! buffers by the advertised flow-control windows, and every queue by the
//! connection deadline.

use std::collections::BTreeMap;
use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustls::Side;
use rustls::crypto::ring::cipher_suite::TLS13_AES_128_GCM_SHA256;
use rustls::pki_types::ServerName;
use rustls::quic::{self, KeyChange, Keys};

use lumen_common::{Error, Result};

use crate::h3;

/// QUIC v1 (RFC 9000).
pub(crate) const QUIC_VERSION: u32 = 1;
/// Decoded-response size bound, shared with the HTTP/1.1 path.
pub(crate) const BODY_LIMIT: usize = 32 * 1024 * 1024;
/// Largest UDP payload this client sends. Servers' `max_udp_payload_size`
/// transport parameter is at least this in practice.
const MAX_DATAGRAM: usize = 1350;
/// A client Initial datagram must be at least 1200 bytes (RFC 9000 §14.1).
const MIN_INITIAL: usize = 1200;
/// AEAD tag length for all TLS 1.3 suites.
const TAG_LEN: usize = 16;
/// Header-protection sample length (AES-128/ChaCha20 QUIC).
const SAMPLE_LEN: usize = 16;
/// Give up after this many PTOs without progress.
const MAX_PTO_COUNT: u32 = 7;
/// How long one `recv` waits before timers are checked.
const POLL: Duration = Duration::from_millis(20);

// ------------------------------------------------------------------ varints

/// Byte length of a QUIC varint (RFC 9000 §16).
pub(crate) fn varint_len(value: u64) -> usize {
    match value {
        0..=63 => 1,
        64..=16_383 => 2,
        16_384..=1_073_741_823 => 4,
        _ => 8,
    }
}

/// Append a QUIC varint.
pub(crate) fn write_varint(value: u64, out: &mut Vec<u8>) {
    match varint_len(value) {
        1 => out.push(value as u8),
        2 => {
            out.push(0x40 | ((value >> 8) as u8 & 0x3f));
            out.push(value as u8);
        }
        4 => {
            out.push(0x80 | ((value >> 24) as u8 & 0x3f));
            out.extend_from_slice(&(value as u32).to_be_bytes()[1..]);
        }
        _ => {
            out.push(0xc0 | ((value >> 56) as u8 & 0x3f));
            out.extend_from_slice(&value.to_be_bytes()[1..]);
        }
    }
}

/// Read a QUIC varint at `*pos`, advancing it.
pub(crate) fn read_varint(buf: &[u8], pos: &mut usize) -> Option<u64> {
    let first = *buf.get(*pos)?;
    let len = 1usize << (first >> 6);
    if *pos + len > buf.len() {
        return None;
    }
    let mut value = (first & 0x3f) as u64;
    for byte in &buf[*pos + 1..*pos + len] {
        value = (value << 8) | *byte as u64;
    }
    *pos += len;
    Some(value)
}

// --------------------------------------------------------- packet numbers

/// Packet-number length for `pn` (RFC 9000 Appendix A.2): the smallest size
/// whose halfway window still contains the peer's largest acknowledged PN.
fn pn_len_for(pn: u64, largest_acked: Option<u64>) -> usize {
    let range = match largest_acked {
        Some(acked) if acked < pn => pn - acked,
        _ => pn,
    };
    for len in 1..=4usize {
        if range < (1u64 << (len * 8 - 1)) {
            return len;
        }
    }
    4
}

/// Reconstruct a full packet number from its truncated form (RFC 9000 A.3).
fn decode_pn(largest: Option<u64>, truncated: u64, len: usize) -> u64 {
    let expected = match largest {
        Some(largest) => largest + 1,
        None => 0,
    };
    let window = 1u64 << (len * 8);
    let half = window / 2;
    let mask = window - 1;
    let mut candidate = (expected & !mask) | truncated;
    if candidate + half <= expected && candidate + window < u64::MAX {
        candidate += window;
    } else if candidate > expected + half && candidate >= window {
        candidate -= window;
    }
    candidate
}

// ------------------------------------------------------------- ACK ranges

/// Received packet numbers as descending, disjoint, inclusive ranges
/// (`ranges[0]` holds the largest acknowledged).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct AckRanges {
    ranges: Vec<(u64, u64)>,
}

impl AckRanges {
    pub fn contains(&self, pn: u64) -> bool {
        self.ranges.iter().any(|&(lo, hi)| pn >= lo && pn <= hi)
    }

    /// Record `pn`, merging it into a neighbour when adjacent/overlapping.
    pub fn insert(&mut self, pn: u64) {
        if self.contains(pn) {
            return;
        }
        self.ranges.push((pn, pn));
        self.ranges
            .sort_unstable_by_key(|range| std::cmp::Reverse(range.0));
        let mut merged: Vec<(u64, u64)> = Vec::with_capacity(self.ranges.len());
        for (lo, hi) in self.ranges.drain(..) {
            if let Some(last) = merged.last_mut()
                && lo <= last.1.saturating_add(1)
                && last.0 <= hi.saturating_add(1)
            {
                last.0 = last.0.min(lo);
                last.1 = last.1.max(hi);
                continue;
            }
            merged.push((lo, hi));
        }
        self.ranges = merged;
    }

    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    /// Descending `(smallest, largest)` ranges.
    pub fn ranges(&self) -> &[(u64, u64)] {
        &self.ranges
    }
}

// ---------------------------------------------------------- flow control

/// Receive-side flow-control accounting: `used` is the highest byte offset
/// the peer has sent so far (RFC 9000 §4.1 counts the largest offset).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct RecvFlow {
    pub limit: u64,
    pub used: u64,
}

impl RecvFlow {
    pub fn new(limit: u64) -> RecvFlow {
        RecvFlow { limit, used: 0 }
    }

    /// Record a stream's new highest offset. Fails when the peer exceeds the
    /// advertised window.
    pub fn extend(&mut self, highest: u64) -> std::result::Result<u64, ()> {
        if highest <= self.used {
            return Ok(0);
        }
        if highest > self.limit {
            return Err(());
        }
        let growth = highest - self.used;
        self.used = highest;
        Ok(growth)
    }

    pub fn update_limit(&mut self, limit: u64) {
        self.limit = limit;
    }

    /// Whether a window extension is worth sending (over half consumed).
    pub fn should_extend(&self) -> bool {
        self.used * 2 > self.limit
    }
}

/// Send-side flow-control accounting against the peer's advertised limits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SendFlow {
    pub limit: u64,
    pub sent: u64,
}

impl SendFlow {
    pub fn new(limit: u64) -> SendFlow {
        SendFlow { limit, sent: 0 }
    }

    pub fn can_send(&self, len: u64) -> bool {
        self.sent.saturating_add(len) <= self.limit
    }

    /// Record `len` bytes as sent; false when that exceeds the window.
    pub fn record(&mut self, len: u64) -> bool {
        if !self.can_send(len) {
            return false;
        }
        self.sent += len;
        true
    }
}

// ------------------------------------------------------------------ frames

/// An ACK frame's payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AckFrame {
    pub largest: u64,
    pub delay: u64,
    /// Descending `(smallest, largest)` ranges, largest first.
    pub ranges: Vec<(u64, u64)>,
}

/// The QUIC frames this client sends or must understand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Frame {
    Padding,
    Ping,
    Ack(AckFrame),
    Crypto {
        offset: u64,
        data: Vec<u8>,
    },
    Stream {
        id: u64,
        offset: u64,
        data: Vec<u8>,
        fin: bool,
    },
    MaxData(u64),
    MaxStreamData {
        id: u64,
        max: u64,
    },
    MaxStreams {
        bidi: bool,
        max: u64,
    },
    DataBlocked(u64),
    StreamDataBlocked {
        id: u64,
        max: u64,
    },
    StreamsBlocked {
        bidi: bool,
        max: u64,
    },
    NewConnectionId,
    RetireConnectionId(u64),
    PathChallenge([u8; 8]),
    PathResponse([u8; 8]),
    ConnectionClose {
        app: bool,
        code: u64,
        reason: Vec<u8>,
    },
    HandshakeDone,
    NewToken(Vec<u8>),
    ResetStream {
        id: u64,
        code: u64,
        final_size: u64,
    },
    StopSending {
        id: u64,
        code: u64,
    },
}

impl Frame {
    /// Whether receiving this frame obliges us to acknowledge the packet.
    pub fn is_ack_eliciting(&self) -> bool {
        !matches!(
            self,
            Frame::Ack(_) | Frame::Padding | Frame::ConnectionClose { .. }
        )
    }

    pub fn encode(&self, out: &mut Vec<u8>) {
        match self {
            Frame::Padding => out.push(0x00),
            Frame::Ping => out.push(0x01),
            Frame::Ack(ack) => {
                out.push(0x02);
                write_varint(ack.largest, out);
                write_varint(ack.delay, out);
                let extra = ack.ranges.len().saturating_sub(1);
                write_varint(extra as u64, out);
                let Some((first_lo, first_hi)) = ack.ranges.first().copied() else {
                    write_varint(0, out);
                    write_varint(0, out);
                    return;
                };
                write_varint(first_hi - first_lo, out);
                for i in 1..ack.ranges.len() {
                    let (lo, hi) = ack.ranges[i];
                    let prev_lo = ack.ranges[i - 1].0;
                    write_varint(prev_lo.saturating_sub(hi).saturating_sub(2), out);
                    write_varint(hi - lo, out);
                }
            }
            Frame::Crypto { offset, data } => {
                out.push(0x06);
                write_varint(*offset, out);
                write_varint(data.len() as u64, out);
                out.extend_from_slice(data);
            }
            Frame::Stream {
                id,
                offset,
                data,
                fin,
            } => {
                // Always carry the offset and length fields.
                out.push(0x08 | 0x04 | 0x02 | u8::from(*fin));
                write_varint(*id, out);
                write_varint(*offset, out);
                write_varint(data.len() as u64, out);
                out.extend_from_slice(data);
            }
            Frame::MaxData(max) => {
                out.push(0x10);
                write_varint(*max, out);
            }
            Frame::MaxStreamData { id, max } => {
                out.push(0x11);
                write_varint(*id, out);
                write_varint(*max, out);
            }
            Frame::MaxStreams { bidi, max } => {
                out.push(if *bidi { 0x12 } else { 0x13 });
                write_varint(*max, out);
            }
            Frame::DataBlocked(limit) => {
                out.push(0x14);
                write_varint(*limit, out);
            }
            Frame::StreamDataBlocked { id, max } => {
                out.push(0x15);
                write_varint(*id, out);
                write_varint(*max, out);
            }
            Frame::StreamsBlocked { bidi, max } => {
                out.push(if *bidi { 0x16 } else { 0x17 });
                write_varint(*max, out);
            }
            Frame::NewConnectionId => {}
            Frame::RetireConnectionId(seq) => {
                out.push(0x19);
                write_varint(*seq, out);
            }
            Frame::PathChallenge(data) => {
                out.push(0x1a);
                out.extend_from_slice(data);
            }
            Frame::PathResponse(data) => {
                out.push(0x1b);
                out.extend_from_slice(data);
            }
            Frame::ConnectionClose { app, code, reason } => {
                out.push(if *app { 0x1d } else { 0x1c });
                write_varint(*code, out);
                if !*app {
                    // The frame type field is 0 for "unknown frame type".
                    write_varint(0, out);
                }
                write_varint(reason.len() as u64, out);
                out.extend_from_slice(reason);
            }
            Frame::HandshakeDone => out.push(0x1e),
            Frame::NewToken(token) => {
                out.push(0x07);
                write_varint(token.len() as u64, out);
                out.extend_from_slice(token);
            }
            Frame::ResetStream {
                id,
                code,
                final_size,
            } => {
                out.push(0x04);
                write_varint(*id, out);
                write_varint(*code, out);
                write_varint(*final_size, out);
            }
            Frame::StopSending { id, code } => {
                out.push(0x05);
                write_varint(*id, out);
                write_varint(*code, out);
            }
        }
    }

    /// Decode one frame at `*pos`.
    pub fn decode(buf: &[u8], pos: &mut usize) -> Option<Frame> {
        let kind = read_varint(buf, pos)?;
        let frame = match kind {
            0x00 => Frame::Padding,
            0x01 => Frame::Ping,
            0x02 | 0x03 => {
                let largest = read_varint(buf, pos)?;
                let delay = read_varint(buf, pos)?;
                let extra = read_varint(buf, pos)?;
                let first = read_varint(buf, pos)?;
                let mut ranges = vec![(largest.saturating_sub(first), largest)];
                let mut prev_lo = largest.saturating_sub(first);
                for _ in 0..extra {
                    let gap = read_varint(buf, pos)?;
                    let len = read_varint(buf, pos)?;
                    let hi = prev_lo.checked_sub(gap + 2)?;
                    let lo = hi.checked_sub(len)?;
                    ranges.push((lo, hi));
                    prev_lo = lo;
                }
                if kind == 0x03 {
                    // ACK_ECN carries ECN counts after the ranges.
                    read_varint(buf, pos)?;
                    read_varint(buf, pos)?;
                    read_varint(buf, pos)?;
                }
                Frame::Ack(AckFrame {
                    largest,
                    delay,
                    ranges,
                })
            }
            0x04 => {
                let id = read_varint(buf, pos)?;
                let code = read_varint(buf, pos)?;
                let final_size = read_varint(buf, pos)?;
                Frame::ResetStream {
                    id,
                    code,
                    final_size,
                }
            }
            0x05 => {
                let id = read_varint(buf, pos)?;
                let code = read_varint(buf, pos)?;
                Frame::StopSending { id, code }
            }
            0x06 => {
                let offset = read_varint(buf, pos)?;
                let len = read_varint(buf, pos)? as usize;
                let data = read_bytes(buf, pos, len)?.to_vec();
                Frame::Crypto { offset, data }
            }
            0x07 => {
                let len = read_varint(buf, pos)? as usize;
                let token = read_bytes(buf, pos, len)?.to_vec();
                Frame::NewToken(token)
            }
            0x08..=0x0f => {
                let fin = kind & 0x01 != 0;
                let has_len = kind & 0x02 != 0;
                let has_offset = kind & 0x04 != 0;
                let id = read_varint(buf, pos)?;
                let offset = if has_offset {
                    read_varint(buf, pos)?
                } else {
                    0
                };
                let len = if has_len {
                    read_varint(buf, pos)? as usize
                } else {
                    buf.len() - *pos
                };
                let data = read_bytes(buf, pos, len)?.to_vec();
                Frame::Stream {
                    id,
                    offset,
                    data,
                    fin,
                }
            }
            0x10 => Frame::MaxData(read_varint(buf, pos)?),
            0x11 => {
                let id = read_varint(buf, pos)?;
                let max = read_varint(buf, pos)?;
                Frame::MaxStreamData { id, max }
            }
            0x12 | 0x13 => Frame::MaxStreams {
                bidi: kind == 0x12,
                max: read_varint(buf, pos)?,
            },
            0x14 => Frame::DataBlocked(read_varint(buf, pos)?),
            0x15 => {
                let id = read_varint(buf, pos)?;
                let max = read_varint(buf, pos)?;
                Frame::StreamDataBlocked { id, max }
            }
            0x16 | 0x17 => Frame::StreamsBlocked {
                bidi: kind == 0x16,
                max: read_varint(buf, pos)?,
            },
            0x18 => {
                let _seq = read_varint(buf, pos)?;
                let _retire = read_varint(buf, pos)?;
                let len = *buf.get(*pos)? as usize;
                *pos += 1;
                read_bytes(buf, pos, len)?;
                read_bytes(buf, pos, 16)?;
                Frame::NewConnectionId
            }
            0x19 => Frame::RetireConnectionId(read_varint(buf, pos)?),
            0x1a => {
                let bytes = read_bytes(buf, pos, 8)?;
                let mut data = [0u8; 8];
                data.copy_from_slice(bytes);
                Frame::PathChallenge(data)
            }
            0x1b => {
                let bytes = read_bytes(buf, pos, 8)?;
                let mut data = [0u8; 8];
                data.copy_from_slice(bytes);
                Frame::PathResponse(data)
            }
            0x1c | 0x1d => {
                let app = kind == 0x1d;
                let code = read_varint(buf, pos)?;
                if !app {
                    let _frame_type = read_varint(buf, pos)?;
                }
                let len = read_varint(buf, pos)? as usize;
                let reason = read_bytes(buf, pos, len)?.to_vec();
                Frame::ConnectionClose { app, code, reason }
            }
            0x1e => Frame::HandshakeDone,
            _ => return None,
        };
        Some(frame)
    }
}

fn read_bytes<'a>(buf: &'a [u8], pos: &mut usize, len: usize) -> Option<&'a [u8]> {
    let end = pos.checked_add(len)?;
    if end > buf.len() {
        return None;
    }
    let out = &buf[*pos..end];
    *pos = end;
    Some(out)
}

// ------------------------------------------------------------ RTT / loss

#[derive(Debug, Clone)]
struct Rtt {
    latest: Duration,
    smoothed: Duration,
    variance: Duration,
    initialised: bool,
}

impl Default for Rtt {
    fn default() -> Self {
        // RFC 9002 §6.2.2 initial values.
        Rtt {
            latest: Duration::from_millis(333),
            smoothed: Duration::from_millis(333),
            variance: Duration::from_millis(166),
            initialised: false,
        }
    }
}

impl Rtt {
    fn sample(&mut self, sample: Duration) {
        self.latest = sample;
        if !self.initialised {
            self.smoothed = sample;
            self.variance = sample / 2;
            self.initialised = true;
            return;
        }
        let diff = self.smoothed.saturating_sub(sample);
        let diff = if sample > self.smoothed {
            sample - self.smoothed
        } else {
            diff
        };
        self.variance = (self.variance * 3 + diff) / 4;
        self.smoothed = (self.smoothed * 7 + sample) / 8;
    }

    fn pto(&self, max_ack_delay: Duration) -> Duration {
        let variance = self.variance * 4;
        let variance = variance.max(Duration::from_millis(1));
        self.smoothed + variance + max_ack_delay
    }
}

// ------------------------------------------------------------ congestion

/// NewReno congestion controller (RFC 9002 §7).
#[derive(Debug, Clone)]
struct Congestion {
    cwnd: u64,
    ssthresh: u64,
    bytes_in_flight: u64,
    recovery_start: Option<Instant>,
    max_datagram: u64,
}

impl Congestion {
    fn new() -> Congestion {
        let max_datagram = MAX_DATAGRAM as u64;
        // RFC 9002 §7.2: min(10*MDS, max(2*MDS, 14720)).
        let cwnd = (10 * max_datagram).min((2 * max_datagram).max(14_720));
        Congestion {
            cwnd,
            ssthresh: u64::MAX,
            bytes_in_flight: 0,
            recovery_start: None,
            max_datagram,
        }
    }

    fn can_send(&self, size: u64) -> bool {
        self.bytes_in_flight + size <= self.cwnd
    }

    fn on_sent(&mut self, size: u64) {
        self.bytes_in_flight += size;
    }

    fn on_ack(&mut self, acked: u64, now: Instant, rtt: Duration) {
        self.bytes_in_flight = self.bytes_in_flight.saturating_sub(acked);
        if self.recovery_start.is_some_and(|start| now <= start) {
            return;
        }
        if self.cwnd < self.ssthresh {
            self.cwnd += acked;
        } else {
            self.cwnd += self.max_datagram * acked / self.cwnd.max(1);
        }
        if rtt > Duration::ZERO {
            self.cwnd = self.cwnd.max(2 * self.max_datagram);
        }
    }

    fn on_loss(&mut self, now: Instant) {
        self.cwnd = (self.cwnd / 2).max(2 * self.max_datagram);
        self.ssthresh = self.cwnd;
        self.recovery_start = Some(now + Duration::from_millis(1));
    }
}

// ------------------------------------------------------- handshake helpers

/// The QUIC key suite: TLS_AES_128_GCM_SHA256 with ring's QUIC AEAD/HP.
fn quic_suite() -> quic::Suite {
    let tls13 = TLS13_AES_128_GCM_SHA256
        .tls13()
        .expect("TLS 1.3 cipher suite");
    quic::Suite {
        suite: tls13,
        quic: tls13.quic.expect("QUIC support in ring provider"),
    }
}

/// Build the TLS client config for QUIC: webpki roots (the same trust store
/// as the HTTP/1.1 path) and ALPN `h3`.
fn tls_config() -> Arc<rustls::ClientConfig> {
    use std::sync::LazyLock;
    static CONFIG: LazyLock<Arc<rustls::ClientConfig>> = LazyLock::new(|| {
        rustls::client::set_chrome_hello_hosts(lumen_common::net::is_chrome_ua_host);
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let roots =
            rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let mut config = rustls::ClientConfig::builder_with_provider(provider)
            // Chrome sends an ECH GREASE extension on every ClientHello;
            // `with_ech` also selects TLS 1.3 only, which is all QUIC uses.
            .with_ech(rustls::crypto::ring::hpke::grease_mode())
            .expect("ECH GREASE setup")
            .with_root_certificates(roots)
            .with_no_client_auth();
        config.alpn_protocols = vec![b"h3".to_vec()];
        config.cert_decompressors = crate::tcp::cert_decompressors();
        Arc::new(config)
    });
    CONFIG.clone()
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut out = [0u8; N];
    let provider = rustls::crypto::ring::default_provider();
    provider.secure_random.fill(&mut out).expect("system RNG");
    out
}

/// Encode the transport parameters we send. This mirrors Chromium's client
/// parameter set byte-for-byte (verified against a Chrome netlog of a Google
/// QUIC connection): the same values and order, no explicit defaults, and
/// Google's private parameters (`initial_round_trip_time`,
/// `google_connection_options` = "ORIG") that Chrome sends to Google
/// origins. Servers ignore parameters they do not know.
fn encode_transport_params(scid: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    fn tp(out: &mut Vec<u8>, id: u64, value: &[u8]) {
        write_varint(id, out);
        write_varint(value.len() as u64, out);
        out.extend_from_slice(value);
    }
    fn int(value: u64) -> Vec<u8> {
        let mut out = Vec::new();
        write_varint(value, &mut out);
        out
    }
    tp(&mut out, 0x01, &int(30_000)); // max_idle_timeout
    tp(&mut out, 0x03, &int(1472)); // max_udp_payload_size
    tp(&mut out, 0x04, &int(15 * 1024 * 1024)); // initial_max_data
    tp(&mut out, 0x05, &int(6 * 1024 * 1024)); // initial_max_stream_data_bidi_local
    tp(&mut out, 0x06, &int(6 * 1024 * 1024)); // initial_max_stream_data_bidi_remote
    tp(&mut out, 0x07, &int(6 * 1024 * 1024)); // initial_max_stream_data_uni
    tp(&mut out, 0x08, &int(100)); // initial_max_streams_bidi
    tp(&mut out, 0x09, &int(103)); // initial_max_streams_uni
    tp(&mut out, 0x0f, scid); // initial_source_connection_id
    tp(&mut out, 0x20, &int(65_536)); // max_datagram_frame_size
    // Chromium's Google-only parameters (quiche constants 0x3127/0x3128).
    tp(&mut out, 0x3127, &int(30_000)); // initial_round_trip_time (µs, advisory)
    tp(&mut out, 0x3128, b"ORIG"); // google_connection_options
    out
}

/// The peer's transport parameters we need.
#[derive(Debug, Clone, Copy)]
struct PeerParams {
    max_data: u64,
    max_stream_bidi: u64,
    max_stream_uni: u64,
    max_streams_bidi: u64,
    max_streams_uni: u64,
    max_ack_delay: Duration,
}

impl PeerParams {
    fn parse(bytes: &[u8]) -> Result<PeerParams> {
        let mut params = PeerParams {
            max_data: 0,
            max_stream_bidi: 0,
            max_stream_uni: 0,
            max_streams_bidi: 0,
            max_streams_uni: 0,
            max_ack_delay: Duration::from_millis(25),
        };
        let mut pos = 0;
        while pos < bytes.len() {
            let id = read_varint(bytes, &mut pos)
                .ok_or_else(|| Error::Network("bad transport parameters".into()))?;
            let len = read_varint(bytes, &mut pos)
                .ok_or_else(|| Error::Network("bad transport parameters".into()))?
                as usize;
            let value = read_bytes(bytes, &mut pos, len)
                .ok_or_else(|| Error::Network("bad transport parameters".into()))?;
            let number = || {
                let mut p = 0;
                read_varint(value, &mut p)
            };
            match id {
                0x04 => params.max_data = number().unwrap_or(0),
                0x06 => params.max_stream_bidi = number().unwrap_or(0),
                0x07 => params.max_stream_uni = number().unwrap_or(0),
                0x08 => params.max_streams_bidi = number().unwrap_or(0),
                0x09 => params.max_streams_uni = number().unwrap_or(0),
                0x0b => {
                    params.max_ack_delay = Duration::from_millis(number().unwrap_or(25));
                }
                _ => {}
            }
        }
        Ok(params)
    }
}

/// TLS handshake bytes reassembled in order, tolerating reordering/overlap.
#[derive(Debug, Default)]
struct Reasm {
    next: u64,
    pending: BTreeMap<u64, Vec<u8>>,
}

impl Reasm {
    /// Insert a chunk; returns the newly contiguous bytes in order.
    fn insert(&mut self, offset: u64, data: &[u8]) -> Vec<u8> {
        if data.is_empty() {
            return Vec::new();
        }
        let end = offset + data.len() as u64;
        if end <= self.next {
            return Vec::new();
        }
        if offset <= self.next {
            let skip = (self.next - offset) as usize;
            let fresh = &data[skip..];
            let mut out = fresh.to_vec();
            self.next += fresh.len() as u64;
            // Absorb anything that has become contiguous from the pending map.
            while let Some((&at, _)) = self.pending.first_key_value() {
                if at > self.next {
                    break;
                }
                let chunk = self.pending.remove(&at).expect("present");
                if at + chunk.len() as u64 <= self.next {
                    continue;
                }
                let skip = (self.next - at) as usize;
                out.extend_from_slice(&chunk[skip..]);
                self.next += (chunk.len() - skip) as u64;
            }
            out
        } else {
            let entry = self.pending.entry(offset).or_default();
            if end > offset + entry.len() as u64 {
                let skip = entry.len();
                entry.extend_from_slice(&data[skip..]);
            }
            Vec::new()
        }
    }
}

// --------------------------------------------------------- packet spaces

#[derive(Debug)]
struct SentPacket {
    time: Instant,
    size: u64,
    ack_eliciting: bool,
    frames: Vec<Frame>,
}

#[derive(Default)]
struct Space {
    keys: Option<Keys>,
    next_pn: u64,
    largest_acked: Option<u64>,
    largest_recv: Option<u64>,
    ack: AckRanges,
    ack_pending: bool,
    recv_crypto: Reasm,
    crypto_out: Vec<u8>,
    crypto_sent: usize,
    deferred_crypto: Vec<u8>,
    sent: BTreeMap<u64, SentPacket>,
    pto_deadline: Option<Instant>,
    pto_count: u32,
}

/// Stream role while reassembling a peer stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StreamKind {
    Request,
    Control,
    QpackEncoder,
    QpackDecoder,
    Push,
    Unknown,
}

#[derive(Default)]
struct RecvStream {
    reasm: Reasm,
    buffer: Vec<u8>,
    highest: u64,
    /// Offset at which a STREAM frame with FIN ended the stream. The stream
    /// is only complete once every byte below this offset has arrived: a FIN
    /// can arrive in an out-of-order frame while earlier bytes are still in
    /// flight, and treating the contiguous prefix as the body truncates it.
    fin_at: Option<u64>,
    kind: Option<StreamKind>,
    flow: RecvFlow,
    headers_seen: bool,
    /// A HEADERS block referenced dynamic QPACK entries that had not arrived
    /// yet; the block is still at the front of `buffer`.
    blocked: bool,
}

impl RecvStream {
    fn new(flow_limit: u64) -> RecvStream {
        RecvStream {
            flow: RecvFlow::new(flow_limit),
            ..RecvStream::default()
        }
    }

    /// Whether the whole stream has been received: FIN seen and all bytes
    /// before its offset reassembled contiguously.
    fn complete(&self) -> bool {
        self.fin_at.is_some_and(|at| self.reasm.next >= at)
    }
}

/// A completed HTTP/3 response.
pub(crate) struct H3Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// Request to send over HTTP/3; header names must be lowercase.
pub(crate) struct H3Request {
    /// Host to resolve and connect to (may differ from the origin when
    /// `Alt-Svc` names another host).
    pub connect_host: String,
    /// TLS server name: always the request's origin host, so the certificate
    /// covers the origin (RFC 7838 §2.1).
    pub sni: String,
    pub port: u16,
    /// `:authority` value (host or host:port when non-default).
    pub authority: String,
    pub method: String,
    pub path: String,
    /// Regular fields (already includes cookies and `accept-encoding`).
    pub headers: Vec<(String, String)>,
    pub deadline: Instant,
}

/// One QUIC connection carrying one HTTP/3 request.
struct Connection {
    socket: UdpSocket,
    tls: quic::ClientConnection,
    suite: quic::Suite,
    name: ServerName<'static>,
    local_cid: Vec<u8>,
    peer_cid: Vec<u8>,
    token: Vec<u8>,
    retried: bool,
    request: H3Request,
    spaces: [Space; 3],
    output_space: usize,
    params: Option<PeerParams>,
    request_sent: bool,
    handshake_done: bool,
    response_headers: Option<(u16, Vec<(String, String)>)>,
    body: Vec<u8>,
    streams: BTreeMap<u64, RecvStream>,
    qpack: h3::QpackDecoder,
    conn_recv: RecvFlow,
    conn_send: SendFlow,
    stream_send: SendFlow,
    uni_send: SendFlow,
    cc: Congestion,
    rtt: Rtt,
    response: Option<H3Response>,
    close_sent: bool,
}

impl Connection {
    fn new(socket: UdpSocket, request: H3Request) -> Result<Connection> {
        let local_cid = random_bytes::<8>().to_vec();
        let dcid = random_bytes::<8>().to_vec();
        let name = ServerName::try_from(request.sni.clone())
            .map_err(|e| Error::Network(format!("invalid server name: {e}")))?;
        let suite = quic_suite();
        let tls = Self::make_tls(&name, &local_cid)?;
        let mut spaces = [Space::default(), Space::default(), Space::default()];
        spaces[0].keys = Some(suite.keys(&dcid, Side::Client, quic::Version::V1));
        let mut conn = Connection {
            socket,
            tls,
            suite,
            name,
            local_cid,
            peer_cid: dcid,
            token: Vec::new(),
            retried: false,
            conn_recv: RecvFlow::new(BODY_LIMIT as u64 + (1 << 20)),
            conn_send: SendFlow::new(0),
            stream_send: SendFlow::new(0),
            uni_send: SendFlow::new(0),
            cc: Congestion::new(),
            rtt: Rtt::default(),
            request,
            spaces,
            output_space: 0,
            params: None,
            request_sent: false,
            handshake_done: false,
            response_headers: None,
            body: Vec::new(),
            streams: BTreeMap::new(),
            qpack: h3::QpackDecoder::new(65_536),
            response: None,
            close_sent: false,
        };
        conn.pump()?;
        Ok(conn)
    }

    fn make_tls(name: &ServerName<'static>, scid: &[u8]) -> Result<quic::ClientConnection> {
        quic::ClientConnection::new(
            tls_config(),
            quic::Version::V1,
            name.clone(),
            encode_transport_params(scid),
        )
        .map_err(|e| Error::Network(format!("QUIC TLS setup failed: {e}")))
    }

    fn pto(&self, kind: usize) -> Duration {
        let max_ack_delay = if kind == 2 {
            self.params
                .map_or(Duration::from_millis(25), |p| p.max_ack_delay)
        } else {
            Duration::ZERO
        };
        let base = self.rtt.pto(max_ack_delay);
        let shift = self.spaces[kind].pto_count.min(10);
        base.saturating_mul(1 << shift)
    }

    /// Flush TLS handshake output, install new keys, and send/queue whatever
    /// became ready.
    fn pump(&mut self) -> Result<()> {
        self.flush_tls_writes()?;
        // Handshake-space CRYPTO can only be fed to rustls once the
        // ServerHello has been processed — which is exactly when the
        // Handshake keys are handed out.
        if self.spaces[1].keys.is_some() {
            let deferred = std::mem::take(&mut self.spaces[1].deferred_crypto);
            if !deferred.is_empty() {
                self.tls
                    .read_hs(&deferred)
                    .map_err(|e| Error::Network(format!("TLS handshake failed: {e}")))?;
                self.flush_tls_writes()?;
            }
        }
        if self.params.is_none()
            && let Some(raw) = self.tls.quic_transport_parameters().map(<[u8]>::to_vec)
        {
            let params = PeerParams::parse(&raw)?;
            self.params = Some(params);
            self.conn_send = SendFlow::new(params.max_data);
            self.stream_send = SendFlow::new(params.max_stream_bidi);
            self.uni_send = SendFlow::new(params.max_stream_uni);
            if params.max_streams_bidi < 1 {
                return Err(Error::Network(
                    "peer allows no bidirectional streams".into(),
                ));
            }
        }
        self.send_queued_crypto(0)?;
        self.send_queued_crypto(1)?;
        if !self.request_sent && self.spaces[2].keys.is_some() && self.params.is_some() {
            self.send_request()?;
        }
        self.flush_acks()?;
        Ok(())
    }

    fn flush_tls_writes(&mut self) -> Result<()> {
        loop {
            let mut buf = Vec::new();
            let change = self.tls.write_hs(&mut buf);
            if !buf.is_empty() {
                let space = self.output_space;
                self.spaces[space].crypto_out.extend_from_slice(&buf);
            }
            match change {
                Some(KeyChange::Handshake { keys }) => {
                    self.spaces[1].keys = Some(keys);
                    self.output_space = 1;
                }
                Some(KeyChange::OneRtt { keys, .. }) => {
                    self.spaces[2].keys = Some(keys);
                    self.output_space = 2;
                }
                None => break,
            }
        }
        if let Some(alpn) = self.tls.alpn_protocol()
            && alpn != b"h3"
        {
            return Err(Error::Network(format!(
                "server selected ALPN {} instead of h3",
                String::from_utf8_lossy(alpn)
            )));
        }
        Ok(())
    }

    fn send_queued_crypto(&mut self, kind: usize) -> Result<()> {
        loop {
            let (offset, chunk) = {
                let space = &self.spaces[kind];
                if space.crypto_sent >= space.crypto_out.len() {
                    break;
                }
                let end = (space.crypto_sent + MAX_DATAGRAM - 160).min(space.crypto_out.len());
                (
                    space.crypto_sent as u64,
                    space.crypto_out[space.crypto_sent..end].to_vec(),
                )
            };
            let frame = Frame::Crypto {
                offset,
                data: chunk.clone(),
            };
            if !self.send_frames(kind, vec![frame], kind == 0)? {
                break;
            }
            self.spaces[kind].crypto_sent += chunk.len();
        }
        Ok(())
    }

    fn send_request(&mut self) -> Result<()> {
        // Control stream (client unidirectional stream 2): type 0 + SETTINGS.
        let mut control = Vec::new();
        write_varint(0x00, &mut control);
        h3::write_frame(h3::FRAME_SETTINGS, &h3::settings_payload(), &mut control);
        self.send_stream(2, true, &control, false)?;

        // Request stream (client bidirectional stream 0): HEADERS + FIN.
        let mut fields = vec![
            (":method".to_owned(), self.request.method.clone()),
            (":scheme".to_owned(), "https".to_owned()),
            (":authority".to_owned(), self.request.authority.clone()),
            (":path".to_owned(), self.request.path.clone()),
        ];
        for (name, value) in &self.request.headers {
            if name.starts_with(':') {
                continue;
            }
            fields.push((name.to_ascii_lowercase(), value.clone()));
        }
        let section = h3::encode_field_section(&fields);
        let mut headers_frame = Vec::with_capacity(section.len() + 8);
        h3::write_frame(h3::FRAME_HEADERS, &section, &mut headers_frame);
        // A large :path (Google's challenge token rides in the query) or many
        // cookies can make the HEADERS frame bigger than one datagram; split
        // it across STREAM frames, as QUIC intends.
        self.send_stream(0, false, &headers_frame, true)?;
        self.request_sent = true;
        Ok(())
    }

    /// Send `data` on stream `id`, split into packets no larger than the
    /// datagram budget and accounted against the peer's flow-control windows.
    fn send_stream(&mut self, id: u64, uni: bool, data: &[u8], fin: bool) -> Result<()> {
        if data.is_empty() {
            self.send_frames(
                2,
                vec![Frame::Stream {
                    id,
                    offset: 0,
                    data: Vec::new(),
                    fin,
                }],
                false,
            )?;
            return Ok(());
        }
        let mut offset = 0usize;
        while offset < data.len() {
            let end = (offset + MAX_DATAGRAM - 200).min(data.len());
            let last = end == data.len();
            let chunk = data[offset..end].to_vec();
            let len = chunk.len() as u64;
            if !self.conn_send.record(len) {
                return Err(Error::Network("connection flow control blocked".into()));
            }
            let allowed = if uni {
                self.uni_send.record(len)
            } else {
                self.stream_send.record(len)
            };
            if !allowed {
                return Err(Error::Network("stream flow control blocked".into()));
            }
            self.send_frames(
                2,
                vec![Frame::Stream {
                    id,
                    offset: offset as u64,
                    data: chunk,
                    fin: fin && last,
                }],
                false,
            )?;
            offset = end;
        }
        Ok(())
    }

    fn flush_acks(&mut self) -> Result<()> {
        for kind in 0..3 {
            let pending = {
                let space = &mut self.spaces[kind];
                if !space.ack_pending || space.ack.is_empty() {
                    continue;
                }
                space.ack_pending = false;
                let ranges = space.ack.ranges().to_vec();
                let largest = ranges.first().map_or(0, |r| r.1);
                // ACK delay is reported in `2^ack_delay_exponent` units; we
                // acknowledge immediately, so it is zero.
                AckFrame {
                    largest,
                    delay: 0,
                    ranges,
                }
            };
            if self.spaces[kind].keys.is_none() {
                continue;
            }
            self.send_frames(kind, vec![Frame::Ack(pending)], false)?;
        }
        Ok(())
    }

    fn keys_for_send(&self, kind: usize) -> Option<&Keys> {
        self.spaces[kind].keys.as_ref()
    }

    /// Encrypt and send one packet carrying `frames`. Returns false when the
    /// congestion window had no room (the caller retries later).
    fn send_frames(&mut self, kind: usize, frames: Vec<Frame>, pad: bool) -> Result<bool> {
        let ack_eliciting = frames.iter().any(Frame::is_ack_eliciting);
        if ack_eliciting
            && kind == 2
            && self.cc.bytes_in_flight > 0
            && !self.cc.can_send(MAX_DATAGRAM as u64)
        {
            return Ok(false);
        }
        let pn = self.spaces[kind].next_pn;
        let Some(keys) = self.keys_for_send(kind) else {
            return Ok(false);
        };
        let packet = Self::build_packet(
            keys,
            kind,
            pn,
            &self.local_cid,
            &self.peer_cid,
            &self.token,
            self.spaces[kind].largest_acked,
            &frames,
            pad,
        )?;
        let size = packet.len() as u64;
        self.socket
            .send(&packet)
            .map_err(|e| Error::Network(format!("QUIC send failed: {e}")))?;
        self.spaces[kind].next_pn += 1;
        if ack_eliciting {
            let now = Instant::now();
            let space = &mut self.spaces[kind];
            space.sent.insert(
                pn,
                SentPacket {
                    time: now,
                    size,
                    ack_eliciting,
                    frames: frames
                        .iter()
                        .filter(|f| matches!(f, Frame::Crypto { .. } | Frame::Stream { .. }))
                        .cloned()
                        .collect(),
                },
            );
            if space.pto_deadline.is_none() {
                let max_ack_delay = if kind == 2 {
                    self.params
                        .map_or(Duration::from_millis(25), |p| p.max_ack_delay)
                } else {
                    Duration::ZERO
                };
                space.pto_deadline = Some(now + self.rtt.pto(max_ack_delay));
            }
            self.cc.on_sent(size);
        }
        Ok(true)
    }

    #[allow(clippy::too_many_arguments)]
    fn build_packet(
        keys: &Keys,
        kind: usize,
        pn: u64,
        local_cid: &[u8],
        peer_cid: &[u8],
        token: &[u8],
        largest_acked: Option<u64>,
        frames: &[Frame],
        pad: bool,
    ) -> Result<Vec<u8>> {
        let mut plaintext = Vec::new();
        for frame in frames {
            frame.encode(&mut plaintext);
        }
        let pn_len = pn_len_for(pn, largest_acked);
        let pn_bytes = &pn.to_be_bytes()[8 - pn_len..];
        let short = kind == 2;
        let mut header = Vec::with_capacity(64);
        let mut token_prefix = Vec::new();
        if !short {
            let type_bits = if kind == 0 { 0x00 } else { 0x20 };
            header.push(0xc0 | type_bits | (pn_len as u8 - 1));
            header.extend_from_slice(&QUIC_VERSION.to_be_bytes());
            header.push(peer_cid.len() as u8);
            header.extend_from_slice(peer_cid);
            header.push(local_cid.len() as u8);
            header.extend_from_slice(local_cid);
            if kind == 0 {
                write_varint(token.len() as u64, &mut token_prefix);
                token_prefix.extend_from_slice(token);
            }
        } else {
            header.push(0x40 | (pn_len as u8 - 1));
            header.extend_from_slice(peer_cid);
        }
        // Header protection needs `pn_offset + 4 + SAMPLE_LEN` bytes in the
        // packet; pad the payload when a frame is very small (e.g. PING).
        let minimum_payload = (4usize.saturating_sub(pn_len)).max(1);
        if plaintext.len() < minimum_payload {
            plaintext.resize(minimum_payload, 0);
        }
        // Initial datagrams must be padded to 1200 bytes; iterate because the
        // length varint may grow while padding.
        loop {
            let mut probe = header.clone();
            probe.extend_from_slice(&token_prefix);
            if !short {
                // Short-header packets have no length field.
                let length = pn_len + plaintext.len() + TAG_LEN;
                write_varint(length as u64, &mut probe);
            }
            let header_len = probe.len() + pn_len;
            let total = header_len + plaintext.len() + TAG_LEN;
            if pad && total < MIN_INITIAL {
                plaintext.resize(plaintext.len() + (MIN_INITIAL - total), 0);
                continue;
            }
            if total > MAX_DATAGRAM {
                return Err(Error::Network("QUIC packet too large".into()));
            }
            header = probe;
            break;
        }
        let header_len = header.len() + pn_len;
        header.extend_from_slice(pn_bytes);
        let pn_offset = header_len - pn_len;
        let mut payload = plaintext;
        let tag = keys
            .local
            .packet
            .encrypt_in_place(pn, &header, &mut payload)
            .map_err(|e| Error::Network(format!("QUIC encrypt failed: {e}")))?;
        let mut packet = header;
        packet.extend_from_slice(&payload);
        packet.extend_from_slice(tag.as_ref());
        let sample_start = pn_offset + 4;
        if sample_start + SAMPLE_LEN > packet.len() {
            return Err(Error::Network("QUIC packet too short to protect".into()));
        }
        let sample: [u8; SAMPLE_LEN] = packet[sample_start..sample_start + SAMPLE_LEN]
            .try_into()
            .expect("sample length");
        let (before, rest) = packet.split_at_mut(pn_offset);
        let (first, _) = before.split_at_mut(1);
        let (pn_area, _) = rest.split_at_mut(4);
        keys.local
            .header
            .encrypt_in_place(&sample, &mut first[0], pn_area)
            .map_err(|e| Error::Network(format!("QUIC header protection failed: {e}")))?;
        Ok(packet)
    }

    /// Remove header protection and decrypt one packet. Returns the packet
    /// number and plaintext frames, or `None` if it does not authenticate.
    fn open_packet(
        keys: &Keys,
        packet: &mut [u8],
        pn_offset: usize,
        largest: Option<u64>,
    ) -> Option<(u64, Vec<u8>)> {
        let sample_start = pn_offset + 4;
        if sample_start + SAMPLE_LEN > packet.len() || pn_offset >= packet.len() {
            return None;
        }
        let sample: [u8; SAMPLE_LEN] = packet[sample_start..sample_start + SAMPLE_LEN]
            .try_into()
            .ok()?;
        {
            let (before, rest) = packet.split_at_mut(pn_offset);
            let (first, _) = before.split_at_mut(1);
            let (pn_area, _) = rest.split_at_mut(4);
            keys.remote
                .header
                .decrypt_in_place(&sample, &mut first[0], pn_area)
                .ok()?;
        }
        let pn_len = (packet[0] & 0x03) as usize + 1;
        if pn_offset + pn_len > packet.len() {
            return None;
        }
        let mut truncated = 0u64;
        for byte in &packet[pn_offset..pn_offset + pn_len] {
            truncated = (truncated << 8) | *byte as u64;
        }
        let pn = decode_pn(largest, truncated, pn_len);
        let header_end = pn_offset + pn_len;
        let (header, payload) = packet.split_at_mut(header_end);
        let plain = keys
            .remote
            .packet
            .decrypt_in_place(pn, header, payload)
            .ok()?;
        Some((pn, plain.to_vec()))
    }

    fn handle_datagram(&mut self, data: &[u8], now: Instant) -> Result<()> {
        let mut pos = 0;
        while pos < data.len() {
            let first = data[pos];
            if first & 0x80 != 0 {
                if pos + 5 > data.len() {
                    break;
                }
                let version = u32::from_be_bytes([
                    data[pos + 1],
                    data[pos + 2],
                    data[pos + 3],
                    data[pos + 4],
                ]);
                let mut at = pos + 5;
                let Some(dcid_len) = data.get(at).copied().map(usize::from) else {
                    break;
                };
                at += 1;
                if at + dcid_len > data.len() {
                    break;
                }
                at += dcid_len;
                let Some(scid_len) = data.get(at).copied().map(usize::from) else {
                    break;
                };
                at += 1;
                if at + scid_len > data.len() {
                    break;
                }
                let scid = &data[at..at + scid_len];
                at += scid_len;
                if version == 0 {
                    return Err(Error::Network(
                        "QUIC version negotiation (no version 1)".into(),
                    ));
                }
                if version != QUIC_VERSION {
                    return Err(Error::Network(format!(
                        "unsupported QUIC version {version}"
                    )));
                }
                let kind_bits = (first >> 4) & 0x03;
                if kind_bits == 3 {
                    // Retry: everything up to the 16-byte integrity tag is
                    // the token.
                    if at + 16 > data.len() {
                        break;
                    }
                    let token = data[at..data.len() - 16].to_vec();
                    self.on_retry(scid.to_vec(), token)?;
                    return Ok(());
                }
                let kind = match kind_bits {
                    0 => 0,
                    2 => 1,
                    _ => return Ok(()), // 0-RTT: never negotiated by us.
                };
                if kind == 0 {
                    let Some(token_len) = read_varint(data, &mut at) else {
                        break;
                    };
                    at = at.saturating_add(token_len as usize);
                    if at > data.len() {
                        break;
                    }
                }
                let Some(len) = read_varint(data, &mut at) else {
                    break;
                };
                let packet_end = at.saturating_add(len as usize);
                if packet_end > data.len() {
                    break;
                }
                if kind == 0 && !scid.is_empty() {
                    // The server's source connection ID becomes our
                    // destination connection ID.
                    self.peer_cid = scid.to_vec();
                }
                let mut packet = data[pos..packet_end].to_vec();
                let pn_offset = at - pos;
                let opened = {
                    let space = &self.spaces[kind];
                    space.keys.as_ref().and_then(|keys| {
                        Self::open_packet(keys, &mut packet, pn_offset, space.largest_recv)
                    })
                };
                if let Some((pn, plain)) = opened {
                    self.on_packet(kind, pn, &plain, now)?;
                }
                pos = packet_end;
            } else {
                let pn_offset = 1 + self.local_cid.len();
                if pn_offset > data.len() {
                    break;
                }
                let mut packet = data[pos..].to_vec();
                let opened = {
                    let space = &self.spaces[2];
                    space.keys.as_ref().and_then(|keys| {
                        Self::open_packet(keys, &mut packet, pn_offset, space.largest_recv)
                    })
                };
                if let Some((pn, plain)) = opened {
                    self.on_packet(2, pn, &plain, now)?;
                }
                break;
            }
        }
        Ok(())
    }

    fn on_packet(&mut self, kind: usize, pn: u64, plain: &[u8], now: Instant) -> Result<()> {
        {
            let space = &mut self.spaces[kind];
            if space.ack.contains(pn) {
                return Ok(());
            }
            space.ack.insert(pn);
            space.ack_pending = true;
            space.largest_recv = Some(space.largest_recv.map_or(pn, |l| l.max(pn)));
        }
        let mut pos = 0;
        let mut frames = Vec::new();
        while pos < plain.len() {
            let Some(frame) = Frame::decode(plain, &mut pos) else {
                return Err(Error::Network("malformed QUIC frame".into()));
            };
            frames.push(frame);
        }
        for frame in frames {
            self.on_frame(kind, frame, now)?;
            if self.response.is_some() {
                break;
            }
        }
        Ok(())
    }

    fn on_frame(&mut self, kind: usize, frame: Frame, now: Instant) -> Result<()> {
        // RFC 9000 §12.4. Initial keys are public and handshake keys exist
        // before the certificate is checked, so anything but the handshake
        // itself could come from anyone on the path. 1-RTT keys (space 2)
        // exist only once TLS has verified the server.
        if kind != 2
            && !matches!(
                frame,
                Frame::Padding
                    | Frame::Ping
                    | Frame::Ack(_)
                    | Frame::Crypto { .. }
                    | Frame::ConnectionClose { app: false, .. }
            )
        {
            return Err(Error::Network(
                "QUIC frame not allowed before the handshake completes".into(),
            ));
        }
        match frame {
            Frame::Padding | Frame::Ping => {}
            Frame::Ack(ack) => self.on_ack(kind, ack, now)?,
            Frame::Crypto { offset, data } => self.on_crypto(kind, offset, &data)?,
            Frame::Stream {
                id,
                offset,
                data,
                fin,
            } => self.on_stream(id, offset, &data, fin)?,
            Frame::MaxData(limit) => {
                self.conn_send.update(limit);
            }
            Frame::MaxStreamData { id, max } => {
                if id == 0 {
                    self.stream_send.update(max);
                }
            }
            Frame::MaxStreams { bidi, max } => {
                if bidi {
                    if let Some(params) = self.params.as_mut() {
                        params.max_streams_bidi = max;
                    }
                } else if let Some(params) = self.params.as_mut() {
                    params.max_streams_uni = max;
                }
            }
            Frame::HandshakeDone => self.handshake_done = true,
            Frame::PathChallenge(data) => {
                let _ = self.send_frames(2, vec![Frame::PathResponse(data)], false);
            }
            Frame::ConnectionClose { app, code, reason } => {
                let kind = if app { "application" } else { "transport" };
                return Err(Error::Network(format!(
                    "peer closed the QUIC connection ({kind} {code}): {}",
                    String::from_utf8_lossy(&reason)
                )));
            }
            Frame::ResetStream { id, code, .. } => {
                if id == 0 {
                    return Err(Error::Network(format!(
                        "response stream reset by peer (code {code})"
                    )));
                }
            }
            Frame::StopSending { id: 0, .. } => {
                return Err(Error::Network(
                    "peer asked us to stop the request stream".into(),
                ));
            }
            Frame::StopSending { .. } => {}
            _ => {}
        }
        Ok(())
    }

    fn on_crypto(&mut self, kind: usize, offset: u64, data: &[u8]) -> Result<()> {
        let delta = {
            let space = &mut self.spaces[kind];
            space.recv_crypto.insert(offset, data)
        };
        if delta.is_empty() {
            return Ok(());
        }
        match kind {
            0 => {
                self.tls
                    .read_hs(&delta)
                    .map_err(|e| Error::Network(format!("TLS handshake failed: {e}")))?;
            }
            1 => {
                if self.spaces[1].keys.is_some() {
                    self.tls
                        .read_hs(&delta)
                        .map_err(|e| Error::Network(format!("TLS handshake failed: {e}")))?;
                } else {
                    self.spaces[1].deferred_crypto.extend_from_slice(&delta);
                }
            }
            _ => {
                // Post-handshake messages (NewSessionTicket): parse, ignore.
                let _ = self.tls.read_hs(&delta);
            }
        }
        self.flush_tls_writes()?;
        Ok(())
    }

    fn on_ack(&mut self, kind: usize, ack: AckFrame, now: Instant) -> Result<()> {
        if ack.ranges.is_empty() {
            return Ok(());
        }
        let largest = ack.ranges[0].1;
        let mut rtt_sample = None;
        let mut acked_bytes = 0u64;
        let mut lost_frames = Vec::new();
        {
            let space = &mut self.spaces[kind];
            if let Some(sent) = space.sent.get(&largest) {
                let sample = now.saturating_duration_since(sent.time);
                if space.largest_acked.is_none_or(|old| largest > old) {
                    rtt_sample = Some(sample);
                }
            }
            let acked_pns: Vec<u64> = space
                .sent
                .keys()
                .copied()
                .filter(|pn| ack.ranges.iter().any(|&(lo, hi)| *pn >= lo && *pn <= hi))
                .collect();
            for pn in acked_pns {
                if let Some(sent) = space.sent.remove(&pn) {
                    acked_bytes += sent.size;
                }
            }
            let loss_delay = self.rtt.latest.max(Duration::from_millis(1)) * 9 / 8;
            let lost: Vec<u64> = space
                .sent
                .iter()
                .filter(|(pn, sent)| {
                    **pn <= largest && (largest - **pn >= 3 || sent.time + loss_delay <= now)
                })
                .map(|(pn, _)| *pn)
                .collect();
            for pn in &lost {
                if let Some(sent) = space.sent.remove(pn) {
                    lost_frames.extend(sent.frames);
                    lost_frames.push(Frame::Ping);
                }
            }
            space.largest_acked = Some(space.largest_acked.map_or(largest, |l| l.max(largest)));
            space.pto_count = 0;
            space.pto_deadline = if space.sent.is_empty() {
                None
            } else {
                Some(now + self.rtt.pto(Duration::from_millis(25)))
            };
        }
        if let Some(sample) = rtt_sample {
            self.rtt.sample(sample);
        }
        self.cc.on_ack(acked_bytes, now, self.rtt.latest);
        if !lost_frames.is_empty() {
            self.cc.on_loss(now);
            for frame in lost_frames {
                self.retransmit(kind, frame)?;
            }
        }
        Ok(())
    }

    fn retransmit(&mut self, kind: usize, frame: Frame) -> Result<()> {
        match frame {
            Frame::Crypto { offset, data } => {
                let mut sent = 0usize;
                while sent < data.len() {
                    let end = (sent + MAX_DATAGRAM - 160).min(data.len());
                    let chunk = data[sent..end].to_vec();
                    self.send_frames(
                        kind,
                        vec![Frame::Crypto {
                            offset: offset + sent as u64,
                            data: chunk.clone(),
                        }],
                        kind == 0,
                    )?;
                    sent = end;
                }
            }
            Frame::Stream {
                id,
                offset,
                data,
                fin,
            } => {
                let mut sent = 0usize;
                if data.is_empty() {
                    self.send_frames(
                        kind,
                        vec![Frame::Stream {
                            id,
                            offset,
                            data: Vec::new(),
                            fin,
                        }],
                        false,
                    )?;
                }
                while sent < data.len() {
                    let end = (sent + MAX_DATAGRAM - 160).min(data.len());
                    let chunk = data[sent..end].to_vec();
                    let last = end == data.len();
                    self.send_frames(
                        kind,
                        vec![Frame::Stream {
                            id,
                            offset: offset + sent as u64,
                            data: chunk,
                            fin: fin && last,
                        }],
                        false,
                    )?;
                    sent = end;
                }
            }
            Frame::Ping => {
                self.send_frames(kind, vec![Frame::Ping], false)?;
            }
            _ => {}
        }
        Ok(())
    }

    fn on_stream(&mut self, id: u64, offset: u64, data: &[u8], fin: bool) -> Result<()> {
        // Only stream 0 (our request) and server-initiated unidirectional
        // streams (control/QPACK, ids 0b11 mod 4) are expected.
        let uni = id & 0x03 == 0x03;
        if id != 0 && !uni {
            return Ok(());
        }
        let highest = offset + data.len() as u64;
        let flow_limit = if id == 0 {
            BODY_LIMIT as u64 + (1 << 16)
        } else {
            1 << 16
        };
        let mut stream = self.streams.remove(&id).unwrap_or_else(|| {
            let mut stream = RecvStream::new(flow_limit);
            if uni {
                stream.kind = Some(StreamKind::Unknown);
            } else {
                stream.kind = Some(StreamKind::Request);
            }
            stream
        });
        if highest > stream.highest {
            let growth = highest - stream.highest;
            if stream.flow.extend(highest).is_err() {
                self.streams.insert(id, stream);
                return Err(Error::Network("peer exceeded stream flow control".into()));
            }
            if self.conn_recv.extend(self.conn_recv.used + growth).is_err() {
                self.streams.insert(id, stream);
                return Err(Error::Network(
                    "peer exceeded connection flow control".into(),
                ));
            }
            stream.highest = highest;
        }
        if fin {
            // A retransmitted FIN repeats the same end offset; keep the
            // furthest one seen (the stream cannot end twice).
            stream.fin_at = Some(stream.fin_at.map_or(highest, |at| at.max(highest)));
        }
        // Extend the receive windows once they are more than half consumed,
        // so a long response is never blocked by our own flow control.
        let mut updates = Vec::new();
        if self.conn_recv.should_extend() {
            let limit = self.conn_recv.used + (8 << 20);
            self.conn_recv.update_limit(limit);
            updates.push(Frame::MaxData(limit));
        }
        if stream.flow.should_extend() {
            let limit = stream.flow.used + (8 << 20);
            stream.flow.update_limit(limit);
            updates.push(Frame::MaxStreamData { id, max: limit });
        }
        let fresh = stream.reasm.insert(offset, data);
        let had_fresh = !fresh.is_empty();
        if had_fresh {
            stream.buffer.extend_from_slice(&fresh);
        }
        // An empty STREAM frame with FIN still completes the response.
        if had_fresh || fin {
            self.parse_stream(&mut stream, id, uni)?;
        }
        self.streams.insert(id, stream);
        for frame in updates {
            self.send_frames(2, vec![frame], false)?;
        }
        Ok(())
    }

    fn parse_stream(&mut self, stream: &mut RecvStream, id: u64, uni: bool) -> Result<()> {
        if uni && stream.kind == Some(StreamKind::Unknown) {
            let mut pos = 0;
            let Some(kind) = read_varint(&stream.buffer, &mut pos) else {
                return Ok(());
            };
            stream.buffer.drain(..pos);
            stream.kind = Some(match kind {
                0x00 => StreamKind::Control,
                0x01 => StreamKind::Push,
                0x02 => StreamKind::QpackEncoder,
                0x03 => StreamKind::QpackDecoder,
                _ => StreamKind::Unknown,
            });
        }
        match stream.kind {
            Some(StreamKind::Request) => self.parse_request_stream(stream, id),
            Some(StreamKind::Control) => {
                let mut pos = 0;
                // SETTINGS/GOAWAY and other control frames: read and ignore.
                while let Some((frame, used)) = h3::read_frame(&stream.buffer[pos..]) {
                    if let h3::H3Frame::GoAway(_) = frame {
                        // Server will not accept new requests; the current one
                        // may still complete.
                    }
                    pos += used;
                }
                stream.buffer.drain(..pos);
                Ok(())
            }
            Some(StreamKind::QpackEncoder) => {
                if self.qpack.feed_encoder(&mut stream.buffer).is_err() {
                    return Err(Error::Network("bad QPACK encoder stream".into()));
                }
                self.retry_blocked()
            }
            _ => {
                // Our own QPACK encoder stream is unused (we send no encoder
                // instructions) and push is disabled.
                stream.buffer.clear();
                Ok(())
            }
        }
    }

    /// Retry request streams whose HEADERS block was waiting for the peer's
    /// QPACK encoder stream (dynamic table inserts).
    fn retry_blocked(&mut self) -> Result<()> {
        let blocked: Vec<u64> = self
            .streams
            .iter()
            .filter(|(_, stream)| stream.blocked && stream.kind == Some(StreamKind::Request))
            .map(|(id, _)| *id)
            .collect();
        for id in blocked {
            let Some(mut stream) = self.streams.remove(&id) else {
                continue;
            };
            let result = self.parse_stream(&mut stream, id, false);
            self.streams.insert(id, stream);
            result?;
        }
        Ok(())
    }

    fn parse_request_stream(&mut self, stream: &mut RecvStream, id: u64) -> Result<()> {
        let mut pos = 0;
        while pos < stream.buffer.len() {
            let Some((frame, used)) = h3::read_frame(&stream.buffer[pos..]) else {
                break;
            };
            pos += used;
            match frame {
                h3::H3Frame::Headers(payload) => {
                    let section = match self.qpack.decode(payload) {
                        Ok(h3::Section::Decoded(section)) => section,
                        Ok(h3::Section::Blocked) => {
                            // Keep this HEADERS frame at the front of the
                            // buffer and retry when the encoder stream inserts
                            // the referenced entries.
                            stream.blocked = true;
                            stream.buffer.drain(..pos);
                            return Ok(());
                        }
                        Err(()) => {
                            return Err(Error::Network("bad QPACK header block".into()));
                        }
                    };
                    stream.blocked = false;
                    let status = section
                        .status()
                        .ok_or_else(|| Error::Network("response has no :status".into()))?;
                    let headers = section
                        .headers()
                        .map(|(name, value)| (name.clone(), value.clone()))
                        .collect();
                    self.response_headers = Some((status, headers));
                    stream.headers_seen = true;
                }
                h3::H3Frame::Data(payload) => {
                    if self.body.len() + payload.len() > BODY_LIMIT {
                        return Err(Error::TooLarge);
                    }
                    self.body.extend_from_slice(payload);
                }
                _ => {}
            }
        }
        stream.buffer.drain(..pos);
        if stream.complete() && !stream.blocked && self.response.is_none() {
            let Some((status, headers)) = self.response_headers.take() else {
                return Err(Error::Network(
                    "response stream ended without headers".into(),
                ));
            };
            self.response = Some(H3Response {
                status,
                headers,
                body: std::mem::take(&mut self.body),
            });
            let _ = id;
        }
        Ok(())
    }

    fn on_retry(&mut self, new_dcid: Vec<u8>, token: Vec<u8>) -> Result<()> {
        if self.retried || new_dcid.is_empty() {
            return Ok(());
        }
        self.retried = true;
        self.token = token;
        self.peer_cid = new_dcid.clone();
        self.tls = Self::make_tls(&self.name, &self.local_cid)?;
        self.spaces = [Space::default(), Space::default(), Space::default()];
        self.spaces[0].keys = Some(self.suite.keys(&new_dcid, Side::Client, quic::Version::V1));
        self.output_space = 0;
        self.params = None;
        self.request_sent = false;
        self.handshake_done = false;
        self.pump()?;
        Ok(())
    }

    fn advance(&mut self, deadline: Instant) -> Result<()> {
        self.socket.set_read_timeout(Some(POLL)).ok();
        let mut buf = [0u8; 2048];
        loop {
            let now = Instant::now();
            if now >= deadline {
                return Err(Error::Timeout);
            }
            self.pump()?;
            if self.response.is_some() {
                self.close();
                return Ok(());
            }
            // PTO expiry: retransmit the oldest outstanding packet (or ping).
            let mut pto_due = None;
            for (kind, space) in self.spaces.iter_mut().enumerate() {
                if let Some(due) = space.pto_deadline
                    && now >= due
                    && !space.sent.is_empty()
                {
                    space.pto_count += 1;
                    pto_due = Some(kind);
                    break;
                }
            }
            if let Some(kind) = pto_due {
                let frames = {
                    let space = &self.spaces[kind];
                    if space.pto_count > MAX_PTO_COUNT {
                        return Err(Error::Timeout);
                    }
                    space
                        .sent
                        .iter()
                        .find(|(_, sent)| sent.ack_eliciting)
                        .map(|(_, sent)| sent.frames.clone())
                        .unwrap_or_default()
                };
                if frames.is_empty() {
                    self.send_frames(kind, vec![Frame::Ping], false)?;
                } else {
                    for frame in frames {
                        self.retransmit(kind, frame)?;
                    }
                }
                let pto = self.pto(kind);
                self.spaces[kind].pto_deadline = Some(now + pto);
                continue;
            }
            match self.socket.recv(&mut buf) {
                Ok(n) => {
                    let datagram = buf[..n].to_vec();
                    self.handle_datagram(&datagram, Instant::now())?;
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {}
                Err(e) => return Err(Error::Network(format!("QUIC recv failed: {e}"))),
            }
        }
    }

    fn close(&mut self) {
        if self.close_sent {
            return;
        }
        self.close_sent = true;
        let _ = self.send_frames(
            2,
            vec![Frame::ConnectionClose {
                app: true,
                code: 0x100, // H3_NO_ERROR
                reason: Vec::new(),
            }],
            false,
        );
    }
}

impl SendFlow {
    fn update(&mut self, limit: u64) {
        self.limit = self.limit.max(limit);
    }
}

// ------------------------------------------------------------- entry point

fn bind_socket(addr: SocketAddr) -> Result<UdpSocket> {
    let bind: SocketAddr = if addr.is_ipv4() {
        "0.0.0.0:0".parse().expect("valid bind address")
    } else {
        "[::]:0".parse().expect("valid bind address")
    };
    let socket = UdpSocket::bind(bind)
        .map_err(|e| Error::Network(format!("QUIC socket bind failed: {e}")))?;
    socket
        .connect(addr)
        .map_err(|e| Error::Network(format!("QUIC connect failed: {e}")))?;
    Ok(socket)
}

/// Perform one HTTP/3 request over a fresh QUIC connection.
///
/// Any failure (DNS, UDP, TLS, QUIC, HTTP/3) is an `Err`: the caller falls
/// back to the HTTP/1.1 path.
pub(crate) fn fetch(request: H3Request) -> Result<H3Response> {
    let deadline = request.deadline;
    let addrs: Vec<SocketAddr> = (request.connect_host.as_str(), request.port)
        .to_socket_addrs()
        .map_err(|e| Error::Network(format!("QUIC DNS failed: {e}")))?
        .collect();
    let Some(addr) = addrs.first().copied() else {
        return Err(Error::Network("QUIC DNS returned no addresses".into()));
    };
    let socket = bind_socket(addr)?;
    let mut conn = Connection::new(socket, request)?;
    conn.advance(deadline)?;
    conn.response
        .take()
        .ok_or_else(|| Error::Network("QUIC connection ended without a response".into()))
}

// ------------------------------------------------------------------ tests

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varint_round_trip() {
        // RFC 9000 Appendix A.1 examples.
        for (value, bytes) in [
            (0u64, &[0x00][..]),
            (37, &[0x25][..]),
            (15293, &[0x7b, 0xbd][..]),
            (494878333, &[0x9d, 0x7f, 0x3e, 0x7d][..]),
            (
                151_288_809_941_952_652,
                &[0xc2, 0x19, 0x7c, 0x5e, 0xff, 0x14, 0xe8, 0x8c][..],
            ),
        ] {
            let mut out = Vec::new();
            write_varint(value, &mut out);
            assert_eq!(out, bytes, "encoding {value}");
            assert_eq!(varint_len(value), bytes.len());
            let mut pos = 0;
            assert_eq!(read_varint(&out, &mut pos), Some(value));
            assert_eq!(pos, out.len());
        }
        // Truncated and 2-bit-prefix mismatch cases.
        assert_eq!(read_varint(&[0x40], &mut 0), None);
    }

    #[test]
    fn packet_number_encoding() {
        // RFC 9000 Appendix A.2: 0xac5c02 with largest acked 0xabe8b3 needs
        // 2 bytes; 0xace8fe needs 3.
        assert_eq!(pn_len_for(0xac5c02, Some(0xabe8b3)), 2);
        assert_eq!(pn_len_for(0xace8fe, Some(0xabe8b3)), 3);
        // RFC 9000 A.3 decoding examples.
        assert_eq!(decode_pn(Some(0xa82f30ea), 0x9b32, 2), 0xa82f9b32);
        assert_eq!(decode_pn(Some(0xa82f30ea), 0xa82f9b32, 4), 0xa82f9b32);
        assert_eq!(decode_pn(None, 0, 1), 0);
        assert_eq!(decode_pn(Some(0xff), 0x01, 1), 0x101);
    }

    #[test]
    fn ack_ranges_merge() {
        let mut ranges = AckRanges::default();
        for pn in [0, 1, 2, 5, 4, 10] {
            ranges.insert(pn);
        }
        assert_eq!(ranges.ranges(), &[(10, 10), (4, 5), (0, 2)]);
        ranges.insert(3);
        assert_eq!(ranges.ranges(), &[(10, 10), (0, 5)]);
        ranges.insert(9);
        ranges.insert(6);
        assert_eq!(ranges.ranges(), &[(9, 10), (0, 6)]);
        // Duplicates do not corrupt the ranges.
        ranges.insert(5);
        assert_eq!(ranges.ranges(), &[(9, 10), (0, 6)]);
        assert!(ranges.contains(0) && ranges.contains(10) && !ranges.contains(7));
    }

    #[test]
    fn frame_round_trip() {
        let frames = vec![
            Frame::Ping,
            Frame::Ack(AckFrame {
                largest: 42,
                delay: 0,
                ranges: vec![(42, 42), (40, 40), (35, 38)],
            }),
            Frame::Crypto {
                offset: 7,
                data: vec![1, 2, 3, 4],
            },
            Frame::Stream {
                id: 0,
                offset: 5,
                data: b"hello".to_vec(),
                fin: true,
            },
            Frame::MaxData(1 << 20),
            Frame::MaxStreamData { id: 0, max: 4096 },
            Frame::MaxStreams {
                bidi: true,
                max: 100,
            },
            Frame::PathChallenge([9; 8]),
            Frame::PathResponse([7; 8]),
            Frame::HandshakeDone,
            Frame::ConnectionClose {
                app: true,
                code: 0x100,
                reason: b"bye".to_vec(),
            },
        ];
        let mut buf = Vec::new();
        for frame in &frames {
            frame.encode(&mut buf);
        }
        let mut pos = 0;
        let mut decoded = Vec::new();
        while pos < buf.len() {
            decoded.push(Frame::decode(&buf, &mut pos).expect("decode"));
        }
        assert_eq!(decoded, frames);
    }

    #[test]
    fn ack_frame_round_trip() {
        let ack = Frame::Ack(AckFrame {
            largest: 100,
            delay: 3,
            ranges: vec![(90, 100), (80, 85), (1, 2)],
        });
        let mut buf = Vec::new();
        ack.encode(&mut buf);
        let mut pos = 0;
        assert_eq!(Frame::decode(&buf, &mut pos), Some(ack));
        assert_eq!(pos, buf.len());
    }

    /// Someone on the path knows the Initial keys (they derive from the
    /// connection ID, sent in clear) and can complete a key exchange, but has
    /// no certificate: a response in those packets must never be accepted.
    #[test]
    fn responses_before_the_handshake_completes_are_refused() {
        let mut forged = vec![0x01, 0x03, 0x00, 0x00, 0xd9]; // HEADERS, :status 200
        forged.extend_from_slice(&[0x00, 0x06]); // DATA
        forged.extend_from_slice(b"forged");
        for kind in [0, 1] {
            let attacker = UdpSocket::bind("127.0.0.1:0").unwrap();
            let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
            socket.connect(attacker.local_addr().unwrap()).unwrap();
            let mut conn = Connection::new(
                socket,
                H3Request {
                    connect_host: "127.0.0.1".into(),
                    sni: "bank.example".into(),
                    port: 443,
                    authority: "bank.example".into(),
                    method: "GET".into(),
                    path: "/".into(),
                    headers: Vec::new(),
                    deadline: Instant::now() + Duration::from_secs(60),
                },
            )
            .unwrap();
            let secret = conn.peer_cid.clone();
            if kind == 1 {
                conn.spaces[1].keys =
                    Some(conn.suite.keys(&secret, Side::Client, quic::Version::V1));
            }
            let packet = Connection::build_packet(
                &conn.suite.keys(&secret, Side::Server, quic::Version::V1),
                kind,
                0,
                b"attacker",
                &conn.local_cid,
                &[],
                None,
                &[Frame::Stream {
                    id: 0,
                    offset: 0,
                    data: forged.clone(),
                    fin: true,
                }],
                true,
            )
            .unwrap();
            let result = conn.handle_datagram(&packet, Instant::now());
            assert!(
                conn.response.is_none(),
                "space {kind}: a forged response was accepted"
            );
            assert!(result.is_err(), "space {kind}: the connection must fail");
        }
    }

    #[test]
    fn recv_flow_control() {
        let mut flow = RecvFlow::new(100);
        assert_eq!(flow.extend(10), Ok(10));
        assert_eq!(flow.extend(5), Ok(0));
        assert_eq!(flow.extend(60), Ok(50));
        assert_eq!(flow.extend(101), Err(()));
        assert_eq!(flow.used, 60);
        assert!(flow.should_extend());
        flow.update_limit(200);
        assert_eq!(flow.extend(150), Ok(90));
        assert_eq!(flow.used, 150);
    }

    #[test]
    fn send_flow_control() {
        let mut flow = SendFlow::new(10);
        assert!(flow.can_send(10));
        assert!(flow.record(7));
        assert!(!flow.can_send(4));
        assert!(!flow.record(4));
        assert_eq!(flow.sent, 7);
        flow.update(20);
        assert!(flow.record(4));
        assert_eq!(flow.sent, 11);
    }

    #[test]
    fn reassembly_orders_and_deduplicates() {
        let mut reasm = Reasm::default();
        assert_eq!(reasm.insert(5, b"world"), Vec::<u8>::new());
        assert_eq!(reasm.insert(0, b"hello"), b"helloworld".to_vec());
        assert_eq!(reasm.insert(0, b"hello"), Vec::<u8>::new());
        assert_eq!(reasm.insert(3, b"lo"), Vec::<u8>::new());
        assert_eq!(reasm.insert(10, b"!"), b"!".to_vec());
    }

    #[test]
    fn stream_with_fin_waits_for_the_gap() {
        let mut stream = RecvStream::new(1 << 16);
        // "world" arrives first in a FIN-carrying frame: the stream ends at
        // offset 10, but only a suffix is contiguous, so it is not complete.
        stream.fin_at = Some(10);
        stream.reasm.insert(5, b"world");
        assert!(!stream.complete());
        // The retransmitted prefix fills the hole; now the whole stream is
        // present and may be parsed (no truncated body).
        stream.reasm.insert(0, b"hello");
        assert!(stream.complete());
        // A stale duplicate FIN does not move the end backwards.
        stream.fin_at = Some(10);
        assert!(stream.complete());
    }

    #[test]
    fn congestion_newreno_basics() {
        let mut cc = Congestion::new();
        let initial = cc.cwnd;
        cc.on_sent(1200);
        assert_eq!(cc.bytes_in_flight, 1200);
        cc.on_ack(1200, Instant::now(), Duration::from_millis(50));
        assert_eq!(cc.bytes_in_flight, 0);
        assert!(cc.cwnd > initial);
        let grown = cc.cwnd;
        cc.on_loss(Instant::now());
        assert_eq!(cc.cwnd, grown / 2);
        assert_eq!(cc.ssthresh, cc.cwnd);
    }
}
