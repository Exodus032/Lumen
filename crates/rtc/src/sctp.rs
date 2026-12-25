//! One SCTP association (RFC 9260) without IO, as data channels need it
//! (RFC 8831): both sides open it at the same time over DTLS, messages are
//! ordered or not, sending can give up (FORWARD-TSN, RFC 3758) and streams
//! can be reset (RE-CONFIG, RFC 6525).
//!
//! Memory: received data is bounded by [`WINDOW`] (including what the page
//! has not taken yet, see [`Sctp::set_backlog`]); the sender's queue is
//! bounded by the caller.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::hash::crc32c;
use crate::wire::{Reader, put16, put32, random_array};

const PORT: u16 = 5000;
/// Largest packet; with DTLS around it a datagram stays within 1200 bytes.
const PACKET: usize = 1160;
/// User data per DATA chunk.
const CHUNK: usize = PACKET - 12 - 16;
/// Received bytes held at once (the advertised window).
const WINDOW: usize = 1 << 20;
/// Largest message received (`a=max-message-size`).
pub(crate) const MAX_MESSAGE: usize = 256 * 1024;
/// Bookkeeping per held chunk, so that tiny chunks cannot outgrow the window.
const OVERHEAD: usize = 64;
/// How far ahead of the next expected number chunks are kept.
const MAX_AHEAD: u64 = 16 * 1024;

const RTO_FIRST: Duration = Duration::from_millis(500);
const RTO_MIN: Duration = Duration::from_millis(200);
const RTO_MAX: Duration = Duration::from_secs(2);
const SACK_DELAY: Duration = Duration::from_millis(40);

const DATA: u8 = 0;
const INIT: u8 = 1;
const INIT_ACK: u8 = 2;
const SACK: u8 = 3;
const HEARTBEAT: u8 = 4;
const HEARTBEAT_ACK: u8 = 5;
const ABORT: u8 = 6;
const SHUTDOWN: u8 = 7;
const SHUTDOWN_ACK: u8 = 8;
const COOKIE_ECHO: u8 = 10;
const COOKIE_ACK: u8 = 11;
const SHUTDOWN_COMPLETE: u8 = 14;
const RE_CONFIG: u8 = 130;
const FORWARD_TSN: u8 = 192;

const FIRST: u8 = 2;
const LAST: u8 = 1;
const UNORDERED: u8 = 4;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Event {
    Connected,
    Message {
        stream: u16,
        ppid: u32,
        data: Vec<u8>,
    },
    /// The peer closed its direction of the stream.
    PeerReset(u16),
    /// Our direction of the stream is closed.
    ResetDone(u16),
    /// Bytes of the stream's queue were sent (or given up) for the first time.
    Sent {
        stream: u16,
        bytes: usize,
    },
    Closed(&'static str),
}

/// How a message is delivered.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Delivery {
    pub unordered: bool,
    pub max_retransmits: Option<u16>,
    pub lifetime: Option<Duration>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// Our INIT is on its way.
    CookieWait,
    CookieEchoed,
    Established,
    Closed,
}

struct Outgoing {
    ppid: u32,
    data: Arc<Vec<u8>>,
    unordered: bool,
    max_retransmits: Option<u32>,
    expires: Option<Instant>,
}

#[derive(Default)]
struct OutStream {
    queue: VecDeque<Outgoing>,
    next_ssn: u16,
    /// Close the stream once the queue is empty.
    reset: bool,
}

/// The message whose fragments are being numbered (they must be adjacent).
struct Current {
    stream: u16,
    ssn: u16,
    id: u64,
    offset: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fate {
    Flying,
    Lost,
    Acked,
    Abandoned,
}

struct Sent {
    tsn: u64,
    message: u64,
    stream: u16,
    ssn: u16,
    ppid: u32,
    flags: u8,
    data: Arc<Vec<u8>>,
    range: (usize, usize),
    at: Instant,
    transmissions: u32,
    missing: u8,
    fate: Fate,
    max_retransmits: Option<u32>,
    expires: Option<Instant>,
}

impl Sent {
    fn len(&self) -> usize {
        self.range.1 - self.range.0
    }

    fn given_up(&self, now: Instant) -> bool {
        self.max_retransmits.is_some_and(|m| self.transmissions > m)
            || self.expires.is_some_and(|at| at <= now)
    }
}

struct Fragment {
    stream: u16,
    ssn: u16,
    ppid: u32,
    flags: u8,
    data: Vec<u8>,
}

#[derive(Default)]
struct InStream {
    next_ssn: u16,
    /// Complete ordered messages waiting for an earlier one.
    early: BTreeMap<u16, (u32, Vec<u8>)>,
}

impl InStream {
    /// The next message that waits before number `end`, in order.
    fn before(&mut self, end: u16) -> Option<(u32, Vec<u8>)> {
        let mut waiting = self.early.range(self.next_ssn..);
        let ssn = *waiting.next().or_else(|| self.early.iter().next())?.0;
        let ahead = |n: u16| n.wrapping_sub(self.next_ssn);
        if ahead(ssn) >= ahead(end) {
            return None;
        }
        self.next_ssn = ssn.wrapping_add(1);
        self.early.remove(&ssn)
    }
}

/// A stream reset request of the peer.
struct PeerRequest {
    last_tsn: u64,
    streams: Vec<u16>,
}

/// Our outstanding stream reset request.
struct Request {
    seq: u32,
    last_tsn: u32,
    streams: Vec<u16>,
}

pub(crate) struct Sctp {
    state: State,
    my_tag: u32,
    my_first_tsn: u32,
    peer_tag: u32,
    /// Our state cookie and the association it stands for.
    cookie: [u8; 16],
    offered: Option<Peer>,
    /// The peer's cookie, repeated until acknowledged.
    echo: Vec<u8>,
    init_at: Option<Instant>,
    init_wait: Duration,

    streams: BTreeMap<u16, OutStream>,
    current: Option<Current>,
    last_stream: u16,
    next_message: u64,
    next_tsn: u64,
    /// Everything up to here was acknowledged.
    acked: u64,
    /// The peer was told to skip up to here.
    skipped: u64,
    forward: bool,
    flight: VecDeque<Sent>,
    flying: usize,
    cwnd: usize,
    ssthresh: usize,
    partial_acked: usize,
    peer_window: usize,
    /// Losses up to here belong to one congestion event.
    recovery: Option<u64>,
    rtt: Option<(Duration, Duration)>,
    rto: Duration,
    resend_at: Option<Instant>,

    /// Everything up to here was received.
    received: u64,
    /// Received numbers above `received`: disjoint, sorted, inclusive.
    ranges: Vec<(u64, u64)>,
    fragments: BTreeMap<u64, Fragment>,
    /// The peer skipped up to here, maybe in the middle of a message.
    cut: Option<u64>,
    inbound: HashMap<u16, InStream>,
    held: usize,
    backlog: usize,
    duplicates: Vec<u32>,
    sack_at: Option<Instant>,
    sack_now: bool,
    unsacked: u8,

    request: Option<Request>,
    request_seq: u32,
    request_at: Option<Instant>,
    /// The peer's next request number, its last answer and a request that
    /// waits for missing data.
    peer_request_seq: u32,
    answered: (u32, u32),
    waiting: Option<PeerRequest>,

    /// Control chunks to send.
    control: Vec<Vec<u8>>,
    out: VecDeque<Vec<u8>>,
    events: VecDeque<Event>,
}

/// What the peer's INIT or INIT ACK said.
#[derive(Clone, Copy)]
struct Peer {
    tag: u32,
    window: usize,
    first_tsn: u32,
}

fn chunk(kind: u8, flags: u8, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + 4);
    out.extend([kind, flags]);
    put16(&mut out, body.len() as u16 + 4);
    out.extend_from_slice(body);
    out
}

/// The full number of `tsn`, the one closest to `near`.
fn widen(near: u64, tsn: u32) -> u64 {
    near.wrapping_add_signed(i64::from(tsn.wrapping_sub(near as u32) as i32))
}

/// Room below the first number, so that widening never underflows.
fn start(tsn: u32) -> u64 {
    (1 << 32) + u64::from(tsn)
}

impl Sctp {
    pub fn new(now: Instant) -> Sctp {
        let first_tsn = u32::from_be_bytes(random_array());
        let mut sctp = Sctp {
            state: State::CookieWait,
            my_tag: u32::from_be_bytes(random_array()).max(1),
            my_first_tsn: first_tsn,
            peer_tag: 0,
            cookie: random_array(),
            offered: None,
            echo: Vec::new(),
            init_at: Some(now),
            init_wait: RTO_FIRST,
            streams: BTreeMap::new(),
            current: None,
            last_stream: 0,
            next_message: 0,
            next_tsn: start(first_tsn),
            acked: start(first_tsn) - 1,
            skipped: start(first_tsn) - 1,
            forward: false,
            flight: VecDeque::new(),
            flying: 0,
            cwnd: 10 * PACKET,
            ssthresh: usize::MAX,
            partial_acked: 0,
            peer_window: 0,
            recovery: None,
            rtt: None,
            rto: RTO_FIRST,
            resend_at: None,
            received: 0,
            ranges: Vec::new(),
            fragments: BTreeMap::new(),
            cut: None,
            inbound: HashMap::new(),
            held: 0,
            backlog: 0,
            duplicates: Vec::new(),
            sack_at: None,
            sack_now: false,
            unsacked: 0,
            request: None,
            request_seq: first_tsn,
            request_at: None,
            peer_request_seq: 0,
            answered: (0, 0),
            waiting: None,
            control: Vec::new(),
            out: VecDeque::new(),
            events: VecDeque::new(),
        };
        sctp.on_timeout(now);
        sctp
    }

    pub fn poll_out(&mut self) -> Option<Vec<u8>> {
        self.out.pop_front()
    }

    pub fn poll_event(&mut self) -> Option<Event> {
        self.events.pop_front()
    }

    /// Queue a message. Nothing happens on a stream that is being closed.
    pub fn send(&mut self, stream: u16, ppid: u32, data: Vec<u8>, how: Delivery, now: Instant) {
        if self.state == State::Closed {
            return;
        }
        let out = self.streams.entry(stream).or_default();
        if out.reset {
            return;
        }
        out.queue.push_back(Outgoing {
            ppid,
            data: Arc::new(data),
            unordered: how.unordered,
            max_retransmits: how.max_retransmits.map(u32::from),
            expires: how.lifetime.map(|t| now + t),
        });
        self.flush(now);
    }

    /// Close our direction of the stream after what is queued.
    pub fn reset(&mut self, stream: u16, now: Instant) {
        self.streams.entry(stream).or_default().reset = true;
        self.flush(now);
    }

    /// Received bytes the application still has to take: they count against
    /// the window. A window that opens again is announced.
    pub fn set_backlog(&mut self, bytes: usize, now: Instant) {
        let before = self.window();
        self.backlog = bytes;
        if self.state == State::Established && before < WINDOW / 4 && self.window() >= WINDOW / 4 {
            self.sack_now = true;
            self.flush(now);
        }
    }

    fn window(&self) -> usize {
        WINDOW.saturating_sub(self.held + self.backlog)
    }

    pub fn timeout(&self) -> Option<Instant> {
        [self.init_at, self.resend_at, self.sack_at, self.request_at]
            .into_iter()
            .flatten()
            .min()
    }

    pub fn on_timeout(&mut self, now: Instant) {
        let due = |at: Option<Instant>| at.is_some_and(|at| at <= now);
        if due(self.init_at) {
            if self.state == State::CookieWait {
                let init = chunk(INIT, 0, &self.init_body());
                self.control.push(init);
            } else {
                self.control.push(chunk(COOKIE_ECHO, 0, &self.echo));
            }
            self.init_at = Some(now + self.init_wait);
            self.init_wait = (self.init_wait * 2).min(RTO_MAX);
        }
        if due(self.sack_at) {
            self.sack_now = true;
        }
        if due(self.request_at) {
            self.push_request(now);
        }
        if due(self.resend_at) {
            self.resend_at = None;
            self.rto = (self.rto * 2).min(RTO_MAX);
            self.ssthresh = (self.cwnd / 2).max(4 * PACKET);
            self.cwnd = PACKET;
            self.partial_acked = 0;
            self.recovery = None;
            for sent in &mut self.flight {
                if sent.fate == Fate::Flying {
                    sent.fate = Fate::Lost;
                    self.flying -= sent.len();
                }
            }
            if self.skipped > self.acked {
                self.forward = true;
            }
        }
        self.flush(now);
    }

    // ----------------------------------------------------------- receiving

    pub fn handle(&mut self, packet: &[u8], now: Instant) {
        if self.state == State::Closed || packet.len() < 12 {
            return;
        }
        let sum = u32::from_le_bytes([packet[8], packet[9], packet[10], packet[11]]);
        if crc32c(&[&packet[..8], &[0; 4], &packet[12..]]) != sum {
            return;
        }
        let tag = u32::from_be_bytes([packet[4], packet[5], packet[6], packet[7]]);
        let mut r = Reader::new(&packet[12..]);
        let mut data = false;
        while !r.is_empty() {
            let Some((kind, flags, body)) = (|| {
                let (kind, flags) = (r.u8()?, r.u8()?);
                let len = usize::from(r.u16()?).checked_sub(4)?;
                let body = r.take(len)?;
                // The padding of the last chunk may be missing.
                r.take((len.wrapping_neg() & 3).min(r.len()));
                Some((kind, flags, body))
            })() else {
                break;
            };
            let reflected = matches!(kind, ABORT | SHUTDOWN_COMPLETE) && flags & 1 == 1;
            let expected = match kind {
                INIT => 0,
                _ if reflected => self.peer_tag,
                _ => self.my_tag,
            };
            if tag != expected {
                break;
            }
            match kind {
                DATA => {
                    data = true;
                    if self.on_data(flags, body).is_none() {
                        break;
                    }
                }
                INIT => self.on_init(body),
                INIT_ACK => self.on_init_ack(body, now),
                COOKIE_ECHO => self.on_cookie(body),
                COOKIE_ACK if self.state == State::CookieEchoed => self.establish(),
                SACK => {
                    self.on_sack(body, now);
                }
                HEARTBEAT => self.control.push(chunk(HEARTBEAT_ACK, 0, body)),
                ABORT => self.close("the peer aborted the association"),
                SHUTDOWN => self.control.push(chunk(SHUTDOWN_ACK, 0, &[])),
                SHUTDOWN_COMPLETE => self.close("the peer shut the association down"),
                RE_CONFIG => {
                    self.on_reconfig(body, now);
                }
                FORWARD_TSN => {
                    data = true;
                    self.on_forward(body);
                }
                // Unknown chunks: skip or stop, as their type says.
                _ if kind & 0x80 == 0 => break,
                _ => {}
            }
            if self.state == State::Closed {
                return;
            }
        }
        if data && self.state == State::Established {
            self.finish_waiting();
            self.unsacked += 1;
            if self.unsacked >= 2 || !self.ranges.is_empty() || !self.duplicates.is_empty() {
                self.sack_now = true;
            } else {
                self.sack_at.get_or_insert(now + SACK_DELAY);
            }
        }
        self.flush(now);
    }

    fn close(&mut self, why: &'static str) {
        if self.state != State::Closed {
            self.state = State::Closed;
            self.streams.clear();
            self.flight.clear();
            self.fragments.clear();
            self.inbound.clear();
            self.init_at = None;
            self.resend_at = None;
            self.sack_at = None;
            self.request_at = None;
            self.events.push_back(Event::Closed(why));
        }
    }

    /// Tell the peer and stop.
    pub fn abort(&mut self, why: &'static str) {
        if self.peer_tag != 0 && self.state != State::Closed {
            // "User-initiated abort" with libwebrtc's reason.
            let mut cause = vec![0, 12, 0, 16];
            cause.extend_from_slice(b"Close called");
            let packet = self.packet(&[chunk(ABORT, 0, &cause)]);
            self.out.push_back(packet);
        }
        self.close(why);
    }

    fn init_body(&self) -> Vec<u8> {
        let mut b = Vec::with_capacity(32);
        put32(&mut b, self.my_tag);
        put32(&mut b, WINDOW as u32);
        put16(&mut b, u16::MAX);
        put16(&mut b, u16::MAX);
        put32(&mut b, self.my_first_tsn);
        // Forward-TSN supported; supported extensions.
        b.extend([0xc0, 0, 0, 4]);
        b.extend([0x80, 0x08, 0, 6, RE_CONFIG, FORWARD_TSN, 0, 0]);
        b
    }

    /// The fixed part and the state cookie.
    fn read_init(body: &[u8]) -> Option<(Peer, Option<&[u8]>)> {
        let mut r = Reader::new(body);
        let tag = r.u32().filter(|t| *t != 0)?;
        let window = r.u32()? as usize;
        if r.u16()? == 0 || r.u16()? == 0 {
            return None; // no streams
        }
        let first_tsn = r.u32()?;
        let mut cookie = None;
        while r.len() >= 4 {
            let kind = r.u16()?;
            let len = usize::from(r.u16()?).checked_sub(4)?;
            let value = r.take(len)?;
            r.take((len.wrapping_neg() & 3).min(r.len()));
            if kind == 7 {
                cookie = Some(value);
            }
        }
        Some((
            Peer {
                tag,
                window,
                first_tsn,
            },
            cookie,
        ))
    }

    fn on_init(&mut self, body: &[u8]) {
        let Some((peer, _)) = Self::read_init(body) else {
            return;
        };
        // DTLS already proves who the peer is; a restart would come with a
        // new DTLS connection.
        if self.state == State::Established
            || self.state == State::CookieEchoed && peer.tag != self.peer_tag
        {
            return;
        }
        self.offered = Some(peer);
        let mut ack = self.init_body();
        put16(&mut ack, 7);
        put16(&mut ack, 20);
        ack.extend(self.cookie);
        let tag = std::mem::replace(&mut self.peer_tag, peer.tag);
        let packet = self.packet(&[chunk(INIT_ACK, 0, &ack)]);
        self.peer_tag = tag;
        self.out.push_back(packet);
    }

    fn on_init_ack(&mut self, body: &[u8], now: Instant) {
        if self.state != State::CookieWait {
            return;
        }
        let Some((peer, Some(cookie))) = Self::read_init(body) else {
            return;
        };
        self.accept(peer);
        self.echo = cookie.to_vec();
        self.state = State::CookieEchoed;
        self.init_wait = RTO_FIRST;
        self.init_at = Some(now + self.init_wait);
        self.control.push(chunk(COOKIE_ECHO, 0, &self.echo));
    }

    fn on_cookie(&mut self, body: &[u8]) {
        if body != self.cookie {
            return;
        }
        if self.state != State::Established {
            // (After its INIT ACK the peer is known, and its data may already
            // be here.)
            if self.state == State::CookieWait {
                let Some(peer) = self.offered else { return };
                self.accept(peer);
            }
            self.establish();
        }
        self.control.insert(0, chunk(COOKIE_ACK, 0, &[]));
    }

    fn accept(&mut self, peer: Peer) {
        self.peer_tag = peer.tag;
        self.peer_window = peer.window;
        self.received = start(peer.first_tsn) - 1;
        self.peer_request_seq = peer.first_tsn;
        self.answered = (peer.first_tsn.wrapping_sub(1), 0);
    }

    fn establish(&mut self) {
        self.state = State::Established;
        self.init_at = None;
        self.echo = Vec::new();
        self.control.retain(|c| c[0] != COOKIE_ECHO && c[0] != INIT);
        self.events.push_back(Event::Connected);
    }

    fn on_data(&mut self, flags: u8, body: &[u8]) -> Option<()> {
        // (DATA may come with the COOKIE ECHO; the peer's own cookie may
        // still be on its way.)
        if !matches!(self.state, State::Established | State::CookieEchoed) {
            return None;
        }
        let mut r = Reader::new(body);
        let tsn = r.u32()?;
        let (stream, ssn, ppid) = (r.u16()?, r.u16()?, r.u32()?);
        let data = r.rest();
        if data.is_empty() {
            self.abort("the peer sent an empty chunk");
            return None;
        }
        let number = widen(self.received, tsn);
        if number <= self.received || self.ranges.iter().any(|r| r.0 <= number && number <= r.1) {
            if self.duplicates.len() < 16 {
                self.duplicates.push(tsn);
            }
            return Some(());
        }
        let cost = data.len() + OVERHEAD;
        let next = number == self.received + 1;
        // The next chunk may exceed the window a little, or a full window of
        // later chunks could never drain.
        let limit = if next { 2 * WINDOW } else { WINDOW };
        if number > self.received + MAX_AHEAD || self.held + self.backlog + cost > limit {
            return Some(()); // unacknowledged: the peer sends it again
        }
        self.mark_received(number);
        self.held += cost;
        self.fragments.insert(
            number,
            Fragment {
                stream,
                ssn,
                ppid,
                flags,
                data: data.to_vec(),
            },
        );
        self.drop_rest();
        self.assemble(number);
        Some(())
    }

    /// Drop the fragments that continue a message whose earlier part was
    /// skipped.
    fn drop_rest(&mut self) {
        while let Some(end) = self.cut
            && let Some(next) = self.fragments.get(&(end + 1))
        {
            let last = next.flags & LAST != 0;
            self.cut = (next.flags & FIRST == 0 && !last).then_some(end + 1);
            if next.flags & FIRST == 0 {
                self.held -= next.data.len() + OVERHEAD;
                self.fragments.remove(&(end + 1));
            }
        }
    }

    fn mark_received(&mut self, number: u64) {
        let at = self.ranges.partition_point(|r| r.1 < number);
        self.ranges.insert(at, (number, number));
        if at + 1 < self.ranges.len() && self.ranges[at + 1].0 == number + 1 {
            self.ranges[at].1 = self.ranges.remove(at + 1).1;
        }
        if at > 0 && self.ranges[at - 1].1 + 1 == number {
            self.ranges[at - 1].1 = self.ranges.remove(at).1;
        }
        self.advance();
    }

    fn advance(&mut self) {
        while let Some(&(from, to)) = self.ranges.first()
            && from <= self.received + 1
        {
            self.received = self.received.max(to);
            self.ranges.remove(0);
        }
    }

    /// Deliver the message fragment `number` completes, if it does.
    fn assemble(&mut self, number: u64) {
        let (stream, unordered) = match self.fragments.get(&number) {
            Some(f) => (f.stream, f.flags & UNORDERED),
            None => return,
        };
        let belongs = |f: &Fragment| f.stream == stream && f.flags & UNORDERED == unordered;
        let mut from = number;
        let mut size = 0;
        for (at, f) in self.fragments.range(..=number).rev() {
            if *at + 1 < from || !belongs(f) || (*at < number && f.flags & LAST != 0) {
                return;
            }
            from = *at;
            size += f.data.len();
            if f.flags & FIRST != 0 {
                break;
            }
        }
        if self.fragments[&from].flags & FIRST == 0 {
            // Even without its start a message must not grow forever.
            if size > MAX_MESSAGE {
                self.abort("the peer sent a message that is too large");
            }
            return;
        }
        let mut to = number;
        for (at, f) in self.fragments.range(number..) {
            if *at > to + 1 || !belongs(f) || (*at > from && f.flags & FIRST != 0) {
                break;
            }
            to = *at;
            if *at > number {
                size += f.data.len();
            }
            if f.flags & LAST != 0 {
                break;
            }
        }
        if size > MAX_MESSAGE {
            self.abort("the peer sent a message that is too large");
            return;
        }
        if self.fragments[&to].flags & LAST == 0 {
            return;
        }
        let mut data = Vec::new();
        let mut head = (0, 0);
        for at in from..=to {
            if let Some(f) = self.fragments.remove(&at) {
                self.held -= f.data.len() + OVERHEAD;
                head = (f.ssn, f.ppid);
                if from == to {
                    data = f.data;
                } else {
                    data.extend_from_slice(&f.data);
                }
            }
        }
        let (ssn, ppid) = head;
        if unordered != 0 {
            self.events.push_back(Event::Message { stream, ppid, data });
            return;
        }
        self.held += data.len() + OVERHEAD;
        let inbound = self.inbound.entry(stream).or_default();
        if inbound.early.insert(ssn, (ppid, data)).is_some() {
            self.abort("the peer repeated a sequence number");
            return;
        }
        self.deliver(stream);
    }

    fn deliver(&mut self, stream: u16) {
        let Some(inbound) = self.inbound.get_mut(&stream) else {
            return;
        };
        while let Some((ppid, data)) = inbound.early.remove(&inbound.next_ssn) {
            inbound.next_ssn = inbound.next_ssn.wrapping_add(1);
            self.held -= data.len() + OVERHEAD;
            self.events.push_back(Event::Message { stream, ppid, data });
        }
    }

    fn on_forward(&mut self, body: &[u8]) -> Option<()> {
        if self.state != State::Established {
            return None;
        }
        let mut r = Reader::new(body);
        let to = widen(self.received, r.u32()?);
        if to <= self.received {
            self.sack_now = true;
            return None;
        }
        if to > self.received + MAX_AHEAD {
            return None;
        }
        self.received = to;
        self.ranges.retain(|r| r.1 > to);
        self.advance();
        // Messages with a fragment in the skipped part are lost as a whole.
        let keep = self.fragments.split_off(&(to + 1));
        for f in std::mem::replace(&mut self.fragments, keep).into_values() {
            self.held -= f.data.len() + OVERHEAD;
        }
        self.cut = Some(to);
        self.drop_rest();
        while let Some((stream, ssn)) = r.u16().zip(r.u16()) {
            let Some(next) = ssn
                .checked_add(1)
                .or(Some(0))
                .filter(|_| self.inbound.contains_key(&stream) || self.inbound.len() < 65_536)
            else {
                break;
            };
            let inbound = self.inbound.entry(stream).or_default();
            // Only forward, half the number space at most.
            if (next.wrapping_sub(inbound.next_ssn) as i16) <= 0 {
                continue;
            }
            // Complete messages before the skipped one are still delivered.
            while let Some((ppid, data)) = inbound.before(next) {
                self.held -= data.len() + OVERHEAD;
                self.events.push_back(Event::Message { stream, ppid, data });
            }
            inbound.next_ssn = next;
            self.deliver(stream);
        }
        Some(())
    }

    // -------------------------------------------------------- stream resets

    fn on_reconfig(&mut self, body: &[u8], now: Instant) -> Option<()> {
        if self.state != State::Established {
            return None;
        }
        let mut r = Reader::new(body);
        while r.len() >= 4 {
            let kind = r.u16()?;
            let len = usize::from(r.u16()?).checked_sub(4)?;
            let mut p = Reader::new(r.take(len)?);
            r.take((len.wrapping_neg() & 3).min(r.len()));
            match kind {
                // Outgoing SSN reset request.
                13 => {
                    let seq = p.u32()?;
                    p.u32()?;
                    let last_tsn = widen(self.received, p.u32()?);
                    if seq == self.answered.0 {
                        let (seq, result) = self.answered;
                        self.answer(seq, result);
                        continue;
                    }
                    if seq != self.peer_request_seq {
                        self.answer(seq, 5);
                        continue;
                    }
                    let mut streams = Vec::new();
                    while let Some(s) = p.u16() {
                        streams.push(s);
                    }
                    if last_tsn > self.received + MAX_AHEAD {
                        continue;
                    }
                    self.waiting = Some(PeerRequest { last_tsn, streams });
                    self.finish_waiting();
                    if self.waiting.is_some() {
                        self.answer(seq, 6); // in progress
                    }
                }
                // Incoming SSN reset, SSN/TSN reset, added streams: denied.
                14 | 15 | 17 | 18 => {
                    let seq = p.u32()?;
                    self.answer(seq, 2);
                    if seq == self.peer_request_seq {
                        self.peer_request_seq = seq.wrapping_add(1);
                        self.answered = (seq, 2);
                    }
                }
                // Response.
                16 => {
                    let (seq, result) = (p.u32()?, p.u32()?);
                    if self.request.as_ref().is_none_or(|q| q.seq != seq) {
                        continue;
                    }
                    if result == 6 {
                        self.request_at = Some(now + self.rto);
                        continue;
                    }
                    let done = self.request.take()?;
                    self.request_at = None;
                    for stream in done.streams {
                        self.streams.remove(&stream);
                        self.events.push_back(Event::ResetDone(stream));
                    }
                }
                _ => {}
            }
        }
        Some(())
    }

    /// Do the peer's reset once all data before it is here.
    fn finish_waiting(&mut self) {
        if self
            .waiting
            .as_ref()
            .is_none_or(|w| w.last_tsn > self.received)
        {
            return;
        }
        let Some(request) = self.waiting.take() else {
            return;
        };
        let mut streams = request.streams;
        if streams.is_empty() {
            streams = self.inbound.keys().copied().collect();
        }
        for stream in streams {
            if let Some(old) = self.inbound.remove(&stream) {
                for (_, data) in old.early.into_values() {
                    self.held -= data.len() + OVERHEAD;
                }
            }
            self.events.push_back(Event::PeerReset(stream));
        }
        let seq = self.peer_request_seq;
        self.peer_request_seq = seq.wrapping_add(1);
        self.answered = (seq, 1);
        self.answer(seq, 1);
    }

    fn answer(&mut self, seq: u32, result: u32) {
        let mut b = vec![0, 16, 0, 12];
        put32(&mut b, seq);
        put32(&mut b, result);
        self.control.push(chunk(RE_CONFIG, 0, &b));
    }

    fn start_reset(&mut self, now: Instant) {
        if self.request.is_some() || self.state != State::Established {
            return;
        }
        let current = self.current.as_ref().map(|c| c.stream);
        let streams: Vec<u16> = self
            .streams
            .iter()
            .filter(|(id, s)| s.reset && s.queue.is_empty() && current != Some(**id))
            .map(|(id, _)| *id)
            .take(256)
            .collect();
        if streams.is_empty() {
            return;
        }
        self.request = Some(Request {
            seq: self.request_seq,
            last_tsn: (self.next_tsn - 1) as u32,
            streams,
        });
        self.request_seq = self.request_seq.wrapping_add(1);
        self.push_request(now);
    }

    fn push_request(&mut self, now: Instant) {
        self.request_at = self.request.is_some().then(|| now + self.rto);
        if let Some(q) = &self.request {
            let mut b = vec![0, 13];
            put16(&mut b, 16 + 2 * q.streams.len() as u16);
            put32(&mut b, q.seq);
            put32(&mut b, self.answered.0);
            put32(&mut b, q.last_tsn);
            for s in &q.streams {
                put16(&mut b, *s);
            }
            self.control.push(chunk(RE_CONFIG, 0, &b));
        }
    }

    // ------------------------------------------------------- acknowledgement

    fn on_sack(&mut self, body: &[u8], now: Instant) -> Option<()> {
        if self.state != State::Established {
            return None;
        }
        let mut r = Reader::new(body);
        let cumulative = widen(self.acked, r.u32()?);
        let window = r.u32()? as usize;
        let gaps = r.u16()?;
        r.u16()?;
        if cumulative < self.acked || cumulative >= self.next_tsn {
            return None;
        }
        let full = self.flying + PACKET > self.cwnd;
        let mut newly = 0;
        let mut highest_new = 0;
        let mut rtt = None;
        let mut ack = |sent: &mut Sent, flying: &mut usize| {
            if matches!(sent.fate, Fate::Acked | Fate::Abandoned) {
                return;
            }
            if sent.fate == Fate::Flying {
                *flying -= sent.len();
            }
            sent.fate = Fate::Acked;
            newly += sent.len();
            highest_new = sent.tsn;
            if sent.transmissions == 1 {
                rtt = Some(now.saturating_duration_since(sent.at));
            }
        };
        let moved = cumulative > self.acked;
        while let Some(sent) = self.flight.front_mut()
            && sent.tsn <= cumulative
        {
            ack(sent, &mut self.flying);
            self.flight.pop_front();
        }
        self.acked = cumulative;
        self.skipped = self.skipped.max(cumulative);
        let first = self.flight.front().map_or(self.next_tsn, |s| s.tsn);
        for _ in 0..gaps {
            let (from, to) = (r.u16()?, r.u16()?);
            let (from, to) = (cumulative + u64::from(from), cumulative + u64::from(to));
            if from < first || to < from || to >= self.next_tsn {
                break;
            }
            for number in from..=to {
                if let Some(sent) = self.flight.get_mut((number - first) as usize) {
                    ack(sent, &mut self.flying);
                }
            }
        }
        if let Some(rtt) = rtt {
            self.measured(rtt);
        }
        let mut lost = false;
        for sent in &mut self.flight {
            if sent.tsn >= highest_new {
                break;
            }
            if sent.fate == Fate::Flying {
                sent.missing += 1;
                if sent.missing >= 3 {
                    sent.fate = Fate::Lost;
                    self.flying -= sent.len();
                    lost = true;
                }
            }
        }
        if self.recovery.is_some_and(|end| cumulative >= end) {
            self.recovery = None;
        }
        if lost && self.recovery.is_none() {
            self.recovery = Some(self.next_tsn - 1);
            self.ssthresh = (self.cwnd / 2).max(4 * PACKET);
            self.cwnd = self.ssthresh;
            self.partial_acked = 0;
        } else if newly > 0 && full && self.recovery.is_none() {
            if self.cwnd < self.ssthresh {
                self.cwnd += newly.min(4 * PACKET);
            } else {
                self.partial_acked += newly;
                if self.partial_acked >= self.cwnd {
                    self.partial_acked -= self.cwnd;
                    self.cwnd += PACKET;
                }
            }
            // More than this only fills queues on the way.
            self.cwnd = self.cwnd.min(4 << 20);
        }
        self.peer_window = window.saturating_sub(self.flying);
        if moved || newly > 0 {
            self.resend_at = None; // `flush` starts it again
        }
        Some(())
    }

    fn measured(&mut self, rtt: Duration) {
        let (smooth, var) = match self.rtt {
            None => (rtt, rtt / 2),
            Some((s, v)) => ((s * 7 + rtt) / 8, (v * 3 + s.abs_diff(rtt)) / 4),
        };
        self.rtt = Some((smooth, var));
        self.rto = (smooth + var * 4).clamp(RTO_MIN, RTO_MAX);
    }

    // -------------------------------------------------------------- sending

    fn packet(&self, chunks: &[Vec<u8>]) -> Vec<u8> {
        let mut out = Vec::with_capacity(PACKET);
        put16(&mut out, PORT);
        put16(&mut out, PORT);
        let tag = if chunks.first().is_some_and(|c| c[0] == INIT) {
            0
        } else {
            self.peer_tag
        };
        put32(&mut out, tag);
        put32(&mut out, 0);
        for c in chunks {
            out.extend_from_slice(c);
            out.resize(out.len().next_multiple_of(4), 0);
        }
        let sum = crc32c(&[&out]);
        out[8..12].copy_from_slice(&sum.to_le_bytes());
        out
    }

    fn sack(&mut self) -> Vec<u8> {
        let mut b = Vec::with_capacity(32);
        put32(&mut b, self.received as u32);
        put32(&mut b, self.window() as u32);
        let gaps = self.ranges.len().min(64);
        put16(&mut b, gaps as u16);
        put16(&mut b, self.duplicates.len() as u16);
        for (from, to) in &self.ranges[..gaps] {
            put16(&mut b, (from - self.received) as u16);
            put16(&mut b, (to - self.received) as u16);
        }
        for d in self.duplicates.drain(..) {
            put32(&mut b, d);
        }
        self.sack_now = false;
        self.sack_at = None;
        self.unsacked = 0;
        chunk(SACK, 0, &b)
    }

    /// Give up on the message: the peer is told to skip its chunks.
    fn abandon(&mut self, message: u64) {
        for sent in self.flight.iter_mut().filter(|s| s.message == message) {
            if sent.fate == Fate::Flying {
                self.flying -= sent.len();
            }
            if sent.fate != Fate::Acked {
                sent.fate = Fate::Abandoned;
            }
        }
        if let Some(current) = self.current.take_if(|c| c.id == message)
            && let Some(stream) = self.streams.get_mut(&current.stream)
            && let Some(rest) = stream.queue.pop_front()
        {
            self.events.push_back(Event::Sent {
                stream: current.stream,
                bytes: rest.data.len() - current.offset,
            });
        }
    }

    /// Move the skip point over given up chunks.
    fn skip(&mut self) {
        for sent in &self.flight {
            if sent.tsn != self.skipped + 1 || sent.fate != Fate::Abandoned {
                if sent.tsn > self.skipped {
                    break;
                }
                continue;
            }
            self.skipped = sent.tsn;
            self.forward = true;
        }
    }

    fn forward_chunk(&mut self) -> Vec<u8> {
        self.forward = false;
        let mut b = Vec::new();
        put32(&mut b, self.skipped as u32);
        let mut last: BTreeMap<u16, u16> = BTreeMap::new();
        for sent in self.flight.iter().take_while(|s| s.tsn <= self.skipped) {
            if sent.flags & UNORDERED == 0 {
                last.insert(sent.stream, sent.ssn);
            }
        }
        for (stream, ssn) in last.into_iter().take(256) {
            put16(&mut b, stream);
            put16(&mut b, ssn);
        }
        chunk(FORWARD_TSN, 0, &b)
    }

    /// Number the next fragment of the next message.
    fn next_chunk(&mut self, now: Instant) -> Option<()> {
        if self.current.is_none() {
            // Streams take turns, one message each.
            let id = loop {
                let after = self.last_stream;
                let ready = |(_, s): &(&u16, &OutStream)| !s.queue.is_empty();
                let id = *self
                    .streams
                    .range(after.wrapping_add(1)..)
                    .find(ready)
                    .or_else(|| self.streams.range(..=after).find(ready))?
                    .0;
                self.last_stream = id;
                let stream = self.streams.get_mut(&id)?;
                if stream.queue.front()?.expires.is_some_and(|at| at <= now) {
                    let old = stream.queue.pop_front()?;
                    self.events.push_back(Event::Sent {
                        stream: id,
                        bytes: old.data.len(),
                    });
                    continue;
                }
                break id;
            };
            let stream = self.streams.get_mut(&id)?;
            let ssn = stream.next_ssn;
            if !stream.queue.front()?.unordered {
                stream.next_ssn = ssn.wrapping_add(1);
            }
            self.next_message += 1;
            self.current = Some(Current {
                stream: id,
                ssn,
                id: self.next_message,
                offset: 0,
            });
        }
        let current = self.current.as_mut()?;
        let queue = &mut self.streams.get_mut(&current.stream)?.queue;
        let message = queue.front()?;
        let from = current.offset;
        let to = (from + CHUNK).min(message.data.len());
        let mut flags = 0;
        if from == 0 {
            flags |= FIRST;
        }
        if to == message.data.len() {
            flags |= LAST;
        }
        if message.unordered {
            flags |= UNORDERED;
        }
        self.flight.push_back(Sent {
            tsn: self.next_tsn,
            message: current.id,
            stream: current.stream,
            ssn: current.ssn,
            ppid: message.ppid,
            flags,
            data: Arc::clone(&message.data),
            range: (from, to),
            at: now,
            transmissions: 0,
            missing: 0,
            // The caller puts it into the packet at once.
            fate: Fate::Lost,
            max_retransmits: message.max_retransmits,
            expires: message.expires,
        });
        self.next_tsn += 1;
        current.offset = to;
        self.events.push_back(Event::Sent {
            stream: current.stream,
            bytes: to - from,
        });
        if flags & LAST != 0 {
            queue.pop_front();
            self.current = None;
        }
        Some(())
    }

    fn flush(&mut self, now: Instant) {
        if self.state == State::Closed {
            return;
        }
        self.start_reset(now);
        // INIT travels alone.
        if let Some(at) = self.control.iter().position(|c| c[0] == INIT) {
            let init = self.control.remove(at);
            let packet = self.packet(&[init]);
            self.out.push_back(packet);
        }
        if self.state != State::Established {
            for c in std::mem::take(&mut self.control) {
                let packet = self.packet(&[c]);
                self.out.push_back(packet);
            }
            return;
        }
        // Give up on what is overdue before anything is repeated.
        let overdue: Vec<u64> = self
            .flight
            .iter()
            .filter(|s| s.fate == Fate::Lost && s.given_up(now))
            .map(|s| s.message)
            .collect();
        for message in overdue {
            self.abandon(message);
        }
        self.skip();
        let mut chunks = std::mem::take(&mut self.control);
        if self.sack_now || (self.sack_at.is_some() && !self.streams.is_empty()) {
            let sack = self.sack();
            chunks.push(sack);
        }
        if self.forward {
            let skip = self.forward_chunk();
            chunks.push(skip);
        }
        let mut size = 12;
        let mut packet: Vec<Vec<u8>> = Vec::new();
        for c in chunks {
            let len = c.len().next_multiple_of(4);
            if size + len > PACKET && !packet.is_empty() {
                let full = self.packet(&packet);
                self.out.push_back(full);
                packet.clear();
                size = 12;
            }
            size += len;
            packet.push(c);
        }
        // Lost chunks first, then new ones.
        let mut at = 0;
        loop {
            while self.flight.get(at).is_some_and(|s| s.fate != Fate::Lost) {
                at += 1;
            }
            if self.flying >= self.cwnd {
                break;
            }
            if at == self.flight.len() {
                // One chunk probes a closed window.
                if self.peer_window == 0 && self.flying > 0 {
                    break;
                }
                if self.next_chunk(now).is_none() {
                    break;
                }
            }
            let sent = &mut self.flight[at];
            let len = sent.len();
            let total = (len + 16).next_multiple_of(4);
            sent.fate = Fate::Flying;
            sent.transmissions += 1;
            sent.missing = 0;
            sent.at = now;
            self.flying += len;
            self.peer_window = self.peer_window.saturating_sub(len);
            let mut b = Vec::with_capacity(len + 16);
            b.extend([DATA, sent.flags]);
            put16(&mut b, len as u16 + 16);
            put32(&mut b, sent.tsn as u32);
            put16(&mut b, sent.stream);
            put16(&mut b, sent.ssn);
            put32(&mut b, sent.ppid);
            b.extend_from_slice(&sent.data[sent.range.0..sent.range.1]);
            if size + total > PACKET {
                let full = self.packet(&packet);
                self.out.push_back(full);
                packet.clear();
                size = 12;
            }
            size += total;
            packet.push(b);
        }
        if !packet.is_empty() {
            let last = self.packet(&packet);
            self.out.push_back(last);
        }
        if self.flying > 0 || self.skipped > self.acked {
            self.resend_at.get_or_insert(now + self.rto);
        } else {
            self.resend_at = None;
        }
        // The queue of a closing stream may just have become empty.
        if self.request.is_none() && self.streams.values().any(|s| s.reset && s.queue.is_empty()) {
            self.start_reset(now);
            for c in std::mem::take(&mut self.control) {
                let packet = self.packet(&[c]);
                self.out.push_back(packet);
            }
        }
    }
}

/// For `crate::damaged`: an association that gets `chunks` in one packet.
#[cfg(test)]
pub(crate) fn read_chunks(chunks: &[u8]) {
    let now = Instant::now();
    let (_, mut b) = tests::associated(now);
    for round in 0..2 {
        let mut packet = vec![0x13, 0x88, 0x13, 0x88];
        put32(&mut packet, b.my_tag);
        put32(&mut packet, 0);
        packet.extend_from_slice(chunks);
        let sum = crc32c(&[&packet]);
        packet[8..12].copy_from_slice(&sum.to_le_bytes());
        b.handle(&packet, now + Duration::from_millis(round));
        while b.poll_event().is_some() || b.poll_out().is_some() {}
        if let Some(at) = b.timeout() {
            b.on_timeout(at);
        }
        assert!(b.held <= 4 * WINDOW);
    }
}

/// Chunks both sides send each other, by packet.
#[cfg(test)]
pub(crate) fn sample_chunks() -> Vec<Vec<u8>> {
    let now = Instant::now();
    let (mut a, mut b) = tests::associated(now);
    let how = |unordered| Delivery {
        unordered,
        max_retransmits: Some(0),
        lifetime: None,
    };
    a.send(1, 51, b"hello".to_vec(), how(false), now);
    a.send(2, 53, vec![7; 3000], how(true), now);
    a.reset(1, now);
    let mut out = Vec::new();
    for _ in 0..8 {
        // Every other packet is lost, so that something is skipped.
        while let Some(packet) = a.poll_out() {
            if out.len() % 2 == 0 {
                b.handle(&packet, now);
            }
            out.push(packet[12..].to_vec());
        }
        while let Some(packet) = b.poll_out() {
            a.handle(&packet, now);
            out.push(packet[12..].to_vec());
        }
        if let Some(at) = a.timeout() {
            a.on_timeout(at);
        }
    }
    out.push(a.init_body());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two sides that are connected.
    pub(super) fn associated(now: Instant) -> (Sctp, Sctp) {
        let mut net = Net::new(1, 0);
        net.now = now;
        net.run(Duration::ZERO);
        assert_eq!(net.got[1], [Event::Connected]);
        (net.a, net.b)
    }

    struct Net {
        a: Sctp,
        b: Sctp,
        now: Instant,
        seed: u32,
        /// Packets of 256 to lose and to deliver late.
        loss: u8,
        late: VecDeque<(bool, Vec<u8>)>,
        got: [Vec<Event>; 2],
    }

    impl Net {
        fn new(seed: u32, loss: u8) -> Net {
            let now = Instant::now();
            Net {
                a: Sctp::new(now),
                b: Sctp::new(now),
                now,
                seed: seed.wrapping_mul(0x9e37_79b9) | 1,
                loss,
                late: VecDeque::new(),
                got: [Vec::new(), Vec::new()],
            }
        }

        fn random(&mut self) -> u32 {
            self.seed ^= self.seed << 13;
            self.seed ^= self.seed >> 17;
            self.seed ^= self.seed << 5;
            self.seed >> 8
        }

        /// Run until nothing is on its way and no timer is due within `span`.
        fn run(&mut self, span: Duration) {
            let end = self.now + span;
            loop {
                let mut packets = Vec::new();
                while let Some(p) = self.a.poll_out() {
                    packets.push((true, p));
                }
                while let Some(p) = self.b.poll_out() {
                    packets.push((false, p));
                }
                if packets.is_empty() {
                    packets.extend(self.late.pop_front());
                }
                for (to_b, p) in packets {
                    assert!(p.len() <= PACKET);
                    let dice = self.random() as u8;
                    if dice < self.loss {
                        continue;
                    }
                    if self.loss > 0 && dice > 200 && self.late.len() < 20 {
                        self.late.push_back((to_b, p));
                        continue;
                    }
                    if to_b {
                        self.b.handle(&p, self.now);
                    } else {
                        self.a.handle(&p, self.now);
                    }
                }
                while let Some(e) = self.a.poll_event() {
                    self.got[0].push(e);
                }
                while let Some(e) = self.b.poll_event() {
                    self.got[1].push(e);
                }
                if self.a.out.is_empty() && self.b.out.is_empty() && self.late.is_empty() {
                    let next = self.a.timeout().into_iter().chain(self.b.timeout()).min();
                    match next {
                        Some(at) if at <= end => {
                            self.now = self.now.max(at);
                            self.a.on_timeout(self.now);
                            self.b.on_timeout(self.now);
                        }
                        _ => return,
                    }
                }
            }
        }

        fn messages(&self, side: usize) -> Vec<(u16, &[u8])> {
            self.got[side]
                .iter()
                .filter_map(|e| match e {
                    Event::Message { stream, data, .. } => Some((*stream, &data[..])),
                    _ => None,
                })
                .collect()
        }
    }

    const MINUTE: Duration = Duration::from_secs(60);

    #[test]
    fn both_sides_open_and_exchange_messages() {
        let mut net = Net::new(1, 0);
        net.a
            .send(1, 51, b"early".to_vec(), Delivery::default(), net.now);
        net.run(MINUTE);
        let big: Vec<u8> = (0..200_000u32).map(|i| (i * 7 / 3) as u8).collect();
        net.b.send(2, 53, big.clone(), Delivery::default(), net.now);
        net.b
            .send(4, 53, b"between".to_vec(), Delivery::default(), net.now);
        net.run(MINUTE);
        assert_eq!(net.got[0][0], Event::Connected);
        assert_eq!(net.got[1][0], Event::Connected);
        assert_eq!(net.messages(1), [(1, &b"early"[..])]);
        assert_eq!(net.messages(0), [(2, &big[..]), (4, &b"between"[..])]);
        let sent: usize = net.got[1]
            .iter()
            .map(|e| match e {
                Event::Sent { bytes, .. } => *bytes,
                _ => 0,
            })
            .sum();
        assert_eq!(sent, 200_007);
        assert_eq!((net.a.held, net.b.held, net.b.flying), (0, 0, 0));
    }

    #[test]
    fn lossy_reordering_network_keeps_order_and_content() {
        for seed in 0..40 {
            let mut net = Net::new(seed, 30);
            for i in 0..60u32 {
                let size = (net.random() % 9000 + 1) as usize;
                let data: Vec<u8> = (0..size).map(|j| (i as usize + j) as u8).collect();
                net.a
                    .send((i % 3) as u16, 53, data, Delivery::default(), net.now);
            }
            net.run(10 * MINUTE);
            let got = net.messages(1);
            assert_eq!(got.len(), 60, "seed {seed}");
            for stream in 0..3 {
                let firsts: Vec<u8> = got
                    .iter()
                    .filter(|m| m.0 == stream)
                    .map(|m| m.1[0])
                    .collect();
                let want: Vec<u8> = (0..60).filter(|i| i % 3 == stream as u8).collect();
                assert_eq!(firsts, want, "seed {seed}");
            }
            for (_, data) in got {
                assert!(
                    data.iter()
                        .enumerate()
                        .all(|(j, b)| *b == (data[0] as usize + j) as u8)
                );
            }
            assert_eq!((net.a.flying, net.b.held), (0, 0));
        }
    }

    #[test]
    fn unreliable_messages_are_skipped_without_blocking_later_ones() {
        let mut skipped = 0;
        for seed in 0..20 {
            let mut net = Net::new(seed, 0);
            net.run(MINUTE);
            net.loss = 80;
            for i in 0..50u8 {
                let how = Delivery {
                    max_retransmits: Some(0),
                    unordered: i % 2 == 1,
                    ..Delivery::default()
                };
                net.a.send(3, 53, vec![i; 3000], how, net.now);
            }
            net.run(MINUTE);
            net.loss = 0;
            net.a
                .send(3, 53, b"end".to_vec(), Delivery::default(), net.now);
            net.run(MINUTE);
            let got = net.messages(1);
            assert_eq!(got.last().unwrap().1, b"end", "seed {seed}");
            skipped += 51 - got.len();
            let ordered: Vec<u8> = got.iter().map(|m| m.1[0]).filter(|b| b % 2 == 0).collect();
            assert!(ordered.is_sorted());
            assert_eq!((net.a.flight.len(), net.b.held), (0, 0));
        }
        assert!(skipped > 100);
    }

    #[test]
    fn expired_messages_leave_the_queue() {
        let mut net = Net::new(1, 0);
        let how = Delivery {
            lifetime: Some(Duration::from_millis(100)),
            ..Delivery::default()
        };
        net.run(MINUTE);
        net.loss = 255;
        net.a.send(0, 51, b"late".to_vec(), how, net.now);
        net.run(Duration::from_secs(3));
        net.loss = 0;
        net.a.send(0, 51, b"fresh".to_vec(), how, net.now);
        net.run(MINUTE);
        assert_eq!(net.messages(1), [(0, &b"fresh"[..])]);
    }

    #[test]
    fn streams_reset_after_their_data_and_can_be_reused() {
        for seed in 0..20 {
            let mut net = Net::new(seed, 40);
            net.a
                .send(5, 53, vec![1; 50_000], Delivery::default(), net.now);
            net.a.reset(5, net.now);
            net.a
                .send(5, 53, b"never".to_vec(), Delivery::default(), net.now);
            net.run(10 * MINUTE);
            let at = net.got[1]
                .iter()
                .position(|e| *e == Event::PeerReset(5))
                .unwrap();
            assert!(
                matches!(&net.got[1][at - 1], Event::Message { data, .. } if data.len() == 50_000)
            );
            assert!(net.got[0].contains(&Event::ResetDone(5)));
            net.a
                .send(5, 53, b"again".to_vec(), Delivery::default(), net.now);
            net.run(10 * MINUTE);
            assert_eq!(net.messages(1).last().unwrap().1, b"again");
        }
    }

    #[test]
    fn a_slow_reader_stops_the_sender_until_it_catches_up() {
        let mut net = Net::new(1, 0);
        net.run(MINUTE);
        net.b.set_backlog(WINDOW, net.now);
        for _ in 0..20 {
            net.a
                .send(0, 53, vec![9; 100_000], Delivery::default(), net.now);
        }
        net.run(Duration::from_secs(20));
        // (The chunk after the last one is always taken, see `on_data`.)
        assert!(net.messages(1).len() < 12);
        net.b.set_backlog(0, net.now);
        net.run(10 * MINUTE);
        assert_eq!(net.messages(1).len(), 20);
    }

    /// The peer names sequence numbers far ahead: only messages that are
    /// here cost anything.
    #[test]
    fn skipping_numbers_costs_only_the_messages_that_wait() {
        let mut s = InStream {
            next_ssn: 65_000,
            ..InStream::default()
        };
        for ssn in [3, 65_010, 400, 65_002, 20_000] {
            s.early.insert(ssn, (u32::from(ssn), Vec::new()));
        }
        let mut got = Vec::new();
        let mut looked = 0;
        for end in [65_005, 500, 500, 10_000] {
            loop {
                looked += 1;
                let Some((ppid, _)) = s.before(end) else {
                    break;
                };
                got.push(ppid);
            }
            s.next_ssn = end;
        }
        assert_eq!(got, [65_002, 65_010, 3, 400]);
        assert_eq!((looked, s.early.len()), (8, 1));
    }

    #[test]
    fn hostile_packets_are_bounded_and_never_panic() {
        for seed in 0..400 {
            let mut net = Net::new(seed, 0);
            if seed % 4 != 0 {
                net.run(MINUTE);
            }
            for _ in 0..200 {
                let mut p = Vec::new();
                put16(&mut p, PORT);
                put16(&mut p, PORT);
                put32(
                    &mut p,
                    if net.random().is_multiple_of(8) {
                        0
                    } else {
                        net.b.my_tag
                    },
                );
                put32(&mut p, 0);
                for _ in 0..net.random() % 4 + 1 {
                    let kinds = [0, 0, 0, 1, 2, 3, 3, 4, 6, 7, 10, 11, 130, 192];
                    let kind = kinds[net.random() as usize % kinds.len()];
                    if kind == ABORT && !net.random().is_multiple_of(16) {
                        continue;
                    }
                    let mut body = Vec::new();
                    let near = match kind {
                        SACK => net.b.next_tsn as u32,
                        RE_CONFIG => 13 << 16 | 20,
                        _ => net.b.received as u32,
                    };
                    put32(
                        &mut body,
                        near.wrapping_add(net.random() % 5).wrapping_sub(1),
                    );
                    if kind == RE_CONFIG {
                        put32(&mut body, net.b.peer_request_seq);
                    }
                    for _ in 0..net.random() % 40 {
                        body.push(
                            net.random() as u8
                                & if net.random().is_multiple_of(2) {
                                    255
                                } else {
                                    3
                                },
                        );
                    }
                    p.extend(chunk(kind, net.random() as u8 & 7, &body));
                    p.resize(p.len().next_multiple_of(4), 0);
                }
                let sum = crc32c(&[&p]);
                p[8..12].copy_from_slice(&sum.to_le_bytes());
                let now = net.now;
                net.b.handle(&p, now);
                if net.random().is_multiple_of(4) {
                    net.b.send(1, 53, vec![1; 2000], Delivery::default(), now);
                }
                net.now += Duration::from_millis(100);
                net.b.on_timeout(net.now);
                assert!(net.b.held <= 2 * WINDOW);
                while net.b.poll_out().is_some() {}
                while net.b.poll_event().is_some() {}
            }
        }
    }
}
