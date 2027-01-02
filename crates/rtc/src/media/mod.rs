//! Media over the transport: RTP streams of the transceivers, their
//! retransmission, feedback and bitrate. Encoders and decoders run on
//! threads of their own ([`voice`], [`picture`]); everything here runs on
//! the connection's thread.

pub(crate) mod feedback;
pub(crate) mod picture;
pub(crate) mod voice;

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use self::feedback::{Arrivals, Departures};
use lumen_common::rtc::{MediaKind, SourceInfo, Stat, StatValue};
use lumen_common::tracks::{Track, TrackSource, now_us};

use crate::rtp::{
    ExtensionIds, Header, Packet, Report, Rtcp, join_h264, join_vp9, packetize_h264, packetize_vp8,
    parse_vp8, parse_vp9, stamp, starts_h264,
};
use crate::wire::random_array;
use picture::{CodedFrame, VideoReceiver, VideoSender};
use voice::{AudioCodec, AudioPacket, AudioReceiver, AudioSender};

/// Bitrate a call starts with, and its bounds.
const START_RATE: u32 = 600_000;
const MIN_RATE: u32 = 60_000;
const MAX_RATE: u32 = 2_500_000;
const REPORT: Duration = Duration::from_secs(1);
/// Packets kept for retransmission (about two seconds of video).
const HISTORY: usize = 600;
/// Video packets waiting for a missing one, in packets and time.
const MAX_WAITING: usize = 600;
const GIVE_UP: Duration = Duration::from_millis(500);
const MAX_NACKS: usize = 200;
const NACK_TRIES: u32 = 8;
/// Streams a peer may start.
const MAX_STREAMS: usize = 128;

/// One encoded frame or 20 ms of sound.
pub(crate) struct Encoded {
    pub data: Vec<u8>,
    pub timestamp: u32,
    pub key: bool,
    pub level: Option<(bool, u8)>,
    pub size: (u32, u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Codec {
    Audio(AudioCodec),
    Vp8,
    /// `profile_idc`.
    H264(u8),
    /// Only received.
    Vp9,
}

impl Codec {
    pub fn name(self) -> &'static str {
        match self {
            Codec::Audio(AudioCodec::Opus) => "audio/opus",
            Codec::Audio(AudioCodec::Pcmu) => "audio/PCMU",
            Codec::Audio(AudioCodec::Pcma) => "audio/PCMA",
            Codec::Vp8 => "video/VP8",
            Codec::H264(_) => "video/H264",
            Codec::Vp9 => "video/VP9",
        }
    }

    pub fn clock(self) -> u32 {
        match self {
            Codec::Audio(a) => a.clock(),
            Codec::Vp8 | Codec::H264(_) | Codec::Vp9 => 90_000,
        }
    }
}

#[derive(Clone)]
pub(crate) struct SendConfig {
    pub ssrc: u32,
    pub rtx: Option<(u32, u8)>,
    /// Its name, as one layer of several.
    pub rid: Option<String>,
    pub payload: u8,
    pub codec: Codec,
    pub track: Option<Arc<Track>>,
    pub active: bool,
    pub max_bitrate: Option<u32>,
    pub max_rate: Option<u32>,
    pub scale: f64,
}

#[derive(Clone)]
pub(crate) struct ReceiveConfig {
    pub payloads: Vec<(u8, Codec)>,
    /// Payload types of retransmissions and what they repeat.
    pub rtx: Vec<(u8, u8)>,
    pub ssrcs: Vec<u32>,
    pub fid: Vec<(u32, u32)>,
    pub source: Arc<TrackSource>,
    pub track_id: String,
    pub info: Arc<std::sync::Mutex<Option<SourceInfo>>>,
}

/// What a description says about one transceiver.
#[derive(Clone)]
pub(crate) struct MediaConfig {
    pub transceiver: u32,
    pub mid: String,
    pub kind: MediaKind,
    pub ids: ExtensionIds,
    pub cname: String,
    /// Several: layers of the same picture (simulcast).
    pub send: Vec<SendConfig>,
    pub receive: Option<ReceiveConfig>,
}

/// A packet to encrypt and send.
pub(crate) enum Out {
    Rtp(Vec<u8>),
    /// Sent before under the same number.
    Repeat(Vec<u8>),
    Rtcp(Vec<u8>),
}

struct Kept {
    seq: u16,
    timestamp: u32,
    marker: bool,
    payload: Vec<u8>,
    packet: Vec<u8>,
    at: Instant,
}

enum Sending {
    Audio(#[allow(dead_code)] AudioSender),
    Video(VideoSender),
}

struct Sender {
    config: SendConfig,
    worker: Option<Sending>,
    /// Names the worker: late frames of an old one are dropped.
    epoch: u32,
    seq: u16,
    rtx_seq: u16,
    base: u32,
    picture: u16,
    history: VecDeque<Kept>,
    packets: u32,
    bytes: u32,
    frames: u64,
    keys: u64,
    repeated: u64,
    nacks: u64,
    picture_losses: u64,
    /// RTP time and when that was, for sender reports.
    last: Option<(u32, Instant)>,
    size: (u32, u32),
    /// What the receiver reported last, and when.
    remote: Option<(Report, Instant)>,
    last_key: Option<Instant>,
}

struct Waiting {
    timestamp: u32,
    marker: bool,
    codec: Codec,
    start: bool,
    bt709: Option<bool>,
    /// VP8: the frame's data; else the payload.
    data: Vec<u8>,
}

struct Missing {
    tries: u32,
    since: Instant,
    next_at: Instant,
}

/// The stream a receiver gets now.
struct Inbound {
    ssrc: u32,
    highest: u64,
    first: u64,
    received: u64,
    bytes: u64,
    reported: (u64, u64),
    jitter: f64,
    transit: Option<f64>,
    clock: u32,
    sender_report: Option<(u32, Instant)>,
    waiting: BTreeMap<u64, Waiting>,
    /// The next video packet to use.
    next: Option<u64>,
    missing: BTreeMap<u64, Missing>,
    frames: u64,
}

struct Receiver {
    config: ReceiveConfig,
    inbound: Option<Inbound>,
    need_key: bool,
    asked: Option<Instant>,
    nacks: u64,
    picture_losses: u64,
    audio: Option<AudioReceiver>,
    video: Option<VideoReceiver>,
    /// Of the last picture.
    codec: Option<Codec>,
    /// Its matrix, if the sender says it.
    bt709: Option<bool>,
    wanted: bool,
}

struct Stream {
    config: MediaConfig,
    senders: Vec<Sender>,
    receiver: Option<Receiver>,
}

/// Receiver-side bandwidth estimate: the queue on the way, seen as send and
/// arrival times drifting apart.
struct Estimate {
    start: Instant,
    /// Last send time and its unwrapped value in 1/2^18 s.
    last: Option<(u32, i64)>,
    drift: Option<f64>,
    /// Smallest drift of the last and the current five seconds.
    floor: [f64; 2],
    turn: Instant,
    window: (Instant, u64),
    incoming: f64,
    rate: f64,
    sent: Option<(u64, Instant)>,
}

impl Estimate {
    fn new(now: Instant) -> Estimate {
        Estimate {
            start: now,
            last: None,
            drift: None,
            floor: [f64::MAX; 2],
            turn: now,
            window: (now, 0),
            incoming: 0.0,
            rate: 1_000_000.0,
            sent: None,
        }
    }

    fn packet(&mut self, send_time: Option<u32>, size: usize, now: Instant) {
        self.window.1 += size as u64;
        let span = (now - self.window.0).as_secs_f64();
        if span >= 0.5 {
            self.incoming = self.window.1 as f64 * 8.0 / span;
            self.window = (now, 0);
            let queue = self.drift.unwrap_or(0.0) - self.floor[0].min(self.floor[1]);
            if queue > 80.0 {
                self.rate = (0.85 * self.incoming).min(self.rate);
            } else if queue < 40.0 {
                // Never far above what was shown to work.
                let limit = (1.5 * self.incoming + 200_000.0).max(self.rate.min(1_000_000.0));
                self.rate = (self.rate * 1.04).min(limit);
            }
            self.rate = self.rate.clamp(100_000.0, 10_000_000.0);
        }
        let Some(t) = send_time else { return };
        let sent = match self.last {
            None => i64::from(t),
            // 24 bits that wrap every 64 s.
            Some((last, full)) => full + i64::from((t.wrapping_sub(last) << 8) as i32 >> 8),
        };
        self.last = Some((t, sent));
        let ms = (now - self.start).as_secs_f64() * 1000.0;
        let drift = ms - sent as f64 * 1000.0 / 262_144.0;
        if now - self.turn > Duration::from_secs(5) {
            self.turn = now;
            self.floor = [self.floor[1], f64::MAX];
        }
        self.floor[1] = self.floor[1].min(drift);
        let smooth = self.drift.get_or_insert(drift);
        *smooth += (drift - *smooth) / 10.0;
    }

    /// The bitrate to report, when it is time to.
    fn due(&mut self, now: Instant) -> Option<u64> {
        let rate = self.rate as u64;
        let due = self.sent.is_none_or(|(last, at)| {
            now - at >= REPORT || rate < last / 100 * 97 && now - at >= REPORT / 5
        });
        due.then(|| {
            self.sent = Some((rate, now));
            rate
        })
    }
}

pub(crate) struct Media {
    streams: Vec<Stream>,
    /// Workers started so far.
    epochs: u32,
    /// SSRC → transceiver, and whether it carries retransmissions.
    known: HashMap<u32, (u32, bool)>,
    /// Starts a thread's callback into the connection's queue.
    feed: Arc<dyn Fn(u32, u32, Feed) -> bool + Send + Sync>,
    out: VecDeque<Out>,
    /// Video packets waiting for their turn (sender, packet).
    pace: VecDeque<(Vec<u8>, ExtensionIds)>,
    /// Sound and repetitions, which do not wait (and whether SRTP saw the
    /// packet before).
    first: VecDeque<(Vec<u8>, ExtensionIds, bool)>,
    next_paced: Instant,
    /// Bytes that may be sent again, and when that was reckoned.
    again: (f64, Instant),
    next_report: Instant,
    own_ssrc: u32,
    /// Send bitrate for everything, and the peer's own limit.
    target: f64,
    limit: Option<u64>,
    /// Start and bytes of the current measurement, and the bitrates sent
    /// during the ones before.
    sent: (Instant, u64),
    rates: [f64; 4],
    rtt: Option<Duration>,
    /// The way to us, or with [`Feedback`](feedback::Feedback) from the
    /// peer the way to it.
    estimate: Estimate,
    way_out: Estimate,
    departures: Departures,
    arrivals: Arrivals,
}

/// What a media thread reports.
pub(crate) enum Feed {
    Frame(Encoded),
    KeyWanted,
}

/// How `share` divides among the layers of one picture: the smallest first,
/// so that something always arrives; a layer that would get too little for its
/// size rests (0).
fn layer_rates(senders: &[Sender], share: u32) -> Vec<u32> {
    let cap = |s: &Sender| s.config.max_bitrate.unwrap_or(u32::MAX);
    if let [one] = senders {
        return vec![share.min(cap(one))];
    }
    let pixels = |s: &Sender| {
        let size = s.config.track.as_ref().and_then(|t| t.video_size());
        let (w, h) = size.unwrap_or((1280, 720));
        f64::from(w) * f64::from(h) / (s.config.scale * s.config.scale)
    };
    let mut order: Vec<usize> = (0..senders.len()).collect();
    order.sort_by(|a, b| pixels(&senders[*a]).total_cmp(&pixels(&senders[*b])));
    let mut rates = vec![0; senders.len()];
    let mut rest = share;
    let mut first = true;
    for at in order {
        let s = &senders[at];
        if !s.config.active {
            continue;
        }
        // What Chrome gives each size, at least and at most.
        let (least, most) = match pixels(s) as u32 {
            0..60_000 => (50_000, 200_000),
            60_000..250_000 => (150_000, 700_000),
            250_000..550_000 => (350_000, 1_200_000),
            _ => (600_000, 2_500_000),
        };
        let rate = rest.min(most).min(cap(s));
        if !first && rate < least.min(cap(s)) {
            continue;
        }
        first = false;
        rates[at] = rate;
        rest -= rate;
    }
    rates
}

/// NTP time (RFC 5905): seconds since 1900 and a fraction, 32 bits each.
fn ntp() -> u64 {
    let t = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    ((t.as_secs() + 2_208_988_800) << 32) | ((u64::from(t.subsec_nanos()) << 32) / 1_000_000_000)
}

/// `abs-send-time`: seconds in 6.18 bits.
fn send_time(now_us: i64) -> u32 {
    ((now_us << 18) / 1_000_000) as u32 & 0xff_ffff
}

/// The full number of `seq`, the one closest to `near`.
fn widen(near: u64, seq: u16) -> u64 {
    near.saturating_add_signed(i64::from(seq.wrapping_sub(near as u16) as i16))
}

impl Media {
    pub fn new(feed: Arc<dyn Fn(u32, u32, Feed) -> bool + Send + Sync>, now: Instant) -> Media {
        Media {
            streams: Vec::new(),
            epochs: 0,
            known: HashMap::new(),
            feed,
            out: VecDeque::new(),
            pace: VecDeque::new(),
            first: VecDeque::new(),
            next_paced: now,
            again: (f64::MAX, now),
            next_report: now + REPORT,
            own_ssrc: u32::from_be_bytes(random_array()).max(1),
            target: START_RATE.into(),
            limit: None,
            sent: (now, 0),
            rates: [0.0; 4],
            rtt: None,
            estimate: Estimate::new(now),
            way_out: Estimate::new(now),
            departures: Departures::default(),
            arrivals: Arrivals::new(now),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.streams.is_empty()
    }

    /// Take over what was negotiated (or changed by the page): streams that
    /// stay keep their numbers and counters.
    pub fn configure(&mut self, configs: Vec<MediaConfig>) {
        let mut old = std::mem::take(&mut self.streams);
        self.known.clear();
        for config in configs {
            let was = old
                .iter()
                .position(|s| s.config.transceiver == config.transceiver)
                .map(|at| old.swap_remove(at));
            let (mut before, receiver) =
                was.map_or((Vec::new(), None), |s| (s.senders, s.receiver));
            let id = config.transceiver;
            let mut senders = Vec::new();
            for c in config.send.clone() {
                let old = before.iter().position(|s| s.config.ssrc == c.ssrc);
                let old = old.map(|at| before.swap_remove(at));
                senders.push(self.sender(id, c, old));
            }
            let receiver = config.receive.clone().map(|c| match receiver {
                Some(mut r) => {
                    if let Some(i) = &r.inbound {
                        self.known.insert(i.ssrc, (id, false));
                    }
                    r.config = c;
                    r
                }
                None => Receiver {
                    config: c,
                    inbound: None,
                    need_key: true,
                    asked: None,
                    nacks: 0,
                    picture_losses: 0,
                    audio: None,
                    video: None,
                    codec: None,
                    bt709: None,
                    wanted: false,
                },
            });
            if let Some(r) = &receiver {
                for s in &r.config.ssrcs {
                    self.known.insert(*s, (id, false));
                }
                for (_, rtx) in &r.config.fid {
                    self.known.insert(*rtx, (id, true));
                }
            }
            self.streams.push(Stream {
                config,
                senders,
                receiver,
            });
        }
        self.share_rate();
    }

    fn sender(&mut self, id: u32, config: SendConfig, old: Option<Sender>) -> Sender {
        let mut s = old.unwrap_or_else(|| Sender {
            config: config.clone(),
            worker: None,
            epoch: 0,
            // Low enough that no peer guesses the rollover wrong.
            seq: u16::from_be_bytes(random_array()) & 0x7fff,
            rtx_seq: u16::from_be_bytes(random_array()) & 0x7fff,
            base: u32::from_be_bytes(random_array()),
            picture: u16::from_be_bytes(random_array()) & 0x7fff,
            history: VecDeque::new(),
            packets: 0,
            bytes: 0,
            frames: 0,
            keys: 0,
            repeated: 0,
            nacks: 0,
            picture_losses: 0,
            last: None,
            size: (0, 0),
            remote: None,
            last_key: None,
        });
        let same_track = match (&s.config.track, &config.track) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        let same = same_track && s.config.codec == config.codec;
        if !same || !config.active {
            s.worker = None;
            s.epoch = 0;
        }
        s.config = config;
        let Some(track) = s.config.track.clone().filter(|_| s.config.active) else {
            return s;
        };
        if s.worker.is_none() {
            let feed = Arc::clone(&self.feed);
            self.epochs += 1;
            s.epoch = self.epochs;
            let epoch = s.epoch;
            let layer = s.config.rid.is_some();
            let out = move |frame| feed(id, epoch, Feed::Frame(frame));
            s.worker = match s.config.codec {
                Codec::Audio(codec) => AudioSender::start(track, codec, out).map(Sending::Audio),
                codec => {
                    VideoSender::start(track, codec, START_RATE, layer, out).map(Sending::Video)
                }
            };
        }
        s
    }

    /// Divide the bitrate among the videos.
    fn share_rate(&self) {
        let total = self
            .limit
            .map_or(self.target, |l| self.target.min(l as f64));
        let mut audio = 0.0;
        let mut videos = 0;
        for s in &self.streams {
            match s.senders.iter().find_map(|s| s.worker.as_ref()) {
                Some(Sending::Audio(_)) => audio += 40_000.0,
                Some(Sending::Video(_)) => videos += 1,
                None => {}
            }
        }
        let share = ((total - audio) / f64::from(videos.max(1))).max(f64::from(MIN_RATE) / 2.0);
        for stream in &self.streams {
            let rates = layer_rates(&stream.senders, share as u32);
            for (s, rate) in stream.senders.iter().zip(rates) {
                let Some(Sending::Video(v)) = &s.worker else {
                    continue;
                };
                v.control.bitrate.store(rate, Ordering::Relaxed);
                let scale = (s.config.scale * 1000.0) as u32;
                v.control.scale.store(scale, Ordering::Relaxed);
                let fps = s.config.max_rate.unwrap_or(30);
                v.control.rate.store(fps, Ordering::Relaxed);
            }
        }
    }

    // ------------------------------------------------------------- sending

    /// A media thread has something to say.
    pub fn feed(&mut self, transceiver: u32, epoch: u32, feed: Feed, now: Instant) {
        let Some(stream) = self
            .streams
            .iter_mut()
            .find(|s| s.config.transceiver == transceiver)
        else {
            return;
        };
        let frame = match feed {
            Feed::Frame(f) => f,
            Feed::KeyWanted => {
                if let Some(r) = &mut stream.receiver {
                    r.need_key = true;
                }
                return;
            }
        };
        let config = &stream.config;
        let Some(s) = stream.senders.iter_mut().find(|s| s.epoch == epoch) else {
            return;
        };
        let timestamp = s.base.wrapping_add(frame.timestamp);
        let video = !matches!(s.config.codec, Codec::Audio(_));
        let payloads = match s.config.codec {
            Codec::Audio(_) => vec![frame.data],
            Codec::H264(_) => packetize_h264(&frame.data),
            Codec::Vp8 | Codec::Vp9 => {
                s.picture = (s.picture + 1) & 0x7fff;
                packetize_vp8(&frame.data, s.picture)
            }
        };
        s.frames += 1;
        s.keys += u64::from(video && frame.key);
        s.size = frame.size;
        s.last = Some((timestamp, now));
        let count = payloads.len();
        for (i, payload) in payloads.into_iter().enumerate() {
            let header = Header {
                payload_type: s.config.payload,
                // The last packet of a picture; the start of talk otherwise.
                marker: video && i + 1 == count,
                seq: s.seq,
                timestamp,
                ssrc: s.config.ssrc,
                mid: &config.mid,
                rid: s.config.rid.as_deref().map(|r| (r, false)),
                audio_level: frame.level,
            };
            let packet = header.packet(&config.ids, &[&payload]);
            s.packets = s.packets.wrapping_add(1);
            s.bytes = s.bytes.wrapping_add(payload.len() as u32);
            if video {
                if s.history.len() == HISTORY {
                    s.history.pop_front();
                }
                s.history.push_back(Kept {
                    seq: s.seq,
                    timestamp,
                    marker: header.marker,
                    payload,
                    packet: packet.clone(),
                    at: now,
                });
                self.pace.push_back((packet, config.ids));
            } else {
                self.first.push_back((packet, config.ids, false));
            }
            s.seq = s.seq.wrapping_add(1);
        }
        if self.pace.len() > 4 * HISTORY {
            // The network stopped taking them: start over with a key frame.
            self.pace.clear();
            if let Some(Sending::Video(v)) = &s.worker {
                v.control.key.store(true, Ordering::Release);
            }
        }
    }

    pub fn poll_out(&mut self, now: Instant) -> Option<Out> {
        if let Some(out) = self.out.pop_front() {
            return Some(out);
        }
        if let Some((mut packet, ids, again)) = self.first.pop_front() {
            self.leave(&mut packet, &ids, now);
            return Some(match again {
                true => Out::Repeat(packet),
                false => Out::Rtp(packet),
            });
        }
        if self.next_paced > now {
            return None;
        }
        let (mut packet, ids) = self.pace.pop_front()?;
        self.leave(&mut packet, &ids, now);
        // Two and a half times the target, so that a key frame does not
        // arrive as one burst (nor late).
        let rate = (self.target * 2.5).max(500_000.0);
        let takes = Duration::from_secs_f64(packet.len() as f64 * 8.0 / rate);
        // (A few milliseconds may be made up for: timers are coarse.)
        let floor = now.checked_sub(Duration::from_millis(10)).unwrap_or(now);
        self.next_paced = self.next_paced.max(floor) + takes;
        Some(Out::Rtp(packet))
    }

    /// A packet leaves now (waiting here was not the network's queue).
    fn leave(&mut self, packet: &mut [u8], ids: &ExtensionIds, now: Instant) {
        let size = packet.len();
        stamp(packet, ids, send_time(now_us()), || {
            self.departures.packet(size, now)
        });
        self.sent.1 += size as u64;
        let span = (now - self.sent.0).as_secs_f64();
        if span >= 0.5 {
            self.rates.rotate_left(1);
            self.rates[3] = self.sent.1 as f64 * 8.0 / span;
            self.sent = (now, 0);
        }
    }

    /// The bitrate that was sent all the time lately (a key frame is only a
    /// burst).
    fn sending(&self) -> f64 {
        self.rates.iter().copied().fold(f64::MAX, f64::min)
    }

    pub fn timeout(&self) -> Option<Instant> {
        if self.is_empty() {
            return None;
        }
        let paced = (!self.pace.is_empty()).then_some(self.next_paced);
        let nack = self
            .receivers()
            .filter_map(|(_, r)| r.inbound.as_ref())
            .flat_map(|i| i.missing.values().map(|m| m.next_at))
            .min();
        let key = self
            .receivers()
            .filter(|(_, r)| r.need_key && r.inbound.is_some() && r.wanted)
            .map(|(_, r)| r.asked.map_or(self.next_report, |at| at + GIVE_UP))
            .min();
        [
            Some(self.next_report),
            paced,
            nack,
            key,
            self.arrivals.timeout(),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    fn receivers(&self) -> impl Iterator<Item = (&MediaConfig, &Receiver)> {
        self.streams
            .iter()
            .filter_map(|s| Some((&s.config, s.receiver.as_ref()?)))
    }

    pub fn on_timeout(&mut self, now: Instant) {
        if self.is_empty() {
            return;
        }
        self.chase(now);
        if let Some(message) = self.arrivals.poll(self.report_ssrc(), now) {
            self.out.push_back(Out::Rtcp(message));
        }
        if self.next_report <= now {
            self.next_report = now + REPORT;
            self.report(now);
        }
    }

    /// Ask for what is missing.
    fn chase(&mut self, now: Instant) {
        let wait = self
            .rtt
            .unwrap_or(Duration::from_millis(100))
            .max(Duration::from_millis(40));
        let mut feedback = Vec::new();
        for s in &mut self.streams {
            let Some(r) = &mut s.receiver else { continue };
            let Some(i) = &mut r.inbound else { continue };
            let mut seqs = Vec::new();
            for (seq, m) in &mut i.missing {
                if m.next_at <= now {
                    m.tries += 1;
                    m.next_at = now + wait + Duration::from_millis(10);
                    seqs.push(*seq as u16);
                }
            }
            i.missing.retain(|_, m| m.tries < NACK_TRIES);
            if !seqs.is_empty() {
                r.nacks += 1;
                feedback.push(Rtcp::Nack {
                    media: i.ssrc,
                    seqs,
                });
            }
            let hopeless = i.next.is_some_and(|next| {
                !i.waiting.contains_key(&next)
                    && (i.waiting.len() > MAX_WAITING
                        || !i.waiting.is_empty()
                            && i.missing.get(&next).is_none_or(|m| now - m.since > GIVE_UP))
            });
            if hopeless {
                // Go on behind the hole, from the next key frame.
                r.need_key = true;
                i.next = i.waiting.keys().next().copied();
                i.missing.clear();
            }
            let video = s.config.kind == MediaKind::Video;
            let due = r.asked.is_none_or(|at| now - at >= GIVE_UP);
            if video && r.need_key && r.wanted && due {
                r.asked = Some(now);
                r.picture_losses += 1;
                feedback.push(Rtcp::PictureLoss(i.ssrc));
            }
        }
        self.send_feedback(&feedback);
    }

    fn send_feedback(&mut self, list: &[Rtcp]) {
        for packet in list {
            let mut out = Vec::new();
            packet.encode(&mut out, self.report_ssrc());
            self.out.push_back(Out::Rtcp(out));
        }
    }

    /// The SSRC reports come from: that of a stream we send, if any.
    fn report_ssrc(&self) -> u32 {
        self.streams
            .iter()
            .find_map(|s| Some(s.senders.first()?.config.ssrc))
            .unwrap_or(self.own_ssrc)
    }

    /// Sender and receiver reports, names and the bandwidth estimate.
    fn report(&mut self, now: Instant) {
        let from = self.report_ssrc();
        let mut reports = Vec::new();
        let mut videos = Vec::new();
        let mut cname = None;
        for s in &mut self.streams {
            cname.get_or_insert_with(|| s.config.cname.clone());
            let Some(i) = s.receiver.as_mut().and_then(|r| r.inbound.as_mut()) else {
                continue;
            };
            if s.config.kind == MediaKind::Video {
                videos.push(i.ssrc);
            }
            let expected = i.highest - i.first + 1;
            let (was_expected, was_received) = i.reported;
            i.reported = (expected, i.received);
            let new = expected.saturating_sub(was_expected);
            let lost = new.saturating_sub(i.received - was_received);
            let (last_report, delay) = i.sender_report.map_or((0, 0), |(at, when)| {
                (at, ((now - when).as_secs_f64() * 65_536.0) as u32)
            });
            reports.push(Report {
                ssrc: i.ssrc,
                lost_share: (lost * 256).checked_div(new).unwrap_or(0).min(255) as u8,
                lost: expected.saturating_sub(i.received).min(0x7f_ffff) as u32,
                highest: i.highest as u32,
                jitter: i.jitter as u32,
                last_report,
                delay,
            });
        }
        let mut out = Vec::new();
        let mut rest = reports.chunks(24);
        for s in self.streams.iter().flat_map(|s| &s.senders) {
            let Some((timestamp, at)) = s.last else {
                continue;
            };
            let since = (now - at).as_secs_f64() * f64::from(s.config.codec.clock());
            Rtcp::Sender {
                ssrc: s.config.ssrc,
                ntp: ntp(),
                timestamp: timestamp.wrapping_add(since as u32),
                packets: s.packets,
                bytes: s.bytes,
                reports: rest.next().unwrap_or_default().to_vec(),
            }
            .encode(&mut out, from);
        }
        for more in rest {
            Rtcp::Receiver {
                ssrc: from,
                reports: more.to_vec(),
            }
            .encode(&mut out, from);
        }
        if out.is_empty() {
            return;
        }
        Rtcp::Description {
            ssrc: from,
            cname: cname.unwrap_or_default(),
        }
        .encode(&mut out, from);
        if !videos.is_empty()
            && !self.arrivals.active()
            && let Some(bitrate) = self.estimate.due(now)
        {
            Rtcp::Remb {
                bitrate,
                media: videos,
            }
            .encode(&mut out, from);
        }
        self.out.push_back(Out::Rtcp(out));
    }

    // ----------------------------------------------------------- receiving

    /// Which transceiver a packet belongs to (RFC 9143 §9.2): its SSRC as
    /// signalled or learned, its MID, or a payload type only one has.
    fn route(&mut self, data: &[u8]) -> Option<(usize, bool, Packet)> {
        let ssrc = u32::from_be_bytes(data.get(8..12)?.try_into().ok()?);
        let find = |id: u32| move |s: &Stream| s.config.transceiver == id;
        if let Some(&(id, repair)) = self.known.get(&ssrc) {
            let at = self.streams.iter().position(find(id))?;
            let p = Packet::parse(data, &self.streams[at].config.ids)?;
            return Some((at, repair, p));
        }
        if self.known.len() >= MAX_STREAMS {
            return None;
        }
        let ids = self.streams.first()?.config.ids;
        let p = Packet::parse(data, &ids)?;
        let takes = |s: &Stream| {
            s.receiver.as_ref().is_some_and(|r| {
                r.config.payloads.iter().any(|c| c.0 == p.payload_type)
                    || r.config.rtx.iter().any(|c| c.0 == p.payload_type)
            })
        };
        let at = match &p.mid {
            Some(mid) => self.streams.iter().position(|s| s.config.mid == *mid)?,
            None => {
                let mut all = (0..self.streams.len()).filter(|i| takes(&self.streams[*i]));
                all.next().filter(|_| all.next().is_none())?
            }
        };
        if !takes(&self.streams[at]) {
            return None;
        }
        let r = self.streams[at].receiver.as_ref()?;
        let repair = r.config.rtx.iter().any(|c| c.0 == p.payload_type);
        let id = self.streams[at].config.transceiver;
        self.known.insert(ssrc, (id, repair));
        Some((at, repair, p))
    }

    pub fn rtp(&mut self, data: &[u8], now: Instant) {
        let Some((at, repair, mut p)) = self.route(data) else {
            return;
        };
        let video = self.streams[at].config.kind == MediaKind::Video;
        if let Some(seq) = p.transport_seq {
            self.arrivals.packet(seq, p.ssrc, now);
        } else if video {
            self.estimate.packet(p.send_time, data.len(), now);
        }
        let Some(r) = &mut self.streams[at].receiver else {
            return;
        };
        if repair {
            // The original number is in front of the payload (RFC 4588 §4).
            let Some(i) = &r.inbound else { return };
            let of = r.config.rtx.iter().find(|c| c.0 == p.payload_type);
            let (Some((seq, rest)), Some((_, of))) = (p.payload.split_first_chunk::<2>(), of)
            else {
                return;
            };
            p.seq = u16::from_be_bytes(*seq);
            p.payload = rest.to_vec();
            p.payload_type = *of;
            p.ssrc = i.ssrc;
        }
        let codec = r.config.payloads.iter().find(|c| c.0 == p.payload_type);
        let Some((_, codec)) = codec.copied() else {
            return;
        };
        if r.inbound.as_ref().is_none_or(|i| i.ssrc != p.ssrc) {
            let seq = 1 << 32 | u64::from(p.seq);
            r.inbound = Some(Inbound {
                ssrc: p.ssrc,
                highest: seq,
                first: seq,
                received: 0,
                bytes: 0,
                reported: (0, 0),
                jitter: 0.0,
                transit: None,
                clock: codec.clock(),
                sender_report: None,
                waiting: BTreeMap::new(),
                next: None,
                missing: BTreeMap::new(),
                frames: 0,
            });
            r.need_key = true;
            r.asked = None;
            r.config.source.set_muted(false);
        }
        let Some(i) = &mut r.inbound else { return };
        let seq = widen(i.highest, p.seq);
        // (Loss is about the stream itself, whatever was repaired.)
        i.received += u64::from(!repair);
        i.bytes += p.payload.len() as u64;
        if !repair {
            let arrival = now_us() as f64 * f64::from(i.clock) / 1e6;
            let transit = arrival - f64::from(p.timestamp);
            if let Some(last) = i.transit {
                let d = (transit - last).abs();
                if d < f64::from(i.clock) * 5.0 {
                    i.jitter += (d - i.jitter) / 16.0;
                }
            }
            i.transit = Some(transit);
        }
        if let Ok(mut info) = r.config.info.lock() {
            *info = Some(SourceInfo {
                ssrc: p.ssrc,
                rtp_timestamp: p.timestamp,
                level: p.audio_level.map(|l| l.1),
                at: now,
            });
        }
        let gap = seq.saturating_sub(i.highest);
        i.missing.remove(&seq);
        if gap > 1 && video {
            if gap > MAX_NACKS as u64 {
                i.missing.clear();
            } else {
                for lost in i.highest + 1..seq {
                    i.missing.insert(
                        lost,
                        Missing {
                            tries: 0,
                            since: now,
                            next_at: now,
                        },
                    );
                }
                while i.missing.len() > MAX_NACKS {
                    i.missing.pop_first();
                }
            }
        }
        i.highest = i.highest.max(seq);
        let wanted = r.config.source.wanted() && !r.config.source.ended();
        if wanted && !r.wanted {
            r.need_key = true;
        }
        r.wanted = wanted;
        if let Codec::Audio(codec) = codec {
            if r.audio.is_none() && wanted {
                r.audio = AudioReceiver::start(Arc::clone(&r.config.source));
            }
            if let Some(a) = &r.audio
                && !p.payload.is_empty()
            {
                a.push(AudioPacket {
                    seq,
                    timestamp: p.timestamp,
                    codec,
                    data: p.payload,
                });
            }
            return;
        }
        if !wanted {
            // Nobody looks: no decoding; the numbers go on.
            i.waiting.clear();
            i.missing.clear();
            i.next = None;
            return;
        }
        let next = *i.next.get_or_insert(seq);
        if seq < next || i.waiting.len() > 2 * MAX_WAITING {
            return;
        }
        // (An empty payload is padding, but its number counts.)
        let (start, data) = match codec {
            Codec::H264(_) => (starts_h264(&p.payload), p.payload),
            Codec::Vp9 => match parse_vp9(&p.payload) {
                Some((d, _)) => (d.start(), p.payload),
                None => (false, Vec::new()),
            },
            _ => match parse_vp8(&p.payload) {
                Some((d, data)) => (d.start, data.to_vec()),
                None => (false, Vec::new()),
            },
        };
        i.waiting.insert(
            seq,
            Waiting {
                timestamp: p.timestamp,
                marker: p.marker,
                codec,
                start,
                bt709: p.bt709,
                data,
            },
        );
        self.assemble(at, now);
        self.chase(now);
    }

    /// Hand complete pictures to the decoder, in order.
    fn assemble(&mut self, at: usize, now: Instant) {
        let id = self.streams[at].config.transceiver;
        let feed = Arc::clone(&self.feed);
        let Some(r) = &mut self.streams[at].receiver else {
            return;
        };
        let Some(i) = &mut r.inbound else { return };
        while let Some(next) = i.next {
            let Some(first) = i.waiting.get(&next) else {
                return;
            };
            if !first.start {
                // Padding, or the tail of a picture whose start is gone.
                i.waiting.remove(&next);
                i.next = Some(next + 1);
                continue;
            }
            let (timestamp, codec) = (first.timestamp, first.codec);
            let mut end = next;
            let complete = loop {
                match i.waiting.get(&end) {
                    None => break false,
                    // The marker got lost, or the next picture began.
                    Some(w) if w.timestamp != timestamp => {
                        end -= 1;
                        break true;
                    }
                    Some(w) if w.marker => break true,
                    Some(_) => end += 1,
                }
            };
            if !complete {
                return;
            }
            let mut told = None;
            let parts: Vec<Vec<u8>> = (next..=end)
                .filter_map(|seq| i.waiting.remove(&seq))
                .map(|w| {
                    told = told.or(w.bt709);
                    w.data
                })
                .collect();
            let (data, key) = match codec {
                Codec::H264(_) => join_h264(&parts),
                Codec::Vp9 => join_vp9(&parts),
                _ => {
                    let frame = parts.concat();
                    let key = frame.first().is_some_and(|b| b & 1 == 0);
                    (frame, key)
                }
            };
            i.next = Some(end + 1);
            i.frames += 1;
            if data.is_empty() || r.need_key && !key {
                continue;
            }
            r.need_key = false;
            // (Said with key frames, and when it changes.)
            if key || told.is_some() {
                r.bt709 = told;
            }
            if r.video.is_none() {
                let feed = Arc::clone(&feed);
                let lost = move || {
                    feed(id, 0, Feed::KeyWanted);
                };
                r.video = VideoReceiver::start(Arc::clone(&r.config.source), lost);
            }
            let frame = CodedFrame {
                codec,
                key,
                bt709: r.bt709,
                data,
            };
            r.codec = Some(codec);
            if r.video.as_ref().is_some_and(|v| !v.push(frame)) {
                r.need_key = true;
                r.asked = Some(now);
            }
        }
    }

    pub fn rtcp(&mut self, data: &[u8], now: Instant) {
        for packet in Rtcp::parse(data) {
            match packet {
                Rtcp::Sender {
                    ssrc, ntp, reports, ..
                } => {
                    for s in &mut self.streams {
                        if let Some(i) = s.receiver.as_mut().and_then(|r| r.inbound.as_mut())
                            && i.ssrc == ssrc
                        {
                            i.sender_report = Some(((ntp >> 16) as u32, now));
                        }
                    }
                    self.on_reports(&reports, now);
                }
                Rtcp::Receiver { reports, .. } => self.on_reports(&reports, now),
                Rtcp::Nack { media, seqs } => self.resend(media, &seqs, now),
                Rtcp::PictureLoss(media) | Rtcp::FullIntra { media, .. } => {
                    self.key_frame(media, now);
                }
                Rtcp::Remb { bitrate, .. } => {
                    // Receivers do not grant much more than what arrives:
                    // while there is little to send, that is no limit of
                    // the network.
                    self.limit =
                        ((bitrate as f64) < self.sending()).then_some(bitrate.max(MIN_RATE.into()));
                    self.share_rate();
                }
                Rtcp::Arrivals(f) => {
                    let way = &mut self.way_out;
                    self.departures.feedback(&f, now, |sent, size, arrival| {
                        let since = sent.saturating_duration_since(way.start).as_micros();
                        way.packet(Some(send_time(since as i64)), size, arrival);
                    });
                    self.limit = Some(way.rate as u64);
                    self.share_rate();
                }
                Rtcp::Bye(list) => {
                    for s in &mut self.streams {
                        if let Some(r) = &mut s.receiver
                            && r.inbound.as_ref().is_some_and(|i| list.contains(&i.ssrc))
                        {
                            r.config.source.set_muted(true);
                            r.inbound = None;
                        }
                    }
                }
                Rtcp::Description { .. } => {}
            }
        }
    }

    fn sender_of(&mut self, ssrc: u32) -> Option<(&MediaConfig, &mut Sender)> {
        self.streams.iter_mut().find_map(|s| {
            let sender = s.senders.iter_mut().find(|s| s.config.ssrc == ssrc)?;
            Some((&s.config, sender))
        })
    }

    fn key_frame(&mut self, media: u32, now: Instant) {
        if let Some((_, s)) = self.sender_of(media) {
            s.picture_losses += 1;
            // Several requests for one loss make one key frame.
            let due = s
                .last_key
                .is_none_or(|at| now - at > Duration::from_millis(300));
            if let (Some(Sending::Video(v)), true) = (&s.worker, due) {
                s.last_key = Some(now);
                v.control.key.store(true, Ordering::Release);
            }
        }
    }

    fn resend(&mut self, media: u32, seqs: &[u16], now: Instant) {
        let wait = self.rtt.unwrap_or(Duration::from_millis(20)) / 2;
        // As much as the target allows, half a second of it at once (as in
        // Chrome): the peer says itself how long the way is and what is lost.
        let (left, then) = self.again;
        let rate = self.target / 8.0;
        let left = left + now.saturating_duration_since(then).as_secs_f64() * rate;
        let mut left = left.min(rate / 2.0);
        let mut again = Vec::new();
        let Some((config, s)) = self.sender_of(media) else {
            return;
        };
        s.nacks += 1;
        for seq in seqs.iter().take(MAX_NACKS) {
            let Some(kept) = s.history.iter_mut().find(|k| k.seq == *seq) else {
                continue;
            };
            // Asked for twice before the first repetition could arrive.
            if s.repeated > 0 && now - kept.at < wait {
                continue;
            }
            if left < kept.packet.len() as f64 {
                break;
            }
            left -= kept.packet.len() as f64;
            kept.at = now;
            s.repeated += 1;
            again.push(match s.config.rtx {
                Some((ssrc, payload_type)) => {
                    let header = Header {
                        payload_type,
                        marker: kept.marker,
                        seq: s.rtx_seq,
                        timestamp: kept.timestamp,
                        ssrc,
                        mid: &config.mid,
                        rid: s.config.rid.as_deref().map(|r| (r, true)),
                        audio_level: None,
                    };
                    s.rtx_seq = s.rtx_seq.wrapping_add(1);
                    let parts = [&kept.seq.to_be_bytes()[..], &kept.payload];
                    (header.packet(&config.ids, &parts), config.ids, false)
                }
                None => (kept.packet.clone(), config.ids, true),
            });
        }
        self.again = (left, now);
        self.first.extend(again);
    }

    fn on_reports(&mut self, reports: &[Report], now: Instant) {
        let mut loss: Option<f64> = None;
        for report in reports {
            let mid_ntp = (ntp() >> 16) as u32;
            let Some((_, s)) = self.sender_of(report.ssrc) else {
                continue;
            };
            s.remote = Some((*report, now));
            let share = f64::from(report.lost_share) / 256.0;
            loss = Some(loss.map_or(share, |l| l.max(share)));
            if report.last_report != 0 {
                let rtt = mid_ntp
                    .wrapping_sub(report.last_report)
                    .wrapping_sub(report.delay);
                if rtt < 65_536 * 10 {
                    let rtt = Duration::from_secs_f64(f64::from(rtt) / 65_536.0);
                    self.rtt = Some(self.rtt.map_or(rtt, |old| (old * 7 + rtt) / 8));
                }
            }
        }
        // Loss-based control (draft-ietf-rmcat-gcc §6).
        if let Some(loss) = loss {
            if loss > 0.1 {
                self.target *= 1.0 - 0.5 * loss;
            } else if loss < 0.02 && self.sending() > self.target * 0.6 {
                self.target = self.target * 1.05 + 1000.0;
            }
            // (The lower layers come on top of the picture itself.)
            let layered = self.streams.iter().any(|s| s.senders.len() > 1);
            let most = f64::from(MAX_RATE + if layered { 900_000 } else { 0 });
            let top = self.limit.map_or(most, |l| (l as f64 * 1.1).min(most));
            self.target = self.target.clamp(MIN_RATE.into(), top.max(MIN_RATE.into()));
            self.share_rate();
        }
    }

    // --------------------------------------------------------------- stats

    pub fn stats(&self, out: &mut Vec<Stat>) {
        use StatValue::{Number, Text};
        let n = |v: u64| Number(v as f64);
        for stream in &self.streams {
            let c = &stream.config;
            let kind = c.kind.as_str();
            let common = |ssrc: u32, codec: &str| {
                vec![
                    ("ssrc", n(ssrc.into())),
                    ("kind", Text(kind.into())),
                    ("mediaType", Text(kind.into())),
                    ("mid", Text(c.mid.clone())),
                    ("transportId", Text("T01".into())),
                    ("codecId", Text(codec.to_owned())),
                ]
            };
            let codec = |way: &str, payload: u8, codec: Codec| {
                let mut values = vec![
                    ("transportId", Text("T01".into())),
                    ("payloadType", n(payload.into())),
                    ("mimeType", Text(codec.name().into())),
                    ("clockRate", n(codec.clock().into())),
                ];
                if codec == Codec::Audio(AudioCodec::Opus) {
                    values.push(("channels", n(2)));
                }
                Stat {
                    id: format!("C{way}T01_{payload}"),
                    kind: "codec",
                    values,
                }
            };
            for (at, s) in stream.senders.iter().enumerate() {
                let stat = codec("O", s.config.payload, s.config.codec);
                let mut values = common(s.config.ssrc, &stat.id);
                let id = format!("OT01{}{}", kind[..1].to_uppercase(), s.config.ssrc);
                if let Some(rid) = &s.config.rid {
                    values.push(("rid", Text(rid.clone())));
                }
                values.extend([
                    ("encodingIndex", n(at as u64)),
                    ("packetsSent", n(s.packets.into())),
                    ("bytesSent", n(s.bytes.into())),
                    ("nackCount", n(s.nacks)),
                    ("retransmittedPacketsSent", n(s.repeated)),
                    ("active", StatValue::Flag(s.config.active)),
                    ("remoteId", Text(format!("RI{id}"))),
                ]);
                if c.kind == MediaKind::Video {
                    values.extend([
                        ("framesEncoded", n(s.frames)),
                        ("framesSent", n(s.frames)),
                        ("keyFramesEncoded", n(s.keys)),
                        ("frameWidth", n(s.size.0.into())),
                        ("frameHeight", n(s.size.1.into())),
                        ("pliCount", n(s.picture_losses)),
                        ("targetBitrate", Number(self.target)),
                    ]);
                }
                if let Some((report, _)) = &s.remote {
                    let clock = f64::from(s.config.codec.clock());
                    let mut remote = common(s.config.ssrc, &stat.id);
                    remote.extend([
                        ("localId", Text(id.clone())),
                        ("packetsLost", n(report.lost.into())),
                        ("jitter", Number(f64::from(report.jitter) / clock)),
                        ("fractionLost", Number(f64::from(report.lost_share) / 256.0)),
                    ]);
                    if let Some(rtt) = self.rtt {
                        remote.push(("roundTripTime", Number(rtt.as_secs_f64())));
                    }
                    out.push(Stat {
                        id: format!("RI{id}"),
                        kind: "remote-inbound-rtp",
                        values: remote,
                    });
                }
                if at == 0 {
                    out.push(stat);
                }
                out.push(Stat {
                    id,
                    kind: "outbound-rtp",
                    values,
                });
            }
            let Some(r) = &stream.receiver else { continue };
            let Some(i) = &r.inbound else { continue };
            let list = &r.config.payloads;
            let used = list.iter().find(|p| Some(p.1) == r.codec);
            let Some((payload, used)) = used.or(list.first()).copied() else {
                continue;
            };
            let stat = codec("I", payload, used);
            let mut values = common(i.ssrc, &stat.id);
            let expected = i.highest - i.first + 1;
            values.extend([
                ("trackIdentifier", Text(r.config.track_id.clone())),
                ("packetsReceived", n(i.received)),
                ("bytesReceived", n(i.bytes)),
                ("packetsLost", Number(expected as f64 - i.received as f64)),
                ("jitter", Number(i.jitter / f64::from(i.clock))),
                ("nackCount", n(r.nacks)),
            ]);
            if let Some(v) = &r.video {
                let get = |a: &std::sync::atomic::AtomicU32| n(a.load(Ordering::Relaxed).into());
                values.extend([
                    ("framesReceived", n(i.frames)),
                    ("framesDecoded", n(v.stats.decoded.load(Ordering::Relaxed))),
                    ("keyFramesDecoded", n(v.stats.keys.load(Ordering::Relaxed))),
                    ("frameWidth", get(&v.stats.width)),
                    ("frameHeight", get(&v.stats.height)),
                    ("pliCount", n(r.picture_losses)),
                ]);
            }
            if let Some(a) = &r.audio {
                let samples = a.stats.samples.load(Ordering::Relaxed);
                values.extend([
                    ("totalSamplesReceived", n(samples)),
                    (
                        "concealedSamples",
                        n(a.stats.concealed.load(Ordering::Relaxed)),
                    ),
                    ("totalSamplesDuration", Number(samples as f64 / 48_000.0)),
                ]);
            }
            out.push(stat);
            out.push(Stat {
                id: format!("IT01{}{}", kind[..1].to_uppercase(), i.ssrc),
                kind: "inbound-rtp",
                values,
            });
        }
    }
}

#[cfg(test)]
mod tests;
