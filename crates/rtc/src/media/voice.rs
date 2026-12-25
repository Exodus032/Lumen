//! Sound: a thread that reads a track and encodes it, and one that evens out
//! the network's jitter, decodes and feeds a track.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::thread;
use std::time::{Duration, Instant};

use kodecs_opus::{Application, Decoder, Encoder, Mapping};
use lumen_common::tracks::{AUDIO_RATE, AudioBlock, Sample, Track, TrackSource, now_us};

use super::Encoded;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AudioCodec {
    Opus,
    Pcmu,
    Pcma,
}

impl AudioCodec {
    pub fn clock(self) -> u32 {
        match self {
            AudioCodec::Opus => 48_000,
            _ => 8_000,
        }
    }
}

/// Samples per packet (20 ms).
const FRAME: usize = 960;
/// Opus needs little for its stack, its encoder more.
const STACK: usize = 512 * 1024;

// ------------------------------------------------------------------- G.711

fn to_ulaw(s: i16) -> u8 {
    let sign = if s < 0 { 0x80 } else { 0 };
    let v = i32::from(s).abs().min(32_635) + 132;
    let exp = 24 - (v as u32).leading_zeros() as i32;
    !(sign | (exp as u8) << 4 | (v >> (exp + 3) & 15) as u8)
}

fn from_ulaw(b: u8) -> i16 {
    let b = !b;
    let v = (((i32::from(b & 15) << 3) + 132) << (b >> 4 & 7)) - 132;
    (if b & 0x80 != 0 { -v } else { v }) as i16
}

fn to_alaw(s: i16) -> u8 {
    let sign = if s >= 0 { 0x80 } else { 0 };
    let v = if s >= 0 {
        i32::from(s)
    } else {
        -i32::from(s) - 1
    } >> 3;
    let b = if v < 32 {
        (v >> 1) as u8
    } else {
        let exp = 27 - (v as u32).leading_zeros() as i32;
        (exp as u8) << 4 | (v >> exp & 15) as u8
    };
    (b | sign) ^ 0x55
}

fn from_alaw(b: u8) -> i16 {
    let b = b ^ 0x55;
    let (exp, m) = (b >> 4 & 7, i32::from(b & 15));
    let v = if exp == 0 {
        (m << 4) + 8
    } else {
        ((m << 4) + 0x108) << (exp - 1)
    };
    (if b & 0x80 != 0 { v } else { -v }) as i16
}

// ----------------------------------------------------------------- sending

/// Stops its thread when dropped.
pub(crate) struct AudioSender {
    stop: Arc<AtomicBool>,
}

impl Drop for AudioSender {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

/// Speech is meant to be loud enough to matter above this (dB below full).
const VOICE: u8 = 50;

fn level(pcm: &[f32]) -> (bool, u8) {
    let power = pcm.iter().map(|s| s * s).sum::<f32>() / pcm.len().max(1) as f32;
    let db = (-10.0 * power.max(1e-13).log10()).clamp(0.0, 127.0) as u8;
    (db < VOICE, db)
}

enum Coder {
    Opus(Box<Encoder>),
    /// Low-pass state for 48 → 8 kHz.
    G711 {
        ulaw: bool,
        last: [f32; 48],
    },
}

impl Coder {
    fn new(codec: AudioCodec, channels: u16) -> Option<Coder> {
        Some(match codec {
            AudioCodec::Opus => {
                let mut e = Encoder::new(AUDIO_RATE, channels as u8, Application::Voip).ok()?;
                e.set_bitrate(32_000 * u32::from(channels)).ok()?;
                Coder::Opus(Box::new(e))
            }
            other => Coder::G711 {
                ulaw: other == AudioCodec::Pcmu,
                last: [0.0; 48],
            },
        })
    }

    fn encode(&mut self, pcm: &[f32], channels: usize) -> Option<Vec<u8>> {
        match self {
            Coder::Opus(e) => {
                let mut out = vec![0; 1275];
                let n = e.encode_float(pcm, &mut out).ok()?;
                out.truncate(n);
                Some(out)
            }
            Coder::G711 { ulaw, last } => {
                let mono: Vec<f32> = pcm
                    .chunks_exact(channels)
                    .map(|c| c.iter().sum::<f32>() / channels as f32)
                    .collect();
                let joined: Vec<f32> = last.iter().chain(&mono).copied().collect();
                last.copy_from_slice(&joined[joined.len() - 48..]);
                let out = (0..mono.len() / 6)
                    .map(|i| {
                        // Windowed sinc with its edge at 3.6 kHz.
                        let at = 6 * i;
                        let sum: f32 = (0..48).map(|k| joined[at + k] * lowpass(k)).sum();
                        let s = (sum * 32_767.0).clamp(-32_768.0, 32_767.0) as i16;
                        if *ulaw { to_ulaw(s) } else { to_alaw(s) }
                    })
                    .collect();
                Some(out)
            }
        }
    }
}

fn lowpass(k: usize) -> f32 {
    use std::f32::consts::PI;
    let x = k as f32 - 23.5;
    let edge = 2.0 * 3600.0 / 48_000.0;
    let sinc = (PI * edge * x).sin() / (PI * x);
    let window = 0.54 - 0.46 * (2.0 * PI * (k as f32 + 0.5) / 48.0).cos();
    sinc * window
}

impl AudioSender {
    pub fn start(
        track: Arc<Track>,
        codec: AudioCodec,
        out: impl Fn(Encoded) -> bool + Send + 'static,
    ) -> Option<AudioSender> {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        thread::Builder::new()
            .name("lumen-rtc-voice".into())
            .stack_size(STACK)
            .spawn(move || send_audio(&track, codec, &flag, &out))
            .ok()?;
        Some(AudioSender { stop })
    }
}

fn send_audio(
    track: &Arc<Track>,
    codec: AudioCodec,
    stop: &AtomicBool,
    out: &dyn Fn(Encoded) -> bool,
) {
    let reader = track.reader(50, None);
    let mut coder: Option<(u16, Coder)> = None;
    let mut buffer: Vec<f32> = Vec::new();
    // Samples sent so far, on the clock of the blocks' timestamps.
    let mut clock: Option<i64> = None;
    while !stop.load(Ordering::Acquire) {
        let block = match reader.next(Duration::from_millis(200)) {
            Some(Sample::Audio(block)) => block,
            _ if reader.finished() => return,
            _ => continue,
        };
        let channels = block.channels.clamp(1, 2);
        if coder.as_ref().is_none_or(|c| c.0 != channels) {
            buffer.clear();
            let Some(new) = Coder::new(codec, channels) else {
                return;
            };
            coder = Some((channels, new));
        }
        let Some((_, coder)) = &mut coder else { return };
        let at = block.timestamp_us * 48 / 1000;
        let have = (buffer.len() / usize::from(channels)) as i64;
        // After a pause the clock moves on with it.
        if clock.is_none_or(|c| at - (c + have) > 4800) {
            buffer.clear();
            clock = Some(at);
        }
        buffer.extend_from_slice(&block.samples);
        let size = FRAME * usize::from(channels);
        let mut from = 0;
        while buffer.len() - from >= size {
            let pcm = &buffer[from..from + size];
            from += size;
            let Some(c) = &mut clock else { return };
            let timestamp = (*c * i64::from(codec.clock()) / 48_000) as u32;
            *c += FRAME as i64;
            let Some(data) = coder.encode(pcm, channels.into()) else {
                continue;
            };
            let encoded = Encoded {
                data,
                timestamp,
                key: true,
                level: Some(level(pcm)),
                size: (0, 0),
            };
            if !out(encoded) {
                return;
            }
        }
        buffer.drain(..from);
    }
}

// --------------------------------------------------------------- receiving

pub(crate) struct AudioPacket {
    /// Extended sequence number.
    pub seq: u64,
    pub timestamp: u32,
    pub codec: AudioCodec,
    pub data: Vec<u8>,
}

#[derive(Default)]
pub(crate) struct AudioStats {
    pub samples: AtomicU64,
    pub concealed: AtomicU64,
    /// Milliseconds of sound waiting, for the statistics.
    pub delay_ms: AtomicU64,
}

/// Ends its thread when dropped.
pub(crate) struct AudioReceiver {
    tx: SyncSender<AudioPacket>,
    pub stats: Arc<AudioStats>,
}

impl AudioReceiver {
    pub fn start(source: Arc<TrackSource>) -> Option<AudioReceiver> {
        let (tx, rx) = mpsc::sync_channel(200);
        let stats = Arc::new(AudioStats::default());
        let shared = Arc::clone(&stats);
        thread::Builder::new()
            .name("lumen-rtc-sound".into())
            .stack_size(STACK)
            .spawn(move || play(&source, &rx, &shared))
            .ok()?;
        Some(AudioReceiver { tx, stats })
    }

    pub fn push(&self, packet: AudioPacket) {
        // A full queue means nobody listens any more.
        let _ = self.tx.try_send(packet);
    }
}

/// Packets kept for later.
const MAX_WAITING: usize = 250;

/// Reorders packets and decides when each is played.
#[derive(Default)]
pub(crate) struct JitterBuffer {
    waiting: BTreeMap<u64, AudioPacket>,
    next: Option<u64>,
    /// Interarrival jitter in ms and the last packet's transit time.
    jitter: f64,
    transit: Option<f64>,
    /// Consecutive frames without a packet.
    gap: u32,
    long: u32,
    /// Sound to have in hand at least (`jitterBufferTarget`), and packets
    /// played since there was less.
    pub hold_ms: f64,
    short: u32,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Play {
    /// Wait for more packets.
    Nothing,
    Packet(Vec<u8>, AudioCodec),
    Conceal,
}

impl std::fmt::Debug for AudioPacket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "AudioPacket({})", self.seq)
    }
}

impl JitterBuffer {
    /// `at_ms`: arrival time.
    pub fn push(&mut self, p: AudioPacket, at_ms: f64) {
        let transit = at_ms - f64::from(p.timestamp) * 1000.0 / f64::from(p.codec.clock());
        if let Some(last) = self.transit {
            let d = (transit - last).abs();
            // (The clock wraps or jumps: not jitter.)
            if d < 5000.0 {
                self.jitter += (d - self.jitter) / 16.0;
            }
        }
        self.transit = Some(transit);
        if self.next.is_some_and(|n| p.seq < n) || self.waiting.len() >= MAX_WAITING {
            return; // too late, or too much
        }
        self.waiting.insert(p.seq, p);
    }

    /// Sound to have in hand before playing.
    fn target_ms(&self) -> f64 {
        (20.0 + 3.0 * self.jitter)
            .clamp(40.0, 400.0)
            .max(self.hold_ms)
    }

    pub fn waiting_ms(&self) -> f64 {
        self.waiting.len() as f64 * 20.0
    }

    /// What to play for the next 20 ms.
    pub fn pull(&mut self) -> Play {
        let Some(next) = self.next else {
            if self.waiting_ms() < self.target_ms() {
                return Play::Nothing;
            }
            self.next = self.waiting.keys().next().copied();
            return self.pull();
        };
        if self.waiting_ms() + 20.0 < self.hold_ms {
            // Stretch the sound until enough is in hand.
            self.short += 1;
            if self.short >= 5 {
                self.short = 0;
                return Play::Conceal;
            }
        }
        if let Some(p) = self.waiting.remove(&next) {
            self.gap = 0;
            self.next = Some(next + 1);
            // Too much in hand for a second: skip a frame to catch up.
            let excess = self.waiting_ms() - self.target_ms();
            if excess > 60.0 {
                self.long += 1;
                // (Far too much, after the hold was let go: sooner.)
                if self.long >= if excess > 400.0 { 5 } else { 50 } {
                    self.long = 0;
                    if self.waiting.remove(&(next + 1)).is_some() {
                        self.next = Some(next + 2);
                    }
                }
            } else {
                self.long = 0;
            }
            return Play::Packet(p.data, p.codec);
        }
        self.gap += 1;
        if let Some(first) = self.waiting.keys().next().copied() {
            // Lost: conceal it and go on; a long hole is skipped.
            self.next = Some(if first - next > 10 { first } else { next + 1 });
            return Play::Conceal;
        }
        if self.gap > 5 {
            // Nothing comes: collect again before playing.
            self.next = None;
            self.gap = 0;
            return Play::Nothing;
        }
        Play::Conceal
    }
}

fn play(source: &TrackSource, rx: &Receiver<AudioPacket>, stats: &AudioStats) {
    let start = Instant::now();
    let ms = |at: Instant| (at - start).as_secs_f64() * 1000.0;
    let mut buffer = JitterBuffer::default();
    let mut decoder: Option<Decoder> = None;
    let mut pcm = vec![0.0f32; 5760 * 2];
    let mut tick: Option<Instant> = None;
    loop {
        let got = match tick {
            None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
            Some(at) => rx.recv_timeout(at.saturating_duration_since(Instant::now())),
        };
        let now = Instant::now();
        match got {
            Ok(p) => {
                if !source.wanted() || source.ended() {
                    // Nobody listens: no decoding, no clock.
                    buffer = JitterBuffer::default();
                    tick = None;
                    continue;
                }
                buffer.push(p, ms(now));
                tick.get_or_insert(now);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        let Some(at) = tick.filter(|at| *at <= now) else {
            continue;
        };
        // (After a long delay of this thread the schedule starts anew.)
        let base = if now - at > Duration::from_millis(100) {
            now
        } else {
            at
        };
        let mut channels = 2;
        buffer.hold_ms = source.hold().as_secs_f64() * 1000.0;
        let n = match buffer.pull() {
            Play::Nothing => {
                // Look again with the next packet, unless some are waiting.
                tick = (buffer.waiting_ms() > 0.0).then(|| now + Duration::from_millis(10));
                continue;
            }
            Play::Packet(data, AudioCodec::Opus) => {
                if decoder.is_none() {
                    decoder = Mapping::family0(2)
                        .and_then(|m| Decoder::new(AUDIO_RATE, &m))
                        .ok();
                }
                let Some(d) = &mut decoder else { return };
                d.decode_float(&data, &mut pcm).unwrap_or(0)
            }
            Play::Packet(data, codec) => {
                channels = 1;
                let data = &data[..data.len().min(pcm.len() / 6)];
                for (i, b) in data.iter().enumerate() {
                    let s = if codec == AudioCodec::Pcmu {
                        from_ulaw(*b)
                    } else {
                        from_alaw(*b)
                    };
                    // Linear interpolation from the sample before.
                    let last = if i == 0 { 0.0 } else { pcm[6 * i - 1] };
                    let to = f32::from(s) / 32_768.0;
                    for k in 0..6 {
                        let part = (k + 1) as f32 / 6.0;
                        pcm[6 * i + k] = last + (to - last) * if i == 0 { 1.0 } else { part };
                    }
                }
                data.len() * 6
            }
            Play::Conceal => {
                stats.concealed.fetch_add(FRAME as u64, Ordering::Relaxed);
                match &mut decoder {
                    Some(d) => d.decode_float(&[], &mut pcm[..FRAME * 2]).unwrap_or(0),
                    None => 0,
                }
            }
        };
        let n = if n == 0 {
            pcm[..FRAME * channels].fill(0.0);
            FRAME
        } else {
            n
        };
        stats.samples.fetch_add(n as u64, Ordering::Relaxed);
        stats
            .delay_ms
            .store(buffer.waiting_ms() as u64, Ordering::Relaxed);
        source.push_audio(Arc::new(AudioBlock {
            channels: channels as u16,
            timestamp_us: now_us(),
            samples: pcm[..n * channels].to_vec(),
        }));
        tick = Some(base + Duration::from_micros(n as u64 * 1_000_000 / u64::from(AUDIO_RATE)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn g711_matches_the_standard_and_round_trips() {
        assert_eq!(
            (to_ulaw(0), to_ulaw(-1), to_ulaw(32_767)),
            (0xff, 0x7f, 0x80)
        );
        assert_eq!(
            (to_alaw(0), to_alaw(-1), to_alaw(32_767)),
            (0xd5, 0x55, 0xaa)
        );
        assert_eq!((from_ulaw(0x80), from_ulaw(0)), (32_124, -32_124));
        assert_eq!((from_alaw(0xaa), from_alaw(0x2a)), (32_256, -32_256));
        for s in (-32_768..32_767).step_by(77) {
            let s = s as i16;
            for back in [from_ulaw(to_ulaw(s)), from_alaw(to_alaw(s))] {
                let error = (i32::from(back) - i32::from(s)).abs();
                assert!(error <= 16 + i32::from(s).abs() / 16, "{s} {back}");
            }
        }
        for b in 0..=255u8 {
            assert_eq!(to_alaw(from_alaw(b)), b);
            assert!(to_ulaw(from_ulaw(b)) == b || b == 0x7f);
        }
    }

    fn packet(seq: u64) -> AudioPacket {
        AudioPacket {
            seq,
            timestamp: seq as u32 * 960,
            codec: AudioCodec::Opus,
            data: vec![seq as u8],
        }
    }

    fn played(p: Play) -> Option<u8> {
        match p {
            Play::Packet(d, _) => Some(d[0]),
            Play::Conceal => None,
            Play::Nothing => Some(255),
        }
    }

    /// `jitterBufferTarget`: the sound waits, also when asked for later, and
    /// catches up when it is no longer.
    #[test]
    fn the_jitter_buffer_holds_what_it_is_asked_to() {
        let mut b = JitterBuffer {
            hold_ms: 200.0,
            ..JitterBuffer::default()
        };
        let mut seq = 0;
        let mut run = |b: &mut JitterBuffer, frames: usize| {
            let mut played = 0;
            for _ in 0..frames {
                b.push(packet(seq), 20.0 * seq as f64);
                seq += 1;
                played += usize::from(matches!(b.pull(), Play::Packet(..)));
            }
            played
        };
        assert_eq!(run(&mut b, 9), 0);
        run(&mut b, 20);
        assert!((180.0..=200.0).contains(&b.waiting_ms()));
        b.hold_ms = 400.0;
        run(&mut b, 100);
        assert!(
            (360.0..=400.0).contains(&b.waiting_ms()),
            "{}",
            b.waiting_ms()
        );
        b.hold_ms = 0.0;
        run(&mut b, 1000);
        assert!(b.waiting_ms() <= 120.0, "{}", b.waiting_ms());
    }

    #[test]
    fn the_jitter_buffer_reorders_conceals_and_catches_up() {
        let mut b = JitterBuffer::default();
        assert_eq!(b.pull(), Play::Nothing);
        for (i, seq) in [11, 10, 13, 14].into_iter().enumerate() {
            b.push(packet(seq), 20.0 * i as f64);
        }
        let got: Vec<_> = (0..5).map(|_| played(b.pull())).collect();
        assert_eq!(got, [Some(10), Some(11), None, Some(13), Some(14)]);
        b.push(packet(12), 100.0); // too late
        assert_eq!(b.pull(), Play::Conceal);
        b.push(packet(15), 120.0); // late, but in time after concealing
        assert_eq!(played(b.pull()), Some(15));
        for _ in 0..5 {
            assert_eq!(b.pull(), Play::Conceal);
        }
        assert_eq!(b.pull(), Play::Nothing, "starved: collect again");

        // A burst leaves too much delay; it shrinks again.
        let mut b = JitterBuffer::default();
        for seq in 0..20 {
            b.push(packet(seq), 0.0);
        }
        for seq in 20..1200 {
            b.push(packet(seq), 20.0 * seq as f64);
            b.pull();
        }
        assert!(b.waiting_ms() <= 160.0, "{}", b.waiting_ms());
    }
}
