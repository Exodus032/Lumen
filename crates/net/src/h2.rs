//! HTTP/2 client (RFC 9113) over the TCP/TLS connections of `tcp.rs`, used
//! for every `https` origin whose server selects `h2` through ALPN.
//!
//! One [`Connection`] per origin multiplexes concurrent requests up to the
//! server's `SETTINGS_MAX_CONCURRENT_STREAMS`. A reader thread per connection
//! decrypts, parses and demultiplexes frames into per-stream channels; the
//! request threads write their own frames. The TLS session sits behind one
//! mutex that nobody holds while the socket blocks: frames are encrypted
//! into an outbox, and whoever holds the `wire` sends it. So a server that
//! stops reading until we have read its responses gets that. No async
//! runtime: blocking threads, like the rest of the network stack.
//!
//! The connection opens the way Chrome's does (the "Akamai" HTTP/2
//! fingerprint `1:65536;2:0;4:6291456;6:262144|15663105|0|m,a,s,p`): the
//! preface, SETTINGS with Chrome's values in Chrome's order, a connection
//! WINDOW_UPDATE of 15663105, then HEADERS carrying the PRIORITY flag
//! (exclusive dependency on the latest open stream of equal or higher
//! priority, Chrome's weights) and pseudo-headers in `:method :authority
//! :scheme :path` order. Server push is disabled (`ENABLE_PUSH=0`).
//!
//! Flow control: 6 MiB per stream, 15 MiB per connection; consumed bytes are
//! returned with WINDOW_UPDATE once more than half a window is outstanding
//! (Chrome's rule), so a reader that keeps reading never stalls the server
//! while one that stops reading buffers at most a window.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::{Duration, Instant};

use lumen_common::Error;

use crate::hpack;

/// The client connection preface (RFC 9113 §3.4).
pub(crate) const PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

pub(crate) const DATA: u8 = 0x0;
pub(crate) const HEADERS: u8 = 0x1;
const PRIORITY: u8 = 0x2;
pub(crate) const RST_STREAM: u8 = 0x3;
pub(crate) const SETTINGS: u8 = 0x4;
const PUSH_PROMISE: u8 = 0x5;
pub(crate) const PING: u8 = 0x6;
pub(crate) const GOAWAY: u8 = 0x7;
pub(crate) const WINDOW_UPDATE: u8 = 0x8;
const CONTINUATION: u8 = 0x9;

const FLAG_END_STREAM: u8 = 0x1;
const FLAG_ACK: u8 = 0x1;
const FLAG_END_HEADERS: u8 = 0x4;
const FLAG_PADDED: u8 = 0x8;
const FLAG_PRIORITY: u8 = 0x20;

pub(crate) const SETTINGS_HEADER_TABLE_SIZE: u16 = 0x1;
pub(crate) const SETTINGS_ENABLE_PUSH: u16 = 0x2;
pub(crate) const SETTINGS_MAX_CONCURRENT_STREAMS: u16 = 0x3;
pub(crate) const SETTINGS_INITIAL_WINDOW_SIZE: u16 = 0x4;
pub(crate) const SETTINGS_MAX_FRAME_SIZE: u16 = 0x5;
pub(crate) const SETTINGS_MAX_HEADER_LIST_SIZE: u16 = 0x6;

pub(crate) const NO_ERROR: u32 = 0x0;
pub(crate) const PROTOCOL_ERROR: u32 = 0x1;
pub(crate) const INTERNAL_ERROR: u32 = 0x2;
pub(crate) const FLOW_CONTROL_ERROR: u32 = 0x3;
const STREAM_CLOSED: u32 = 0x5;
pub(crate) const FRAME_SIZE_ERROR: u32 = 0x6;
pub(crate) const REFUSED_STREAM: u32 = 0x7;
pub(crate) const CANCEL: u32 = 0x8;
const COMPRESSION_ERROR: u32 = 0x9;
const ENHANCE_YOUR_CALM: u32 = 0xb;
pub(crate) const HTTP_1_1_REQUIRED: u32 = 0xd;

/// Chrome's SETTINGS frame, in Chrome's order.
pub(crate) const CHROME_SETTINGS: [(u16, u32); 4] = [
    (SETTINGS_HEADER_TABLE_SIZE, HEADER_TABLE_SIZE as u32),
    (SETTINGS_ENABLE_PUSH, 0),
    (SETTINGS_INITIAL_WINDOW_SIZE, STREAM_WINDOW),
    (SETTINGS_MAX_HEADER_LIST_SIZE, MAX_HEADER_LIST as u32),
];
/// Chrome's connection-level WINDOW_UPDATE right after its SETTINGS.
pub(crate) const CHROME_CONNECTION_WINDOW_UPDATE: u32 = 15_663_105;
/// Our per-stream receive window (`SETTINGS_INITIAL_WINDOW_SIZE`).
const STREAM_WINDOW: u32 = 6_291_456;
/// Our connection receive window: the default plus Chrome's update.
const CONNECTION_WINDOW: u32 = DEFAULT_WINDOW + CHROME_CONNECTION_WINDOW_UPDATE;
const DEFAULT_WINDOW: u32 = 65_535;
const HEADER_TABLE_SIZE: usize = 65_536;
const MAX_HEADER_LIST: usize = 262_144;
/// Largest frame payload either side may send before SETTINGS say more.
pub(crate) const DEFAULT_MAX_FRAME: usize = 16_384;
/// Streams assumed allowed before the server's SETTINGS arrive (Chrome's
/// initial value).
const INITIAL_MAX_STREAMS: usize = 100;
const MAX_STREAM_ID: u32 = (1 << 31) - 1;
const MAX_WINDOW: i64 = (1 << 31) - 1;
/// A connection without streams for this long is closed.
const IDLE_TIMEOUT: Duration = Duration::from_secs(240);
/// How often the reader wakes up on a silent connection to check idleness.
const IDLE_POLL: Duration = Duration::from_secs(30);
/// Bytes read at once from a connection that says little, and from one that
/// fills this.
const QUIET_READ: usize = 2 * 1024;
const BUSY_READ: usize = 32 * 1024;
/// Most bytes given to one blocking socket write, so that its timeout bounds
/// how slowly a server may read.
const WRITE_CHUNK: usize = 16 * 1024;
/// Largest DATA frame sent, whatever the server allows: a request thread has
/// at most one in the outbox.
const MAX_DATA_FRAME: usize = 64 * 1024;
/// Unsent bytes at which a connection is given up instead of answering more
/// of a server's PINGs and SETTINGS that it does not let us answer.
const MAX_OUTBOX: usize = 1 << 20;
/// Weight of each of Chrome's request priorities (0 = highest … 4 = idle),
/// as Chrome maps them onto HTTP/2 stream weights.
const WEIGHTS: [u16; 5] = [256, 220, 183, 147, 110];

/// RFC 9113 §7 error code names (unknown codes print in hex).
pub(crate) fn error_name(code: u32) -> String {
    let name = match code {
        0x0 => "NO_ERROR",
        0x1 => "PROTOCOL_ERROR",
        0x2 => "INTERNAL_ERROR",
        0x3 => "FLOW_CONTROL_ERROR",
        0x4 => "SETTINGS_TIMEOUT",
        0x5 => "STREAM_CLOSED",
        0x6 => "FRAME_SIZE_ERROR",
        0x7 => "REFUSED_STREAM",
        0x8 => "CANCEL",
        0x9 => "COMPRESSION_ERROR",
        0xa => "CONNECT_ERROR",
        0xb => "ENHANCE_YOUR_CALM",
        0xc => "INADEQUATE_SECURITY",
        0xd => "HTTP_1_1_REQUIRED",
        other => return format!("0x{other:x}"),
    };
    name.to_owned()
}

// ------------------------------------------------------------------ frames

/// Stream dependency of a HEADERS/PRIORITY frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Priority {
    pub exclusive: bool,
    pub depends_on: u32,
    /// 1..=256.
    pub weight: u16,
}

/// One parsed frame borrowing its payload.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Frame<'a> {
    Data {
        stream: u32,
        end_stream: bool,
        data: &'a [u8],
        /// Payload length including padding (what flow control counts).
        flow_len: u32,
    },
    Headers {
        stream: u32,
        end_stream: bool,
        end_headers: bool,
        priority: Option<Priority>,
        block: &'a [u8],
    },
    Priority,
    RstStream {
        stream: u32,
        code: u32,
    },
    Settings {
        ack: bool,
        params: Vec<(u16, u32)>,
    },
    PushPromise,
    Ping {
        ack: bool,
        data: [u8; 8],
    },
    GoAway {
        last_stream: u32,
        code: u32,
        debug: &'a [u8],
    },
    WindowUpdate {
        stream: u32,
        increment: u32,
    },
    Continuation {
        stream: u32,
        end_headers: bool,
        block: &'a [u8],
    },
    Unknown,
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/// Strip the padding of a PADDED frame payload.
fn unpad(flags: u8, payload: &[u8]) -> Result<&[u8], u32> {
    if flags & FLAG_PADDED == 0 {
        return Ok(payload);
    }
    let pad = *payload.first().ok_or(FRAME_SIZE_ERROR)? as usize;
    if pad >= payload.len() {
        return Err(PROTOCOL_ERROR);
    }
    Ok(&payload[1..payload.len() - pad])
}

/// Parse the frame at the front of `buf`: `Ok(None)` until it is complete,
/// `Err(code)` for a connection error.
pub(crate) fn parse_frame(
    buf: &[u8],
    max_payload: usize,
) -> Result<Option<(Frame<'_>, usize)>, u32> {
    if buf.len() < 9 {
        return Ok(None);
    }
    let len = (buf[0] as usize) << 16 | (buf[1] as usize) << 8 | buf[2] as usize;
    if len > max_payload {
        return Err(FRAME_SIZE_ERROR);
    }
    if buf.len() < 9 + len {
        return Ok(None);
    }
    let (kind, flags) = (buf[3], buf[4]);
    let stream = u32_at(buf, 5) & MAX_STREAM_ID;
    let payload = &buf[9..9 + len];
    let on_stream = |frame: Frame<'static>| -> Result<Frame<'static>, u32> {
        if stream == 0 {
            Err(PROTOCOL_ERROR)
        } else {
            Ok(frame)
        }
    };
    let frame = match kind {
        DATA => {
            on_stream(Frame::Unknown)?;
            Frame::Data {
                stream,
                end_stream: flags & FLAG_END_STREAM != 0,
                data: unpad(flags, payload)?,
                flow_len: len as u32,
            }
        }
        HEADERS => {
            on_stream(Frame::Unknown)?;
            let mut block = unpad(flags, payload)?;
            let mut priority = None;
            if flags & FLAG_PRIORITY != 0 {
                if block.len() < 5 {
                    return Err(FRAME_SIZE_ERROR);
                }
                let dep = u32_at(block, 0);
                priority = Some(Priority {
                    exclusive: dep >> 31 == 1,
                    depends_on: dep & MAX_STREAM_ID,
                    weight: block[4] as u16 + 1,
                });
                block = &block[5..];
            }
            Frame::Headers {
                stream,
                end_stream: flags & FLAG_END_STREAM != 0,
                end_headers: flags & FLAG_END_HEADERS != 0,
                priority,
                block,
            }
        }
        PRIORITY => {
            on_stream(Frame::Unknown)?;
            if len != 5 {
                return Err(FRAME_SIZE_ERROR);
            }
            Frame::Priority
        }
        RST_STREAM => {
            on_stream(Frame::Unknown)?;
            if len != 4 {
                return Err(FRAME_SIZE_ERROR);
            }
            Frame::RstStream {
                stream,
                code: u32_at(payload, 0),
            }
        }
        SETTINGS => {
            if stream != 0 {
                return Err(PROTOCOL_ERROR);
            }
            let ack = flags & FLAG_ACK != 0;
            if !len.is_multiple_of(6) || (ack && len != 0) {
                return Err(FRAME_SIZE_ERROR);
            }
            let params = payload
                .chunks(6)
                .map(|c| (u16::from_be_bytes([c[0], c[1]]), u32_at(c, 2)))
                .collect();
            Frame::Settings { ack, params }
        }
        PUSH_PROMISE => Frame::PushPromise,
        PING => {
            if stream != 0 {
                return Err(PROTOCOL_ERROR);
            }
            if len != 8 {
                return Err(FRAME_SIZE_ERROR);
            }
            let mut data = [0; 8];
            data.copy_from_slice(payload);
            Frame::Ping {
                ack: flags & FLAG_ACK != 0,
                data,
            }
        }
        GOAWAY => {
            if stream != 0 {
                return Err(PROTOCOL_ERROR);
            }
            if len < 8 {
                return Err(FRAME_SIZE_ERROR);
            }
            Frame::GoAway {
                last_stream: u32_at(payload, 0) & MAX_STREAM_ID,
                code: u32_at(payload, 4),
                debug: &payload[8..],
            }
        }
        WINDOW_UPDATE => {
            if len != 4 {
                return Err(FRAME_SIZE_ERROR);
            }
            Frame::WindowUpdate {
                stream,
                increment: u32_at(payload, 0) & MAX_STREAM_ID,
            }
        }
        CONTINUATION => {
            on_stream(Frame::Unknown)?;
            Frame::Continuation {
                stream,
                end_headers: flags & FLAG_END_HEADERS != 0,
                block: payload,
            }
        }
        _ => Frame::Unknown,
    };
    Ok(Some((frame, 9 + len)))
}

pub(crate) fn write_frame_header(out: &mut Vec<u8>, len: usize, kind: u8, flags: u8, stream: u32) {
    out.extend_from_slice(&(len as u32).to_be_bytes()[1..]);
    out.push(kind);
    out.push(flags);
    out.extend_from_slice(&stream.to_be_bytes());
}

pub(crate) fn write_settings(out: &mut Vec<u8>, params: &[(u16, u32)]) {
    write_frame_header(out, params.len() * 6, SETTINGS, 0, 0);
    for (id, value) in params {
        out.extend_from_slice(&id.to_be_bytes());
        out.extend_from_slice(&value.to_be_bytes());
    }
}

pub(crate) fn write_settings_ack(out: &mut Vec<u8>) {
    write_frame_header(out, 0, SETTINGS, FLAG_ACK, 0);
}

pub(crate) fn write_window_update(out: &mut Vec<u8>, stream: u32, increment: u32) {
    write_frame_header(out, 4, WINDOW_UPDATE, 0, stream);
    out.extend_from_slice(&increment.to_be_bytes());
}

pub(crate) fn write_rst_stream(out: &mut Vec<u8>, stream: u32, code: u32) {
    write_frame_header(out, 4, RST_STREAM, 0, stream);
    out.extend_from_slice(&code.to_be_bytes());
}

pub(crate) fn write_ping(out: &mut Vec<u8>, ack: bool, data: [u8; 8]) {
    write_frame_header(out, 8, PING, if ack { FLAG_ACK } else { 0 }, 0);
    out.extend_from_slice(&data);
}

pub(crate) fn write_goaway(out: &mut Vec<u8>, last_stream: u32, code: u32) {
    write_frame_header(out, 8, GOAWAY, 0, 0);
    out.extend_from_slice(&last_stream.to_be_bytes());
    out.extend_from_slice(&code.to_be_bytes());
}

pub(crate) fn write_data(out: &mut Vec<u8>, stream: u32, data: &[u8], end_stream: bool) {
    let flags = if end_stream { FLAG_END_STREAM } else { 0 };
    write_frame_header(out, data.len(), DATA, flags, stream);
    out.extend_from_slice(data);
}

/// HEADERS (plus CONTINUATION frames when the block exceeds `max_frame`).
pub(crate) fn write_headers(
    out: &mut Vec<u8>,
    stream: u32,
    block: &[u8],
    end_stream: bool,
    priority: Option<Priority>,
    max_frame: usize,
) {
    let prefix = if priority.is_some() { 5 } else { 0 };
    let first = block.len().min(max_frame - prefix);
    let mut flags = if end_stream { FLAG_END_STREAM } else { 0 };
    if first == block.len() {
        flags |= FLAG_END_HEADERS;
    }
    if priority.is_some() {
        flags |= FLAG_PRIORITY;
    }
    write_frame_header(out, prefix + first, HEADERS, flags, stream);
    if let Some(p) = priority {
        let dep = p.depends_on | if p.exclusive { 1 << 31 } else { 0 };
        out.extend_from_slice(&dep.to_be_bytes());
        out.push((p.weight - 1) as u8);
    }
    out.extend_from_slice(&block[..first]);
    let mut rest = &block[first..];
    while !rest.is_empty() {
        let n = rest.len().min(max_frame);
        let flags = if n == rest.len() { FLAG_END_HEADERS } else { 0 };
        write_frame_header(out, n, CONTINUATION, flags, stream);
        out.extend_from_slice(&rest[..n]);
        rest = &rest[n..];
    }
}

// ------------------------------------------------------------ flow control

/// A receive window (RFC 9113 §6.9) managed like Chrome's: the peer may
/// send `window` more bytes; consumed bytes are returned in one
/// WINDOW_UPDATE once more than half of `max` is outstanding.
#[derive(Debug)]
pub(crate) struct RecvWindow {
    window: i64,
    max: i64,
    unacked: i64,
}

impl RecvWindow {
    pub(crate) fn new(max: u32) -> RecvWindow {
        RecvWindow {
            window: max as i64,
            max: max as i64,
            unacked: 0,
        }
    }

    /// `len` flow-controlled bytes arrived; `Err` when the peer overran
    /// the window (`FLOW_CONTROL_ERROR`).
    pub(crate) fn received(&mut self, len: u32) -> Result<(), ()> {
        self.window -= len as i64;
        if self.window < 0 { Err(()) } else { Ok(()) }
    }

    /// `len` received bytes were consumed: the WINDOW_UPDATE increment to
    /// send, if it is time.
    pub(crate) fn consumed(&mut self, len: u32) -> Option<u32> {
        self.unacked += len as i64;
        if self.unacked > self.max / 2 {
            let increment = self.unacked;
            self.window += increment;
            self.unacked = 0;
            Some(increment as u32)
        } else {
            None
        }
    }
}

/// A send window: how much the peer currently lets us send.
#[derive(Debug)]
pub(crate) struct SendWindow(i64);

impl SendWindow {
    pub(crate) fn new(size: u32) -> SendWindow {
        SendWindow(size as i64)
    }

    pub(crate) fn available(&self) -> usize {
        self.0.max(0) as usize
    }

    pub(crate) fn take(&mut self, n: usize) {
        self.0 -= n as i64;
    }

    /// A WINDOW_UPDATE; `Err` when the window would exceed 2^31-1.
    pub(crate) fn grow(&mut self, increment: u32) -> Result<(), ()> {
        self.adjust(increment as i64)
    }

    /// Apply a change of `SETTINGS_INITIAL_WINDOW_SIZE` (may go negative).
    pub(crate) fn adjust(&mut self, delta: i64) -> Result<(), ()> {
        self.0 += delta;
        if self.0 > MAX_WINDOW { Err(()) } else { Ok(()) }
    }
}

// -------------------------------------------------------------- connection

/// Why a request did not get (all of) its response.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum StreamError {
    /// The server did not process the request (GOAWAY above its last
    /// stream, REFUSED_STREAM, or a reused connection that died before any
    /// response): safe to send again on a new connection.
    Retry,
    /// `HTTP_1_1_REQUIRED`: send it over HTTP/1.1 instead.
    Http11Required,
    Fatal(Error),
}

/// What a stream's reader hears from the connection's reader thread.
enum Event {
    Head {
        status: u16,
        headers: Vec<(String, String)>,
    },
    Data(Vec<u8>),
    End,
    Failed(StreamError),
}

/// One request to send.
pub(crate) struct Request<'a> {
    pub method: &'a str,
    pub authority: &'a str,
    pub path: &'a str,
    /// Lowercase regular headers in sending order, without connection-
    /// specific ones.
    pub headers: &'a [(String, String)],
    pub body: Option<&'a [u8]>,
    /// Chrome's request priority: 0 (highest) … 4 (idle).
    pub priority: u8,
}

/// A final response head plus its streaming body.
pub(crate) struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Body,
}

/// A multiplexed HTTP/2 connection (cheap to clone).
#[derive(Clone)]
pub(crate) struct Connection {
    inner: Arc<Inner>,
}

struct Inner {
    io: Mutex<Io>,
    /// Held while writing to the socket: before `io`, never inside it.
    wire: Mutex<()>,
    sock: TcpStream,
    state: Mutex<State>,
    /// Signalled on window growth, freed stream slots, settings and death.
    changed: Condvar,
    label: String,
}

/// The order of what goes on the wire: lock order is always `io` before
/// `state`, and nothing waits on the socket while holding either.
struct Io {
    tls: rustls::ClientConnection,
    /// Encrypted records not yet handed to the socket.
    outbox: Vec<u8>,
    /// The outbox holds something of the reader thread, which does not wait
    /// to see it sent.
    unattended: bool,
    encoder: hpack::Encoder,
    next_stream: u32,
}

struct State {
    streams: HashMap<u32, Slot>,
    send_window: SendWindow,
    recv_window: RecvWindow,
    peer_initial_window: u32,
    peer_max_frame: usize,
    peer_max_streams: usize,
    /// Highest stream id opened so far.
    highest: u32,
    /// Open streams with their priority, oldest first (dependencies).
    open: Vec<(u32, u8)>,
    /// Streams opened over the connection's life.
    opened: u32,
    goaway: bool,
    failed: Option<Error>,
    last_used: Instant,
    /// A peer `SETTINGS_HEADER_TABLE_SIZE` for the encoder.
    table_size: Option<usize>,
}

struct Slot {
    tx: Sender<Event>,
    send: SendWindow,
    recv: RecvWindow,
    head: bool,
    local_closed: bool,
    remote_closed: bool,
    /// The connection had carried another stream before this one.
    reused: bool,
}

impl Io {
    /// Encrypt `bytes` into the outbox (rustls buffers are bounded, so feed
    /// and drain in turns).
    fn queue(&mut self, mut bytes: &[u8]) -> io::Result<()> {
        while !bytes.is_empty() {
            let n = self.tls.writer().write(bytes)?;
            bytes = &bytes[n..];
            self.drain()?;
            if n == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
        }
        Ok(())
    }

    /// Move what the TLS session wants to send to the outbox.
    fn drain(&mut self) -> io::Result<()> {
        while self.tls.wants_write() {
            self.tls.write_tls(&mut self.outbox)?;
        }
        Ok(())
    }
}

impl State {
    /// Remove a stream from the books; the caller notifies waiters.
    fn remove(&mut self, id: u32) -> Option<Slot> {
        let slot = self.streams.remove(&id)?;
        self.open.retain(|(s, _)| *s != id);
        self.last_used = Instant::now();
        Some(slot)
    }

    /// The server finished its side of `id`.
    fn close_remote(&mut self, id: u32) {
        let Some(slot) = self.streams.get_mut(&id) else {
            return;
        };
        slot.remote_closed = true;
        let _ = slot.tx.send(Event::End);
        if slot.local_closed {
            self.remove(id);
        }
    }

    /// Fail stream `id` with a stream error: RST_STREAM `code` to the peer,
    /// `error` to the reader.
    fn reset(&mut self, id: u32, code: u32, error: StreamError, out: &mut Vec<u8>) {
        if let Some(slot) = self.remove(id) {
            let _ = slot.tx.send(Event::Failed(error));
        }
        write_rst_stream(out, id, code);
    }

    /// Return consumed connection-level bytes; appends the WINDOW_UPDATE.
    fn credit_connection(&mut self, len: u32, out: &mut Vec<u8>) {
        if let Some(increment) = self.recv_window.consumed(len) {
            write_window_update(out, 0, increment);
        }
    }

    fn usable(&self) -> bool {
        self.failed.is_none() && !self.goaway
    }
}

impl Inner {
    fn io(&self) -> MutexGuard<'_, Io> {
        self.io.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Send frames, blocking while the server does not read; a failure
    /// shuts the socket so the reader fails every stream consistently. Not
    /// for the reader thread, which must go on reading.
    fn write(&self, bytes: &[u8]) -> io::Result<()> {
        let result = self.io().queue(bytes);
        result.and_then(|()| self.flush(true)).inspect_err(|_| {
            let _ = self.sock.shutdown(Shutdown::Both);
        })
    }

    /// Hand the outbox to the socket. `wait`: when another thread is at it,
    /// wait until it is done; otherwise leave the outbox to it.
    fn flush(&self, wait: bool) -> io::Result<()> {
        if !wait {
            self.io().unattended = true;
        }
        loop {
            let wire = match self.wire.try_lock() {
                Ok(wire) => wire,
                Err(TryLockError::Poisoned(e)) => e.into_inner(),
                Err(TryLockError::WouldBlock) if wait => {
                    self.wire.lock().unwrap_or_else(PoisonError::into_inner)
                }
                // Its holder checks `unattended` after letting go.
                Err(TryLockError::WouldBlock) => return Ok(()),
            };
            let bytes = {
                let mut io = self.io();
                io.unattended = false;
                std::mem::take(&mut io.outbox)
            };
            for chunk in bytes.chunks(WRITE_CHUNK) {
                (&self.sock).write_all(chunk)?;
            }
            drop(wire);
            if !self.io().unattended {
                return Ok(());
            }
        }
    }

    /// `len` bytes of stream `id` reached the consumer.
    fn consumed(&self, id: u32, len: usize) {
        let mut out = Vec::new();
        {
            let mut st = self.state();
            st.credit_connection(len as u32, &mut out);
            if let Some(slot) = st.streams.get_mut(&id)
                && !slot.remote_closed
                && let Some(increment) = slot.recv.consumed(len as u32)
            {
                write_window_update(&mut out, id, increment);
            }
        }
        if !out.is_empty() {
            let _ = self.write(&out);
        }
    }

    /// The consumer gave up on stream `id`: reset it if the server is still
    /// sending and return the bytes it never read to the connection window.
    fn cancel(&self, id: u32, rx: &Receiver<Event>) {
        let mut out = Vec::new();
        {
            let mut st = self.state();
            if let Some(slot) = st.remove(id)
                && !slot.remote_closed
            {
                write_rst_stream(&mut out, id, CANCEL);
            }
            let unread: usize = rx
                .try_iter()
                .map(|e| match e {
                    Event::Data(d) => d.len(),
                    _ => 0,
                })
                .sum();
            if unread > 0 {
                st.credit_connection(unread as u32, &mut out);
            }
        }
        self.changed.notify_all();
        if !out.is_empty() {
            let _ = self.write(&out);
        }
    }
}

impl Connection {
    /// Take over an established TLS session that negotiated `h2`: send the
    /// preface and start the reader thread.
    pub(crate) fn start(
        tls: rustls::ClientConnection,
        sock: TcpStream,
        label: String,
    ) -> io::Result<Connection> {
        let reader = sock.try_clone()?;
        reader.set_read_timeout(Some(IDLE_POLL))?;
        sock.set_write_timeout(Some(crate::TIMEOUT))?;
        let inner = Arc::new(Inner {
            io: Mutex::new(Io {
                tls,
                outbox: Vec::new(),
                unattended: false,
                encoder: hpack::Encoder::new(4096),
                next_stream: 1,
            }),
            wire: Mutex::new(()),
            sock,
            state: Mutex::new(State {
                streams: HashMap::new(),
                send_window: SendWindow::new(DEFAULT_WINDOW),
                recv_window: RecvWindow::new(CONNECTION_WINDOW),
                peer_initial_window: DEFAULT_WINDOW,
                peer_max_frame: DEFAULT_MAX_FRAME,
                peer_max_streams: INITIAL_MAX_STREAMS,
                highest: 0,
                open: Vec::new(),
                opened: 0,
                goaway: false,
                failed: None,
                last_used: Instant::now(),
                table_size: None,
            }),
            changed: Condvar::new(),
            label,
        });
        let mut preface = PREFACE.to_vec();
        write_settings(&mut preface, &CHROME_SETTINGS);
        write_window_update(&mut preface, 0, CHROME_CONNECTION_WINDOW_UPDATE);
        inner.write(&preface)?;
        let thread_inner = Arc::clone(&inner);
        std::thread::Builder::new()
            .name("lumen-h2".into())
            .stack_size(256 * 1024)
            .spawn(move || run_reader(&thread_inner, reader))?;
        Ok(Connection { inner })
    }

    /// Open no more streams here; the connection closes after the last one.
    pub(crate) fn retire(&self) {
        self.inner.state().goaway = true;
    }

    /// Whether new streams may still be opened here.
    pub(crate) fn usable(&self) -> bool {
        self.inner.state().usable()
    }

    /// Send one request and wait for its final response head.
    pub(crate) fn request(&self, req: &Request<'_>) -> Result<Response, StreamError> {
        let inner = &*self.inner;
        let (tx, rx) = mpsc::channel();
        let end_stream = req.body.is_none_or(<[u8]>::is_empty);
        let deadline = Instant::now() + crate::TIMEOUT;
        // Open the stream: id order on the wire = HPACK order = io lock order.
        let (id, reused) = loop {
            let mut io = inner.io();
            let mut st = inner.state();
            if !st.usable() {
                return Err(StreamError::Retry);
            }
            if st.streams.len() < st.peer_max_streams {
                let id = io.next_stream;
                if id > MAX_STREAM_ID {
                    st.goaway = true;
                    return Err(StreamError::Retry);
                }
                io.next_stream += 2;
                let reused = st.opened > 0;
                st.opened += 1;
                st.highest = id;
                st.last_used = Instant::now();
                let depends_on = st
                    .open
                    .iter()
                    .rev()
                    .find(|(_, p)| *p <= req.priority)
                    .map_or(0, |(s, _)| *s);
                st.open.push((id, req.priority));
                let send = SendWindow::new(st.peer_initial_window);
                st.streams.insert(
                    id,
                    Slot {
                        tx,
                        send,
                        recv: RecvWindow::new(STREAM_WINDOW),
                        head: false,
                        local_closed: end_stream,
                        remote_closed: false,
                        reused,
                    },
                );
                let max_frame = st.peer_max_frame;
                drop(st);
                let mut block = Vec::with_capacity(512);
                let pseudo = [
                    (":method", req.method),
                    (":authority", req.authority),
                    (":scheme", "https"),
                    (":path", req.path),
                ];
                io.encoder
                    .encode(pseudo.into_iter().chain(crumbs(req.headers)), &mut block);
                let mut frames = Vec::with_capacity(block.len() + 32);
                let priority = Priority {
                    exclusive: true,
                    depends_on,
                    weight: WEIGHTS[req.priority.min(4) as usize],
                };
                write_headers(
                    &mut frames,
                    id,
                    &block,
                    end_stream,
                    Some(priority),
                    max_frame,
                );
                let queued = io.queue(&frames);
                drop(io);
                if let Err(e) = queued.and_then(|()| inner.flush(true)) {
                    let _ = inner.sock.shutdown(Shutdown::Both);
                    inner.cancel(id, &rx);
                    return Err(if reused {
                        StreamError::Retry
                    } else {
                        StreamError::Fatal(io_error(&e))
                    });
                }
                break (id, reused);
            }
            drop(io);
            let now = Instant::now();
            if now >= deadline {
                return Err(StreamError::Fatal(Error::Timeout));
            }
            drop(inner.changed.wait_timeout(st, deadline - now));
        };
        if !end_stream && let Some(body) = req.body {
            self.send_body(id, body, reused, &rx)?;
        }
        match rx.recv_timeout(crate::TIMEOUT) {
            Ok(Event::Head { status, headers }) => Ok(Response {
                status,
                headers,
                body: Body {
                    inner: Arc::clone(&self.inner),
                    id,
                    rx,
                    chunk: Vec::new(),
                    pos: 0,
                    done: false,
                },
            }),
            Ok(Event::Failed(e)) => Err(e),
            Ok(Event::Data(_) | Event::End) => {
                inner.cancel(id, &rx);
                Err(StreamError::Fatal(protocol_error(
                    "response without headers",
                )))
            }
            Err(RecvTimeoutError::Timeout) => {
                inner.cancel(id, &rx);
                Err(StreamError::Fatal(Error::Timeout))
            }
            Err(RecvTimeoutError::Disconnected) => Err(StreamError::Fatal(closed())),
        }
    }

    /// Send a request body as DATA frames within the peer's windows.
    fn send_body(
        &self,
        id: u32,
        body: &[u8],
        reused: bool,
        rx: &Receiver<Event>,
    ) -> Result<(), StreamError> {
        let inner = &*self.inner;
        let mut sent = 0;
        while sent < body.len() {
            let deadline = Instant::now() + crate::TIMEOUT;
            let (n, last) = {
                let mut st = inner.state();
                loop {
                    if let Some(error) = &st.failed {
                        let error = error.clone();
                        drop(st);
                        inner.cancel(id, rx);
                        return Err(if reused {
                            StreamError::Retry
                        } else {
                            StreamError::Fatal(error)
                        });
                    }
                    let conn = st.send_window.available();
                    let max_frame = st.peer_max_frame.min(MAX_DATA_FRAME);
                    // A stream the server already ended or reset: stop
                    // uploading and let its events tell the outcome.
                    let Some(slot) = st.streams.get_mut(&id) else {
                        return Ok(());
                    };
                    if slot.remote_closed {
                        // The server answered before taking the whole body:
                        // stop uploading (its events stay in the channel).
                        st.remove(id);
                        drop(st);
                        inner.changed.notify_all();
                        let mut rst = Vec::new();
                        write_rst_stream(&mut rst, id, CANCEL);
                        let _ = inner.write(&rst);
                        return Ok(());
                    }
                    let n = (body.len() - sent)
                        .min(max_frame)
                        .min(conn)
                        .min(slot.send.available());
                    if n > 0 {
                        slot.send.take(n);
                        let last = sent + n == body.len();
                        slot.local_closed = last;
                        st.send_window.take(n);
                        break (n, last);
                    }
                    let now = Instant::now();
                    if now >= deadline {
                        drop(st);
                        inner.cancel(id, rx);
                        return Err(StreamError::Fatal(Error::Timeout));
                    }
                    st = inner
                        .changed
                        .wait_timeout(st, deadline - now)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0;
                }
            };
            let mut frame = Vec::with_capacity(9 + n);
            write_data(&mut frame, id, &body[sent..sent + n], last);
            if let Err(e) = inner.write(&frame) {
                inner.cancel(id, rx);
                return Err(StreamError::Fatal(io_error(&e)));
            }
            sent += n;
        }
        Ok(())
    }
}

/// The request headers as HPACK fields, `cookie` split into one field per
/// crumb as Chrome sends it (RFC 9113 §8.2.3).
fn crumbs(headers: &[(String, String)]) -> impl Iterator<Item = (&str, &str)> {
    headers.iter().flat_map(|(name, value)| {
        let split = name == "cookie";
        let mut parts = value.split("; ");
        let mut whole = Some(value.as_str());
        std::iter::from_fn(move || if split { parts.next() } else { whole.take() })
            .map(move |v| (name.as_str(), v))
    })
}

fn io_error(e: &io::Error) -> Error {
    if matches!(
        e.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    ) {
        Error::Timeout
    } else {
        Error::Network(format!("io: {e}"))
    }
}

fn protocol_error(what: &str) -> Error {
    Error::Network(format!("HTTP/2 protocol error: {what}"))
}

fn closed() -> Error {
    Error::Network("io: HTTP/2 connection closed".into())
}

/// A response body: reads DATA as the reader thread delivers it and returns
/// flow-control credit as it is consumed. Dropping it early resets the
/// stream (`CANCEL`).
pub(crate) struct Body {
    inner: Arc<Inner>,
    id: u32,
    rx: Receiver<Event>,
    chunk: Vec<u8>,
    pos: usize,
    done: bool,
}

/// A transport error inside the `io::Error` a [`Body`] read returns.
#[derive(Debug)]
pub(crate) struct BodyError(pub Error);

impl std::fmt::Display for BodyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for BodyError {}

impl Read for Body {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.pos == self.chunk.len() {
            if self.done {
                return Ok(0);
            }
            let event = match self.rx.recv_timeout(crate::TIMEOUT) {
                Ok(event) => event,
                Err(RecvTimeoutError::Timeout) => {
                    self.done = true;
                    self.inner.cancel(self.id, &self.rx);
                    return Err(io::Error::other(BodyError(Error::Timeout)));
                }
                Err(RecvTimeoutError::Disconnected) => {
                    self.done = true;
                    return Err(io::Error::other(BodyError(closed())));
                }
            };
            match event {
                Event::Data(data) => {
                    self.inner.consumed(self.id, data.len());
                    self.chunk = data;
                    self.pos = 0;
                }
                Event::End => self.done = true,
                Event::Failed(error) => {
                    self.done = true;
                    let error = match error {
                        StreamError::Fatal(e) => e,
                        StreamError::Retry | StreamError::Http11Required => closed(),
                    };
                    return Err(io::Error::other(BodyError(error)));
                }
                Event::Head { .. } => {}
            }
        }
        let n = buf.len().min(self.chunk.len() - self.pos);
        buf[..n].copy_from_slice(&self.chunk[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

impl Drop for Body {
    fn drop(&mut self) {
        if !self.done {
            self.inner.cancel(self.id, &self.rx);
        }
    }
}

// ------------------------------------------------------------ reader thread

/// Why the reader thread stopped.
enum Stop {
    /// A connection error we detected: GOAWAY with this code.
    Protocol(u32, &'static str),
    Io(io::Error),
    Tls(rustls::Error),
    /// EOF or close_notify.
    Closed,
    /// GOAWAY received and every remaining stream finished, or idle.
    Done,
}

/// Per-connection reader state: the HPACK decoder and a header block
/// awaiting CONTINUATION frames.
struct Reader {
    decoder: hpack::Decoder,
    pending: Option<(u32, bool, Vec<u8>)>,
}

fn run_reader(inner: &Inner, sock: TcpStream) {
    // A panic must not leave the connection in the pool: its requests, and
    // all later ones to this server, would wait for nobody.
    let read = std::panic::AssertUnwindSafe(|| read_frames(inner, &sock));
    let stop = std::panic::catch_unwind(read)
        .unwrap_or(Stop::Protocol(INTERNAL_ERROR, "the reader failed"));
    finish(inner, stop);
    let _ = sock.shutdown(Shutdown::Both);
}

/// The buffers for the next read, after one of `fresh` bytes that left `plain`.
/// (Pages leave two hundred connections behind that say nothing more.)
fn fit_read(raw: &mut Vec<u8>, plain: &mut Vec<u8>, fresh: usize) {
    if fresh == raw.len() && fresh < BUSY_READ {
        *raw = vec![0; BUSY_READ];
    } else if fresh <= QUIET_READ && raw.len() > QUIET_READ {
        *raw = vec![0; QUIET_READ];
    }
    if raw.len() == QUIET_READ && plain.is_empty() {
        *plain = Vec::new();
    }
}

fn read_frames(inner: &Inner, mut sock: &TcpStream) -> Stop {
    let mut raw = vec![0u8; QUIET_READ];
    let mut plain = Vec::new();
    let mut reader = Reader {
        decoder: hpack::Decoder::new(HEADER_TABLE_SIZE),
        pending: None,
    };
    let mut fresh = 0;
    'conn: loop {
        // Feed the TLS session (the first pass drains records rustls read
        // during the handshake), then parse every complete frame.
        let peer_closed = match feed_tls(inner, &raw[..fresh], &mut plain) {
            Ok(closed) => closed,
            Err(stop) => break stop,
        };
        let mut out = Vec::new();
        let mut used = 0;
        loop {
            match parse_frame(&plain[used..], DEFAULT_MAX_FRAME) {
                Ok(Some((frame, len))) => {
                    used += len;
                    if let Err(stop) = reader.handle(inner, frame, &mut out) {
                        break 'conn stop;
                    }
                }
                Ok(None) => break,
                Err(code) => break 'conn Stop::Protocol(code, "malformed frame"),
            }
        }
        plain.drain(..used);
        let table_size = inner.state().table_size.take();
        if !out.is_empty() || table_size.is_some() {
            let mut io = inner.io();
            if let Some(size) = table_size {
                io.encoder.set_max_size(size);
            }
            if io.outbox.len() + out.len() > MAX_OUTBOX {
                break Stop::Protocol(ENHANCE_YOUR_CALM, "unread answers");
            }
            let queued = io.queue(&out);
            drop(io);
            if let Err(e) = queued.and_then(|()| inner.flush(false)) {
                break Stop::Io(e);
            }
        }
        if peer_closed {
            break Stop::Closed;
        }
        {
            let st = inner.state();
            if st.goaway && st.streams.is_empty() {
                break Stop::Done;
            }
        }
        fit_read(&mut raw, &mut plain, fresh);
        fresh = loop {
            match sock.read(&mut raw) {
                Ok(0) => break 'conn Stop::Closed,
                Ok(n) => break n,
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                    ) =>
                {
                    let mut st = inner.state();
                    let idle = st.goaway || st.last_used.elapsed() >= IDLE_TIMEOUT;
                    if st.streams.is_empty() && idle {
                        st.goaway = true;
                        drop(st);
                        let mut bye = Vec::new();
                        write_goaway(&mut bye, 0, NO_ERROR);
                        // (Sent by `finish`.)
                        let _ = inner.io().queue(&bye);
                        break 'conn Stop::Done;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => break 'conn Stop::Io(e),
            }
        };
    }
}

/// Decrypt `data` into `plain`; `Ok(true)` once the peer sent close_notify
/// (what follows it is not read).
fn feed_tls(inner: &Inner, mut data: &[u8], plain: &mut Vec<u8>) -> Result<bool, Stop> {
    let mut io = inner.io();
    let mut closed = false;
    loop {
        let state = match io.tls.process_new_packets() {
            Ok(state) => state,
            Err(e) => {
                // The alert goes out with `finish`.
                let _ = io.drain();
                return Err(Stop::Tls(e));
            }
        };
        let pending = state.plaintext_bytes_to_read();
        closed |= state.peer_has_closed();
        if pending > 0 {
            let start = plain.len();
            plain.resize(start + pending, 0);
            io.tls
                .reader()
                .read_exact(&mut plain[start..])
                .map_err(Stop::Io)?;
        }
        // (rustls takes no more bytes after a close_notify.)
        if closed || data.is_empty() {
            break;
        }
        io.tls.read_tls(&mut data).map_err(Stop::Io)?;
    }
    io.drain().map_err(Stop::Io)?;
    let pending = !io.outbox.is_empty();
    drop(io);
    if pending {
        inner.flush(false).map_err(Stop::Io)?;
    }
    Ok(closed)
}

/// Fail what is left after the reader stopped and retire the connection.
fn finish(inner: &Inner, stop: Stop) {
    let error = match &stop {
        Stop::Protocol(code, what) => {
            let mut bye = Vec::new();
            write_goaway(&mut bye, 0, *code);
            let _ = inner.io().queue(&bye);
            protocol_error(&format!("{} ({what})", error_name(*code)))
        }
        Stop::Io(e) => io_error(e),
        Stop::Tls(e) => Error::Network(format!("rustls: {e}")),
        Stop::Closed | Stop::Done => closed(),
    };
    if *crate::LOG_REQUESTS && !matches!(stop, Stop::Done) {
        eprintln!("net h2 connection {} ended: {error}", inner.label);
    }
    let _ = inner.flush(false);
    let mut st = inner.state();
    st.goaway = true;
    let retryable = !matches!(stop, Stop::Protocol(..));
    for (_, slot) in st.streams.drain() {
        let failure = if retryable && slot.reused && !slot.head {
            StreamError::Retry
        } else {
            StreamError::Fatal(error.clone())
        };
        let _ = slot.tx.send(Event::Failed(failure));
    }
    st.open.clear();
    st.failed = Some(error);
    drop(st);
    inner.changed.notify_all();
    let _ = inner.sock.shutdown(Shutdown::Both);
}

impl Reader {
    fn handle(&mut self, inner: &Inner, frame: Frame<'_>, out: &mut Vec<u8>) -> Result<(), Stop> {
        if let Some((pending_stream, end_stream, mut block)) = self.pending.take() {
            let Frame::Continuation {
                stream,
                end_headers,
                block: more,
            } = frame
            else {
                return Err(Stop::Protocol(PROTOCOL_ERROR, "expected CONTINUATION"));
            };
            if stream != pending_stream {
                return Err(Stop::Protocol(
                    PROTOCOL_ERROR,
                    "CONTINUATION on another stream",
                ));
            }
            block.extend_from_slice(more);
            if block.len() > 4 * MAX_HEADER_LIST {
                return Err(Stop::Protocol(PROTOCOL_ERROR, "header block too large"));
            }
            if end_headers {
                return self.header_block(inner, stream, end_stream, &block, out);
            }
            self.pending = Some((stream, end_stream, block));
            return Ok(());
        }
        match frame {
            Frame::Headers {
                stream,
                end_stream,
                end_headers,
                block,
                priority,
            } => {
                let highest = inner.state().highest;
                if stream % 2 == 0 || stream > highest {
                    return Err(Stop::Protocol(
                        PROTOCOL_ERROR,
                        "HEADERS on an unopened stream",
                    ));
                }
                if priority.is_some_and(|p| p.depends_on == stream) {
                    // RFC 9113 §5.3.1 (treated as a connection error).
                    return Err(Stop::Protocol(PROTOCOL_ERROR, "self-dependent stream"));
                }
                if end_headers {
                    self.header_block(inner, stream, end_stream, block, out)?;
                } else {
                    self.pending = Some((stream, end_stream, block.to_vec()));
                }
            }
            Frame::Continuation { .. } => {
                return Err(Stop::Protocol(PROTOCOL_ERROR, "unexpected CONTINUATION"));
            }
            Frame::Data {
                stream,
                end_stream,
                data,
                flow_len,
            } => {
                let mut st = inner.state();
                if st.recv_window.received(flow_len).is_err() {
                    return Err(Stop::Protocol(
                        FLOW_CONTROL_ERROR,
                        "connection window overrun",
                    ));
                }
                let padding = flow_len - data.len() as u32;
                let Some(slot) = st.streams.get_mut(&stream) else {
                    if stream % 2 == 0 || stream > st.highest {
                        return Err(Stop::Protocol(PROTOCOL_ERROR, "DATA on an unopened stream"));
                    }
                    // A stream we reset or finished: count and drop.
                    st.credit_connection(flow_len, out);
                    return Ok(());
                };
                let failure = if !slot.head {
                    Some((PROTOCOL_ERROR, "DATA before HEADERS"))
                } else if slot.remote_closed {
                    Some((STREAM_CLOSED, "DATA after END_STREAM"))
                } else if slot.recv.received(flow_len).is_err() {
                    Some((FLOW_CONTROL_ERROR, "stream window overrun"))
                } else {
                    None
                };
                if let Some((code, what)) = failure {
                    st.credit_connection(flow_len, out);
                    st.reset(stream, code, StreamError::Fatal(protocol_error(what)), out);
                    return Ok(());
                }
                // Padding is consumed on arrival.
                let stream_increment = if padding > 0 {
                    slot.recv.consumed(padding)
                } else {
                    None
                };
                if !data.is_empty() {
                    let _ = slot.tx.send(Event::Data(data.to_vec()));
                }
                if let Some(increment) = stream_increment {
                    write_window_update(out, stream, increment);
                }
                if padding > 0 {
                    st.credit_connection(padding, out);
                }
                if end_stream {
                    st.close_remote(stream);
                    drop(st);
                    inner.changed.notify_all();
                }
            }
            Frame::RstStream { stream, code } => {
                let mut st = inner.state();
                if let Some(slot) = st.remove(stream) {
                    if !slot.remote_closed {
                        let error = match code {
                            REFUSED_STREAM if !slot.head => StreamError::Retry,
                            HTTP_1_1_REQUIRED => StreamError::Http11Required,
                            _ => StreamError::Fatal(Error::Network(format!(
                                "HTTP/2 stream reset by the server: {}",
                                error_name(code)
                            ))),
                        };
                        let _ = slot.tx.send(Event::Failed(error));
                    }
                } else if stream > st.highest {
                    return Err(Stop::Protocol(
                        PROTOCOL_ERROR,
                        "RST_STREAM on an unopened stream",
                    ));
                }
                drop(st);
                inner.changed.notify_all();
            }
            Frame::Settings { ack: true, .. } | Frame::Priority | Frame::Unknown => {}
            Frame::Settings { ack: false, params } => {
                let mut st = inner.state();
                for (id, value) in params {
                    match id {
                        SETTINGS_HEADER_TABLE_SIZE => {
                            st.table_size = Some((value as usize).min(HEADER_TABLE_SIZE));
                        }
                        SETTINGS_ENABLE_PUSH if value > 1 => {
                            return Err(Stop::Protocol(PROTOCOL_ERROR, "bad ENABLE_PUSH"));
                        }
                        SETTINGS_MAX_CONCURRENT_STREAMS => st.peer_max_streams = value as usize,
                        SETTINGS_INITIAL_WINDOW_SIZE => {
                            if value as i64 > MAX_WINDOW {
                                return Err(Stop::Protocol(
                                    FLOW_CONTROL_ERROR,
                                    "bad INITIAL_WINDOW_SIZE",
                                ));
                            }
                            let delta = value as i64 - st.peer_initial_window as i64;
                            for slot in st.streams.values_mut() {
                                if slot.send.adjust(delta).is_err() {
                                    return Err(Stop::Protocol(
                                        FLOW_CONTROL_ERROR,
                                        "window overflow",
                                    ));
                                }
                            }
                            st.peer_initial_window = value;
                        }
                        SETTINGS_MAX_FRAME_SIZE => {
                            if !(DEFAULT_MAX_FRAME as u32..=0xff_ffff).contains(&value) {
                                return Err(Stop::Protocol(PROTOCOL_ERROR, "bad MAX_FRAME_SIZE"));
                            }
                            st.peer_max_frame = value as usize;
                        }
                        _ => {}
                    }
                }
                drop(st);
                write_settings_ack(out);
                inner.changed.notify_all();
            }
            Frame::PushPromise => {
                return Err(Stop::Protocol(
                    PROTOCOL_ERROR,
                    "PUSH_PROMISE with push disabled",
                ));
            }
            Frame::Ping { ack, data } => {
                if !ack {
                    write_ping(out, true, data);
                }
            }
            Frame::GoAway {
                last_stream,
                code,
                debug,
            } => {
                if *crate::LOG_REQUESTS {
                    eprintln!(
                        "net h2 GOAWAY from {} (last stream {last_stream}, {}) {}",
                        inner.label,
                        error_name(code),
                        String::from_utf8_lossy(debug)
                    );
                }
                let mut st = inner.state();
                st.goaway = true;
                let unprocessed: Vec<u32> = st
                    .streams
                    .keys()
                    .copied()
                    .filter(|id| *id > last_stream)
                    .collect();
                for id in unprocessed {
                    if let Some(slot) = st.remove(id) {
                        let error = if code == HTTP_1_1_REQUIRED {
                            StreamError::Http11Required
                        } else {
                            StreamError::Retry
                        };
                        let _ = slot.tx.send(Event::Failed(error));
                    }
                }
                drop(st);
                inner.changed.notify_all();
            }
            Frame::WindowUpdate { stream, increment } => {
                let mut st = inner.state();
                if stream == 0 {
                    if increment == 0 {
                        return Err(Stop::Protocol(PROTOCOL_ERROR, "zero WINDOW_UPDATE"));
                    }
                    if st.send_window.grow(increment).is_err() {
                        return Err(Stop::Protocol(
                            FLOW_CONTROL_ERROR,
                            "connection window overflow",
                        ));
                    }
                } else {
                    let bad = match st.streams.get_mut(&stream) {
                        Some(_) if increment == 0 => Some(PROTOCOL_ERROR),
                        Some(slot) => slot.send.grow(increment).err().map(|()| FLOW_CONTROL_ERROR),
                        None => None,
                    };
                    if let Some(code) = bad {
                        let error = StreamError::Fatal(protocol_error("bad WINDOW_UPDATE"));
                        st.reset(stream, code, error, out);
                    }
                }
                drop(st);
                inner.changed.notify_all();
            }
        }
        Ok(())
    }

    /// A complete header block: response head, informational head or
    /// trailers. Always decoded (HPACK state is per connection).
    fn header_block(
        &mut self,
        inner: &Inner,
        stream: u32,
        end_stream: bool,
        block: &[u8],
        out: &mut Vec<u8>,
    ) -> Result<(), Stop> {
        let (fields, list_size) = self
            .decoder
            .decode(block, MAX_HEADER_LIST)
            .map_err(|_| Stop::Protocol(COMPRESSION_ERROR, "undecodable header block"))?;
        let mut st = inner.state();
        let Some(slot) = st.streams.get(&stream) else {
            return Ok(());
        };
        let head_seen = slot.head;
        if slot.remote_closed {
            let error = StreamError::Fatal(protocol_error("HEADERS after END_STREAM"));
            st.reset(stream, STREAM_CLOSED, error, out);
            return Ok(());
        }
        if head_seen {
            // Trailers: must end the stream; their fields are not used.
            if !end_stream {
                let error = StreamError::Fatal(protocol_error("trailers without END_STREAM"));
                st.reset(stream, PROTOCOL_ERROR, error, out);
                return Ok(());
            }
        } else {
            if list_size > MAX_HEADER_LIST {
                let error =
                    StreamError::Fatal(Error::Network("HTTP/2 response headers too large".into()));
                st.reset(stream, PROTOCOL_ERROR, error, out);
                return Ok(());
            }
            let Some((status, headers)) = response_head(fields) else {
                let error = StreamError::Fatal(protocol_error("malformed response headers"));
                st.reset(stream, PROTOCOL_ERROR, error, out);
                return Ok(());
            };
            if (100..200).contains(&status) {
                if end_stream {
                    let error = StreamError::Fatal(protocol_error("informational END_STREAM"));
                    st.reset(stream, PROTOCOL_ERROR, error, out);
                }
                return Ok(());
            }
            if let Some(slot) = st.streams.get_mut(&stream) {
                slot.head = true;
                let _ = slot.tx.send(Event::Head { status, headers });
            }
        }
        if end_stream {
            st.close_remote(stream);
            drop(st);
            inner.changed.notify_all();
        }
        Ok(())
    }
}

/// `:status` and the regular fields of a response header block; `None`
/// when it is malformed (missing/invalid status, unknown or late
/// pseudo-headers).
fn response_head(fields: Vec<(String, String)>) -> Option<(u16, Vec<(String, String)>)> {
    let mut status = None;
    let mut headers = Vec::with_capacity(fields.len());
    for (name, value) in fields {
        if name.starts_with(':') {
            if name != ":status" || status.is_some() || !headers.is_empty() {
                return None;
            }
            status = Some(
                value
                    .parse::<u16>()
                    .ok()
                    .filter(|s| (100..1000).contains(s))?,
            );
        } else {
            headers.push((name, value));
        }
    }
    Some((status?, headers))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quiet_connections_have_small_buffers() {
        let (mut raw, mut plain) = (vec![0; QUIET_READ], Vec::new());
        let mut after = |fresh, left: &[u8]| {
            plain.reserve(BUSY_READ);
            plain.extend_from_slice(left);
            fit_read(&mut raw, &mut plain, fresh);
            let sizes = (raw.len(), plain.capacity() > 0);
            plain.clear();
            sizes
        };
        assert_eq!(after(QUIET_READ, b""), (BUSY_READ, true));
        assert_eq!(after(BUSY_READ, b""), (BUSY_READ, true));
        assert_eq!(after(BUSY_READ / 2, b""), (BUSY_READ, true));
        // (Half a frame is not lost.)
        assert_eq!(after(9, b"half"), (QUIET_READ, true));
        assert_eq!(after(17, b""), (QUIET_READ, false));
    }

    #[test]
    fn frames_round_trip() {
        let mut out = Vec::new();
        write_settings(&mut out, &CHROME_SETTINGS);
        write_window_update(&mut out, 0, CHROME_CONNECTION_WINDOW_UPDATE);
        write_ping(&mut out, false, *b"12345678");
        write_rst_stream(&mut out, 3, CANCEL);
        write_goaway(&mut out, 5, NO_ERROR);
        write_data(&mut out, 1, b"hello", true);
        let priority = Priority {
            exclusive: true,
            depends_on: 0,
            weight: 256,
        };
        write_headers(&mut out, 1, &[0x82; 40], false, Some(priority), 20);
        let mut frames = Vec::new();
        let mut at = 0;
        while let Some((frame, len)) = parse_frame(&out[at..], DEFAULT_MAX_FRAME).unwrap() {
            frames.push(frame);
            at += len;
        }
        assert_eq!(at, out.len());
        assert_eq!(
            frames[..6],
            [
                Frame::Settings {
                    ack: false,
                    params: CHROME_SETTINGS.to_vec()
                },
                Frame::WindowUpdate {
                    stream: 0,
                    increment: 15_663_105
                },
                Frame::Ping {
                    ack: false,
                    data: *b"12345678"
                },
                Frame::RstStream {
                    stream: 3,
                    code: CANCEL
                },
                Frame::GoAway {
                    last_stream: 5,
                    code: NO_ERROR,
                    debug: &[]
                },
                Frame::Data {
                    stream: 1,
                    end_stream: true,
                    data: b"hello",
                    flow_len: 5
                },
            ]
        );
        // 40 bytes of block in 20-byte frames: HEADERS carries 15 after the
        // 5 priority bytes, then CONTINUATIONs of 20 and 5.
        assert_eq!(
            frames[6],
            Frame::Headers {
                stream: 1,
                end_stream: false,
                end_headers: false,
                priority: Some(priority),
                block: &[0x82; 15],
            }
        );
        assert_eq!(
            frames[7..],
            [
                Frame::Continuation {
                    stream: 1,
                    end_headers: false,
                    block: &[0x82; 20]
                },
                Frame::Continuation {
                    stream: 1,
                    end_headers: true,
                    block: &[0x82; 5]
                },
            ]
        );
        // The HEADERS frame header: length 20, PRIORITY flag, weight 255.
        let headers_at = out.len() - (9 + 20) - (9 + 20) - (9 + 5);
        assert_eq!(
            &out[headers_at..headers_at + 9],
            [0, 0, 20, 1, 0x20, 0, 0, 0, 1]
        );
        assert_eq!(&out[headers_at + 9..headers_at + 14], [0x80, 0, 0, 0, 255]);
    }

    #[test]
    fn frame_parse_errors() {
        // Incomplete frames wait for more bytes.
        assert_eq!(parse_frame(&[0, 0, 4, 8, 0, 0, 0, 0], 16_384), Ok(None));
        assert_eq!(
            parse_frame(&[0, 0, 4, 8, 0, 0, 0, 0, 0, 0], 16_384),
            Ok(None)
        );
        // Oversized, DATA on stream 0, bad SETTINGS length, bad padding.
        assert_eq!(
            parse_frame(&[0, 0x40, 1, 0, 0, 0, 0, 0, 1], 16_384),
            Err(FRAME_SIZE_ERROR)
        );
        assert_eq!(
            parse_frame(&[0, 0, 0, DATA, 0, 0, 0, 0, 0], 16_384),
            Err(PROTOCOL_ERROR)
        );
        let mut bad = Vec::new();
        write_frame_header(&mut bad, 5, SETTINGS, 0, 0);
        bad.extend_from_slice(&[0; 5]);
        assert_eq!(parse_frame(&bad, 16_384), Err(FRAME_SIZE_ERROR));
        let mut padded = Vec::new();
        write_frame_header(&mut padded, 3, DATA, FLAG_PADDED, 1);
        padded.extend_from_slice(&[5, b'a', b'b']);
        assert_eq!(parse_frame(&padded, 16_384), Err(PROTOCOL_ERROR));
        // Valid padding: data without the pad bytes, flow length with them.
        let mut padded = Vec::new();
        write_frame_header(&mut padded, 5, DATA, FLAG_PADDED, 1);
        padded.extend_from_slice(&[2, b'a', b'b', 0, 0]);
        assert_eq!(
            parse_frame(&padded, 16_384).unwrap().unwrap().0,
            Frame::Data {
                stream: 1,
                end_stream: false,
                data: b"ab",
                flow_len: 5
            }
        );
    }

    #[test]
    fn flow_control_accounting() {
        // Receive side: updates only after more than half the window was
        // consumed, for exactly what was consumed.
        let mut window = RecvWindow::new(STREAM_WINDOW);
        window.received(3_000_000).unwrap();
        assert_eq!(window.consumed(3_000_000), None);
        window.received(3_291_456).unwrap();
        assert_eq!(window.received(1), Err(()), "the peer overran the window");
        let mut window = RecvWindow::new(STREAM_WINDOW);
        window.received(STREAM_WINDOW).unwrap();
        assert_eq!(window.consumed(3_145_728), None);
        assert_eq!(window.consumed(1), Some(3_145_729));
        window.received(3_145_729).unwrap();
        assert_eq!(window.received(1), Err(()));
        // Connection window: the default plus Chrome's update.
        let mut conn = RecvWindow::new(CONNECTION_WINDOW);
        assert_eq!(CONNECTION_WINDOW, 15 * 1024 * 1024);
        conn.received(CONNECTION_WINDOW).unwrap();
        assert_eq!(conn.consumed(CONNECTION_WINDOW / 2), None);
        assert_eq!(conn.consumed(16_384), Some(CONNECTION_WINDOW / 2 + 16_384));

        // Send side: taking, growing, settings changes, overflow.
        let mut send = SendWindow::new(DEFAULT_WINDOW);
        send.take(65_535);
        assert_eq!(send.available(), 0);
        send.grow(100).unwrap();
        assert_eq!(send.available(), 100);
        send.adjust(-1000).unwrap();
        assert_eq!(
            send.available(),
            0,
            "a smaller initial window can go negative"
        );
        send.adjust(1000).unwrap();
        assert_eq!(send.available(), 100);
        assert_eq!(SendWindow::new(1).grow(MAX_WINDOW as u32), Err(()));
    }

    #[test]
    fn cookies_are_split_into_crumbs() {
        let headers = vec![
            ("user-agent".to_owned(), "x; y".to_owned()),
            ("cookie".to_owned(), "a=1; b=2; c=3".to_owned()),
        ];
        let fields: Vec<(&str, &str)> = crumbs(&headers).collect();
        assert_eq!(
            fields,
            [
                ("user-agent", "x; y"),
                ("cookie", "a=1"),
                ("cookie", "b=2"),
                ("cookie", "c=3")
            ]
        );
    }

    #[test]
    fn response_heads_are_validated() {
        let f = |v: &[(&str, &str)]| {
            v.iter()
                .map(|(a, b)| ((*a).to_owned(), (*b).to_owned()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            response_head(f(&[(":status", "200"), ("a", "b")])),
            Some((200, f(&[("a", "b")])))
        );
        assert_eq!(response_head(f(&[("a", "b"), (":status", "200")])), None);
        assert_eq!(response_head(f(&[(":status", "20x")])), None);
        assert_eq!(response_head(f(&[(":path", "/")])), None);
        assert_eq!(response_head(f(&[("a", "b")])), None);
    }
}
