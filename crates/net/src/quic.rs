//! Minimal QUIC v1 client (RFC 9000/9001/9002) for HTTP/3.
//!
//! A connected UDP socket, rustls's `quic` API for the TLS handshake and
//! packet/header keys (the ring provider does the AEAD and header protection),
//! and our own packet spaces, ACK ranges, loss detection/PTO, NewReno
//! congestion control, flow control and stream reassembly. No migration, no
//! 0-RTT; key updates only when the server starts one.
//!
//! The requests to one server share a connection ([`Pool`]): each is a stream
//! of it, sent by the thread that makes the request, which then waits. The
//! connection's own thread reads, and ends with it ([`IDLE_TIMEOUT`]).
//!
//! Memory is bounded: a response body by [`BODY_LIMIT`], what arrives out of
//! order by the advertised flow-control windows (which never let a server
//! send more than [`MAX_RECEIVED`] on a stream), handshake data by
//! [`MAX_CRYPTO_GAP`].

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::net::{SocketAddr, UdpSocket};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use ring::aead::{AES_128_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use rustls::Side;
use rustls::crypto::ring::cipher_suite::TLS13_AES_128_GCM_SHA256;
use rustls::pki_types::ServerName;
use rustls::quic::{self, KeyChange, Keys, PacketKey, PacketKeySet, Secrets};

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
/// Our receive windows, as Chromium's (transport parameters 0x04 to 0x07).
const CONN_WINDOW: u64 = 15 * 1024 * 1024;
const STREAM_WINDOW: u64 = 6 * 1024 * 1024;
/// Most bytes a server may send on one stream: the largest body and room for
/// headers and framing.
const MAX_RECEIVED: u64 = BODY_LIMIT as u64 + (2 << 20);
/// Unidirectional streams the server may open (transport parameter 0x09).
const MAX_SERVER_STREAMS: u64 = 103;
/// How far ahead of the contiguous part handshake data may arrive.
const MAX_CRYPTO_GAP: u64 = 64 * 1024;
/// Pieces of one stream waiting for a gap to be filled.
const MAX_PIECES: usize = 16 * 1024;
/// Ranges of received packet numbers remembered; older numbers count as
/// received.
const MAX_ACK_RANGES: usize = 64;
/// AEAD tag length for all TLS 1.3 suites.
const TAG_LEN: usize = 16;
/// The bit of a short header that says which keys the packet has.
const KEY_PHASE: u8 = 0x04;
/// Header-protection sample length (AES-128/ChaCha20 QUIC).
const SAMPLE_LEN: usize = 16;
/// Give up after this many PTOs without progress.
const MAX_PTO_COUNT: u32 = 6;
/// How long one `recv` waits before timers are checked and what was received
/// is acknowledged (less than the 25 ms we may take).
const POLL: Duration = Duration::from_millis(20);
/// A connection without requests ends after this long (servers forget it
/// after 30 seconds, as our parameters say, or earlier, as theirs do).
const IDLE_TIMEOUT: Duration = Duration::from_secs(25);
/// Payload of the packets that carry several frames.
const PAYLOAD: usize = MAX_DATAGRAM - 100;
/// Connection IDs of the server kept for later (it may give us two at once).
const MAX_SPARE_CIDS: usize = 8;
/// Client-initiated streams for the HTTP/3 control stream and for what the
/// QPACK decoder says.
const CONTROL_STREAM: u64 = 2;
const DECODER_STREAM: u64 = 6;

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
    /// Everything below is taken as received (a range was forgotten).
    floor: u64,
}

impl AckRanges {
    pub fn contains(&self, pn: u64) -> bool {
        pn < self.floor || self.ranges.iter().any(|&(lo, hi)| pn >= lo && pn <= hi)
    }

    /// Record `pn`, merging it into a neighbour when adjacent/overlapping.
    pub fn insert(&mut self, pn: u64) {
        if let Some((_, last)) = self.ranges.first_mut()
            && pn == *last + 1
        {
            *last = pn;
            return;
        }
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
        if merged.len() > MAX_ACK_RANGES {
            merged.truncate(MAX_ACK_RANGES);
            self.floor = merged[MAX_ACK_RANGES - 1].0;
        }
        self.ranges = merged;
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
    /// What the peer may send in all, as advertised.
    limit: u64,
    used: u64,
    window: u64,
    /// `limit` never exceeds this.
    most: u64,
}

impl RecvFlow {
    /// `window`: what the transport parameters advertised.
    pub fn new(window: u64, most: u64) -> RecvFlow {
        RecvFlow {
            limit: window,
            used: 0,
            window,
            most,
        }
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

    /// The new limit to advertise once more than half of the window is used,
    /// never above `most`.
    pub fn grant(&mut self) -> Option<u64> {
        let limit = (self.used + self.window).min(self.most);
        if (self.limit - self.used) * 2 >= self.window || limit <= self.limit {
            return None;
        }
        self.limit = limit;
        Some(limit)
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

    /// How many bytes may be sent now.
    pub fn room(&self) -> u64 {
        self.limit.saturating_sub(self.sent)
    }
}

// ------------------------------------------------------------------ frames

/// What ends a packet by which a server says that it does not know the
/// connection any more (RFC 9000 §10.3).
type ResetToken = [u8; 16];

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
    NewConnectionId {
        seq: u64,
        retire: u64,
        cid: Vec<u8>,
        reset: ResetToken,
    },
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
    /// Whether it has to arrive: a lost one is sent again.
    fn is_needed(&self) -> bool {
        matches!(
            self,
            Frame::Crypto { .. }
                | Frame::Stream { .. }
                | Frame::MaxData(_)
                | Frame::MaxStreamData { .. }
                | Frame::RetireConnectionId(_)
                | Frame::ResetStream { .. }
                | Frame::StopSending { .. }
        )
    }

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
            Frame::NewConnectionId {
                seq,
                retire,
                cid,
                reset,
            } => {
                out.push(0x18);
                write_varint(*seq, out);
                write_varint(*retire, out);
                out.push(cid.len() as u8);
                out.extend_from_slice(cid);
                out.extend_from_slice(reset);
            }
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
                let seq = read_varint(buf, pos)?;
                let retire = read_varint(buf, pos)?;
                let cid = read_cid(buf, pos)?.to_vec();
                let reset = read_bytes(buf, pos, 16)?.try_into().ok()?;
                Frame::NewConnectionId {
                    seq,
                    retire,
                    cid,
                    reset,
                }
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
        // Chromium's guess (RFC 9002 §6.2.2 would wait a second for a lost
        // ClientHello).
        Rtt {
            latest: Duration::from_millis(100),
            smoothed: Duration::from_millis(100),
            variance: Duration::from_millis(50),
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

    /// `acked` bytes sent at `sent` arrived.
    fn on_ack(&mut self, acked: u64, sent: Instant) {
        self.bytes_in_flight = self.bytes_in_flight.saturating_sub(acked);
        if self.recovery_start.is_some_and(|start| sent <= start) {
            return;
        }
        if self.cwnd < self.ssthresh {
            self.cwnd += acked;
        } else {
            self.cwnd += self.max_datagram * acked / self.cwnd.max(1);
        }
    }

    /// Something sent at `sent` was lost: once per round trip the window is
    /// halved.
    fn on_loss(&mut self, sent: Instant, now: Instant) {
        if self.recovery_start.is_some_and(|start| sent <= start) {
            return;
        }
        self.cwnd = (self.cwnd / 2).max(2 * self.max_datagram);
        self.ssthresh = self.cwnd;
        self.recovery_start = Some(now);
    }
}

// ------------------------------------------------------- handshake helpers

/// The QUIC key suite: TLS_AES_128_GCM_SHA256 with ring's QUIC AEAD/HP.
pub(crate) fn quic_suite() -> quic::Suite {
    let tls13 = TLS13_AES_128_GCM_SHA256
        .tls13()
        .expect("TLS 1.3 cipher suite");
    quic::Suite {
        suite: tls13,
        quic: tls13.quic.expect("QUIC support in ring provider"),
    }
}

/// The TLS client config for QUIC: ALPN `h3`, certificates judged as on the
/// HTTP/1.1 path.
pub(crate) fn tls_config(certs: Arc<crate::certs::Verifier>) -> rustls::ClientConfig {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = rustls::ClientConfig::builder_with_provider(provider)
        // Chrome sends an ECH GREASE extension on every ClientHello;
        // `with_ech` also selects TLS 1.3 only, which is all QUIC uses.
        .with_ech(rustls::crypto::ring::hpke::grease_mode())
        .expect("ECH GREASE setup")
        .dangerous()
        .with_custom_certificate_verifier(certs)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"h3".to_vec()];
    config.cert_decompressors = crate::tcp::cert_decompressors();
    config
}

/// From the system's generator.
pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut out = [0u8; N];
    let provider = rustls::crypto::ring::default_provider();
    provider.secure_random.fill(&mut out).expect("system RNG");
    out
}

/// The integrity tag of a Retry packet (RFC 9001 §5.8): `packet` without its
/// tag, in answer to an Initial packet to `original_dcid`.
pub(crate) fn retry_tag(original_dcid: &[u8], packet: &[u8]) -> [u8; TAG_LEN] {
    const KEY: [u8; 16] = [
        0xbe, 0x0c, 0x69, 0x0b, 0x9f, 0x66, 0x57, 0x5a, 0x1d, 0x76, 0x6b, 0x54, 0xe3, 0x68, 0xc8,
        0x4e,
    ];
    const NONCE: [u8; 12] = [
        0x46, 0x15, 0x99, 0xd3, 0x5d, 0x63, 0x2b, 0xf2, 0x23, 0x98, 0x25, 0xbb,
    ];
    let mut pseudo = Vec::with_capacity(1 + original_dcid.len() + packet.len());
    pseudo.push(original_dcid.len() as u8);
    pseudo.extend_from_slice(original_dcid);
    pseudo.extend_from_slice(packet);
    let key = UnboundKey::new(&AES_128_GCM, &KEY).expect("key length");
    let tag = LessSafeKey::new(key)
        .seal_in_place_separate_tag(
            Nonce::assume_unique_for_key(NONCE),
            Aad::from(pseudo),
            &mut [],
        )
        .expect("tag of an empty plaintext");
    tag.as_ref().try_into().expect("tag length")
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
    tp(&mut out, 0x04, &int(CONN_WINDOW)); // initial_max_data
    tp(&mut out, 0x05, &int(STREAM_WINDOW)); // initial_max_stream_data_bidi_local
    tp(&mut out, 0x06, &int(STREAM_WINDOW)); // initial_max_stream_data_bidi_remote
    tp(&mut out, 0x07, &int(STREAM_WINDOW)); // initial_max_stream_data_uni
    tp(&mut out, 0x08, &int(100)); // initial_max_streams_bidi
    tp(&mut out, 0x09, &int(MAX_SERVER_STREAMS)); // initial_max_streams_uni
    tp(&mut out, 0x0f, scid); // initial_source_connection_id
    tp(&mut out, 0x20, &int(65_536)); // max_datagram_frame_size
    // Chromium's Google-only parameters (quiche constants 0x3127/0x3128).
    tp(&mut out, 0x3127, &int(30_000)); // initial_round_trip_time (µs, advisory)
    tp(&mut out, 0x3128, b"ORIG"); // google_connection_options
    out
}

/// The peer's transport parameters we need.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PeerParams {
    /// The connection IDs the server saw and chose, which only it can vouch
    /// for: `original_destination_connection_id`,
    /// `initial_source_connection_id`, `retry_source_connection_id`.
    original_dcid: Option<Vec<u8>>,
    initial_scid: Option<Vec<u8>>,
    retry_scid: Option<Vec<u8>>,
    max_data: u64,
    max_stream_bidi: u64,
    max_stream_uni: u64,
    max_streams_bidi: u64,
    max_streams_uni: u64,
    max_ack_delay: Duration,
    /// It forgets a quiet connection after this long.
    idle: Option<Duration>,
    reset: Option<ResetToken>,
}

impl PeerParams {
    fn parse(bytes: &[u8]) -> Result<PeerParams> {
        let mut params = PeerParams {
            original_dcid: None,
            initial_scid: None,
            retry_scid: None,
            max_data: 0,
            max_stream_bidi: 0,
            max_stream_uni: 0,
            max_streams_bidi: 0,
            max_streams_uni: 0,
            max_ack_delay: Duration::from_millis(25),
            idle: None,
            reset: None,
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
                0x00 => params.original_dcid = Some(value.to_vec()),
                0x01 => {
                    let idle = number().filter(|ms| *ms > 0);
                    params.idle = idle.map(Duration::from_millis);
                }
                0x02 => params.reset = value.try_into().ok(),
                0x0f => params.initial_scid = Some(value.to_vec()),
                0x10 => params.retry_scid = Some(value.to_vec()),
                0x04 => params.max_data = number().unwrap_or(0),
                0x06 => params.max_stream_bidi = number().unwrap_or(0),
                0x07 => params.max_stream_uni = number().unwrap_or(0),
                0x08 => params.max_streams_bidi = number().unwrap_or(0),
                0x09 => params.max_streams_uni = number().unwrap_or(0),
                0x0b => {
                    // (RFC 9000 §18.2: 2^14 and more are invalid. The
                    // timers could not hold them either.)
                    let delay = number().unwrap_or(25);
                    if delay >= 1 << 14 {
                        return Err(Error::Network("bad transport parameters".into()));
                    }
                    params.max_ack_delay = Duration::from_millis(delay);
                }
                _ => {}
            }
        }
        Ok(params)
    }
}

/// Handshake or stream bytes reassembled in order, tolerating reordering and
/// overlap.
#[derive(Debug, Default)]
pub(crate) struct Reasm {
    /// Everything below was returned.
    pub next: u64,
    /// Pieces after a gap, which do not overlap.
    pending: BTreeMap<u64, Vec<u8>>,
}

impl Reasm {
    /// Insert a chunk; returns the newly contiguous bytes in order.
    pub fn insert(&mut self, offset: u64, data: &[u8]) -> Vec<u8> {
        let skip = self.next.saturating_sub(offset).min(data.len() as u64);
        let mut data = &data[skip as usize..];
        let mut at = offset + skip;
        if self.pending.is_empty() && at == self.next {
            self.next += data.len() as u64;
            return data.to_vec();
        }
        // Keep only what no other piece holds.
        while !data.is_empty() {
            let known = match self.pending.range(..=at).next_back() {
                Some((start, piece)) => (start + piece.len() as u64).saturating_sub(at),
                None => 0,
            };
            if known > 0 {
                let n = known.min(data.len() as u64);
                data = &data[n as usize..];
                at += n;
                continue;
            }
            let gap = match self.pending.range(at..).next() {
                Some((start, _)) => start - at,
                None => u64::MAX,
            };
            let n = gap.min(data.len() as u64);
            self.pending.insert(at, data[..n as usize].to_vec());
            data = &data[n as usize..];
            at += n;
        }
        let mut out = Vec::new();
        while let Some(piece) = self.pending.remove(&self.next) {
            self.next += piece.len() as u64;
            if out.is_empty() {
                out = piece;
            } else {
                out.extend_from_slice(&piece);
            }
        }
        out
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
    /// Packets that want an acknowledgement and have none yet.
    unacked: u32,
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
    /// Of no interest: the peer's QPACK decoder, pushes, a response nobody
    /// waits for any more.
    Ignored,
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
    /// The HTTP/3 frame whose payload is arriving, and how much is missing.
    frame: Option<(u64, u64)>,
    /// A HEADERS block referenced dynamic QPACK entries that had not arrived
    /// yet; the block is still at the front of `buffer`.
    blocked: bool,
}

impl RecvStream {
    fn new(kind: StreamKind) -> RecvStream {
        RecvStream {
            kind: Some(kind),
            flow: RecvFlow::new(STREAM_WINDOW, MAX_RECEIVED),
            ..RecvStream::default()
        }
    }

    /// Read frame headers and hand the payload of every frame but HEADERS to
    /// `payload` as it arrives, without waiting for the whole frame. Stops at
    /// a HEADERS frame (`true`) or for lack of bytes.
    fn frames(&mut self, mut payload: impl FnMut(u64, &[u8], u64) -> Result<()>) -> Result<bool> {
        let mut pos = 0;
        let headers = loop {
            if let Some((kind, missing)) = &mut self.frame {
                if *kind == h3::FRAME_HEADERS {
                    break true;
                }
                let n =
                    (self.buffer.len() - pos).min(usize::try_from(*missing).unwrap_or(usize::MAX));
                payload(*kind, &self.buffer[pos..pos + n], *missing)?;
                pos += n;
                *missing -= n as u64;
                if *missing > 0 {
                    break false;
                }
                self.frame = None;
            }
            let mut at = pos;
            let (Some(kind), Some(len)) = (
                read_varint(&self.buffer, &mut at),
                read_varint(&self.buffer, &mut at),
            ) else {
                break false;
            };
            pos = at;
            self.frame = Some((kind, len));
        };
        self.buffer.drain(..pos);
        Ok(headers)
    }

    /// Whether the whole stream has been received: FIN seen and all bytes
    /// before its offset reassembled contiguously.
    fn complete(&self) -> bool {
        self.fin_at.is_some_and(|at| self.reasm.next >= at)
    }
}

/// What goes out on one of our streams.
struct SendStream {
    data: Vec<u8>,
    /// How much of it is under way, and of the stream before it.
    sent: usize,
    offset: u64,
    flow: SendFlow,
    /// The stream ends with `data`.
    fin: bool,
}

impl SendStream {
    fn new(data: Vec<u8>, fin: bool) -> SendStream {
        SendStream {
            data,
            sent: 0,
            offset: 0,
            flow: SendFlow::new(0),
            fin,
        }
    }
}

/// The keys of the 1-RTT packets before and after those in use
/// (RFC 9001 §6).
struct KeyUpdates {
    /// The bit packets under the keys in use carry.
    phase: bool,
    /// The lowest packet number received under them.
    first: u64,
    /// For what arrives late.
    old: Option<Box<dyn PacketKey>>,
    next: PacketKeySet,
    secrets: Secrets,
}

impl KeyUpdates {
    fn new(mut secrets: Secrets) -> KeyUpdates {
        KeyUpdates {
            phase: false,
            first: 0,
            old: None,
            next: secrets.next_packet_keys(),
            secrets,
        }
    }

    /// Decrypt a packet without header protection; the first one under the
    /// next keys makes them the ones in `keys`.
    fn open(&mut self, keys: &mut Keys, packet: &mut [u8], pn: u64, at: usize) -> Option<Vec<u8>> {
        let phase = packet[0] & KEY_PHASE != 0;
        if phase == self.phase {
            self.first = self.first.min(pn);
            return decrypt(&*keys.remote.packet, packet, pn, at);
        }
        if pn < self.first {
            return decrypt(self.old.as_deref()?, packet, pn, at);
        }
        let plain = decrypt(&*self.next.remote, packet, pn, at)?;
        let next = std::mem::replace(&mut self.next, self.secrets.next_packet_keys());
        self.old = Some(std::mem::replace(&mut keys.remote.packet, next.remote));
        keys.local.packet = next.local;
        (self.phase, self.first) = (phase, pn);
        Some(plain)
    }
}

/// Remove `packet`'s header protection: its number and where its payload
/// starts.
fn unprotect(
    key: &dyn quic::HeaderProtectionKey,
    packet: &mut [u8],
    pn_offset: usize,
    largest: Option<u64>,
) -> Option<(u64, usize)> {
    let sample_start = pn_offset + 4;
    let sample: [u8; SAMPLE_LEN] = packet
        .get(sample_start..sample_start + SAMPLE_LEN)?
        .try_into()
        .ok()?;
    let (before, rest) = packet.split_at_mut(pn_offset);
    let (pn_area, _) = rest.split_at_mut(4);
    key.decrypt_in_place(&sample, &mut before[0], pn_area)
        .ok()?;
    let pn_len = (packet[0] & 0x03) as usize + 1;
    let mut truncated = 0u64;
    for byte in &packet[pn_offset..pn_offset + pn_len] {
        truncated = (truncated << 8) | *byte as u64;
    }
    Some((decode_pn(largest, truncated, pn_len), pn_offset + pn_len))
}

/// The payload of `packet`, number `pn`, which starts at `at`.
fn decrypt(key: &dyn PacketKey, packet: &mut [u8], pn: u64, at: usize) -> Option<Vec<u8>> {
    let (header, payload) = packet.split_at_mut(at);
    let plain = key.decrypt_in_place(pn, header, payload).ok()?;
    Some(plain.to_vec())
}

/// A request under way.
struct Exchange {
    headers: Option<(u16, Vec<(String, String)>)>,
    body: Vec<u8>,
    /// When something of the response arrived last.
    progress: Instant,
    result: Option<Result<H3Response>>,
    /// There is a result.
    done: Arc<Condvar>,
}

impl Exchange {
    /// The first result counts.
    fn finish(&mut self, result: Result<H3Response>) {
        if self.result.is_none() {
            self.result = Some(result);
            self.done.notify_one();
        }
    }
}

/// A completed HTTP/3 response.
#[derive(Debug, PartialEq)]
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
    /// Without credentials: on connections of its own.
    pub anonymous: bool,
    /// The server has to have answered by then,
    pub answer_by: Instant,
    /// and the connection has to be there.
    pub deadline: Instant,
    pub tls: Arc<rustls::ClientConfig>,
}

/// One QUIC connection.
pub(crate) struct Connection {
    socket: UdpSocket,
    tls: quic::ClientConnection,
    suite: quic::Suite,
    local_cid: Vec<u8>,
    /// Where our packets go: a random ID, then the one a Retry packet named,
    /// then the one of the server's first Initial packet.
    peer_cid: Vec<u8>,
    /// The random one.
    original_dcid: Vec<u8>,
    retry_scid: Option<Vec<u8>>,
    token: Vec<u8>,
    /// A packet of the server was decrypted.
    heard: bool,
    /// When the last packet came, or we asked for one.
    heard_at: Instant,
    /// The number of the server's connection ID in use and its token, and
    /// those it gave us for later.
    peer_cid_seq: u64,
    reset: Option<ResetToken>,
    spare_cids: BTreeMap<u64, (Vec<u8>, ResetToken)>,
    spaces: [Space; 3],
    updates: Option<KeyUpdates>,
    output_space: usize,
    params: Option<PeerParams>,
    exchanges: BTreeMap<u64, Exchange>,
    /// The stream of the next request.
    next_stream: u64,
    outgoing: BTreeMap<u64, SendStream>,
    /// 1-RTT frames the congestion window has no room for yet.
    waiting: VecDeque<Frame>,
    streams: BTreeMap<u64, RecvStream>,
    qpack: h3::QpackDecoder,
    conn_recv: RecvFlow,
    conn_send: SendFlow,
    cc: Congestion,
    rtt: Rtt,
    /// It takes no more requests: the server said so, or it was forgotten.
    draining: bool,
    /// Why it ended.
    failed: Option<Error>,
    /// The last request ended.
    used: Instant,
    /// The reader waits for longer than timers can: whoever sends sees to
    /// them until something arrives.
    asleep: bool,
}

impl Connection {
    fn new(socket: UdpSocket, sni: &str, config: Arc<rustls::ClientConfig>) -> Result<Connection> {
        let local_cid = random_bytes::<8>().to_vec();
        let dcid = random_bytes::<8>().to_vec();
        let name = ServerName::try_from(sni.to_owned())
            .map_err(|e| Error::Network(format!("invalid server name: {e}")))?;
        let suite = quic_suite();
        let tls = quic::ClientConnection::new(
            config,
            quic::Version::V1,
            name,
            encode_transport_params(&local_cid),
        )
        .map_err(|e| Error::Network(format!("QUIC TLS setup failed: {e}")))?;
        let mut spaces = [Space::default(), Space::default(), Space::default()];
        spaces[0].keys = Some(suite.keys(&dcid, Side::Client, quic::Version::V1));
        // The control stream: type 0 and SETTINGS.
        let mut control = Vec::new();
        write_varint(0x00, &mut control);
        h3::write_frame(h3::FRAME_SETTINGS, &h3::settings_payload(), &mut control);
        let mut conn = Connection {
            socket,
            tls,
            suite,
            local_cid,
            peer_cid: dcid.clone(),
            original_dcid: dcid,
            retry_scid: None,
            token: Vec::new(),
            heard: false,
            heard_at: Instant::now(),
            peer_cid_seq: 0,
            reset: None,
            spare_cids: BTreeMap::new(),
            conn_recv: RecvFlow::new(CONN_WINDOW, 1 << 61),
            conn_send: SendFlow::new(0),
            cc: Congestion::new(),
            rtt: Rtt::default(),
            spaces,
            updates: None,
            output_space: 0,
            params: None,
            exchanges: BTreeMap::new(),
            next_stream: 0,
            outgoing: BTreeMap::from([(CONTROL_STREAM, SendStream::new(control, false))]),
            waiting: VecDeque::new(),
            streams: BTreeMap::new(),
            qpack: h3::QpackDecoder::new(65_536),
            draining: false,
            failed: None,
            used: Instant::now(),
            asleep: false,
        };
        conn.pump(true)?;
        Ok(conn)
    }

    /// Whether it takes another request.
    fn has_room(&self) -> bool {
        let streams = self.params.as_ref().map_or(100, |p| p.max_streams_bidi);
        self.failed.is_none()
            && !self.draining
            && self.next_stream >> 2 < streams
            && !self.is_forgotten()
    }

    /// Whether nothing happened for so long that the server may not know
    /// this connection any more.
    fn is_forgotten(&self) -> bool {
        self.exchanges.is_empty() && self.used.elapsed() >= self.idle()
    }

    /// How long it may be without requests.
    fn idle(&self) -> Duration {
        let theirs = self.params.as_ref().and_then(|p| p.idle);
        theirs.map_or(IDLE_TIMEOUT, |idle| (idle / 4 * 3).min(IDLE_TIMEOUT))
    }

    /// Send `request` as soon as the server is verified; its stream.
    fn start(&mut self, request: &H3Request) -> u64 {
        let mut fields = vec![
            (":method".to_owned(), request.method.clone()),
            (":scheme".to_owned(), "https".to_owned()),
            (":authority".to_owned(), request.authority.clone()),
            (":path".to_owned(), request.path.clone()),
        ];
        for (name, value) in &request.headers {
            if name.starts_with(':') {
                continue;
            }
            fields.push((name.to_ascii_lowercase(), value.clone()));
        }
        let section = h3::encode_field_section(&fields);
        let mut data = Vec::with_capacity(section.len() + 8);
        h3::write_frame(h3::FRAME_HEADERS, &section, &mut data);
        let id = self.next_stream;
        self.next_stream += 4;
        let mut stream = SendStream::new(data, true);
        stream.flow.limit = self.params.as_ref().map_or(0, |p| p.max_stream_bidi);
        self.outgoing.insert(id, stream);
        self.streams
            .insert(id, RecvStream::new(StreamKind::Request));
        self.exchanges.insert(
            id,
            Exchange {
                headers: None,
                body: Vec::new(),
                progress: Instant::now(),
                result: None,
                done: Arc::default(),
            },
        );
        id
    }

    /// The outcome of the request on stream `id`.
    fn take(&mut self, id: u64) -> Option<Result<H3Response>> {
        let result = self.exchanges.get_mut(&id)?.result.take()?;
        self.exchanges.remove(&id);
        self.rest();
        Some(result)
    }

    /// A request ended.
    fn rest(&mut self) {
        self.used = Instant::now();
        if self.draining {
            self.drain();
        }
    }

    /// Take no more requests, and end after those under way.
    fn drain(&mut self) {
        self.draining = true;
        if self.exchanges.is_empty() && self.failed.is_none() {
            self.close();
        }
    }

    /// Nobody waits for stream `id` any more.
    fn cancel(&mut self, id: u64) {
        const REQUEST_CANCELLED: u64 = 0x10c;
        self.exchanges.remove(&id);
        self.ignore(id, REQUEST_CANCELLED);
        let _ = self.flush();
        self.rest();
    }

    /// Take nothing more from stream `id`, and send nothing more.
    fn ignore(&mut self, id: u64, code: u64) {
        self.drop_section(id);
        let unsent = self.outgoing.remove(&id);
        if let Some(stream) = self.streams.get_mut(&id) {
            stream.kind = Some(StreamKind::Ignored);
            stream.buffer = Vec::new();
            self.waiting.push_back(Frame::StopSending { id, code });
        }
        if let Some(stream) = unsent {
            self.waiting.push_back(Frame::ResetStream {
                id,
                code,
                final_size: stream.offset,
            });
        }
    }

    /// The headers on stream `id` are not decoded any more; the server's
    /// table has to keep nothing for them (RFC 9204 §4.4.2).
    fn drop_section(&mut self, id: u64) {
        if self.qpack.is_used() {
            let decoder = decoder_stream(&mut self.outgoing, self.params.as_ref());
            h3::write_prefixed_int(0x40, 6, id, &mut decoder.data);
        }
    }

    /// The end, for everybody who waits.
    fn fail(&mut self, error: Error) {
        for exchange in self.exchanges.values_mut() {
            exchange.finish(Err(error.clone()));
        }
        self.failed.get_or_insert(error);
    }

    fn max_ack_delay(&self, kind: usize) -> Duration {
        match &self.params {
            _ if kind != 2 => Duration::ZERO,
            Some(params) => params.max_ack_delay,
            None => Duration::from_millis(25),
        }
    }

    /// The time until a lost packet is missed.
    fn pto(&self, kind: usize) -> Duration {
        let base = self.rtt.pto(self.max_ack_delay(kind));
        let shift = self.spaces[kind].pto_count.min(10);
        base.saturating_mul(1 << shift)
    }

    /// Flush TLS handshake output, install new keys, and send/queue whatever
    /// became ready. `quiet`: nothing more arrives right now, so what did is
    /// to be acknowledged.
    fn pump(&mut self, quiet: bool) -> Result<()> {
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
        // (Before the server is verified, a resumed TLS session names those
        // of the connection its ticket comes from.)
        if self.params.is_none()
            && self.spaces[2].keys.is_some()
            && let Some(raw) = self.tls.quic_transport_parameters().map(<[u8]>::to_vec)
        {
            let params = PeerParams::parse(&raw)?;
            // RFC 9000 §7.3: whoever made up a connection ID on the way here
            // cannot make up these.
            if params.original_dcid.as_deref() != Some(&*self.original_dcid)
                || params.initial_scid.as_deref() != Some(&*self.peer_cid)
                || params.retry_scid != self.retry_scid
            {
                return Err(Error::Network(
                    "QUIC connection IDs do not match the handshake".into(),
                ));
            }
            self.reset = params.reset;
            self.conn_send = SendFlow::new(params.max_data);
            for (id, stream) in &mut self.outgoing {
                stream.flow.limit = match id & 2 {
                    0 => params.max_stream_bidi,
                    _ => params.max_stream_uni,
                };
            }
            if params.max_streams_bidi < 1 {
                return Err(Error::Network(
                    "peer allows no bidirectional streams".into(),
                ));
            }
            self.params = Some(params);
        }
        self.send_queued_crypto(0)?;
        self.send_queued_crypto(1)?;
        self.flush_acks(quiet)?;
        self.queue_streams();
        self.flush()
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
                Some(KeyChange::OneRtt { keys, next }) => {
                    self.updates = Some(KeyUpdates::new(next));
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

    /// Cut what our streams have to say into frames, as far as the server's
    /// flow control lets them.
    fn queue_streams(&mut self) {
        let Some(params) = self.params.as_ref() else {
            return;
        };
        let (bidi, uni) = (params.max_streams_bidi, params.max_streams_uni);
        self.outgoing.retain(|&id, stream| {
            if id >> 2 >= if id & 2 == 0 { bidi } else { uni } {
                return true;
            }
            while stream.sent < stream.data.len() {
                let len = ((stream.data.len() - stream.sent).min(PAYLOAD - 50) as u64)
                    .min(stream.flow.room())
                    .min(self.conn_send.room());
                if len == 0 {
                    return true;
                }
                let end = stream.sent + len as usize;
                stream.flow.sent += len;
                self.conn_send.sent += len;
                self.waiting.push_back(Frame::Stream {
                    id,
                    offset: stream.offset,
                    data: stream.data[stream.sent..end].to_vec(),
                    fin: stream.fin && end == stream.data.len(),
                });
                stream.offset += len;
                stream.sent = end;
            }
            stream.data.clear();
            stream.sent = 0;
            !stream.fin
        });
    }

    /// Send the waiting frames, several to a packet, while the congestion
    /// window has room.
    fn flush(&mut self) -> Result<()> {
        while !self.waiting.is_empty() && self.spaces[2].keys.is_some() {
            let mut frames = Vec::new();
            let mut size = 0;
            while let Some(frame) = self.waiting.front() {
                size += match frame {
                    Frame::Stream { data, .. } => data.len() + 25,
                    _ => 25,
                };
                if size > PAYLOAD && !frames.is_empty() {
                    break;
                }
                frames.extend(self.waiting.pop_front());
            }
            if !self.cc.can_send(MAX_DATAGRAM as u64) {
                for frame in frames.into_iter().rev() {
                    self.waiting.push_front(frame);
                }
                break;
            }
            self.send_frames(2, frames, false)?;
        }
        Ok(())
    }

    /// Handshake packets are acknowledged at once, others in pairs.
    fn flush_acks(&mut self, quiet: bool) -> Result<()> {
        for kind in 0..3 {
            let space = &mut self.spaces[kind];
            let enough = if kind == 2 && !quiet { 2 } else { 1 };
            if space.unacked < enough || space.keys.is_none() {
                continue;
            }
            space.unacked = 0;
            let ranges = space.ack.ranges().to_vec();
            let largest = ranges.first().map_or(0, |r| r.1);
            // (The delay is one of ours, which no one needs to know.)
            let ack = AckFrame {
                largest,
                delay: 0,
                ranges,
            };
            // (Any datagram with an Initial packet is a large one.)
            self.send_frames(kind, vec![Frame::Ack(ack)], kind == 0)?;
        }
        Ok(())
    }

    /// Encrypt and send one packet carrying `frames`; `false` without keys.
    fn send_frames(&mut self, kind: usize, frames: Vec<Frame>, pad: bool) -> Result<bool> {
        let ack_eliciting = frames.iter().any(Frame::is_ack_eliciting);
        let pn = self.spaces[kind].next_pn;
        let Some(keys) = &self.spaces[kind].keys else {
            return Ok(false);
        };
        let phase = kind == 2 && self.updates.as_ref().is_some_and(|u| u.phase);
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
            phase,
        )?;
        let size = packet.len() as u64;
        self.socket
            .send(&packet)
            .map_err(|e| Error::Network(format!("QUIC send failed: {e}")))?;
        if kind == 1 {
            // RFC 9001 §4.9.1: the Initial keys are public.
            self.discard(0);
        }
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
                    frames: frames.into_iter().filter(Frame::is_needed).collect(),
                },
            );
            if space.pto_deadline.is_none() {
                self.spaces[kind].pto_deadline = Some(now + self.rtt.pto(self.max_ack_delay(kind)));
            }
            self.cc.on_sent(size);
        }
        Ok(true)
    }

    /// Forget a packet number space: its packets are neither read, sent nor
    /// missed any more.
    fn discard(&mut self, kind: usize) {
        let space = std::mem::take(&mut self.spaces[kind]);
        let in_flight: u64 = space.sent.values().map(|sent| sent.size).sum();
        self.cc.bytes_in_flight = self.cc.bytes_in_flight.saturating_sub(in_flight);
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn build_packet(
        keys: &Keys,
        kind: usize,
        pn: u64,
        local_cid: &[u8],
        peer_cid: &[u8],
        token: &[u8],
        largest_acked: Option<u64>,
        frames: &[Frame],
        pad: bool,
        phase: bool,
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
            let phase = if phase { KEY_PHASE } else { 0 };
            header.push(0x40 | phase | (pn_len as u8 - 1));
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
    pub(crate) fn open_packet(
        keys: &Keys,
        packet: &mut [u8],
        pn_offset: usize,
        largest: Option<u64>,
    ) -> Option<(u64, Vec<u8>)> {
        let (pn, at) = unprotect(&*keys.remote.header, packet, pn_offset, largest)?;
        let plain = decrypt(&*keys.remote.packet, packet, pn, at)?;
        Some((pn, plain))
    }

    /// The same for one with a short header.
    fn open_short(&mut self, packet: &mut [u8]) -> Option<(u64, Vec<u8>)> {
        let (space, updates) = (&mut self.spaces[2], self.updates.as_mut()?);
        let keys = space.keys.as_mut()?;
        let pn_offset = 1 + self.local_cid.len();
        let (pn, at) = unprotect(&*keys.remote.header, packet, pn_offset, space.largest_recv)?;
        Some((pn, updates.open(keys, packet, pn, at)?))
    }

    fn handle_datagram(&mut self, data: &[u8], now: Instant) -> Result<()> {
        self.heard_at = now;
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
                let Some(dcid) = read_cid(data, &mut at) else {
                    break;
                };
                let Some(scid) = read_cid(data, &mut at) else {
                    break;
                };
                if dcid != self.local_cid {
                    break;
                }
                if version == 0 && !self.heard {
                    return Err(Error::Network(
                        "QUIC version negotiation (no version 1)".into(),
                    ));
                }
                if version != QUIC_VERSION {
                    break;
                }
                let kind_bits = (first >> 4) & 0x03;
                if kind_bits == 3 {
                    // Retry: everything up to the 16-byte integrity tag is
                    // the token.
                    if at + TAG_LEN < data.len() {
                        let (packet, tag) = data[pos..].split_at(data.len() - pos - TAG_LEN);
                        if retry_tag(&self.peer_cid, packet) == *tag {
                            self.on_retry(scid, packet[at - pos..].to_vec())?;
                        }
                    }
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
                // The server's first source connection ID becomes our
                // destination connection ID, and it keeps it.
                if self.heard && scid != self.peer_cid {
                    pos = packet_end;
                    continue;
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
                    if !self.heard {
                        self.heard = true;
                        self.peer_cid = scid.to_vec();
                    }
                    self.on_packet(kind, pn, &plain, now)?;
                }
                pos = packet_end;
            } else {
                let packet = &data[pos..];
                let ours = packet[1..].starts_with(&self.local_cid);
                match ours
                    .then(|| self.open_short(&mut packet.to_vec()))
                    .flatten()
                {
                    Some((pn, plain)) => self.on_packet(2, pn, &plain, now)?,
                    None if packet.len() > 20
                        && self.reset.is_some_and(|token| packet.ends_with(&token)) =>
                    {
                        return Err(Error::Network(
                            "the server does not know the QUIC connection".into(),
                        ));
                    }
                    None => {}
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
        if frames.iter().any(Frame::is_ack_eliciting) {
            let space = &mut self.spaces[kind];
            // (The server wants to hear of a gap at once.)
            let gap = space.ack.ranges().len() > 1;
            space.unacked += if gap { 2 } else { 1 };
        }
        for frame in frames {
            self.on_frame(kind, frame, now)?;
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
                if let Some(stream) = self.outgoing.get_mut(&id) {
                    stream.flow.update(max);
                }
            }
            Frame::MaxStreams { bidi, max } => {
                if let Some(params) = self.params.as_mut() {
                    let limit = match bidi {
                        true => &mut params.max_streams_bidi,
                        false => &mut params.max_streams_uni,
                    };
                    *limit = (*limit).max(max);
                }
            }
            Frame::HandshakeDone => {
                self.discard(1);
            }
            Frame::PathChallenge(data) => {
                self.waiting.push_back(Frame::PathResponse(data));
            }
            Frame::ConnectionClose { app, code, reason } => {
                let kind = if app { "application" } else { "transport" };
                return Err(Error::Network(format!(
                    "peer closed the QUIC connection ({kind} {code}): {}",
                    String::from_utf8_lossy(&reason)
                )));
            }
            Frame::ResetStream {
                id,
                code,
                final_size,
            } => {
                // (What it had sent counts, received or not.)
                if let Some(stream) = self.streams.remove(&id) {
                    let missed = final_size.saturating_sub(stream.highest);
                    let used = self.conn_recv.used.saturating_add(missed);
                    if self.conn_recv.extend(used).is_err() {
                        return Err(Error::Network(
                            "peer exceeded connection flow control".into(),
                        ));
                    }
                    self.waiting
                        .extend(self.conn_recv.grant().map(Frame::MaxData));
                }
                self.outgoing.remove(&id);
                self.drop_section(id);
                self.refuse(
                    id,
                    Error::Network(format!("response stream reset by peer (code {code})")),
                );
            }
            // (A request is sent whole; the server says so when it has
            // answered without needing all of it.)
            Frame::StopSending { .. } => {}
            Frame::NewConnectionId {
                seq,
                retire,
                cid,
                reset,
            } => {
                if seq > self.peer_cid_seq && self.spare_cids.len() < MAX_SPARE_CIDS {
                    self.spare_cids.insert(seq, (cid, reset));
                }
                if retire > self.peer_cid_seq {
                    let later = self.spare_cids.split_off(&retire);
                    let gone = std::mem::replace(&mut self.spare_cids, later);
                    let Some((seq, (cid, reset))) = self.spare_cids.pop_first() else {
                        return Err(Error::Network("peer left no connection ID".into()));
                    };
                    let old = std::mem::replace(&mut self.peer_cid_seq, seq);
                    self.peer_cid = cid;
                    self.reset = Some(reset);
                    self.waiting.push_back(Frame::RetireConnectionId(old));
                    self.waiting
                        .extend(gone.into_keys().map(Frame::RetireConnectionId));
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn on_crypto(&mut self, kind: usize, offset: u64, data: &[u8]) -> Result<()> {
        let reasm = &mut self.spaces[kind].recv_crypto;
        let end = offset.saturating_add(data.len() as u64);
        if end.saturating_sub(reasm.next) > MAX_CRYPTO_GAP || reasm.pending.len() > MAX_PIECES {
            return Err(Error::Network(
                "QUIC handshake data exceeds the buffer".into(),
            ));
        }
        let delta = reasm.insert(offset, data);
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
        if largest >= self.spaces[kind].next_pn {
            return Err(Error::Network("peer acknowledged an unsent packet".into()));
        }
        let mut rtt_sample = None;
        let mut acked_bytes = 0u64;
        let mut acked_sent = None;
        let mut lost_bytes = 0u64;
        let mut lost_sent = None;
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
                    acked_sent = Some(sent.time);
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
                    lost_bytes += sent.size;
                    lost_sent = Some(sent.time);
                    lost_frames.extend(sent.frames);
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
        if let Some(sent) = acked_sent {
            self.cc.on_ack(acked_bytes, sent);
        }
        if let Some(sent) = lost_sent {
            self.cc.bytes_in_flight = self.cc.bytes_in_flight.saturating_sub(lost_bytes);
            self.cc.on_loss(sent, now);
            // (In front of what was not sent yet.)
            for frame in lost_frames.into_iter().rev() {
                self.retransmit(kind, frame)?;
            }
            self.flush()?;
        }
        Ok(())
    }

    fn retransmit(&mut self, kind: usize, frame: Frame) -> Result<()> {
        let frame = match frame {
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
                return Ok(());
            }
            // Window updates are sent once, so a lost one would stall the
            // server; what counts is the limit now.
            Frame::MaxData(_) => Frame::MaxData(self.conn_recv.limit),
            Frame::MaxStreamData { id, .. } => match self.streams.get(&id) {
                Some(stream) => Frame::MaxStreamData {
                    id,
                    max: stream.flow.limit,
                },
                None => return Ok(()),
            },
            frame => frame,
        };
        self.waiting.push_front(frame);
        Ok(())
    }

    fn on_stream(&mut self, id: u64, offset: u64, data: &[u8], fin: bool) -> Result<()> {
        // Only our requests' and server-initiated unidirectional streams
        // (control/QPACK, ids 0b11 mod 4) are expected. (One not known any
        // more is over.)
        let uni = id & 0x03 == 0x03;
        if !uni && !self.streams.contains_key(&id) {
            return Ok(());
        }
        if uni && id >> 2 >= MAX_SERVER_STREAMS {
            return Err(Error::Network("peer opened too many streams".into()));
        }
        let highest = offset + data.len() as u64;
        let mut stream =
            (self.streams.remove(&id)).unwrap_or_else(|| RecvStream::new(StreamKind::Unknown));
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
        self.waiting
            .extend(self.conn_recv.grant().map(Frame::MaxData));
        let grant = stream.flow.grant();
        self.waiting
            .extend(grant.map(|max| Frame::MaxStreamData { id, max }));
        if stream.reasm.pending.len() > MAX_PIECES {
            return Err(Error::Network("stream in too many pieces".into()));
        }
        let fresh = stream.reasm.insert(offset, data);
        let had_fresh = !fresh.is_empty();
        if had_fresh {
            stream.buffer.extend_from_slice(&fresh);
        }
        // An empty STREAM frame with FIN still completes the response.
        let result = match had_fresh || fin {
            true => self.parse_stream(&mut stream, id, uni),
            false => Ok(()),
        };
        // (Control streams stay for as long as the connection.)
        if uni || !stream.complete() || stream.blocked {
            self.streams.insert(id, stream);
        }
        result?;
        self.flush()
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
                0x02 => StreamKind::QpackEncoder,
                _ => StreamKind::Ignored,
            });
        }
        match stream.kind {
            Some(StreamKind::Request) => self.parse_request_stream(stream, id),
            // SETTINGS and other control frames are read and ignored.
            Some(StreamKind::Control) => {
                let mut goaway = None;
                let headers = stream.frames(|kind, payload, missing| {
                    if kind == h3::FRAME_GOAWAY {
                        // (Without its number, if that came in pieces.)
                        let whole = payload.len() as u64 == missing;
                        let id = whole.then(|| read_varint(payload, &mut 0)).flatten();
                        goaway = Some(id.unwrap_or(u64::MAX));
                    }
                    Ok(())
                })?;
                if headers {
                    return Err(Error::Network("HEADERS on the control stream".into()));
                }
                if let Some(first) = goaway {
                    self.draining = true;
                    let refused: Vec<u64> =
                        self.exchanges.range(first..).map(|(id, _)| *id).collect();
                    for id in refused {
                        self.outgoing.remove(&id);
                        self.refuse(id, Error::Network("request not processed".into()));
                    }
                }
                Ok(())
            }
            Some(StreamKind::QpackEncoder) => {
                if self.qpack.feed_encoder(&mut stream.buffer).is_err() {
                    return Err(Error::Network("bad QPACK encoder stream".into()));
                }
                self.retry_blocked()
            }
            _ => {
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
            if !stream.complete() || stream.blocked {
                self.streams.insert(id, stream);
            }
            result?;
        }
        Ok(())
    }

    /// The request on stream `id` fails, the others go on.
    fn refuse(&mut self, id: u64, error: Error) {
        if let Some(exchange) = self.exchanges.get_mut(&id) {
            exchange.finish(Err(error));
        }
    }

    fn parse_request_stream(&mut self, stream: &mut RecvStream, id: u64) -> Result<()> {
        const INTERNAL_ERROR: u64 = 0x102;
        match self.read_response(stream, id) {
            Err(Broken::Request(error)) => {
                self.refuse(id, error);
                self.drop_section(id);
                stream.kind = Some(StreamKind::Ignored);
                stream.buffer = Vec::new();
                self.waiting.push_back(Frame::StopSending {
                    id,
                    code: INTERNAL_ERROR,
                });
                Ok(())
            }
            Err(Broken::Connection(error)) => Err(error),
            Ok(()) => Ok(()),
        }
    }

    fn read_response(&mut self, stream: &mut RecvStream, id: u64) -> Result<(), Broken> {
        let Some(exchange) = self.exchanges.get_mut(&id) else {
            return Ok(());
        };
        let refused = |why: &str| Broken::Request(Error::Network(why.to_owned()));
        exchange.progress = Instant::now();
        let body = &mut exchange.body;
        while stream
            .frames(|kind, payload, missing| {
                if kind == h3::FRAME_DATA {
                    if missing > (BODY_LIMIT - body.len()) as u64 {
                        return Err(Error::TooLarge);
                    }
                    body.extend_from_slice(payload);
                }
                Ok(())
            })
            .map_err(Broken::Request)?
        {
            // The HEADERS frame is kept at the front of the buffer until it is
            // whole and the encoder stream has inserted what it references.
            let len = stream.frame.map_or(0, |(_, len)| len);
            if len > h3::MAX_FIELD_SECTION as u64 {
                return Err(refused("response headers too large"));
            }
            let Some(payload) = stream.buffer.get(..len as usize) else {
                break;
            };
            let section = match self.qpack.decode(payload) {
                Ok(h3::Section::Decoded(section)) => section,
                Ok(h3::Section::Blocked) => {
                    stream.blocked = true;
                    return Ok(());
                }
                Err(()) => {
                    let why = "bad QPACK header block";
                    return Err(Broken::Connection(Error::Network(why.into())));
                }
            };
            if section.referenced {
                // (Until it knows, the server's table cannot drop the entries.)
                let decoder = decoder_stream(&mut self.outgoing, self.params.as_ref());
                h3::write_prefixed_int(0x80, 7, id, &mut decoder.data);
            }
            stream.blocked = false;
            stream.frame = None;
            stream.buffer.drain(..len as usize);
            let got_final = matches!(exchange.headers, Some((200.., _)));
            match section.status() {
                // (Informational responses come before the final one.)
                Some(status) if !got_final => {
                    let headers = section
                        .headers()
                        .map(|(name, value)| (name.clone(), value.clone()))
                        .collect();
                    exchange.headers = Some((status, headers));
                }
                // Trailers.
                None if got_final => {}
                _ => return Err(refused("unexpected response headers")),
            }
        }
        if stream.complete() && !stream.blocked && exchange.result.is_none() {
            let Some((status, headers)) = exchange.headers.take() else {
                return Err(refused("response stream ended without headers"));
            };
            let body = std::mem::take(&mut exchange.body);
            exchange.finish(Ok(H3Response {
                status,
                headers,
                body,
            }));
        }
        Ok(())
    }

    /// An authentic Retry packet: start over with its token, unless the
    /// server already answered or asked before (RFC 9000 §17.2.5.2). Nothing
    /// was received then, so the first space is all there is to rebuild; the
    /// ClientHello and the packet numbers go on.
    fn on_retry(&mut self, scid: &[u8], token: Vec<u8>) -> Result<()> {
        if self.heard || self.retry_scid.is_some() || scid == self.peer_cid {
            return Ok(());
        }
        self.token = token;
        self.peer_cid = scid.to_vec();
        self.retry_scid = Some(scid.to_vec());
        self.cc = Congestion::new();
        self.rtt = Rtt::default();
        let old = std::mem::take(&mut self.spaces[0]);
        self.spaces[0] = Space {
            keys: Some(self.suite.keys(scid, Side::Client, quic::Version::V1)),
            next_pn: old.next_pn,
            crypto_out: old.crypto_out,
            ..Space::default()
        };
        self.pump(true)
    }

    /// Send again what was not acknowledged in time.
    fn check_timers(&mut self, now: Instant) -> Result<()> {
        // The server may have to hear from us before it can send again what
        // was lost of its handshake (RFC 9002 §6.2.2.1).
        let handshake = usize::from(self.spaces[1].keys.is_some());
        if self.params.is_none()
            && self.spaces.iter().all(|space| space.sent.is_empty())
            && now.saturating_duration_since(self.heard_at) >= self.pto(handshake)
        {
            self.heard_at = now;
            self.send_frames(handshake, vec![Frame::Ping], handshake == 0)?;
        }
        for kind in 0..3 {
            let space = &mut self.spaces[kind];
            if space.sent.is_empty() || space.pto_deadline.is_none_or(|due| now < due) {
                continue;
            }
            space.pto_count += 1;
            if space.pto_count > MAX_PTO_COUNT {
                return Err(self.timed_out());
            }
            // The oldest packet once more (or a ping), whatever the congestion
            // window says.
            let mut frames = (space.sent.values())
                .find(|sent| sent.ack_eliciting)
                .map(|sent| sent.frames.clone())
                .unwrap_or_default();
            if frames.is_empty() {
                frames.push(Frame::Ping);
            }
            self.send_frames(kind, frames, kind == 0)?;
            self.spaces[kind].pto_deadline = Some(now + self.pto(kind));
        }
        Ok(())
    }

    /// How long to wait for the next packet.
    fn poll(&self) -> Duration {
        let quiet = self.exchanges.is_empty()
            && self.spaces[2].unacked == 0
            && self.spaces.iter().all(|space| space.sent.is_empty());
        if quiet {
            (self.idle().saturating_sub(self.used.elapsed())).max(POLL)
        } else {
            POLL
        }
    }

    /// [`Error::Timeout`] when the server never answered: UDP may not get
    /// through. Otherwise it is this server that is slow.
    fn timed_out(&self) -> Error {
        if self.heard {
            Error::Network("the QUIC connection timed out".into())
        } else {
            Error::Timeout
        }
    }

    /// Say goodbye.
    fn close(&mut self) {
        let bye = Frame::ConnectionClose {
            app: true,
            code: 0x100, // H3_NO_ERROR
            reason: Vec::new(),
        };
        let _ = self.send_frames(2, vec![bye], false);
        self.fail(Error::Network("the QUIC connection was closed".into()));
    }
}

/// What a response that cannot be read ends.
enum Broken {
    Request(Error),
    Connection(Error),
}

impl SendFlow {
    fn update(&mut self, limit: u64) {
        self.limit = self.limit.max(limit);
    }
}

/// Our stream for what the QPACK decoder has to say.
fn decoder_stream<'a>(
    outgoing: &'a mut BTreeMap<u64, SendStream>,
    params: Option<&PeerParams>,
) -> &'a mut SendStream {
    outgoing.entry(DECODER_STREAM).or_insert_with(|| {
        let mut stream = SendStream::new(vec![0x03], false);
        stream.flow.limit = params.map_or(0, |p| p.max_stream_uni);
        stream
    })
}

/// A connection ID behind its length, at most 20 bytes (RFC 9000 §17.2).
fn read_cid<'a>(data: &'a [u8], at: &mut usize) -> Option<&'a [u8]> {
    let len = usize::from(*data.get(*at)?);
    *at += 1;
    read_bytes(data, at, len).filter(|cid| cid.len() <= 20)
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

/// Whose requests share a connection.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Key {
    connect_host: String,
    port: u16,
    sni: String,
    anonymous: bool,
}

/// A connection between its reader and those who wait for a response.
struct Shared {
    conn: Mutex<Connection>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The connection to a server; locked while one is being opened, so that
/// requests made meanwhile use the same.
type Slot = Arc<Mutex<Option<Arc<Shared>>>>;

/// The open connections of a profile.
#[derive(Default)]
pub(crate) struct Pool {
    slots: Mutex<HashMap<Key, Slot>>,
}

impl Pool {
    /// Perform one HTTP/3 request.
    ///
    /// Any failure (DNS, UDP, TLS, QUIC, HTTP/3) is an `Err`: the caller falls
    /// back to the TCP path.
    pub(crate) fn fetch(&self, request: &H3Request) -> Result<H3Response> {
        let (shared, opened) = self.connection(request)?;
        match shared.exchange(request) {
            // The server closed the connection meanwhile, or lost it.
            Err(Failure::Used(error)) if !opened && error != Error::TooLarge => {}
            Err(Failure::Used(error) | Failure::New(error)) => return Err(error),
            Ok(response) => return Ok(response),
        }
        lock(&shared.conn).drain();
        let (shared, _) = self.connection(request)?;
        shared
            .exchange(request)
            .map_err(|(Failure::Used(error) | Failure::New(error))| error)
    }

    /// A connection for `request`, and whether it is a new one.
    fn connection(&self, request: &H3Request) -> Result<(Arc<Shared>, bool)> {
        let key = Key {
            connect_host: request.connect_host.clone(),
            port: request.port,
            sni: request.sni.clone(),
            anonymous: request.anonymous,
        };
        let slot = lock(&self.slots).entry(key).or_default().clone();
        let mut slot = lock(&slot);
        if let Some(shared) = &*slot
            && lock(&shared.conn).has_room()
        {
            return Ok((shared.clone(), false));
        }
        let addrs = crate::tcp::resolve(&request.connect_host, request.port)
            .map_err(|e| Error::Network(format!("QUIC DNS failed: {e}")))?;
        let Some(addr) = addrs.first().copied() else {
            return Err(Error::Network("QUIC DNS returned no addresses".into()));
        };
        let socket = bind_socket(addr)?;
        let reader =
            (socket.try_clone()).map_err(|e| Error::Network(format!("QUIC socket: {e}")))?;
        let shared = Arc::new(Shared {
            conn: Mutex::new(Connection::new(socket, &request.sni, request.tls.clone())?),
        });
        let own = shared.clone();
        std::thread::Builder::new()
            .name("lumen-quic".to_owned())
            .stack_size(256 << 10)
            .spawn(move || own.read(&reader))
            .map_err(|e| Error::Network(format!("QUIC thread: {e}")))?;
        *slot = Some(shared.clone());
        drop(slot);
        // (Those that ended meanwhile.)
        lock(&self.slots).retain(|_, slot| {
            slot.try_lock().is_err()
                || Arc::strong_count(slot) > 1
                || (lock(slot).as_ref()).is_some_and(|s| lock(&s.conn).failed.is_none())
        });
        Ok((shared, true))
    }

    /// Start over with every server. (Requests under way finish.)
    pub(crate) fn clear(&self) {
        let slots: Vec<Slot> = lock(&self.slots).drain().map(|(_, slot)| slot).collect();
        for slot in slots {
            // (A slot in use is connecting, for requests already under way.)
            if let Some(shared) = slot.try_lock().ok().and_then(|mut slot| slot.take()) {
                lock(&shared.conn).drain();
            }
        }
    }
}

/// How a request failed: with a connection that had worked, or with one that
/// never did.
enum Failure {
    Used(Error),
    New(Error),
}

impl Shared {
    fn exchange(&self, request: &H3Request) -> Result<H3Response, Failure> {
        let mut conn = lock(&self.conn);
        let id = conn.start(request);
        let done = conn.exchanges[&id].done.clone();
        let failed = conn.failed.clone();
        if let Some(error) = failed.or_else(|| conn.pump(false).err()) {
            conn.fail(error);
        }
        loop {
            if let Some(result) = conn.take(id) {
                return result.map_err(|error| match conn.params.is_some() {
                    true => Failure::Used(error),
                    false => Failure::New(error),
                });
            }
            let now = Instant::now();
            let connected = conn.params.is_some();
            let progress = conn.exchanges.get(&id).map_or(now, |e| e.progress);
            let until = match connected {
                true => progress + crate::TIMEOUT,
                false if conn.heard => request.deadline,
                false => request.answer_by,
            };
            if now >= until {
                let error = conn.timed_out();
                if connected {
                    conn.cancel(id);
                    return Err(Failure::New(error));
                }
                conn.fail(error);
                continue;
            }
            let wait = if conn.asleep { POLL } else { until - now };
            let waited = done.wait_timeout(conn, wait.min(until - now));
            conn = waited.unwrap_or_else(PoisonError::into_inner).0;
            if conn.asleep
                && let Err(error) = conn.check_timers(Instant::now())
            {
                conn.fail(error);
            }
        }
    }

    /// The connection's thread.
    fn read(&self, socket: &UdpSocket) {
        use std::io::ErrorKind as K;
        let mut buf = [0u8; 2048];
        let mut poll = Duration::ZERO;
        loop {
            let wanted = {
                let mut conn = lock(&self.conn);
                let wanted = conn.poll();
                conn.asleep = wanted > POLL;
                wanted
            };
            if poll != wanted {
                poll = wanted;
                socket.set_read_timeout(Some(poll)).ok();
            }
            let received = socket.recv(&mut buf);
            let now = Instant::now();
            let mut conn = lock(&self.conn);
            conn.asleep = false;
            let result = match received {
                Ok(n) => conn
                    .handle_datagram(&buf[..n], now)
                    .and_then(|()| conn.pump(false)),
                // (Nobody listens there. Later on this could be anyone's
                // word.)
                Err(e) if e.kind() == K::ConnectionReset && !conn.heard => {
                    Err(Error::Network("QUIC port unreachable".into()))
                }
                Err(e) if matches!(e.kind(), K::WouldBlock | K::TimedOut | K::ConnectionReset) => {
                    conn.pump(true)
                }
                Err(e) => Err(Error::Network(format!("QUIC recv failed: {e}"))),
            };
            if let Err(error) = result.and_then(|()| conn.check_timers(now)) {
                conn.fail(error);
            }
            if conn.failed.is_none() && conn.is_forgotten() {
                conn.close();
            }
            if conn.failed.is_some() {
                return;
            }
        }
    }
}

// ------------------------------------------------------------------ tests

/// For `crate::damaged`: a connection that takes `plain`, the frames of one
/// packet, as if it had been decrypted after the handshake.
#[cfg(test)]
pub(crate) fn read_frames(plain: &[u8]) {
    let (mut conn, _peer) = tests::connection();
    conn.spaces[2].keys = Some(quic_suite().keys(b"any", Side::Client, quic::Version::V1));
    for pn in 0..2 {
        if conn.on_packet(2, pn, plain, Instant::now()).is_err() {
            break;
        }
    }
    conn.pto(2);
}

/// The same for transport parameters.
#[cfg(test)]
pub(crate) fn read_parameters(bytes: &[u8]) {
    let (mut conn, _peer) = tests::connection();
    conn.params = PeerParams::parse(bytes).ok();
    conn.spaces[2].pto_count = 10;
    let _ = Instant::now() + conn.pto(2);
}

/// An authentic first answer of the server with a damaged datagram behind it.
#[cfg(test)]
pub(crate) fn read_datagram(data: &[u8]) {
    let (mut conn, _peer) = tests::connection();
    let mut datagram = data.to_vec();
    if let Some(to) = datagram.get_mut(6..14) {
        to.copy_from_slice(&conn.local_cid);
    }
    let _ = conn.handle_datagram(&datagram, Instant::now());
}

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
            Frame::NewConnectionId {
                seq: 2,
                retire: 1,
                cid: vec![5; 8],
                reset: [6; 16],
            },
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

    /// A connection that has sent its first packet to the socket returned.
    pub(super) fn connection() -> (Connection, UdpSocket) {
        let peer = UdpSocket::bind("127.0.0.1:0").unwrap();
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        socket.connect(peer.local_addr().unwrap()).unwrap();
        let request = H3Request {
            connect_host: "127.0.0.1".into(),
            sni: "bank.example".into(),
            port: 443,
            authority: "bank.example".into(),
            method: "GET".into(),
            path: "/".into(),
            headers: Vec::new(),
            anonymous: false,
            answer_by: Instant::now() + Duration::from_secs(60),
            deadline: Instant::now() + Duration::from_secs(60),
            tls: crate::tcp::Tcp::new().quic_config(false),
        };
        let mut conn = Connection::new(socket, &request.sni, request.tls.clone()).unwrap();
        assert_eq!(conn.start(&request), 0);
        (conn, peer)
    }

    /// An Initial packet anyone who sees `conn`'s first one can make.
    fn initial(conn: &Connection, scid: &[u8], pn: u64, frame: Frame) -> Vec<u8> {
        let keys = quic_suite().keys(&conn.original_dcid, Side::Server, quic::Version::V1);
        let to = &conn.local_cid;
        Connection::build_packet(&keys, 0, pn, scid, to, &[], None, &[frame], true, false).unwrap()
    }

    #[test]
    fn retry_integrity_tag() {
        // RFC 9001 Appendix A.4.
        let packet = b"\xff\x00\x00\x00\x01\x00\x08\xf0\x67\xa5\x50\x2a\x42\x62\xb5token";
        let tag = [
            0x04, 0xa2, 0x65, 0xba, 0x2e, 0xff, 0x4d, 0x82, 0x90, 0x58, 0xfb, 0x3f, 0x0f, 0x24,
            0x96, 0xba,
        ];
        let dcid = [0x83, 0x94, 0xc8, 0xf0, 0x3e, 0x51, 0x57, 0x08];
        assert_eq!(retry_tag(&dcid, packet), tag);
    }

    /// Only an authentic Retry, and only as the first answer, changes
    /// anything; connection IDs come from packets that decrypt.
    #[test]
    fn injected_packets_do_not_redirect_the_connection() {
        let retry = |conn: &Connection, scid: &[u8], dcid: &[u8]| {
            let mut packet = vec![0xf0, 0, 0, 0, 1, conn.local_cid.len() as u8];
            packet.extend_from_slice(&conn.local_cid);
            packet.push(scid.len() as u8);
            packet.extend_from_slice(scid);
            packet.extend_from_slice(b"token");
            let tag = retry_tag(dcid, &packet);
            packet.extend_from_slice(&tag);
            packet
        };
        let now = Instant::now();
        let (mut conn, _peer) = connection();
        let first = conn.peer_cid.clone();
        let forged = retry(&conn, b"evil", b"guessed!");
        conn.handle_datagram(&forged, now).unwrap();
        assert_eq!((&conn.peer_cid, conn.token.len()), (&first, 0));
        let mut broken = initial(&conn, b"evil", 0, Frame::Ping);
        *broken.last_mut().unwrap() ^= 1;
        conn.handle_datagram(&broken, now).unwrap();
        assert_eq!(conn.peer_cid, first);

        // The first Retry counts: same ClientHello, next packet number.
        let hello = conn.spaces[0].crypto_out.clone();
        let sent = conn.spaces[0].next_pn;
        let authentic = retry(&conn, b"next", &first);
        conn.handle_datagram(&authentic, now).unwrap();
        assert_eq!(conn.peer_cid, b"next");
        assert_eq!(conn.token, b"token");
        assert_eq!(conn.spaces[0].crypto_out, hello);
        assert!(conn.spaces[0].next_pn > sent);
        let second = retry(&conn, b"evil", b"next");
        conn.handle_datagram(&second, now).unwrap();
        assert_eq!(conn.peer_cid, b"next");

        // After any answer of the server a Retry is too late, and so is
        // another connection ID.
        let (mut conn, _peer) = connection();
        assert_eq!(conn.timed_out(), Error::Timeout);
        let answer = initial(&conn, b"server", 0, Frame::Ping);
        conn.handle_datagram(&answer, now).unwrap();
        assert_eq!(conn.peer_cid, b"server");
        assert_ne!(conn.timed_out(), Error::Timeout);
        let late = retry(&conn, b"evil", b"server");
        conn.handle_datagram(&late, now).unwrap();
        let other = initial(&conn, b"evil", 1, Frame::Ping);
        conn.handle_datagram(&other, now).unwrap();
        assert_eq!(conn.peer_cid, b"server");
        assert!(!conn.spaces[0].ack.contains(1));
    }

    #[test]
    fn handshake_data_far_ahead_is_refused() {
        let crypto = |offset| Frame::Crypto {
            offset,
            data: vec![0; 100],
        };
        let (mut conn, _peer) = connection();
        let near = initial(&conn, b"server", 0, crypto(MAX_CRYPTO_GAP - 100));
        conn.handle_datagram(&near, Instant::now()).unwrap();
        let far = initial(&conn, b"server", 1, crypto(MAX_CRYPTO_GAP - 99));
        assert!(conn.handle_datagram(&far, Instant::now()).is_err());
    }

    #[test]
    fn overlapping_pieces_are_stored_once() {
        let mut reasm = Reasm::default();
        let data: Vec<u8> = (0..=255).collect();
        for start in (1..200).rev() {
            assert!(reasm.insert(start, &data[start as usize..]).is_empty());
        }
        let stored: usize = reasm.pending.values().map(Vec::len).sum();
        assert_eq!(stored, 255);
        assert_eq!(reasm.insert(0, &data[..3]), data);
        assert!(reasm.pending.is_empty());
    }

    #[test]
    fn forgotten_packet_numbers_count_as_received() {
        let mut ranges = AckRanges::default();
        for i in 0..1000 {
            ranges.insert(i * 2);
        }
        assert_eq!(ranges.ranges().len(), MAX_ACK_RANGES);
        assert_eq!(ranges.ranges()[0], (1998, 1998));
        assert!(ranges.contains(1) && !ranges.contains(1997));
    }

    #[test]
    fn lost_window_updates_are_repeated() {
        let (mut conn, _peer) = connection();
        conn.spaces[2].keys = Some(quic_suite().keys(b"any", Side::Client, quic::Version::V1));
        let chunk = vec![0; STREAM_WINDOW as usize / 2 + 1];
        conn.on_stream(3, 0, &chunk, false).unwrap();
        let update = Frame::MaxStreamData {
            id: 3,
            max: chunk.len() as u64 + STREAM_WINDOW,
        };
        assert_eq!(
            conn.spaces[2].sent[&0].frames,
            std::slice::from_ref(&update)
        );
        for _ in 0..3 {
            conn.send_frames(2, vec![Frame::Ping], false).unwrap();
        }
        let ack = AckFrame {
            largest: 3,
            delay: 0,
            ranges: vec![(1, 3)],
        };
        conn.on_ack(2, ack, Instant::now()).unwrap();
        assert_eq!(conn.spaces[2].sent[&4].frames, [update]);
    }

    /// What the congestion window has no room for goes out later, in order.
    #[test]
    fn requests_wait_for_the_congestion_window() {
        let (mut conn, _peer) = connection();
        conn.spaces[2].keys = Some(quic_suite().keys(b"any", Side::Client, quic::Version::V1));
        let mut params = PeerParams::parse(&[]).unwrap();
        (params.max_streams_bidi, params.max_streams_uni) = (50, 3);
        (params.max_stream_bidi, params.max_stream_uni) = (1 << 20, 1 << 20);
        conn.conn_send = SendFlow::new(1 << 20);
        for stream in conn.outgoing.values_mut() {
            stream.flow.limit = 1 << 20;
        }
        conn.params = Some(params);
        let request = H3Request {
            connect_host: String::new(),
            sni: String::new(),
            port: 443,
            authority: "bank.example".into(),
            method: "GET".into(),
            path: format!("/{}", "x".repeat(2000)),
            headers: Vec::new(),
            anonymous: false,
            answer_by: Instant::now(),
            deadline: Instant::now(),
            tls: crate::tcp::Tcp::new().quic_config(false),
        };
        for _ in 0..60 {
            conn.start(&request);
        }
        conn.queue_streams();
        conn.flush().unwrap();
        assert!(!conn.waiting.is_empty());
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..1000 {
            let space = &conn.spaces[2];
            for frame in space.sent.values().flat_map(|sent| &sent.frames) {
                if let Frame::Stream { id, fin: true, .. } = frame {
                    seen.insert(*id);
                }
            }
            let Some((&last, _)) = space.sent.last_key_value() else {
                break;
            };
            let ack = AckFrame {
                largest: last,
                delay: 0,
                ranges: vec![(0, last)],
            };
            conn.on_ack(2, ack, Instant::now()).unwrap();
            conn.flush().unwrap();
        }
        // (The rest needs more streams than the server allows.)
        assert_eq!(seen, (0..50).map(|n| n * 4).collect());
        assert!(!conn.has_room());
        assert_eq!(conn.outgoing.len(), 12);
    }

    #[test]
    fn a_retired_connection_id_is_replaced() {
        let (mut conn, _peer) = connection();
        let new = |seq, retire| Frame::NewConnectionId {
            seq,
            retire,
            cid: vec![seq as u8; 8],
            reset: [seq as u8; 16],
        };
        let now = Instant::now();
        conn.on_frame(2, new(1, 0), now).unwrap();
        assert_eq!(conn.peer_cid_seq, 0);
        conn.on_frame(2, new(2, 2), now).unwrap();
        assert_eq!((conn.peer_cid_seq, &conn.peer_cid), (2, &vec![2; 8]));
        assert_eq!(conn.reset, Some([2; 16]));
        assert_eq!(
            conn.waiting,
            [Frame::RetireConnectionId(0), Frame::RetireConnectionId(1)]
        );
        assert!(conn.on_frame(2, new(3, 9), now).is_err());
    }

    #[test]
    fn servers_open_only_the_streams_allowed() {
        let (mut conn, _peer) = connection();
        let id = |n: u64| n << 2 | 3;
        assert!(conn.on_stream(id(102), 0, &[0x21], false).is_ok());
        assert!(conn.on_stream(id(103), 0, &[0x21], false).is_err());
    }

    /// Frames are used as they arrive: what is not needed takes no memory,
    /// and a body over the limit is refused by its length.
    #[test]
    fn frames_are_not_collected() {
        let (mut conn, _peer) = connection();
        let mut head = vec![0x01, 0x03, 0x00, 0x00, 0xd9];
        write_varint(0x21, &mut head);
        write_varint(1 << 40, &mut head);
        conn.on_stream(0, 0, &head, false).unwrap();
        let mut offset = head.len() as u64;
        for _ in 0..100 {
            conn.on_stream(0, offset, &[7; 1000], false).unwrap();
            offset += 1000;
            assert!(conn.streams[&0].buffer.is_empty());
        }
        let (mut conn, _peer) = connection();
        let mut head = vec![0x01, 0x03, 0x00, 0x00, 0xd9, 0x00];
        write_varint(BODY_LIMIT as u64 + 1, &mut head);
        conn.on_stream(0, 0, &head, false).unwrap();
        assert_eq!(conn.take(0), Some(Err(Error::TooLarge)));
        // HEADERS are needed whole, so their length is limited.
        let (mut conn, _peer) = connection();
        let mut head = vec![0x01];
        write_varint(h3::MAX_FIELD_SECTION as u64 + 1, &mut head);
        conn.on_stream(0, 0, &head, false).unwrap();
        assert!(conn.take(0).is_some_and(|result| result.is_err()));
    }

    /// The largest body fits the windows, which follow it only so far.
    #[test]
    fn windows_admit_the_largest_body_and_no_more() {
        let (mut conn, _peer) = connection();
        let mut head = vec![0x01, 0x03, 0x00, 0x00, 0xd9, 0x00];
        write_varint(BODY_LIMIT as u64, &mut head);
        conn.on_stream(0, 0, &head, false).unwrap();
        let mut offset = head.len() as u64;
        let chunk = vec![1; 1 << 20];
        for i in 1..=BODY_LIMIT >> 20 {
            let fin = i == BODY_LIMIT >> 20;
            conn.on_stream(0, offset, &chunk, fin).unwrap();
            offset += chunk.len() as u64;
        }
        let response = conn.take(0).unwrap().unwrap();
        assert_eq!(response.body.len(), BODY_LIMIT);
        // Another stream goes on, but no further than that either.
        let more = |conn: &mut Connection, i: u64| conn.on_stream(3, i << 20, &chunk, false);
        for i in 0..MAX_RECEIVED >> 20 {
            more(&mut conn, i).unwrap();
        }
        assert!(more(&mut conn, MAX_RECEIVED >> 20).is_err());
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
            let (mut conn, _attacker) = connection();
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
                false,
            )
            .unwrap();
            let result = conn.handle_datagram(&packet, Instant::now());
            assert!(
                conn.take(0).is_none(),
                "space {kind}: a forged response was accepted"
            );
            assert!(result.is_err(), "space {kind}: the connection must fail");
        }
    }

    #[test]
    fn recv_flow_control() {
        let mut flow = RecvFlow::new(100, 220);
        assert_eq!(flow.extend(10), Ok(10));
        assert_eq!(flow.extend(5), Ok(0));
        assert_eq!(flow.extend(60), Ok(50));
        assert_eq!(flow.extend(101), Err(()));
        assert_eq!(flow.used, 60);
        assert_eq!(flow.grant(), Some(160));
        assert_eq!(flow.grant(), None, "one update per half window");
        assert_eq!(flow.extend(150), Ok(90));
        assert_eq!(flow.used, 150);
        assert_eq!(flow.grant(), Some(220), "never more than `most`");
    }

    /// A request larger than the server's windows goes out as far as they
    /// allow, to the last byte: the server may wait for just that.
    #[test]
    fn requests_fill_the_servers_windows() {
        let (mut conn, _peer) = connection();
        conn.params = Some(PeerParams {
            max_streams_bidi: 1,
            ..PeerParams::parse(&[]).unwrap()
        });
        conn.outgoing.remove(&CONTROL_STREAM);
        let whole = conn.outgoing[&0].data.clone();
        let limits = |conn: &mut Connection, stream: u64, all: u64| {
            let now = Instant::now();
            conn.on_frame(2, Frame::MaxStreamData { id: 0, max: stream }, now)
                .unwrap();
            conn.on_frame(2, Frame::MaxData(all), now).unwrap();
            conn.queue_streams();
            let sent = conn.waiting.iter().map(|frame| match frame {
                Frame::Stream { data, fin, .. } => (data.len(), *fin),
                other => panic!("{other:?}"),
            });
            sent.collect::<Vec<_>>()
        };
        assert_eq!(limits(&mut conn, 0, 9), []);
        assert_eq!(limits(&mut conn, 5, 9), [(5, false)]);
        assert_eq!(limits(&mut conn, 100, 9), [(5, false), (4, false)]);
        // (An older, smaller limit takes nothing back.)
        assert_eq!(limits(&mut conn, 7, 3).len(), 2);
        let rest = whole.len() - 9;
        assert_eq!(limits(&mut conn, 1000, 1000)[2..], [(rest, true)]);
        assert!(conn.outgoing.is_empty());
    }

    /// Losses within one round trip halve the window once.
    #[test]
    fn one_loss_event_halves_the_window_once() {
        let mut cc = Congestion::new();
        let (sent, now) = (Instant::now(), Instant::now() + Duration::from_millis(50));
        let before = cc.cwnd;
        cc.on_loss(sent, now);
        cc.on_loss(sent + Duration::from_millis(1), now);
        assert_eq!(cc.cwnd, before / 2);
        cc.on_loss(
            now + Duration::from_millis(1),
            now + Duration::from_millis(60),
        );
        assert_eq!(cc.cwnd, before / 4);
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
        let mut stream = RecvStream::new(StreamKind::Request);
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
        cc.on_ack(1200, Instant::now());
        assert_eq!(cc.bytes_in_flight, 0);
        assert!(cc.cwnd > initial);
        let grown = cc.cwnd;
        cc.on_loss(Instant::now(), Instant::now());
        assert_eq!(cc.cwnd, grown / 2);
        assert_eq!(cc.ssthresh, cc.cwnd);
    }
}
