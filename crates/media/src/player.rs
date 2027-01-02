//! Playback engine: one player per media element, with a decode/present
//! thread, an audio thread and (for progressive URLs) a fetch thread.
//!
//! The tab thread only reads [`Shared`] atomics and mutates them; all decoding
//! happens on worker threads. Frames are published through [`SharedSurface`].

mod hls;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use lumen_common::media::{
    AppendError, AppendResult, AudioSink, AudioTap, ContentKeys, ControlsState, MediaErrorCode,
    MediaPlayer, PlayerEvent, PlayerState, ReadyState, SourceBufferId, VideoSurface,
    VideoSurfaceRef,
};
use lumen_common::net::{Fetcher, Request};
use lumen_common::tracks::{PixelFormat, TrackSource, VideoFrame, now_us};

use crate::accel::Wish;
use crate::convert::{self, Converter, Nv12Frame, Turn};
use crate::crypt::{CryptError, Decryptor};
use crate::decode::video_available;
#[cfg(windows)]
use crate::decode::{VideoDecoder, Warmth};
use crate::frame_queue::{Decoded, FrameQueue};
use crate::idle::{Idle, Use};
use crate::mime;
use crate::mp4::{self, Append, Codec, Colour, FragTrack, Kind};
use crate::pace::Pace;
use crate::remote::Loss;
use crate::segment::SegmentParser;
use crate::source::RangeLoader;
use crate::source_track::{Buffer, SourceTrack};
use crate::surface::Surface;
use crate::track_buffer::{AUDIO_QUOTA, Sample, TrackBuffer, VIDEO_QUOTA};
use crate::track_out::TrackOut;
use crate::turns::Permit;

/// How far ahead of the clock the decoder is allowed to run (seconds).
const DECODE_AHEAD: f64 = 2.0;
/// How often a player looks whether it needs a decoder again, or has the key
/// it waits for.
const RESTING_WAIT: Duration = Duration::from_millis(50);
/// Between two tries to get a decoder.
const TURN_WAIT: Duration = Duration::from_millis(20);
/// A thread with nothing to do until the next call sleeps this long.
const IDLE_WAIT: Duration = Duration::from_millis(500);
/// The buffers are full: a playing film makes room in them slowly.
const FULL_WAIT: Duration = Duration::from_millis(50);
/// The longest wait for a picture's time, in seconds: the clock is told
/// anew at least this often.
const MOST_WAIT: f64 = 0.05;
/// Largest `moov` box read into memory.
const MAX_MOOV: u64 = 64 << 20;
/// Largest coded sample an MP4 sample table may state.
const MAX_SAMPLE: u32 = 32 << 20;
/// PCM kept ahead of the device (seconds).
const PCM_AHEAD: f64 = 0.5;
/// Coded audio decoded in front of a start position (seconds): Opus and
/// Vorbis need earlier packets to converge, an MP3 frame may need twenty.
const PREROLL: f64 = 0.55;
/// Progressive read-ahead kept in the track buffers: so many bytes if they
/// are enough seconds, else up to the most. A video that was never played
/// needs little more than its first frame.
const VIDEO_FETCH_AHEAD: (usize, f64) = (3 << 20, 4.0);
const VIDEO_FETCH_UNTOUCHED: (usize, f64) = (1 << 20, 0.5);
const VIDEO_FETCH_MOST: usize = 12 << 20;
const AUDIO_FETCH_AHEAD: usize = 1 << 20;
/// The same in seconds, for audio files above 1.6 Mbit/s (WAV, FLAC), and the
/// most that may be.
const AUDIO_SECONDS_AHEAD: f64 = 5.0;
const AUDIO_FETCH_MOST: usize = 12 << 20;
/// Buffered seconds that count as `HAVE_ENOUGH_DATA`, as does a buffer that
/// is full with less.
const ENOUGH_SECONDS: f64 = 10.0;
/// Playback of appended media that ran dry goes on with this many seconds.
const RESUME_SECONDS: f64 = 0.3;
/// A player that has not seen a surface read for this long skips conversion.
const HIDDEN_AFTER_MS: u64 = 500;
/// Controls position updates are throttled (the serial drives shell damage).
const CONTROLS_PERIOD: Duration = Duration::from_millis(250);

/// Decrypted packets in a row without a sound: they had another key.
const MAX_UNHEARD: usize = 16;

/// A position this far (seconds) behind its keyframe is worth a decoder of its
/// own ([`VideoDecoder::hasty`]), if the pictures have at least so many pixels.
const FAR: f64 = 0.25;
const FAR_PIXELS: u64 = 640 * 360;
/// So much faster it is at least.
const HASTE: f64 = 3.0;
/// A seek may go on so long although another position is wanted by now: whoever
/// drags the position wants to see pictures on the way. Then only the newest
/// wish counts.
const FINISH: Duration = Duration::from_millis(300);
/// The same as long as nothing of the position has arrived.
const ARRIVE: Duration = Duration::from_millis(150);
/// A playing film decodes ahead for so long before it looks at the clock again.
const AT_A_TIME: Duration = Duration::from_millis(8);
/// No wish, no seek.
const NONE: u64 = u64::MAX;

const NO_DECODER: &str = "no decoder for the video codec";

fn secs_to_us(seconds: f64) -> u64 {
    if seconds.is_finite() && seconds > 0.0 {
        (seconds * 1_000_000.0) as u64
    } else {
        0
    }
}

fn us_to_secs(us: u64) -> f64 {
    us as f64 / 1_000_000.0
}

fn f64_bits(value: f64) -> u64 {
    value.to_bits()
}

fn bits_f64(bits: u64) -> f64 {
    f64::from_bits(bits)
}

#[derive(Default)]
struct Signal {
    /// Counts the notifications: one that comes before the wait counts too.
    count: Mutex<u64>,
    cv: Condvar,
}

impl Signal {
    fn notify(&self) {
        *self.count.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        self.cv.notify_all();
    }

    /// Wait for a notification the thread has not `seen` yet.
    fn wait(&self, seen: &mut u64, duration: Duration) {
        let count = self.count.lock().unwrap_or_else(|e| e.into_inner());
        let (count, _) = self
            .cv
            .wait_timeout_while(count, duration, |count| *count == *seen)
            .unwrap_or_else(|e| e.into_inner());
        *seen = *count;
    }
}

/// State shared by the tab thread and the player's worker threads.
struct Shared {
    surface: Surface,
    playing: AtomicBool,
    clock_us: AtomicU64,
    duration_us: AtomicU64,
    /// First and last audible moment of an audio file, when they differ from
    /// 0 and the duration (a cut recording, a truncated file).
    media_start_us: AtomicU64,
    media_end_us: AtomicU64,
    rate: AtomicU32,
    volume: AtomicU32,
    muted: AtomicBool,
    sink: Mutex<AudioSink>,
    has_audio: AtomicBool,
    has_video: AtomicBool,
    metadata_ready: AtomicBool,
    audio_done: AtomicBool,
    video_done: AtomicBool,
    audio_clock: AtomicU64,
    audio_clock_active: AtomicBool,
    /// Playback holds the clock while the output device starts (so a slow
    /// endpoint does not skip the beginning of the media).
    audio_starting: AtomicBool,
    audio_starting_deadline_ms: AtomicU64,
    /// The media clock runs only after the first frame (or first audio
    /// buffer for audio-only media) is ready, so a slow decoder start does
    /// not make every later frame late.
    started: AtomicBool,
    frames_decoded: AtomicU32,
    frames_dropped: AtomicU32,
    frames_presented: AtomicU32,
    /// Encoded bytes given to the decoders.
    audio_bytes: AtomicU64,
    video_bytes: AtomicU64,
    video_size: AtomicU64,
    ready: AtomicU8,
    loading: AtomicBool,
    ended: AtomicBool,
    stop: AtomicBool,
    seek_generation: AtomicU64,
    seek_ack: AtomicU64,
    seek_target_us: AtomicU64,
    /// Where to seek next, while a seek is under way ([`FINISH`]); or
    /// [`NONE`]. Changes while `events` is locked.
    wish_us: AtomicU64,
    /// The seek the reading thread works for: it stops waiting for the network
    /// when there is a newer one. [`NONE`]: it does not, for it reads what the
    /// file begins with.
    reading: AtomicU64,
    events: Mutex<Vec<PlayerEvent>>,
    waker: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Who takes the events ([`MediaPlayer::set_event_waker`]).
    event_waker: OnceLock<Arc<dyn Fn() + Send + Sync>>,
    /// `captureStream()`: the pictures and the sound also go here.
    capture: Mutex<Capture>,
    /// The element is on screen ([`MediaPlayer::set_visible`]).
    visible: AtomicBool,
    /// No decoder and no waiting frames (`idle.rs`).
    resting: AtomicBool,
    /// Script has not appended what comes next, or its key is missing: the
    /// clock stands.
    stalled: AtomicBool,
    /// A track is encrypted: nothing plays before `keys` are set.
    encrypted: AtomicBool,
    keys: Mutex<Option<Arc<ContentKeys>>>,
}

/// See [`Shared::keys`].
enum Keys {
    /// Nothing is encrypted.
    Clear,
    /// The element has no `MediaKeys`: not even clear samples play.
    Missing,
    Known(Arc<ContentKeys>),
}

impl Keys {
    /// Whether `sample` can be decoded.
    fn open(&self, sample: &crate::track_buffer::Sample) -> bool {
        match (self, &sample.crypt) {
            (Keys::Clear, _) | (Keys::Known(_), None) => true,
            (Keys::Missing, _) => false,
            (Keys::Known(keys), Some(crypt)) => keys.contains(&crypt.key_id),
        }
    }
}

#[derive(Default)]
struct Capture {
    video: Option<Arc<TrackSource>>,
    audio: Option<Arc<TrackSource>>,
}

impl Shared {
    fn new(surface: Surface, waker: Option<Arc<dyn Fn() + Send + Sync>>) -> Shared {
        Shared {
            surface,
            playing: AtomicBool::new(false),
            clock_us: AtomicU64::new(0),
            duration_us: AtomicU64::new(u64::MAX),
            media_start_us: AtomicU64::new(0),
            media_end_us: AtomicU64::new(u64::MAX),
            rate: AtomicU32::new(1.0f32.to_bits()),
            volume: AtomicU32::new(1.0f32.to_bits()),
            muted: AtomicBool::new(false),
            sink: Mutex::default(),
            has_audio: AtomicBool::new(false),
            has_video: AtomicBool::new(false),
            metadata_ready: AtomicBool::new(false),
            audio_done: AtomicBool::new(true),
            video_done: AtomicBool::new(false),
            audio_clock: AtomicU64::new(0),
            audio_clock_active: AtomicBool::new(false),
            audio_starting: AtomicBool::new(false),
            audio_starting_deadline_ms: AtomicU64::new(0),
            started: AtomicBool::new(false),
            frames_decoded: AtomicU32::new(0),
            frames_dropped: AtomicU32::new(0),
            frames_presented: AtomicU32::new(0),
            audio_bytes: AtomicU64::new(0),
            video_bytes: AtomicU64::new(0),
            video_size: AtomicU64::new(0),
            ready: AtomicU8::new(0),
            loading: AtomicBool::new(true),
            ended: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            seek_generation: AtomicU64::new(0),
            seek_ack: AtomicU64::new(0),
            seek_target_us: AtomicU64::new(0),
            wish_us: AtomicU64::new(NONE),
            reading: AtomicU64::new(NONE),
            events: Mutex::new(Vec::new()),
            waker,
            event_waker: OnceLock::new(),
            capture: Mutex::default(),
            visible: AtomicBool::new(true),
            resting: AtomicBool::new(false),
            stalled: AtomicBool::new(false),
            encrypted: AtomicBool::new(false),
            keys: Mutex::default(),
        }
    }

    fn clock(&self) -> f64 {
        us_to_secs(self.clock_us.load(Ordering::Acquire))
    }

    /// What the page is told: where it wants to be.
    fn position(&self) -> f64 {
        self.wish().unwrap_or_else(|| self.clock())
    }

    fn wish(&self) -> Option<f64> {
        let us = self.wish_us.load(Ordering::Acquire);
        (us != NONE).then(|| us_to_secs(us))
    }

    fn set_clock(&self, seconds: f64) {
        self.clock_us
            .store(secs_to_us(seconds.max(0.0)), Ordering::Release);
    }

    fn duration_opt(&self) -> Option<f64> {
        let us = self.duration_us.load(Ordering::Acquire);
        (us != u64::MAX).then(|| us_to_secs(us))
    }

    fn duration(&self) -> f64 {
        self.duration_opt().unwrap_or(f64::NAN)
    }

    fn set_duration(&self, seconds: f64) {
        let us = if seconds.is_finite() && seconds >= 0.0 {
            secs_to_us(seconds)
        } else {
            u64::MAX
        };
        self.duration_us.store(us, Ordering::Release);
    }

    fn rate(&self) -> f64 {
        f32::from_bits(self.rate.load(Ordering::Acquire)) as f64
    }

    fn volume(&self) -> f32 {
        f32::from_bits(self.volume.load(Ordering::Acquire))
    }

    fn playing(&self) -> bool {
        self.playing.load(Ordering::Acquire)
    }

    fn stop(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    fn seek_generation(&self) -> u64 {
        self.seek_generation.load(Ordering::Acquire)
    }

    fn seek_target(&self) -> f64 {
        us_to_secs(self.seek_target_us.load(Ordering::Acquire))
    }

    /// What `buffer` holds from before the clock is not needed again. (Until
    /// a seek is done the clock may show the old position.)
    fn advance(&self, buffer: &mut TrackBuffer) {
        if self.seek_ack.load(Ordering::Acquire) == self.seek_generation() {
            buffer.playhead = buffer.playhead.max(self.clock());
        }
    }

    /// The seek `generation` is done, unless there is a newer wish to follow.
    fn finish_seek(&self, generation: u64) {
        let mut events = self.events.lock().unwrap_or_else(|e| e.into_inner());
        if self.wish().is_some() {
            drop(events);
            return self.follow_wish();
        }
        events.push(PlayerEvent::Seeked);
        self.seek_ack.store(generation, Ordering::Release);
        drop(events);
        self.tell();
    }

    /// Whether the reading thread is to leave what it does.
    fn read_in_vain(&self) -> bool {
        let reading = self.reading.load(Ordering::Acquire);
        self.stop() || (reading != NONE && reading != self.seek_generation())
    }

    /// The reading thread works for seek `generation` from now on.
    fn read_for(&self, generation: u64) {
        self.reading.store(generation, Ordering::Release);
    }

    fn set_audio_clock(&self, seconds: f64) {
        self.audio_clock.store(f64_bits(seconds), Ordering::Release);
    }

    fn set_audio_clock_active(&self, active: bool) {
        self.audio_clock_active.store(active, Ordering::Release);
    }

    fn silent(&self) -> bool {
        self.muted.load(Ordering::Acquire) || self.volume() <= 0.0
    }

    /// Someone reads the captured track `pick`s. (Script may not read another
    /// origin's media.)
    fn captured(
        &self,
        pick: impl Fn(&Capture) -> &Option<Arc<TrackSource>>,
    ) -> Option<Arc<TrackSource>> {
        let capture = self.capture.lock().unwrap_or_else(|e| e.into_inner());
        let source = pick(&capture).as_ref().filter(|s| s.wanted())?;
        (!self.surface.0.is_opaque()).then(|| Arc::clone(source))
    }

    fn wants_audio(&self) -> bool {
        self.has_audio.load(Ordering::Acquire)
            && (!self.silent() || self.captured(|c| &c.audio).is_some())
    }

    /// Freeze the clock until the audio endpoint is ready (bounded).
    fn begin_audio_wait(&self, playing: bool) {
        if self.wants_audio() && playing {
            self.audio_starting.store(true, Ordering::Release);
            self.audio_starting_deadline_ms.store(
                crate::surface::now_ms().saturating_add(1_500),
                Ordering::Release,
            );
        } else {
            self.end_audio_wait();
        }
    }

    fn end_audio_wait(&self) {
        self.audio_starting.store(false, Ordering::Release);
    }

    fn audio_wait_active(&self) -> bool {
        self.audio_starting.load(Ordering::Acquire)
            && crate::surface::now_ms() < self.audio_starting_deadline_ms.load(Ordering::Acquire)
    }

    fn audio_clock(&self) -> f64 {
        bits_f64(self.audio_clock.load(Ordering::Acquire))
    }

    fn video_size(&self) -> Option<(u32, u32)> {
        let packed = self.video_size.load(Ordering::Acquire);
        if packed == 0 {
            None
        } else {
            Some(((packed >> 32) as u32, packed as u32))
        }
    }

    fn set_video_size(&self, width: u32, height: u32) {
        self.video_size
            .store(((width as u64) << 32) | height as u64, Ordering::Release);
        self.surface.0.set_size(width, height);
    }

    fn push_event(&self, event: PlayerEvent) {
        let mut events = self.events.lock().unwrap_or_else(|e| e.into_inner());
        events.push(event);
        drop(events);
        self.tell();
    }

    /// There is something in `events`.
    fn tell(&self) {
        if let Some(wake) = self.event_waker.get() {
            wake();
        }
    }

    fn take_events(&self) -> Vec<PlayerEvent> {
        let mut events = self.events.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *events)
    }

    fn wake(&self) {
        if let Some(waker) = &self.waker {
            waker();
        }
    }

    fn controls(&self) -> ControlsState {
        ControlsState {
            idle: false,
            paused: !self.playing() || self.ended.load(Ordering::Acquire),
            muted: self.muted.load(Ordering::Acquire),
            position: self.position(),
            duration: match self.duration_opt() {
                // (It has begun without one: it is live.)
                None if self.metadata_ready.load(Ordering::Acquire) => f64::INFINITY,
                known => known.unwrap_or(f64::NAN),
            },
            volume: f64::from(self.volume()),
            rate: self.rate(),
            captions: false,
            focused: None,
        }
    }

    /// Enough coded video is ahead: `buffer` has it up to `end`.
    fn video_full(&self, buffer: &TrackBuffer, end: f64) -> bool {
        let (bytes, seconds) = if self.surface.untouched() {
            VIDEO_FETCH_UNTOUCHED
        } else {
            VIDEO_FETCH_AHEAD
        };
        buffer.bytes >= VIDEO_FETCH_MOST || (buffer.bytes >= bytes && end - self.clock() >= seconds)
    }

    /// The same for the reading threads.
    fn video_read_enough(&self, tracks: &Tracks) -> bool {
        let tracks = tracks.lock().unwrap_or_else(|e| e.into_inner());
        tracks.iter().any(|slot| {
            let Buffer::File(buffer) = &slot.buffer else {
                return false;
            };
            let end = buffer.samples.back().map_or(0.0, |s| s.pts + s.dur);
            slot.kind == Kind::Video && self.video_full(buffer, end)
        })
    }

    /// What the player can decrypt with now.
    fn keys(&self) -> Keys {
        if !self.encrypted.load(Ordering::Acquire) {
            return Keys::Clear;
        }
        let keys = self.keys.lock().unwrap_or_else(|e| e.into_inner());
        keys.clone().map_or(Keys::Missing, Keys::Known)
    }

    /// Where encrypted media without its key holds playback: the time of the
    /// first sample to come that cannot be decrypted, and how many tracks
    /// have one.
    fn locked(&self, tracks: &Tracks, clock: f64) -> Option<(f64, usize)> {
        let keys = self.keys();
        match keys {
            Keys::Clear => return None,
            // (All tracks wait.)
            Keys::Missing => return Some((clock, usize::MAX)),
            Keys::Known(_) => {}
        }
        let generation = self.seek_generation();
        let mut tracks = tracks.lock().unwrap_or_else(|e| e.into_inner());
        let slots = tracks.iter_mut().filter(|s| !s.buffer.stale(generation));
        slots
            .filter_map(|slot| {
                let sample = slot.buffer.peek()?;
                (!keys.open(sample)).then_some((sample.pts, 1))
            })
            .reduce(|(a, n), (b, m)| (a.min(b), n + m))
    }

    /// Decrypt `sample`. `false`: its key is gone, and the sample with it.
    fn decrypt(
        &self,
        decryptor: &mut Decryptor,
        sample: &mut crate::track_buffer::Sample,
    ) -> lumen_common::Result<bool> {
        let Some(crypt) = sample.crypt.take() else {
            return Ok(true);
        };
        let Keys::Known(keys) = self.keys() else {
            return Ok(false);
        };
        match decryptor.decrypt(&keys, &crypt, &mut sample.data) {
            Ok(()) => Ok(true),
            Err(CryptError::NoKey) => Ok(false),
            Err(CryptError::Damaged(what)) => {
                Err(lumen_common::Error::Decode(format!("decryption: {what}")))
            }
        }
    }

    fn sync_controls(&self) {
        self.surface.0.set_controls(self.controls());
    }

    fn fail(&self, code: MediaErrorCode, message: String) {
        self.push_event(PlayerEvent::Error(code, message));
        self.loading.store(false, Ordering::Release);
        self.playing.store(false, Ordering::Release);
        self.audio_done.store(true, Ordering::Release);
        self.video_done.store(true, Ordering::Release);
        self.sync_controls();
        self.wake();
    }

    fn ready_state(&self) -> ReadyState {
        match self.ready.load(Ordering::Acquire) {
            0 => ReadyState::HaveNothing,
            1 => ReadyState::HaveMetadata,
            2 => ReadyState::HaveCurrentData,
            3 => ReadyState::HaveFutureData,
            _ => ReadyState::HaveEnoughData,
        }
    }

    /// Raise the ready state and publish the transition.
    fn advance_ready(&self, next: ReadyState, generation: u64) {
        if next > self.ready_state() {
            self.set_ready(next, generation);
        }
    }

    /// Change the ready state for the position of seek `generation`, unless
    /// another one came since.
    fn set_ready(&self, next: ReadyState, generation: u64) {
        let mut events = self.events.lock().unwrap_or_else(|e| e.into_inner());
        if next == self.ready_state() || generation != self.seek_generation() {
            return;
        }
        self.ready.store(next as u8, Ordering::Release);
        events.push(PlayerEvent::ReadyState(next));
        drop(events);
        self.tell();
        self.wake();
    }

    /// Seek to `target`, at once or after the seek under way (the decoding
    /// thread decides).
    fn seek(&self, target: f64) {
        let mut events = self.events.lock().unwrap_or_else(|e| e.into_inner());
        if self.seek_ack.load(Ordering::Acquire) == self.seek_generation() {
            self.begin_seek(target, &mut events);
        } else {
            self.wish_us.store(secs_to_us(target), Ordering::Release);
        }
    }

    /// Leave the seek under way for the newest wish.
    fn follow_wish(&self) {
        let mut events = self.events.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(target) = self.wish() {
            self.wish_us.store(NONE, Ordering::Release);
            self.begin_seek(target, &mut events);
        }
    }

    /// A new position: nothing of it is there yet (Chrome, also when it is
    /// buffered).
    fn begin_seek(&self, target: f64, events: &mut Vec<PlayerEvent>) {
        self.begin_audio_wait(self.playing());
        self.ended.store(false, Ordering::Release);
        self.audio_done.store(false, Ordering::Release);
        self.video_done.store(false, Ordering::Release);
        self.seek_target_us
            .store(secs_to_us(target), Ordering::Release);
        self.set_clock(target);
        self.seek_generation.fetch_add(1, Ordering::Release);
        self.started.store(false, Ordering::Release);
        self.stalled.store(false, Ordering::Release);
        if self.ready_state() > ReadyState::HaveMetadata {
            self.ready
                .store(ReadyState::HaveMetadata as u8, Ordering::Release);
            events.push(PlayerEvent::ReadyState(ReadyState::HaveMetadata));
        }
    }
}

/// One track's coded samples.
struct TrackSlot {
    kind: Kind,
    codec: Option<Arc<Codec>>,
    /// From the stored pictures to the shown ones.
    turn: Turn,
    buffer: Buffer,
}

type Tracks = Arc<Mutex<Vec<TrackSlot>>>;

fn find_slot(tracks: &mut [TrackSlot], kind: Kind) -> Option<&mut TrackSlot> {
    tracks.iter_mut().find(|slot| slot.kind == kind)
}

/// Go on with the buffers a file was read into, if they have all of `target`,
/// where seek `generation` leads: nothing is read again. (Whichever thread
/// hears of the seek first.)
fn keep(tracks: &mut [TrackSlot], generation: u64, target: f64) -> bool {
    let files = || {
        tracks.iter().filter_map(|slot| match &slot.buffer {
            Buffer::File(buffer) => Some(buffer),
            Buffer::Script(_) => None,
        })
    };
    if files().next().is_none() {
        return false;
    }
    if files().all(|buffer| buffer.generation == Some(generation)) {
        return true;
    }
    if !files().all(|buffer| buffer.covers(target)) {
        return false;
    }
    for slot in tracks.iter_mut() {
        let buffer = slot.buffer.file();
        buffer.generation = Some(generation);
        buffer.playhead = target;
        if buffer.kind == Kind::Audio {
            buffer.seek(target);
        }
    }
    true
}

/// The reading thread lost what comes next: no seek goes on with these buffers.
fn forget(tracks: &mut [TrackSlot]) {
    for slot in tracks {
        let buffer = slot.buffer.file();
        *buffer = TrackBuffer {
            codec: buffer.codec.take(),
            generation: Some(NONE),
            ..TrackBuffer::new(buffer.kind, buffer.quota)
        };
    }
}

/// What every track has (`HTMLMediaElement.buffered`). At the end of the
/// stream a shorter track does not count.
fn common_ranges<'a>(tracks: impl Iterator<Item = &'a TrackSlot>) -> Vec<(f64, f64)> {
    let tracks: Vec<&TrackSlot> = tracks.collect();
    let ended = !tracks.is_empty() && tracks.iter().all(|slot| slot.buffer.eos());
    let ends = tracks.iter().filter_map(|slot| slot.buffer.end_time());
    let end = ends.fold(0.0, f64::max);
    let mut all = tracks.iter().map(|slot| {
        let mut ranges = slot.buffer.buffered();
        if let Some(last) = ranges.last_mut().filter(|_| ended) {
            last.1 = end;
        }
        ranges
    });
    let first = all.next().unwrap_or_default();
    all.fold(first, |a, b| {
        a.iter()
            .flat_map(|a| b.iter().map(|b| (a.0.max(b.0), a.1.min(b.1))))
            .filter(|(start, end)| start < end)
            .collect()
    })
}

struct SourceBufferState {
    id: SourceBufferId,
    /// The tracks it fills: pictures, sound or both.
    kinds: Vec<Kind>,
    parser: SegmentParser,
}

/// One media element's player. Lives on the tab thread.
pub struct Player {
    shared: Arc<Shared>,
    video_surface: VideoSurfaceRef,
    tracks: Tracks,
    source_buffers: Vec<SourceBufferState>,
    next_source_buffer: SourceBufferId,
    signal: Arc<Signal>,
    workers: Vec<JoinHandle<()>>,
    fetch_thread: Option<JoinHandle<()>>,
    video: bool,
    media_source: bool,
    /// Web Audio tap (`createMediaElementSource`): decoded PCM goes here
    /// instead of the speakers.
    audio_tap: Arc<Mutex<Option<Arc<AudioTap>>>>,
}

impl Player {
    /// What source buffer `index` got: its tracks and samples.
    fn store(&self, index: usize, parsed: Append) -> Result<AppendResult, AppendError> {
        for (kind, data) in parsed.init_data {
            self.shared.push_event(PlayerEvent::Encrypted(kind, data));
        }
        let SourceBufferState { kinds, parser, .. } = &self.source_buffers[index];
        let (timestamp_offset, in_segment) = (parser.timestamp_offset(), parser.in_segment());
        let init_segment = parsed.init.is_some();
        let duration = parsed.init.as_ref().and_then(|init| init.duration);
        if let Some(init) = &parsed.init {
            let track = |kind| init.tracks.iter().find(|t| t.kind == kind);
            // (Playback would wait for its samples for ever.)
            if kinds.len() > 1 && kinds.iter().any(|&kind| track(kind).is_none()) {
                return Err(AppendError::Decode(
                    "Initialization segment misses an expected track.".to_owned(),
                ));
            }
            if kinds
                .iter()
                .any(|&kind| track(kind).is_some_and(|t| t.encrypted))
            {
                self.shared.encrypted.store(true, Ordering::Release);
            }
            if let Some(track) = track(Kind::Video).filter(|_| kinds.contains(&Kind::Video)) {
                if track.codec.as_ref().is_some_and(|c| !video_available(c)) {
                    return Err(AppendError::Decode(NO_DECODER.to_owned()));
                }
                let size = (track.width, track.height);
                if size.0 > 0 && size.1 > 0 && self.shared.video_size() != Some(size) {
                    self.shared.set_video_size(size.0, size.1);
                    self.shared
                        .push_event(PlayerEvent::VideoSize(size.0, size.1));
                }
            }
            if self
                .source_buffers
                .iter()
                .all(|s| s.parser.init().is_some())
            {
                self.shared.metadata_ready.store(true, Ordering::Release);
                let generation = self.shared.seek_generation();
                self.shared
                    .advance_ready(ReadyState::HaveMetadata, generation);
            }
        }
        // The configuration these samples decode with (the latest init): of
        // each kind the first track.
        let known = parser.init().map_or(&[][..], |init| &init.tracks);
        type Part<'a> = (&'a FragTrack, Option<Arc<Codec>>, Vec<Sample>);
        let mut parts: Vec<Part> = kinds
            .iter()
            .filter_map(|&kind| known.iter().find(|t| t.kind == kind))
            .map(|track| (track, track.codec.clone().map(Arc::new), Vec::new()))
            .collect();
        for sample in parsed.samples {
            let part = parts.iter_mut().find(|(t, ..)| t.id == sample.track_id);
            if let Some((_, codec, samples)) = part {
                samples.push(Sample {
                    dts: sample.dts,
                    pts: sample.pts,
                    dur: sample.dur,
                    keyframe: sample.keyframe,
                    data: sample.data,
                    codec: codec.clone(),
                    span: None,
                    crypt: sample.crypt,
                    alpha: sample.alpha,
                });
            }
        }
        let buffered = {
            let mut tracks = self.tracks.lock().unwrap_or_else(|e| e.into_inner());
            for (track, codec, samples) in parts {
                let slot = find_slot(&mut tracks, track.kind)
                    .ok_or_else(|| AppendError::Decode("SourceBuffer track missing".to_owned()))?;
                if init_segment && codec.is_some() {
                    slot.codec = codec;
                    slot.turn = track.turn;
                }
                if let Some(track) = slot.buffer.script() {
                    // Appending to an ended source opens it again.
                    track.eos = false;
                    if init_segment {
                        track.discontinue();
                    }
                    track.append(samples);
                }
            }
            common_ranges(tracks.iter().filter(|slot| kinds.contains(&slot.kind)))
        };
        self.signal.notify();
        Ok(AppendResult {
            init_segment,
            duration,
            buffered,
            timestamp_offset,
            in_segment,
        })
    }
}

impl std::fmt::Debug for Player {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Player")
            .field("video", &self.video)
            .field("media_source", &self.media_source)
            .field("clock", &self.current_time())
            .finish()
    }
}

impl Player {
    /// Progressive (`<video src>` / `<audio src>`) player.
    pub fn open(
        request: Request,
        fetcher: Arc<dyn Fetcher>,
        video: bool,
        waker: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Player {
        let surface = Surface::new();
        let shared = Arc::new(Shared::new(surface.clone(), waker));
        let tracks: Tracks = Arc::new(Mutex::new(Vec::new()));
        let signal = Arc::new(Signal::default());
        let decoder = signal.clone();
        surface.0.set_waker(move || decoder.notify());
        let mut player = Player {
            shared: shared.clone(),
            video_surface: VideoSurfaceRef(Arc::new(surface.clone())),
            tracks: tracks.clone(),
            source_buffers: Vec::new(),
            next_source_buffer: 0,
            signal: signal.clone(),
            workers: Vec::new(),
            fetch_thread: None,
            video,
            media_source: false,
            audio_tap: Arc::new(Mutex::new(None)),
        };
        player.spawn_decode(true);
        player.spawn_audio();
        let fetch_shared = shared.clone();
        let fetch_tracks = tracks.clone();
        let fetch_signal = signal.clone();
        let handle = spawn("lumen-media-fetch", move || {
            run_fetch(
                fetch_shared,
                fetch_tracks,
                fetch_signal,
                request,
                fetcher,
                video,
            );
        });
        player.fetch_thread = Some(handle);
        // The waker is installed by the engine right after construction; the
        // surface is published to the page immediately after.
        player.shared.sync_controls();
        player
    }

    /// MSE player; bytes arrive through [`MediaPlayer::append`].
    pub fn open_media_source(video: bool, waker: Option<Arc<dyn Fn() + Send + Sync>>) -> Player {
        let surface = Surface::new();
        let shared = Arc::new(Shared::new(surface.clone(), waker));
        let tracks: Tracks = Arc::new(Mutex::new(Vec::new()));
        let signal = Arc::new(Signal::default());
        let decoder = signal.clone();
        surface.0.set_waker(move || decoder.notify());
        let mut player = Player {
            shared: shared.clone(),
            video_surface: VideoSurfaceRef(Arc::new(surface.clone())),
            tracks: tracks.clone(),
            source_buffers: Vec::new(),
            next_source_buffer: 0,
            signal: signal.clone(),
            workers: Vec::new(),
            fetch_thread: None,
            video,
            media_source: true,
            audio_tap: Arc::new(Mutex::new(None)),
        };
        player.shared.loading.store(false, Ordering::Release);
        player.spawn_decode(false);
        player.spawn_audio();
        player.shared.sync_controls();
        player
    }

    /// Published audio clock (device position), if a device is running.
    pub fn audio_clock_seconds(&self) -> Option<f64> {
        self.shared
            .audio_clock_active
            .load(Ordering::Acquire)
            .then(|| self.shared.audio_clock())
    }

    pub fn has_audio(&self) -> bool {
        self.shared.has_audio.load(Ordering::Acquire)
    }

    /// Whether the player let its decoder and its decoded frames go.
    pub fn resting(&self) -> bool {
        self.shared.resting.load(Ordering::Acquire)
    }

    /// Whether it let its picture go too.
    pub fn picture_gone(&self) -> bool {
        self.shared.surface.0.gone()
    }

    pub fn video_size(&self) -> Option<(u32, u32)> {
        self.shared.video_size()
    }

    /// `in_order`: samples come in file order (not appended by script).
    fn spawn_decode(&mut self, in_order: bool) {
        let shared = self.shared.clone();
        let tracks = self.tracks.clone();
        let signal = self.signal.clone();
        let video = self.video;
        self.workers.push(spawn("lumen-media-decode", move || {
            let guard_target = shared.clone();
            guard("decode", guard_target, || {
                run_decode(shared, tracks, signal, video, in_order);
            });
        }));
    }

    fn spawn_audio(&mut self) {
        let shared = self.shared.clone();
        let tracks = self.tracks.clone();
        let signal = self.signal.clone();
        let tap = self.audio_tap.clone();
        self.workers.push(spawn("lumen-media-audio", move || {
            let guard_target = shared.clone();
            guard("audio", guard_target, || {
                run_audio(shared, tracks, signal, tap);
            });
        }));
    }
}

fn spawn(name: &str, body: impl FnOnce() + Send + 'static) -> JoinHandle<()> {
    let body = move || {
        // (See `guard`.)
        let _expendable = lumen_memory::expendable();
        body();
    };
    lumen_memory::spawn(name, None, body).expect("spawn media worker")
}

fn guard(name: &str, shared: Arc<Shared>, body: impl FnOnce()) {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(body));
    if result.is_err() {
        shared.fail(MediaErrorCode::Decode, format!("{name} thread panicked"));
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        self.signal.notify();
        // They leave within milliseconds, unless a system decoder hangs:
        // then the thread stays behind and the tab goes on.
        let deadline = Instant::now() + Duration::from_millis(500);
        for worker in self.workers.drain(..) {
            while !worker.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(1));
            }
            if worker.is_finished() {
                let _ = worker.join();
            }
        }
        // The fetch thread can be blocked inside a network request; it owns
        // no UI state and exits as soon as the request returns.
        self.fetch_thread.take();
    }
}

// ---------------------------------------------------------------------------
// MediaPlayer implementation (tab thread)
// ---------------------------------------------------------------------------

impl MediaPlayer for Player {
    fn surface(&self) -> VideoSurfaceRef {
        self.video_surface.clone()
    }

    fn play(&mut self) {
        self.shared.surface.0.touch();
        let duration = self.shared.duration_opt();
        if self.shared.ended.load(Ordering::Acquire)
            || duration.is_some_and(|d| self.shared.position() + 0.001 >= d)
        {
            self.seek(0.0);
        }
        self.shared.ended.store(false, Ordering::Release);
        self.shared.begin_audio_wait(true);
        self.shared.playing.store(true, Ordering::Release);
        self.shared.sync_controls();
        self.shared.wake();
        self.signal.notify();
    }

    fn pause(&mut self) {
        self.shared.playing.store(false, Ordering::Release);
        self.shared
            .audio_clock_active
            .store(false, Ordering::Release);
        self.shared.sync_controls();
        self.shared.wake();
        self.signal.notify();
    }

    fn seek(&mut self, seconds: f64) {
        self.shared.surface.0.touch();
        let target = {
            let duration = self.shared.duration_opt();
            match duration {
                Some(duration) => seconds.clamp(0.0, duration),
                None => seconds.max(0.0),
            }
        };
        self.shared.seek(target);
        self.shared.sync_controls();
        self.shared.wake();
        self.signal.notify();
    }

    fn set_visible(&mut self, visible: bool) {
        self.shared.visible.store(visible, Ordering::Release);
        self.signal.notify();
    }

    fn set_sink(&mut self, sink: AudioSink) {
        *self.shared.sink.lock().unwrap_or_else(|e| e.into_inner()) = sink;
        self.shared.wake();
    }

    fn set_volume(&mut self, volume: f64, muted: bool) {
        let volume = if volume.is_finite() {
            volume.clamp(0.0, 1.0) as f32
        } else {
            1.0
        };
        self.shared
            .volume
            .store(volume.to_bits(), Ordering::Release);
        self.shared.muted.store(muted, Ordering::Release);
        self.shared.begin_audio_wait(self.shared.playing());
        self.shared.sync_controls();
        self.shared.wake();
        self.signal.notify();
    }

    fn set_rate(&mut self, rate: f64) {
        let rate = if rate.is_finite() {
            rate.clamp(0.0625, 16.0)
        } else {
            1.0
        };
        self.shared
            .rate
            .store((rate as f32).to_bits(), Ordering::Release);
        self.shared.sync_controls();
        self.signal.notify();
    }

    fn current_time(&self) -> f64 {
        self.shared.position()
    }

    fn state(&self) -> PlayerState {
        let buffered = {
            let tracks = self.tracks.lock().unwrap_or_else(|e| e.into_inner());
            if self.media_source {
                common_ranges(tracks.iter())
            } else {
                let video = tracks.iter().find(|s| s.kind == Kind::Video);
                let slot = video.or_else(|| tracks.first());
                slot.map(|s| s.buffer.buffered()).unwrap_or_default()
            }
        };
        PlayerState {
            current_time: self.shared.position(),
            duration: self.shared.duration(),
            buffered,
            video_size: self.shared.video_size(),
            has_audio: self.shared.has_audio.load(Ordering::Acquire),
            frames_decoded: self.shared.frames_decoded.load(Ordering::Acquire),
            frames_dropped: self.shared.frames_dropped.load(Ordering::Acquire),
            frames_presented: self.shared.frames_presented.load(Ordering::Acquire),
            audio_bytes_decoded: self.shared.audio_bytes.load(Ordering::Acquire),
            video_bytes_decoded: self.shared.video_bytes.load(Ordering::Acquire),
        }
    }

    fn take_events(&mut self) -> Vec<PlayerEvent> {
        self.shared.take_events()
    }

    fn set_event_waker(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        // (One for its life.)
        let _ = self.shared.event_waker.set(wake);
    }

    fn active(&self) -> bool {
        let pending_events = !self
            .shared
            .events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty();
        pending_events
            || self.shared.loading.load(Ordering::Acquire)
            || self.shared.playing()
            || self.shared.seek_ack.load(Ordering::Acquire)
                < self.shared.seek_generation.load(Ordering::Acquire)
    }

    fn audible(&self) -> bool {
        self.shared.playing()
            && self.shared.has_audio.load(Ordering::Acquire)
            && !self.shared.muted.load(Ordering::Acquire)
            && self.shared.volume() > 0.0
    }

    fn add_source_buffer(&mut self, mime: &str) -> Option<SourceBufferId> {
        if !self.media_source {
            return None;
        }
        let kinds: Vec<Kind> = mime::source_buffer_kinds(mime)?;
        let container = mime::container(mime)?;
        let id = self.next_source_buffer;
        self.next_source_buffer += 1;
        {
            let mut tracks = self.tracks.lock().unwrap_or_else(|e| e.into_inner());
            if tracks.iter().any(|slot| kinds.contains(&slot.kind)) {
                // One track per kind.
                return None;
            }
            tracks.extend(kinds.iter().map(|&kind| {
                let quota = if kind == Kind::Video {
                    VIDEO_QUOTA
                } else {
                    AUDIO_QUOTA
                };
                TrackSlot {
                    kind,
                    codec: None,
                    turn: Turn::default(),
                    buffer: Buffer::Script(SourceTrack::new(kind, quota)),
                }
            }));
        }
        for kind in &kinds {
            match kind {
                Kind::Video => self.shared.has_video.store(true, Ordering::Release),
                Kind::Audio => {
                    self.shared.has_audio.store(true, Ordering::Release);
                    self.shared.audio_done.store(false, Ordering::Release);
                }
            }
        }
        self.source_buffers.push(SourceBufferState {
            id,
            kinds,
            parser: SegmentParser::new(container),
        });
        Some(id)
    }

    fn remove_source_buffer(&mut self, sb: SourceBufferId) {
        let Some(index) = self.source_buffers.iter().position(|s| s.id == sb) else {
            return;
        };
        let kinds = self.source_buffers.remove(index).kinds;
        let mut tracks = self.tracks.lock().unwrap_or_else(|e| e.into_inner());
        tracks.retain(|slot| !kinds.contains(&slot.kind));
        drop(tracks);
        for kind in kinds {
            match kind {
                Kind::Video => self.shared.has_video.store(false, Ordering::Release),
                Kind::Audio => self.shared.has_audio.store(false, Ordering::Release),
            }
        }
        self.signal.notify();
    }

    fn append(&mut self, sb: SourceBufferId, bytes: &[u8]) -> Result<AppendResult, AppendError> {
        let Some(index) = self.source_buffers.iter().position(|s| s.id == sb) else {
            return Err(AppendError::Decode("unknown SourceBuffer".to_owned()));
        };
        {
            // Before the parser sees them: script appends them again.
            let mut tracks = self.tracks.lock().unwrap_or_else(|e| e.into_inner());
            let kinds = &self.source_buffers[index].kinds;
            let clock = self.shared.clock();
            for &kind in kinds {
                // (With pictures in the same bytes, few of them are sound.)
                let added = if kind == Kind::Audio && kinds.len() > 1 {
                    0
                } else {
                    bytes.len()
                };
                let track = find_slot(&mut tracks, kind).and_then(|slot| slot.buffer.script());
                if track.is_some_and(|t| !t.make_room(clock, added)) {
                    return Err(AppendError::QuotaExceeded);
                }
            }
        }
        let parser = &mut self.source_buffers[index].parser;
        let parsed = parser.append(bytes).map_err(AppendError::Decode)?;
        self.store(index, parsed)
    }

    fn remove(&mut self, sb: SourceBufferId, start: f64, end: f64) -> Vec<(f64, f64)> {
        let Some(state) = self.source_buffers.iter().find(|s| s.id == sb) else {
            return Vec::new();
        };
        let mut tracks = self.tracks.lock().unwrap_or_else(|e| e.into_inner());
        for &kind in &state.kinds {
            let slot = find_slot(&mut tracks, kind);
            if let Some(track) = slot.and_then(|slot| slot.buffer.script()) {
                track.remove(start, end);
            }
        }
        self.signal.notify();
        common_ranges(
            tracks
                .iter()
                .filter(|slot| state.kinds.contains(&slot.kind)),
        )
    }

    fn reset_parser(&mut self, sb: SourceBufferId) {
        if let Some(state) = self.source_buffers.iter_mut().find(|s| s.id == sb) {
            state.parser.reset();
            let mut tracks = self.tracks.lock().unwrap_or_else(|e| e.into_inner());
            for &kind in &state.kinds {
                let slot = find_slot(&mut tracks, kind);
                if let Some(track) = slot.and_then(|slot| slot.buffer.script()) {
                    track.discontinue();
                }
            }
        }
    }

    fn set_timestamp_offset(&mut self, sb: SourceBufferId, offset: f64) {
        if let Some(state) = self.source_buffers.iter_mut().find(|s| s.id == sb) {
            state.parser.set_timestamp_offset(offset);
        }
    }

    fn set_sequence(&mut self, sb: SourceBufferId, sequence: bool) {
        if let Some(state) = self.source_buffers.iter_mut().find(|s| s.id == sb) {
            state.parser.set_sequence(sequence);
        }
    }

    fn set_append_window(&mut self, sb: SourceBufferId, start: f64, end: f64) {
        if let Some(state) = self.source_buffers.iter_mut().find(|s| s.id == sb) {
            state.parser.set_window(start, end);
        }
    }

    fn change_type(&mut self, sb: SourceBufferId, mime: &str) -> bool {
        let Some(state) = self.source_buffers.iter_mut().find(|s| s.id == sb) else {
            return false;
        };
        if mime::source_buffer_kinds(mime).is_none_or(|kinds| kinds != state.kinds) {
            return false;
        }
        let Some(container) = mime::container(mime) else {
            return false;
        };
        state.parser.switch(container);
        true
    }

    fn buffered(&self, sb: SourceBufferId) -> Vec<(f64, f64)> {
        let Some(state) = self.source_buffers.iter().find(|s| s.id == sb) else {
            return Vec::new();
        };
        let tracks = self.tracks.lock().unwrap_or_else(|e| e.into_inner());
        common_ranges(
            tracks
                .iter()
                .filter(|slot| state.kinds.contains(&slot.kind)),
        )
    }

    fn set_duration(&mut self, seconds: f64) {
        self.shared.set_duration(seconds);
        self.shared.sync_controls();
        self.signal.notify();
    }

    fn end_of_stream(&mut self) {
        for index in 0..self.source_buffers.len() {
            // (An unfinished end that makes no sense adds nothing.)
            let rest = self.source_buffers[index].parser.finish();
            if let Some(rest) = rest.ok().filter(|rest| !rest.samples.is_empty()) {
                let _ = self.store(index, rest);
            }
        }
        {
            let mut tracks = self.tracks.lock().unwrap_or_else(|e| e.into_inner());
            for slot in tracks.iter_mut() {
                slot.buffer.set_eos();
            }
        }
        self.signal.notify();
    }

    fn set_capture(&mut self, video: Option<Arc<TrackSource>>, audio: Option<Arc<TrackSource>>) {
        if let (Some(video), Some((w, h))) = (&video, self.shared.video_size()) {
            video.set_video_size(w, h);
        }
        *self
            .shared
            .capture
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Capture { video, audio };
        self.signal.notify();
    }

    fn set_keys(&mut self, keys: Option<Arc<ContentKeys>>) {
        *self.shared.keys.lock().unwrap_or_else(|e| e.into_inner()) = keys;
        self.signal.notify();
    }

    fn origin_clean(&self) -> bool {
        !self.shared.surface.0.is_opaque()
    }

    fn set_audio_tap(&mut self, tap: Option<Arc<AudioTap>>) {
        let mut slot = self.audio_tap.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(old) = slot.take() {
            old.clear();
            old.set_playing(false);
        }
        *slot = tap;
        drop(slot);
        self.signal.notify();
    }
}

// ---------------------------------------------------------------------------
// Decode / present thread
// ---------------------------------------------------------------------------

/// What the container or the stream's headers state about the colours.
pub(crate) fn stated_colour(codec: &Codec) -> Colour {
    match codec {
        Codec::Avc { sps, .. } => {
            let info = sps.first().and_then(|sps| mp4::sps::parse_sps(sps));
            let mut colour = info.map(|info| info.colour).unwrap_or_default();
            // Chromium shows small H.264 without a description as SMPTE 170M,
            // primaries included. (Not so the other codecs.)
            if colour.matrix.is_none()
                && colour.primaries.is_none()
                && info.is_some_and(|i| {
                    convert::Options::matrix_for_height(i.height) == mp4::Matrix::Bt601
                })
            {
                colour.matrix = Some(mp4::Matrix::Bt601);
            }
            colour
        }
        Codec::Vp8 { colour, .. }
        | Codec::Vp9 { colour, .. }
        | Codec::Hevc { colour, .. }
        | Codec::Av1 { colour, .. } => *colour,
        _ => Colour::default(),
    }
}

/// Queue a frame that the decoder finished.
fn decoded(shared: &Shared, queue: &mut FrameQueue, frame: Nv12Frame, colour: Colour, turn: Turn) {
    shared.frames_decoded.fetch_add(1, Ordering::AcqRel);
    let opts = convert::Options::new(colour, frame.size().1, turn);
    queue.push(frame, opts);
}

/// The displayed part of a decoded frame. (One that tracks have no words for
/// is handed on as RGBA.)
fn captured_frame(
    converter: &mut Converter,
    frame: &Nv12Frame,
    opts: &convert::Options,
) -> VideoFrame {
    let timestamp_us = now_us();
    let bt709 = opts.matrix == mp4::Matrix::Bt709;
    let mut plain = convert::Options {
        matrix: opts.matrix,
        ..convert::Options::default()
    };
    if opts.matrix == mp4::Matrix::Bt601 && opts.look.is_bt601() {
        plain.look = opts.look;
    }
    let other_matrix = !matches!(opts.matrix, mp4::Matrix::Bt601 | mp4::Matrix::Bt709);
    if frame.deep || other_matrix || *opts != plain {
        let mut data = Vec::new();
        let (width, height) = converter.convert(frame, opts, 1, &mut data);
        return VideoFrame {
            width,
            height,
            format: PixelFormat::Rgba,
            bt709,
            timestamp_us,
            data,
        };
    }
    let convert::Crop {
        x,
        y,
        width,
        height,
    } = frame.crop;
    let mut data = Vec::with_capacity(PixelFormat::Nv12.size(width, height));
    let mut rows = |first: usize, count: u32| {
        // Pairs of chroma samples cover an odd last column.
        let odd = first >= frame.height as usize;
        let bytes = if odd {
            width.next_multiple_of(2)
        } else {
            width
        } as usize;
        for row in first..first + count as usize {
            let start = row * frame.stride + x as usize;
            data.extend_from_slice(&frame.data[start..start + bytes]);
        }
    };
    rows(y as usize, height);
    rows((frame.height + y / 2) as usize, height.div_ceil(2));
    VideoFrame {
        width,
        height,
        format: PixelFormat::Nv12,
        bt709,
        timestamp_us,
        data,
    }
}

/// Show a frame. Returns one whose memory the decoder may use again.
fn present(shared: &Shared, converter: &mut Converter, picture: Decoded) -> Option<Decoded> {
    let crop = picture.frame.crop;
    if crop.width == 0 || crop.height == 0 {
        return Some(picture);
    }
    shared.frames_presented.fetch_add(1, Ordering::AcqRel);
    // (The next pictures come whole, once a track wants them.)
    if let Some(source) = shared.captured(|c| &c.video)
        && picture.frame.reduced.is_none()
    {
        source.push_video(Arc::new(captured_frame(
            converter,
            &picture.frame,
            &picture.opts,
        )));
    }
    let surface = &shared.surface.0;
    // A paused video shows few frames, and script may draw one much later.
    let visible = surface.read_recently(HIDDEN_AFTER_MS)
        || !surface.has_presented()
        || surface.gone()
        || !shared.playing();
    if !visible {
        return surface.present_unseen(picture);
    }
    if shared.video_size().is_none() {
        let (width, height) = picture.opts.turn.size(picture.frame.size());
        shared.set_video_size(width, height);
    }
    let free = surface.present(picture);
    shared.wake();
    free
}

/// A picture was looked at this recently: it is on screen.
const READ_MS: u64 = 300;

/// How often a player lost its decoder with the process it was in.
#[derive(Default)]
struct Losses {
    /// The last ones it may have caused, the last ones of others.
    own: Vec<Instant>,
    others: Vec<Instant>,
}

impl Losses {
    /// Whether to go on after this one.
    fn bearable(&mut self, now: Instant, loss: Loss) -> bool {
        let (list, most) = match loss {
            Loss::Own => (&mut self.own, 2),
            Loss::Others => (&mut self.others, 10),
            Loss::Card => return true,
        };
        list.retain(|then| now.duration_since(*then) < Duration::from_secs(60));
        list.push(now);
        list.len() <= most
    }
}

/// Give a shown or skipped frame's memory back to the decoder.
fn reuse(decoder: &mut Option<VideoDecoder>, frame: Option<Decoded>) {
    if let (Some(decoder), Some(frame)) = (decoder, frame) {
        decoder.recycle(frame.frame);
    }
}

/// Whether and when this video may be decoded on the graphics card.
#[derive(Default)]
struct Card {
    /// What the card did not take.
    refused: Option<Codec>,
    /// It failed: not before this time again.
    after: Option<Instant>,
    failures: u32,
    /// The card gets ready while the video still plays without it.
    warmth: Option<Warmth>,
    pace: Pace,
}

/// A silent film shorter than this is part of the page.
const BRIEF_SECONDS: f64 = 60.0;

/// A card that failed so often is left alone…
const CARD_FAILURES: u32 = 3;
/// …and until then for this long.
const CARD_AGAIN: Duration = Duration::from_secs(30);

impl Card {
    fn failed(&mut self, now: Instant) {
        self.failures += 1;
        self.after = Some(now + CARD_AGAIN);
    }

    fn may(&self, shared: &Shared, codec: &Codec) -> bool {
        // (Decrypted samples stay where they are.)
        !shared.encrypted.load(Ordering::Acquire)
            && self.failures < CARD_FAILURES
            && self.after.is_none_or(|after| Instant::now() >= after)
            && self.refused.as_ref() != Some(codec)
    }

    fn wish(&self, shared: &Shared, codec: &Codec) -> Option<Wish> {
        Some(Wish {
            size: codec.size()?,
            shown: shared.surface.0.shown(),
            late: self.pace.late,
            rate: self.pace.rate,
            lasting: self.pace.lasting,
            brief: (shared.silent() || !shared.has_audio.load(Ordering::Acquire))
                && shared.duration_opt().is_some_and(|d| d < BRIEF_SECONDS),
            heavy: matches!(codec, Codec::Hevc { .. }),
        })
    }

    /// A decoder on the card, if there is room and it takes the video.
    fn open(&mut self, shared: &Shared, codec: &Codec) -> Option<VideoDecoder> {
        if !self.may(shared, codec) {
            return None;
        }
        let wish = self.wish(shared, codec)?;
        // (A cold driver takes its time: the processor begins, `moves` does
        // the rest. Where that costs as much memory it does not.)
        if !wish.heavy && !crate::accel::is_awake() && self.warmth.is_none() {
            return None;
        }
        let claim = crate::accel::claim(wish)?;
        let decoder = VideoDecoder::on_card(codec, claim);
        self.warmth = None;
        if decoder.is_none() {
            self.refused = Some(codec.clone());
        }
        decoder
    }

    /// Whether the next keyframe should go to another kind of decoder.
    fn moves(&mut self, shared: &Shared, decoder: &VideoDecoder, codec: &Codec) -> bool {
        if let Some(claim) = decoder.claim() {
            return claim.is_over() || shared.encrypted.load(Ordering::Acquire);
        }
        let wish = self.wish(shared, codec);
        if !self.may(shared, codec) || !wish.is_some_and(crate::accel::has_room) {
            self.warmth = None;
            return false;
        }
        let warmth = self
            .warmth
            .get_or_insert_with(|| VideoDecoder::warm_up(codec));
        let ready = warmth.ready();
        if ready == Some(false) {
            self.warmth = None;
            self.refused = Some(codec.clone());
        }
        ready == Some(true)
    }
}

/// How much smaller than they are the next pictures are wanted.
fn shrink_wanted(shared: &Shared) -> u32 {
    if shared.captured(|c| &c.video).is_some() {
        return 1;
    }
    shared.surface.0.next_shrink()
}

#[allow(clippy::too_many_lines)]
fn run_decode(
    shared: Arc<Shared>,
    tracks: Tracks,
    signal: Arc<Signal>,
    video: bool,
    in_order: bool,
) {
    let mut woken = 0;
    let mut decoder: Option<VideoDecoder> = None;
    let mut decoder_codec: Option<Codec> = None;
    let mut stated = Colour::default();
    let mut turn = Turn::default();
    let mut converter = Converter::default();
    let mut queue = FrameQueue::default();
    let mut idle = Idle::default();
    let mut losses = Losses::default();
    let mut card = Card::default();
    // Samples are of no use before the next keyframe.
    let mut until_key = false;
    // The video moves between card and processor, and let a keyframe pass.
    let mut passed_key = false;
    // No decoder and no frames: nobody looks.
    let mut resting = false;
    // From opening a decoder to its first picture.
    let mut permit: Option<Permit> = None;
    let mut waits = false;
    let mut clock = shared.clock();
    let mut anchor_clock = clock;
    let mut anchor_wall = Instant::now();
    let mut was_playing = shared.playing();
    let mut last_rate = shared.rate();
    let mut seen_seek = 0;
    let mut drop_until = 0.0f64;
    // The last frame in front of `drop_until`: shown when the next one is
    // later than the position.
    let mut skipped: Option<Decoded> = None;
    // A hasty decoder that gets nothing more, with the pictures it still has,
    // dozens of them. The next one starts when they are in the queue.
    let mut leaving: Option<VideoDecoder> = None;
    // A seek is done when there is something to show or hear.
    let mut seeking: Option<u64> = None;
    // When it began, and whether the decoder got something for it.
    let (mut began, mut decoding) = (Instant::now(), false);
    // The decoder goes on from what is on the screen, and no picture in front
    // of this time comes out of it any more.
    let mut stays = false;
    let mut reached = f64::NEG_INFINITY;
    let mut eos_sent = false;
    let mut drained = false;
    let mut ended = false;
    let mut last_controls = Instant::now();
    // The clock stands until script appended more (`Shared::stalled`).
    let mut stalled = !in_order;
    // Its key is missing: where the clock has to stop.
    let mut locked: Option<f64> = None;
    let mut told = 0;
    let mut decryptor = Decryptor::default();

    loop {
        if shared.stop() {
            break;
        }
        let patience = if decoding { FINISH } else { ARRIVE };
        if shared.wish().is_some() && began.elapsed() >= patience {
            shared.follow_wish();
        }
        let generation = shared.seek_generation();
        if generation != seen_seek {
            seen_seek = generation;
            let target = shared.seek_target();
            (began, decoding) = (Instant::now(), false);
            // A loop that nobody sees starts again without a decoder.
            let unseen = ended && !shared.visible.load(Ordering::Acquire);
            clock = target;
            anchor_clock = target;
            anchor_wall = Instant::now();
            shared.started.store(false, Ordering::Release);
            shared.set_clock(target);
            stays = {
                let mut tracks = tracks.lock().unwrap_or_else(|e| e.into_inner());
                // (An audio file's reader starts again.)
                if video && shared.has_video.load(Ordering::Acquire) {
                    keep(&mut tracks, generation, target);
                }
                let slot = tracks.iter_mut().find(|s| s.kind == Kind::Video);
                slot.is_some_and(|slot| {
                    let goes_on = target >= reached
                        && !eos_sent
                        && !until_key
                        && !slot.buffer.stale(generation)
                        && decoder.as_ref().is_some_and(|decoder| {
                            let fast = decoder.is_hasty() || decoder.claim().is_some();
                            let whole = slot.buffer.key_time(target).map(|key| target - key);
                            fast || whole.is_some_and(|all| (target - reached) * HASTE < all + FAR)
                        })
                        && slot.buffer.go_on(target);
                    if !goes_on {
                        slot.buffer.seek(target);
                    }
                    goes_on
                })
            };
            if !stays {
                if !decoder.as_mut().is_some_and(|decoder| decoder.flush()) {
                    decoder = None;
                    decoder_codec = None;
                }
                queue.clear();
                leaving = None;
                skipped = None;
                reached = f64::NEG_INFINITY;
            }
            if !unseen {
                resting = false;
                idle = Idle::default();
                shared.resting.store(false, Ordering::Release);
            }
            drop_until = target;
            eos_sent = false;
            drained = false;
            ended = false;
            stalled = !in_order;
            seeking = Some(generation);
            shared.sync_controls();
            shared.wake();
            continue;
        }

        let now = Instant::now();
        // It looks at the clock in the middle of its work.
        let mut hurries = false;
        let mut reach = f64::INFINITY;
        let was_locked = locked.is_some();
        let waiting = shared.locked(&tracks, clock);
        locked = waiting.map(|(at, _)| at);
        if shared.metadata_ready.load(Ordering::Acquire) {
            // One event for each track, as in Chrome; one without `MediaKeys`.
            let now = waiting.map_or(0, |(_, count)| count);
            let events = if now == usize::MAX { 1 } else { now };
            for _ in told..events {
                shared.push_event(PlayerEvent::WaitingForKey);
                shared.wake();
            }
            told = now;
        }
        let opened = was_locked && locked.is_none();
        if in_order && (locked.is_some() || opened) {
            reach = locked.unwrap_or(reach);
            stalled = reach - clock < 0.01;
            if stalled != shared.stalled.swap(stalled, Ordering::AcqRel) {
                signal.notify();
            }
        }
        if !in_order {
            let tracks = tracks.lock().unwrap_or_else(|e| e.into_inner());
            for slot in tracks.iter() {
                if let Buffer::Script(track) = &slot.buffer {
                    reach = reach.min(track.reach(clock));
                }
            }
            reach = reach.min(locked.unwrap_or(reach));
            let ahead = reach - clock;
            stalled = ahead < if stalled { RESUME_SECONDS } else { 0.01 };
            if stalled != shared.stalled.swap(stalled, Ordering::AcqRel) {
                signal.notify();
            }
        }
        let held = locked.is_some() && stalled;
        if held && in_order && shared.ready_state() > ReadyState::HaveCurrentData {
            shared.set_ready(ReadyState::HaveCurrentData, seen_seek);
        }
        let playing = shared.playing() && !stalled;
        let rate = shared.rate();
        if playing && (!was_playing || (rate - last_rate).abs() > 1e-6) {
            // (Re)anchor the wall-clock timeline at the current position.
            anchor_clock = clock;
            anchor_wall = now;
        }
        was_playing = playing;
        last_rate = rate;
        let started = shared.started.load(Ordering::Acquire);
        let has_video = video && shared.has_video.load(Ordering::Acquire);
        if playing && started && !has_video && shared.audio_wait_active() {
            // The first sound belongs to this position.
            anchor_clock = clock;
            anchor_wall = now;
        } else if playing && started {
            // Smooth media clock: a monotonic wall clock, nudged to the audio
            // device position when it drifts (the device position updates in
            // audio-engine quanta and must not drive presentation directly).
            let wall = anchor_clock + now.duration_since(anchor_wall).as_secs_f64() * rate;
            let mut next = wall;
            if shared.audio_clock_active.load(Ordering::Acquire) && !shared.audio_wait_active() {
                let audio = shared.audio_clock();
                if audio.is_finite() && (audio - wall).abs() > 0.25 {
                    anchor_clock = audio;
                    anchor_wall = now;
                    next = audio;
                }
            }
            clock = next.min(reach);
            if let Some(duration) = shared.duration_opt()
                && clock > duration
            {
                clock = duration;
            }
            shared.set_clock(clock);
        }
        let mut video_done = !has_video && shared.metadata_ready.load(Ordering::Acquire);
        if !has_video && shared.metadata_ready.load(Ordering::Acquire) {
            // Audio-only element: nothing to present, start the clock where
            // there is something to hear.
            let ready = {
                let keys = shared.keys();
                let mut tracks = tracks.lock().unwrap_or_else(|e| e.into_inner());
                tracks.iter_mut().find(|s| s.kind == Kind::Audio).map_or(
                    !shared.has_audio.load(Ordering::Acquire),
                    |slot| {
                        !slot.buffer.stale(generation)
                            && match slot.buffer.peek() {
                                Some(sample) => keys.open(sample),
                                None => slot.buffer.eos(),
                            }
                    },
                )
            };
            if ready && !shared.started.load(Ordering::Acquire) {
                clock = clock.max(us_to_secs(shared.media_start_us.load(Ordering::Acquire)));
                anchor_clock = clock;
                anchor_wall = Instant::now();
                shared.set_clock(clock);
                shared.started.store(true, Ordering::Release);
            }
        }

        if let Some(loss) = decoder.as_ref().and_then(|decoder| decoder.lost()) {
            // Its process ended, or the graphics card failed. The next one
            // starts at the keyframe before the position, unless this video
            // ends every process.
            if loss == Loss::Card {
                card.failed(now);
            }
            decoder = None;
            decoder_codec = None;
            queue.clear();
            leaving = None;
            skipped = None;
            eos_sent = false;
            drained = false;
            let position = drop_until
                .max(clock)
                .max(us_to_secs(shared.media_start_us.load(Ordering::Acquire)));
            let mut tracks = tracks.lock().unwrap_or_else(|e| e.into_inner());
            let slot = tracks.iter_mut().find(|s| s.kind == Kind::Video);
            let again = slot.filter(|s| s.buffer.can_replay(position));
            if let Some(slot) = again.filter(|_| losses.bearable(now, loss)) {
                slot.buffer.replay(position);
                drop_until = position;
            } else if loss == Loss::Card {
                // (Script took away what is on the screen.)
                until_key = true;
            } else {
                drop(tracks);
                let why = "the decoder process stopped".to_owned();
                shared.fail(MediaErrorCode::Decode, why);
                return;
            }
        }

        if has_video {
            let missed = shared.surface.0.missed();
            let rests = !missed
                && idle.rests(
                    now,
                    Use {
                        playing,
                        ended,
                        wanted: Permit::wanted(now),
                        hasty: leaving.is_some()
                            || decoder.as_ref().is_some_and(VideoDecoder::is_hasty),
                        visible: shared.visible.load(Ordering::Acquire),
                        read: shared.surface.0.read_recently(READ_MS)
                            || shared.captured(|c| &c.video).is_some(),
                    },
                );
            if resting != rests && (resting || (started && drop_until == 0.0)) {
                let mut tracks = tracks.lock().unwrap_or_else(|e| e.into_inner());
                let slot = tracks.iter_mut().find(|s| s.kind == Kind::Video);
                // The next decoder starts at the keyframe before the clock.
                let ready =
                    slot.is_some_and(|s| !s.buffer.stale(generation) && s.buffer.can_replay(clock));
                if resting {
                    resting = false;
                    drop_until = clock;
                } else if ready {
                    resting = true;
                    card.warmth = None;
                    let surface = &shared.surface.0;
                    let pts = surface.reduced();
                    let whole = decoder.as_mut().and_then(|decoder| decoder.whole(pts?));
                    if let Some(frame) = whole {
                        surface.refine(frame);
                    }
                    decoder = None;
                    decoder_codec = None;
                    queue.clear();
                    leaving = None;
                    skipped = None;
                    eos_sent = false;
                    drained = false;
                    shared.surface.0.pack();
                }
                shared.resting.store(resting, Ordering::Release);
            }
        }

        if resting {
            permit = None;
            shared.surface.0.let_go();
        }
        if has_video && resting {
            // The clock runs on alone; what it passes is not needed again.
            let mut tracks = tracks.lock().unwrap_or_else(|e| e.into_inner());
            let slot = tracks.iter_mut().find(|s| s.kind == Kind::Video);
            if let Some(slot) = slot.filter(|s| !s.buffer.stale(generation)) {
                let mut full = false;
                if let Buffer::File(buffer) = &mut slot.buffer {
                    buffer.playhead = clock;
                    let end = buffer.end_time().unwrap_or(0.0);
                    full = buffer.eos || shared.video_full(buffer, end);
                }
                slot.buffer.replay(clock);
                let end = slot.buffer.end_time().unwrap_or(0.0);
                video_done = slot.buffer.eos() && clock + 0.05 >= end;
                // The new position is there as soon as its samples are.
                if !started && !slot.buffer.is_empty() {
                    shared.started.store(true, Ordering::Release);
                    anchor_clock = clock;
                    anchor_wall = now;
                    drop_until = 0.0;
                }
                if in_order && !held && shared.started.load(Ordering::Acquire) {
                    let ready = if full || end - clock >= ENOUGH_SECONDS {
                        ReadyState::HaveEnoughData
                    } else {
                        ReadyState::HaveCurrentData
                    };
                    shared.advance_ready(ready, seen_seek);
                }
            }
        } else if has_video {
            let track_turn;
            let next_key;
            let (track_codec, finished, buffered_end, full) = {
                let mut tracks = tracks.lock().unwrap_or_else(|e| e.into_inner());
                let mut slot = tracks.iter_mut().find(|s| s.kind == Kind::Video);
                track_turn = slot.as_ref().map_or(turn, |slot| slot.turn);
                next_key = slot.as_mut().and_then(|slot| {
                    let fresh = !slot.buffer.stale(generation);
                    let next = slot.buffer.peek().filter(|_| fresh);
                    next.filter(|sample| sample.keyframe).map(|s| s.pts)
                });
                match slot {
                    Some(slot) if slot.buffer.stale(generation) => {
                        (decoder_codec.clone(), false, clock, false)
                    }
                    Some(slot) => {
                        let finished = slot.buffer.finished();
                        if let Some(track) = slot.buffer.script() {
                            if eos_sent && drained && !finished {
                                // The stream goes on after all, and the
                                // decoder was told that it does not.
                                track.restart();
                                decoder = None;
                                decoder_codec = None;
                                eos_sent = false;
                                drained = false;
                            }
                            track.peek();
                            if let Some(skip) = track.take_skip() {
                                drop_until = drop_until.max(skip);
                            }
                        }
                        // The next sample's own configuration (a quality
                        // switch takes effect where its frames start).
                        let next = slot.buffer.peek();
                        let waiting = next.is_none() && decoder_codec.is_some();
                        let codec = match next.and_then(|s| s.codec.clone()) {
                            _ if waiting => decoder_codec.clone(),
                            Some(codec) => Some(codec.as_ref().clone()),
                            None => slot.codec.as_deref().cloned(),
                        };
                        let end = slot.buffer.end_time().unwrap_or(0.0);
                        let full = match &slot.buffer {
                            Buffer::File(buffer) => buffer.eos || shared.video_full(buffer, end),
                            Buffer::Script(_) => false,
                        };
                        (codec, finished, end, full)
                    }
                    None => (None, false, 0.0, false),
                }
            };
            let buffered_ahead = (buffered_end - clock).max(0.0);

            let (width, height) = shared.video_size().unwrap_or_default();
            let pixels = u64::from(width) * u64::from(height);
            let far = pixels >= FAR_PIXELS
                && next_key.is_some_and(|key| drop_until - key > FAR)
                && track_codec.as_ref().is_some_and(VideoDecoder::can_hurry);
            if far
                && decoder
                    .as_ref()
                    .is_some_and(|d| !d.is_hasty() && d.claim().is_none())
            {
                decoder = None;
                decoder_codec = None;
            }
            waits = false;
            if decoder.is_none() && leaving.is_none() && permit.is_none() && track_codec.is_some() {
                permit = Permit::take(now, pixels, shared.surface.shared().awaited());
                waits = permit.is_none();
            }
            if decoder.is_none()
                && leaving.is_none()
                && permit.is_some()
                && let Some(codec) = &track_codec
            {
                let made = card.open(&shared, codec);
                let make = || match far {
                    true => VideoDecoder::hasty(codec),
                    false => VideoDecoder::new(codec),
                };
                match made.map_or_else(make, Ok) {
                    Ok(created) => {
                        stated = stated_colour(codec);
                        turn = track_turn;
                        decoder = Some(created);
                        queue.starts = !queue.is_empty();
                        decoder_codec = Some(codec.clone());
                    }
                    Err(error) => {
                        shared.fail(MediaErrorCode::Decode, error.to_string());
                        return;
                    }
                }
            }
            if decoder.as_ref().is_some_and(|d| d.claim().is_none()) {
                let seen = playing
                    && shared.started.load(Ordering::Acquire)
                    && shared.surface.0.read_recently(READ_MS);
                let shown = shared.frames_presented.load(Ordering::Acquire);
                let dropped = shared.frames_dropped.load(Ordering::Acquire);
                card.pace.look(now, seen, shown, dropped);
            }
            let moves = !eos_sent
                && decoder
                    .as_ref()
                    .zip(track_codec.as_ref())
                    .is_some_and(|(decoder, codec)| card.moves(&shared, decoder, codec));
            // The hasty one takes more memory than playing needs.
            let hurried = !eos_sent
                && playing
                && drop_until == 0.0
                && decoder.as_ref().is_some_and(VideoDecoder::is_hasty);
            queue.bridges = moves || leaving.is_some();
            let moves = moves || hurried;
            // (Those of a film with a single one come round after round.)
            passed_key &= moves || eos_sent;
            // Too few pictures to bridge the change: at the next keyframe,
            // then in any case. (Before the first picture there is nothing to
            // bridge.)
            let mut passes_key = moves
                && next_key.is_some()
                && playing
                && !queue.full()
                && !passed_key
                && shared.started.load(Ordering::Acquire);
            passed_key |= passes_key;
            if (moves && next_key.is_some() && !passes_key)
                || decoder_codec.as_ref() != track_codec.as_ref()
            {
                // `changeType` or another quality: the next samples need a new
                // decoder. So do they when the video comes to the graphics
                // card or leaves it. The frames the old one still has come
                // first.
                if let Some(mut old) = decoder.take() {
                    let _ = old.signal_eos();
                    if old.is_hasty() && playing {
                        leaving = Some(old);
                    } else {
                        while let Ok(Some(frame)) = old.pull() {
                            decoded(&shared, &mut queue, frame, stated.or(old.colour()), turn);
                        }
                    }
                }
                decoder_codec = None;
            }

            // The screen or script wants more of the picture than it has.
            if let Some(pts) = shared.surface.0.wants_whole() {
                let whole = decoder.as_mut().and_then(|decoder| decoder.whole(pts));
                if let Some(frame) = whole {
                    shared.surface.0.refine(frame);
                    shared.wake();
                } else if !playing {
                    // (While it plays, the next one is there soon.)
                    let mut tracks = tracks.lock().unwrap_or_else(|e| e.into_inner());
                    let slot = tracks.iter_mut().find(|s| s.kind == Kind::Video);
                    if let Some(slot) =
                        slot.filter(|s| !s.buffer.stale(generation) && s.buffer.can_replay(clock))
                    {
                        slot.buffer.replay(clock);
                        drop_until = clock;
                        decoder = None;
                        decoder_codec = None;
                        queue.clear();
                        leaving = None;
                        skipped = None;
                        eos_sent = false;
                        drained = false;
                    }
                }
            }

            // (The pictures that wait already have their times.)
            let has_time =
                |queue: &FrameQueue| !playing || queue.is_empty() || now.elapsed() < AT_A_TIME;
            if let Some(old) = &mut leaving {
                while !queue.full() && has_time(&queue) {
                    if let Ok(Some(frame)) = old.pull() {
                        decoded(&shared, &mut queue, frame, stated.or(old.colour()), turn);
                    } else {
                        leaving = None;
                        break;
                    }
                }
            }
            // Drain decoder output into the frame queue.
            if let Some(decoder) = decoder.as_mut() {
                decoder.show_at(shrink_wanted(&shared));
                decoder.skip_to(drop_until);
                reached = reached.max(drop_until);
                while !queue.full() && has_time(&queue) {
                    match decoder.pull() {
                        Ok(Some(frame)) => {
                            decoded(
                                &shared,
                                &mut queue,
                                frame,
                                stated.or(decoder.colour()),
                                turn,
                            );
                        }
                        Ok(None) => break,
                        Err(_) if decoder.lost().is_some() => break,
                        Err(error) => {
                            shared.fail(MediaErrorCode::Decode, error.to_string());
                            return;
                        }
                    }
                }
            }

            // Feed samples up to the decode horizon.
            if let Some(decoder) = decoder.as_mut() {
                // (A picture shows until the next one, however late that comes:
                // the first one after a seek needs to know the next.)
                let horizon = if shared.started.load(Ordering::Acquire) {
                    clock + DECODE_AHEAD
                } else {
                    f64::INFINITY
                };
                let mut fed = 0;
                let keys = shared.keys();
                while !queue.full() && has_time(&queue) && fed < 16 && decoder.takes_more() {
                    if shared.wish().is_some() && began.elapsed() >= FINISH {
                        break;
                    }
                    let mut sample = {
                        let mut tracks = tracks.lock().unwrap_or_else(|e| e.into_inner());
                        let slot = tracks
                            .iter_mut()
                            .find(|s| s.kind == Kind::Video && !s.buffer.stale(generation));
                        match slot {
                            Some(slot) => {
                                // (Nobody would see them.)
                                while drop_until > 0.0
                                    && slot.buffer.next_is_needless(drop_until)
                                    && let Some(sample) = slot.buffer.peek()
                                    && let Some(codec) = &decoder_codec
                                    && mp4::is_disposable(codec, &sample.data)
                                {
                                    slot.buffer.pass_video(clock);
                                }
                                match slot.buffer.peek() {
                                    // (The next decoder's.)
                                    Some(sample) if moves && sample.keyframe && !passes_key => None,
                                    Some(sample) if sample.dts <= horizon && keys.open(sample) => {
                                        slot.buffer.take(clock)
                                    }
                                    _ => None,
                                }
                            }
                            None => None,
                        }
                    };
                    let Some(sample) = &mut sample else {
                        break;
                    };
                    fed += 1;
                    decoding = true;
                    passes_key &= !sample.keyframe;
                    if until_key && !sample.keyframe {
                        continue;
                    }
                    until_key = false;
                    let bytes = sample.data.len() as u64;
                    shared.video_bytes.fetch_add(bytes, Ordering::AcqRel);
                    match shared.decrypt(&mut decryptor, sample) {
                        Ok(true) => {}
                        Ok(false) => continue,
                        Err(error) => {
                            shared.fail(MediaErrorCode::Decode, error.to_string());
                            return;
                        }
                    }
                    if let Err(error) = decoder.push_sample(sample) {
                        if decoder.lost().is_some() {
                            break;
                        }
                        shared.fail(MediaErrorCode::Decode, error.to_string());
                        return;
                    }
                    while !queue.full() && has_time(&queue) {
                        match decoder.pull() {
                            Ok(Some(frame)) => {
                                decoded(
                                    &shared,
                                    &mut queue,
                                    frame,
                                    stated.or(decoder.colour()),
                                    turn,
                                );
                            }
                            Ok(None) => break,
                            Err(_) if decoder.lost().is_some() => break,
                            Err(error) => {
                                shared.fail(MediaErrorCode::Decode, error.to_string());
                                return;
                            }
                        }
                    }
                }
            }

            hurries = !queue.full() && !has_time(&queue);

            // End of stream, then drain the reorder buffer.
            if finished && !eos_sent && !waits {
                if let Some(decoder) = decoder.as_mut() {
                    let _ = decoder.signal_eos();
                }
                eos_sent = true;
            }
            if eos_sent
                && !drained
                && let Some(decoder) = decoder.as_mut()
            {
                loop {
                    if queue.full() {
                        break;
                    }
                    match decoder.pull() {
                        Ok(Some(frame)) => {
                            decoded(
                                &shared,
                                &mut queue,
                                frame,
                                stated.or(decoder.colour()),
                                turn,
                            );
                        }
                        Ok(None) => {
                            drained = true;
                            break;
                        }
                        Err(_) if decoder.lost().is_some() => break,
                        Err(error) => {
                            shared.fail(MediaErrorCode::Decode, error.to_string());
                            return;
                        }
                    }
                }
            }

            // Present everything due, keeping only the newest.
            let mut chosen: Option<Decoded> = None;
            let mut due = 0usize;
            while let Some(front) = queue.front() {
                if front.frame.pts <= clock + 0.002 {
                    reuse(&mut decoder, chosen.take());
                    chosen = queue.pop();
                    due += 1;
                } else {
                    break;
                }
            }
            // A track that starts after the position: its first picture shows
            // from the beginning.
            if chosen.is_none() && skipped.is_none() && !shared.started.load(Ordering::Acquire) {
                if stays && (!queue.is_empty() || (eos_sent && drained)) {
                    // Nothing lies between what is on the screen and the next
                    // picture: it shows here too.
                    shared.started.store(true, Ordering::Release);
                    anchor_clock = clock;
                    anchor_wall = Instant::now();
                    drop_until = 0.0;
                    shared.frames_presented.fetch_add(1, Ordering::AcqRel);
                    shared.wake();
                } else if !stays {
                    chosen = queue.pop();
                }
            }
            // (Frames in front of a position are no dropped ones.)
            if due > 1 && drop_until == 0.0 {
                shared
                    .frames_dropped
                    .fetch_add((due - 1) as u32, Ordering::AcqRel);
            }
            if let Some(frame) = chosen {
                reached = reached.max(frame.frame.pts);
                if frame.frame.pts + 0.002 < drop_until {
                    reuse(&mut decoder, skipped.replace(frame));
                } else {
                    reuse(&mut decoder, skipped.take());
                    if !shared.started.load(Ordering::Acquire) {
                        shared.started.store(true, Ordering::Release);
                        anchor_clock = clock;
                        anchor_wall = Instant::now();
                    }
                    reuse(&mut decoder, present(&shared, &mut converter, frame));
                    drop_until = 0.0;
                }
            }
            // The first picture is there; what is on the screen goes on, the
            // others hold their permit until they rest, playing or not.
            if drop_until == 0.0
                && shared.started.load(Ordering::Acquire)
                && shared.surface.0.awaited()
            {
                permit = None;
            }

            // (Also while it plays, after its decoder was lost: nothing else may
            // follow.)
            if (!queue.is_empty() || (eos_sent && drained))
                && let Some(frame) = skipped.take()
            {
                if !shared.started.swap(true, Ordering::AcqRel) {
                    anchor_clock = clock;
                    anchor_wall = Instant::now();
                }
                reuse(&mut decoder, present(&shared, &mut converter, frame));
                drop_until = 0.0;
            }

            if shared.wish().is_some() && shared.started.load(Ordering::Acquire) {
                // (One picture on the way to the newest position.)
                shared.follow_wish();
                continue;
            }

            video_done = eos_sent && drained && queue.is_empty();

            let to_the_end = shared
                .duration_opt()
                .is_some_and(|duration| clock + buffered_ahead + 0.1 >= duration);
            // (A short film may be all in the decoder.)
            let taken = eos_sent;
            // (Script may draw the picture as soon as it hears of this.)
            let shown = shared.started.load(Ordering::Acquire) || video_done;
            if in_order
                && shown
                && !held
                && !waits
                && (taken
                    || (buffered_ahead > 0.0
                        && (to_the_end || full || buffered_ahead >= ENOUGH_SECONDS)))
            {
                shared.advance_ready(ReadyState::HaveEnoughData, seen_seek);
            } else if in_order && !held && shared.started.load(Ordering::Acquire) {
                // (Only what is reached is told: who looks at `canplay` finds
                // the highest state, as in Chrome.)
                let next = if buffered_ahead >= 2.0 {
                    ReadyState::HaveFutureData
                } else {
                    ReadyState::HaveCurrentData
                };
                shared.advance_ready(next, seen_seek);
            }
        } else if in_order && !held && shared.metadata_ready.load(Ordering::Acquire) {
            // Audio-only element: derive the ready state from the audio
            // buffer (there are no video frames to present).
            let (buffered, has_samples, complete) = {
                let tracks = tracks.lock().unwrap_or_else(|e| e.into_inner());
                match tracks.iter().find(|s| s.kind == Kind::Audio) {
                    Some(slot) => (
                        (slot.buffer.end_time().unwrap_or(0.0) - clock).max(0.0),
                        !slot.buffer.is_empty(),
                        matches!(&slot.buffer, Buffer::File(b) if b.eos || b.bytes >= AUDIO_FETCH_AHEAD),
                    ),
                    None => (0.0, false, false),
                }
            };
            if has_samples {
                // Longer files are read ahead only so far.
                let enough = complete
                    || shared
                        .duration_opt()
                        .is_some_and(|duration| clock + buffered + 0.1 >= duration);
                let next = if enough || buffered >= ENOUGH_SECONDS {
                    ReadyState::HaveEnoughData
                } else if buffered >= 2.0 {
                    ReadyState::HaveFutureData
                } else {
                    ReadyState::HaveCurrentData
                };
                shared.advance_ready(next, seen_seek);
            }
        }

        // (Script seeks to the end when it learns that a recording has one
        // before the time it asked for: that seek is the one to finish.)
        let beyond = |end: f64| shared.seek_target() > end + 0.001;
        if (shared.started.load(Ordering::Acquire) || video_done)
            && !(seeking.is_some() && in_order && shared.duration_opt().is_some_and(beyond))
            && let Some(generation) = seeking.take()
        {
            shared.finish_seek(generation);
            shared.wake();
        }

        if !in_order && shared.metadata_ready.load(Ordering::Acquire) {
            // Script does not say how much more it will append: what is there
            // is enough until it runs dry (Chrome).
            let next = if !shared.started.load(Ordering::Acquire) {
                ReadyState::HaveMetadata
            } else if stalled {
                ReadyState::HaveCurrentData
            } else {
                ReadyState::HaveEnoughData
            };
            shared.set_ready(next, seen_seek);
        }

        shared.video_done.store(video_done, Ordering::Release);

        // Ended when both tracks are exhausted and the clock reached the end.
        if !ended
            && shared.video_done.load(Ordering::Acquire)
            && shared.audio_done.load(Ordering::Acquire)
            && shared.metadata_ready.load(Ordering::Acquire)
        {
            let duration = shared.duration_opt();
            let media_end = us_to_secs(shared.media_end_us.load(Ordering::Acquire));
            let reached_end =
                duration.is_none_or(|duration| clock + 0.02 >= duration.min(media_end));
            if reached_end {
                ended = true;
                shared.advance_ready(ReadyState::HaveEnoughData, seen_seek);
                shared.playing.store(false, Ordering::Release);
                shared.ended.store(true, Ordering::Release);
                shared.audio_clock_active.store(false, Ordering::Release);
                if let Some(duration) = duration {
                    shared.set_clock(duration);
                }
                shared.sync_controls();
                shared.push_event(PlayerEvent::Ended);
                shared.wake();
            }
        }

        if last_controls.elapsed() >= CONTROLS_PERIOD {
            last_controls = Instant::now();
            let before = shared.surface.controls();
            shared.sync_controls();
            if shared.surface.controls() != before {
                shared.wake();
            }
        }

        // Paused with everything due shown: the next call wakes the thread.
        let settled = !playing
            && shared.started.load(Ordering::Acquire)
            && shared.ready_state() == ReadyState::HaveEnoughData;
        let wait = if settled {
            IDLE_WAIT
        } else if resting || held {
            RESTING_WAIT
        } else if waits {
            TURN_WAIT
        } else if hurries {
            Duration::from_millis(1)
        } else if playing
            && shared.started.load(Ordering::Acquire)
            && queue.full()
            && let Some(next) = queue.front()
        {
            // Nothing to decode before the next picture is due.
            let until = (next.frame.pts - clock) / rate.max(0.01);
            Duration::from_secs_f64(until.clamp(0.001, MOST_WAIT))
        } else {
            Duration::from_millis(5)
        };
        signal.wait(&mut woken, wait);
    }
}

// ---------------------------------------------------------------------------
// Audio thread
// ---------------------------------------------------------------------------

/// Whether a sample with codec `next` continues in the decoder for `current`.
/// The streams of a chained file (`exact` accounting) each restart it, even
/// when configured alike; MSE appends repeat equal configurations.
fn same_codec(current: Option<&Arc<Codec>>, next: Option<&Arc<Codec>>, exact: bool) -> bool {
    match (current, next) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b) || (!exact && a == b),
        (a, b) => a.is_none() && b.is_none(),
    }
}

/// Decode one packet to interleaved samples.
fn decode_sample(
    decoder: &mut crate::decode::AudioDecoder,
    sample: &crate::track_buffer::Sample,
) -> lumen_common::Result<Vec<f32>> {
    decoder.push(&sample.data, sample.pts)?;
    let mut pcm = decoder.pull()?.unwrap_or_default();
    while let Some(more) = decoder.pull()? {
        pcm.extend(more);
    }
    Ok(pcm)
}

/// Decoded audio waiting for the device.
#[derive(Default)]
struct PcmQueue {
    samples: VecDeque<f32>,
    rate: u32,
    channels: u16,
    /// Media time after the last queued frame ([`Self::place`]d ones);
    /// `None` until [`Self::start`].
    end: Option<f64>,
    /// Nothing was placed since then.
    fresh: bool,
    /// Decoded samples that lie in front of it ([`Self::extend`]).
    early: usize,
    /// Samples of silence that come behind `samples`, before anything else.
    silence: usize,
}

impl PcmQueue {
    fn start(&mut self, time: f64, rate: u32, channels: u16) {
        self.samples.clear();
        self.rate = rate.max(1);
        self.channels = channels.max(1);
        self.end = Some(time);
        self.fresh = true;
        self.early = 0;
        self.silence = 0;
    }

    /// Lay up silence that is due, until there are `most` samples.
    fn hush(&mut self, most: usize) {
        let now = self.silence.min(most.saturating_sub(self.samples.len()));
        self.silence -= now;
        self.samples.extend(std::iter::repeat_n(0.0, now));
    }

    /// Queue what follows without a place of its own.
    fn extend(&mut self, pcm: &[f32]) {
        let cut = self.early.min(pcm.len());
        self.early -= cut;
        self.samples.extend(&pcm[cut..]);
    }

    fn stop(&mut self) {
        self.samples.clear();
        self.end = None;
    }

    fn started(&self) -> bool {
        self.end.is_some()
    }

    fn is_empty(&self) -> bool {
        self.samples.is_empty() && self.silence == 0
    }

    /// Queue PCM belonging at `time`: what lies in front of the queue's end
    /// is dropped, a gap is filled with silence.
    fn place(&mut self, time: f64, pcm: &[f32]) {
        let channels = self.channels as usize;
        let end = self.end.unwrap_or(time);
        let offset = ((time - end) * self.rate as f64).round() as i64;
        let frames = pcm.len() / channels;
        // Positions rounded to milliseconds jitter without a real gap (the
        // first one is exact).
        let jitter = if self.fresh {
            0
        } else {
            self.rate as i64 / 200
        };
        if frames == 0 && offset <= jitter {
            return;
        }
        let mut from = 0;
        if offset > jitter {
            self.samples
                .extend(std::iter::repeat_n(0.0, offset as usize * channels));
        } else if offset < -jitter {
            from = (-offset) as usize;
            if from >= frames {
                return;
            }
        }
        self.fresh = false;
        self.samples.extend(&pcm[from * channels..]);
        self.end = Some(time + frames as f64 / self.rate as f64);
    }
}

/// Hand interleaved `samples` of `queue` to a captured track. Surround sound
/// gives its center and side channels to the front ones.
fn feed(out: &mut TrackOut, samples: &[f32], queue: &PcmQueue) {
    let channels = usize::from(queue.channels);
    let frame = |i: usize| &samples[i * channels..][..channels];
    let rate = f64::from(queue.rate);
    out.push(channels, samples.len() / channels, rate, |c, i| {
        let f = frame(i);
        match channels {
            6.. => f[c] + (f[2] + f[4 + c]) * std::f32::consts::FRAC_1_SQRT_2,
            4 => f[c] + f[2 + c] * std::f32::consts::FRAC_1_SQRT_2,
            _ => f[c],
        }
    });
}

fn run_audio(
    shared: Arc<Shared>,
    tracks: Tracks,
    signal: Arc<Signal>,
    tap: Arc<Mutex<Option<Arc<AudioTap>>>>,
) {
    let mut woken = 0;
    let mut decoder: Option<crate::decode::AudioDecoder> = None;
    let mut decoder_codec: Option<Arc<Codec>> = None;
    let mut device: Option<crate::sys::AudioOut> = None;
    let mut sink = AudioSink::Default;
    let mut pcm = PcmQueue::default();
    let mut audio_base = 0.0f64;
    let mut seen_seek = 0;
    let mut done = false;
    let mut device_failed = false;
    let mut capture: Option<TrackOut> = None;
    let mut losses = Losses::default();
    // No decoder for this codec: do not ask again and again.
    let mut refused = false;
    let mut decryptor = Decryptor::default();
    let mut unheard = 0;

    loop {
        if shared.stop() {
            break;
        }
        let generation = shared.seek_generation();
        if generation != seen_seek {
            seen_seek = generation;
            decoder = None;
            decoder_codec = None;
            refused = false;
            device = None;
            pcm.stop();
            audio_base = shared.seek_target();
            device_failed = false;
            done = false;
            shared.audio_done.store(false, Ordering::Release);
            shared.set_audio_clock_active(false);
            let target = shared.seek_target();
            let mut tracks = tracks.lock().unwrap_or_else(|e| e.into_inner());
            for slot in tracks.iter_mut().filter(|s| s.kind == Kind::Audio) {
                slot.buffer.seek(target);
            }
            continue;
        }

        if !shared.has_audio.load(Ordering::Acquire) {
            if !done && shared.metadata_ready.load(Ordering::Acquire) {
                done = true;
                shared.audio_done.store(true, Ordering::Release);
            }
            signal.wait(&mut woken, Duration::from_millis(50));
            continue;
        }

        let playing = shared.playing() && !shared.stalled.load(Ordering::Acquire);
        if shared.ended.load(Ordering::Acquire) && !playing && device.is_some() {
            // Playing again starts with a seek.
            device = None;
            decoder = None;
            decoder_codec = None;
            pcm.stop();
            shared.set_audio_clock_active(false);
        }
        let wanted = shared
            .sink
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if wanted != sink {
            sink = wanted;
            device = None;
            device_failed = false;
            pcm.stop();
            shared.set_audio_clock_active(false);
        }
        // A captured element plays on, inaudibly, while it is muted.
        let captured = shared.captured(|c| &c.audio);
        let silent = shared.silent();
        let muted = silent && captured.is_none();
        match &captured {
            Some(source)
                if !capture
                    .as_ref()
                    .is_some_and(|c| Arc::ptr_eq(c.source(), source)) =>
            {
                capture = Some(TrackOut::new(Arc::clone(source)));
            }
            Some(_) => {}
            None => capture = None,
        }
        let clock = shared.clock();
        // When a Web Audio MediaElementSource owns this element, decoded PCM
        // goes to its tap instead of the speakers.
        let tap_now = tap.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let tapped = tap_now.is_some();
        if let Some(t) = &tap_now {
            t.set_playing(playing && !silent);
        }
        // Attaching a Web Audio source takes the element off the speakers:
        // close the device so decoded PCM is pushed into the tap instead.
        if tapped && device.is_some() {
            device = None;
            pcm.stop();
            shared.set_audio_clock_active(false);
        }

        let (codec, exact, finished) = {
            let mut tracks = tracks.lock().unwrap_or_else(|e| e.into_inner());
            match tracks.iter_mut().find(|s| s.kind == Kind::Audio) {
                Some(slot) if slot.buffer.stale(generation) => (decoder_codec.clone(), true, false),
                Some(slot) => {
                    let next = slot.buffer.peek();
                    // The next sample's own configuration (a chained file or
                    // a quality switch changes it where its samples start).
                    let codec = match next {
                        Some(sample) => sample.codec.clone(),
                        None => decoder_codec.clone(),
                    };
                    (
                        codec.or_else(|| slot.codec.clone()),
                        next.is_some_and(|s| s.span.is_some()),
                        slot.buffer.finished(),
                    )
                }
                None => (None, false, false),
            }
        };
        if done && !finished {
            // Samples of a new position arrived after all.
            done = false;
            shared.audio_done.store(false, Ordering::Release);
        }

        // Open the decoder/device when playback needs sound.
        let mut draining = false;
        if !same_codec(decoder_codec.as_ref(), codec.as_ref(), exact) {
            let format = |codec: &Option<Arc<Codec>>| codec.as_ref()?.audio_format();
            if format(&decoder_codec) != format(&codec) && pcm.started() {
                // Another rate or channel count needs another device stream,
                // once this one has played out.
                draining = match &device {
                    Some(dev) => !pcm.is_empty() || !dev.drained(),
                    None => pcm.end.is_some_and(|end| end > clock),
                };
                if !draining {
                    device = None;
                    pcm.stop();
                    shared.set_audio_clock_active(false);
                }
            }
            if !draining {
                decoder = None;
                decoder_codec = codec.clone();
                refused = false;
            }
        }
        if (tapped || (!device_failed && !muted))
            && !draining
            && playing
            && shared.started.load(Ordering::Acquire)
            && let Some(codec) = &codec
        {
            if decoder.is_none() && !refused {
                decoder = crate::decode::AudioDecoder::new(codec).ok();
                refused = decoder.is_none();
                if refused {
                    shared.end_audio_wait();
                }
            }
            if let Some(dec) = &decoder
                && device.is_none()
                && !tapped
            {
                let id = match &sink {
                    AudioSink::Device(id) => Some(id.as_str()),
                    _ => None,
                };
                match crate::sys::AudioOut::new(dec.sample_rate(), dec.channels(), id) {
                    Ok(opened) => {
                        device = Some(opened);
                        pcm.stop();
                    }
                    Err(_) => {
                        device_failed = true;
                        shared.end_audio_wait();
                    }
                }
            }
            if let Some(dec) = &decoder
                && (tapped || device.is_some())
                && !pcm.started()
            {
                // Start at the current position (opening took a moment).
                audio_base = shared.clock();
                pcm.start(audio_base, dec.sample_rate(), dec.channels());
                let mut tracks = tracks.lock().unwrap_or_else(|e| e.into_inner());
                for slot in tracks.iter_mut().filter(|s| s.kind == Kind::Audio) {
                    slot.buffer.seek(audio_base);
                    let exact = slot.buffer.peek().map(|s| s.span.is_some());
                    if exact == Some(true) {
                        slot.buffer.seek(audio_base - PREROLL);
                    } else if let Some(first) = slot.buffer.peek().map(|s| s.pts) {
                        // Appended sound that starts a little later, or a
                        // packet that began before.
                        let frames = (first - audio_base) * f64::from(pcm.rate);
                        let samples =
                            (frames.abs() as usize).saturating_mul(usize::from(pcm.channels));
                        if frames < 0.0 {
                            pcm.early = samples;
                        } else {
                            // (It may be far away: that much never waits.)
                            pcm.silence = samples;
                        }
                    }
                }
            }
        }
        if device.is_some() && (muted || tapped || !shared.started.load(Ordering::Acquire)) {
            device = None;
            pcm.stop();
            shared.set_audio_clock_active(false);
        }
        if let Some(dev) = device.as_mut() {
            // A pause keeps the queued PCM: its packets are consumed.
            dev.set_running(playing);
        }

        if pcm.started() && decoder.is_some() && (device.is_some() || (tapped && playing)) {
            shared.end_audio_wait();
            let rate = shared.rate();
            if let Some(dev) = device.as_mut() {
                let _ = dev.set_rate(rate);
            }
            // Fill the PCM queue ahead of the clock.
            let horizon = clock + PCM_AHEAD;
            let max_samples = (pcm.rate as f64 * PCM_AHEAD) as usize * pcm.channels as usize;
            let mut pushed = 0;
            let keys = shared.keys();
            pcm.hush(max_samples);
            while let Some(dec) = decoder.as_mut()
                && !draining
                && pcm.silence == 0
                && pcm.samples.len() < max_samples
                && pushed < 64
            {
                let mut sample = {
                    let mut tracks = tracks.lock().unwrap_or_else(|e| e.into_inner());
                    let mut slot = tracks
                        .iter_mut()
                        .find(|s| s.kind == Kind::Audio && !s.buffer.stale(generation));
                    let next = slot
                        .as_mut()
                        .and_then(|slot| slot.buffer.peek())
                        .filter(|sample| keys.open(sample))
                        .map(|s| (s.pts, s.span.is_some(), s.codec.clone()));
                    match (slot, next) {
                        (Some(_), Some((_, exact, Some(codec))))
                            if !same_codec(decoder_codec.as_ref(), Some(&codec), exact) =>
                        {
                            None
                        }
                        (Some(slot), Some((pts, ..))) if pts <= horizon => slot.buffer.take(clock),
                        (_, Some((_, true, _))) => {
                            // A gap in the file is silence.
                            pcm.place(horizon, &[]);
                            None
                        }
                        _ => None,
                    }
                };
                let Some(sample) = &mut sample else {
                    break;
                };
                pushed += 1;
                let bytes = sample.data.len() as u64;
                shared.audio_bytes.fetch_add(bytes, Ordering::AcqRel);
                let encrypted = sample.crypt.is_some();
                match shared.decrypt(&mut decryptor, sample) {
                    Ok(true) => {}
                    Ok(false) => continue,
                    Err(error) => {
                        shared.fail(MediaErrorCode::Decode, error.to_string());
                        return;
                    }
                }
                let decoded = match decode_sample(dec, sample) {
                    Ok(decoded) => decoded,
                    // Its process ended: this packet is lost, the next one
                    // gets a new decoder.
                    Err(_)
                        if dec
                            .lost()
                            .is_some_and(|loss| losses.bearable(Instant::now(), loss)) =>
                    {
                        decoder = None;
                        break;
                    }
                    // A damaged packet of a file played in order is skipped,
                    // like a lost one.
                    Err(_) if sample.span.is_some() => continue,
                    Err(error) => {
                        shared.fail(MediaErrorCode::Decode, error.to_string());
                        return;
                    }
                };
                // (The AAC decoder passes over what it does not understand.)
                unheard = match encrypted && decoded.is_empty() {
                    true => unheard + 1,
                    false => 0,
                };
                if unheard > MAX_UNHEARD {
                    let message = "the decrypted sound cannot be decoded".to_owned();
                    shared.fail(MediaErrorCode::Decode, message);
                    return;
                }
                match sample.span {
                    None => pcm.extend(&decoded),
                    Some(span) => {
                        let channels = pcm.channels as usize;
                        let (kept, late) = span.cut(decoded.len() / channels);
                        pcm.place(
                            sample.pts + late as f64 / pcm.rate as f64,
                            &decoded[kept.start * channels..kept.end * channels],
                        );
                    }
                }
            }

            if playing {
                if let Some(dev) = device.as_mut() {
                    let available = dev.available().unwrap_or(0) as usize;
                    let frames_have = pcm.samples.len() / pcm.channels as usize;
                    let frames = available.min(frames_have);
                    if frames > 0 {
                        let mut buffer: Vec<f32> = pcm
                            .samples
                            .drain(..frames * pcm.channels as usize)
                            .collect();
                        if let Some(capture) = &mut capture {
                            feed(capture, &buffer, &pcm);
                        }
                        let volume = if silent { 0.0 } else { shared.volume() };
                        if volume < 1.0 {
                            for sample in &mut buffer {
                                *sample *= volume;
                            }
                        }
                        match dev.write(&buffer) {
                            Ok(_) => {}
                            Err(crate::sys::AudioError::Invalidated) => {
                                device = None;
                                shared.set_audio_clock_active(false);
                            }
                            Err(_) => {
                                device = None;
                                shared.set_audio_clock_active(false);
                            }
                        }
                    }
                } else if let Some(t) = &tap_now {
                    let channels = pcm.channels as usize;
                    let take = (pcm.samples.len() / channels) * channels;
                    if take > 0 {
                        let mut buffer: Vec<f32> = pcm.samples.drain(..take).collect();
                        if let Some(capture) = &mut capture {
                            feed(capture, &buffer, &pcm);
                        }
                        // Script reads the tap: another origin's media is silent there.
                        let volume = if shared.surface.0.is_opaque() {
                            0.0
                        } else {
                            shared.volume()
                        };
                        if volume < 1.0 {
                            for sample in &mut buffer {
                                *sample *= volume;
                            }
                        }
                        t.push(&buffer, pcm.rate, pcm.channels);
                    }
                }
            }
            if tapped
                && !playing
                && let Some(t) = &tap_now
            {
                t.clear();
                t.set_playing(false);
            }

            if let Some(dev) = device.as_ref() {
                // At the end of the track the device stops while the clock goes
                // on to the end of the media.
                if playing && !done {
                    let position = audio_base + dev.position_seconds();
                    shared.set_audio_clock(position);
                    shared.audio_clock_active.store(true, Ordering::Release);
                } else {
                    shared.audio_clock_active.store(false, Ordering::Release);
                }
            }

            if finished && pcm.is_empty() && !done {
                done = true;
                shared.audio_done.store(true, Ordering::Release);
            }
            // The endpoint is polled (no event callback), so idle here:
            // without this the thread spins and starves video decoding.
            signal.wait(
                &mut woken,
                if playing && tapped {
                    Duration::from_millis(4)
                } else if playing {
                    // (A fifth of what the device holds.)
                    Duration::from_millis(20)
                } else {
                    IDLE_WAIT
                },
            );
        } else {
            // No device (muted, audio-only fallback or no endpoint): consume
            // samples as the clock passes them so positions stay in sync.
            let mut at_source_end = false;
            let clock_at_end = shared
                .duration_opt()
                .is_some_and(|duration| clock + 0.02 >= duration);
            let starting = shared.audio_wait_active() || !shared.started.load(Ordering::Acquire);
            if !starting {
                let mut tracks = tracks.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(slot) = tracks
                    .iter_mut()
                    .find(|s| s.kind == Kind::Audio && !s.buffer.stale(generation))
                {
                    while let Some(sample) = slot.buffer.peek() {
                        // Sound may start any moment: the sample playing now
                        // and those the decoder converges on stay.
                        let end = sample.pts + sample.dur + PREROLL;
                        if end <= clock + 1e-3 || clock_at_end {
                            slot.buffer.pass();
                        } else {
                            break;
                        }
                    }
                    at_source_end = slot.buffer.finished();
                }
            }
            if at_source_end && !done {
                done = true;
                shared.audio_done.store(true, Ordering::Release);
            }
            if !playing && !starting {
                signal.wait(&mut woken, IDLE_WAIT);
            } else {
                signal.wait(&mut woken, Duration::from_millis(20));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Progressive fetch thread
// ---------------------------------------------------------------------------

fn run_fetch(
    shared: Arc<Shared>,
    tracks: Tracks,
    signal: Arc<Signal>,
    request: Request,
    fetcher: Arc<dyn Fetcher>,
    video: bool,
) {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        fetch_loop(&shared, &tracks, &signal, request, fetcher, video)
    }));
    match result {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            let code = if !shared.metadata_ready.load(Ordering::Acquire) {
                // The resource never became a playable one.
                MediaErrorCode::SrcNotSupported
            } else if matches!(error, lumen_common::Error::Decode(_)) {
                MediaErrorCode::Decode
            } else {
                MediaErrorCode::Network
            };
            shared.fail(code, error.to_string());
        }
        Err(_) => shared.fail(MediaErrorCode::Decode, "fetch thread panicked".to_owned()),
    }
}

/// Which video and audio track of a file to play: the first one of each kind.
/// As in Chrome, a track of an unknown codec is as good as absent, but a known
/// video codec that does not decode here fails the whole file.
fn choose<'a>(
    codecs: impl Iterator<Item = Option<&'a Codec>>,
    video: bool,
) -> lumen_common::Result<[Option<usize>; 2]> {
    let mut chosen = [None; 2];
    let mut decodes = true;
    for (index, codec) in codecs.enumerate() {
        let Some(codec) = codec else {
            continue;
        };
        let is_video = codec.kind() == Kind::Video;
        let slot = &mut chosen[usize::from(!is_video)];
        if slot.is_none() {
            *slot = Some(index);
            decodes &= !(is_video && video) || video_available(codec);
        }
    }
    if !decodes {
        return Err(lumen_common::Error::Decode(NO_DECODER.to_owned()));
    }
    // An `<audio>` element has no use for the pictures.
    if !video && chosen[1].is_some() {
        chosen[0] = None;
    }
    if chosen == [None; 2] {
        return Err(lumen_common::Error::Decode(
            "no supported tracks".to_owned(),
        ));
    }
    Ok(chosen)
}

fn fetch_loop(
    shared: &Arc<Shared>,
    tracks: &Tracks,
    signal: &Arc<Signal>,
    request: Request,
    fetcher: Arc<dyn Fetcher>,
    video: bool,
) -> lumen_common::Result<()> {
    let mut woken = 0;
    let whole = (request.clone(), fetcher.clone());
    let mut loader = RangeLoader::new(request, fetcher, shared.surface.shared().clone(), {
        let shared = shared.clone();
        move || shared.read_in_vain()
    });
    // Sniff the container before looking for MP4 boxes: a WebM file starts
    // with the EBML magic (`1A 45 DF A3`).
    let magic = loader.read(0, 4)?;
    if magic.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        return fetch_webm(shared, tracks, signal, loader, video);
    }
    if magic == b"#EXT" || magic == b"\xef\xbb\xbf#" {
        drop(loader);
        return hls::fetch(shared, tracks, signal, whole.0, whole.1, video);
    }
    if let Some(file) = crate::audio::open(&mut loader)? {
        return fetch_audio(shared, tracks, signal, loader, file);
    }
    let (moov_offset, moov_len) = find_moov(&mut loader)?;
    if moov_len > MAX_MOOV {
        return Err(lumen_common::Error::TooLarge);
    }
    let moov_bytes = loader.read(moov_offset, moov_len as usize)?;
    let mut movie = mp4::moov::parse_moov_payload(&moov_bytes)
        .map_err(|e| lumen_common::Error::Decode(format!("MP4 moov: {e}")))?;
    let chosen = choose(movie.tracks.iter().map(|t| t.codec.as_ref()), video)?;
    let mut index = 0;
    movie.tracks.retain(|_| {
        index += 1;
        chosen.contains(&Some(index - 1))
    });

    if !movie.pssh.is_empty() {
        let pssh = std::mem::take(&mut movie.pssh);
        shared.push_event(PlayerEvent::Encrypted("cenc", pssh));
    }
    for track in &mut movie.tracks {
        let encrypted = track.crypt.as_ref().is_some_and(|c| c.encrypted());
        shared.encrypted.fetch_or(encrypted, Ordering::AcqRel);
        if let Some(table) = &mut track.crypts
            && let Some((start, len)) = table.outside()
            && len <= MAX_AUX
        {
            table.load(start, loader.read(start, len as usize)?);
        }
    }

    // Publish metadata before samples start flowing.
    if let Some(video) = movie.video_track() {
        let (width, height) = video.display_size();
        if width > 0 && height > 0 {
            shared.has_video.store(true, Ordering::Release);
            shared.set_video_size(width, height);
            shared.push_event(PlayerEvent::VideoSize(width, height));
        }
    }
    let has_audio = movie.audio_track().is_some();
    shared.has_audio.store(has_audio, Ordering::Release);
    if has_audio {
        shared.audio_done.store(false, Ordering::Release);
    }
    let fragmented = movie.fragmented && movie.tracks.iter().all(|t| t.samples.is_empty());
    let moov = fragmented.then(|| {
        let size = (moov_len as u32 + 8).to_be_bytes();
        [&size[..], b"moov", &moov_bytes].concat()
    });
    let duration = match &moov {
        Some(moov) if movie.duration <= 0.0 => {
            fragments_end(&mut loader, moov, moov_offset + moov_len)?.unwrap_or(f64::INFINITY)
        }
        _ => movie.duration,
    };
    shared.set_duration(duration);
    shared.push_event(PlayerEvent::Duration(duration));
    shared.metadata_ready.store(true, Ordering::Release);
    shared.advance_ready(ReadyState::HaveMetadata, shared.seek_generation());
    shared.sync_controls();
    shared.wake();

    // One track buffer per demuxed track.
    struct Cursor {
        track: mp4::Track,
        next: usize,
    }
    let mut cursors: Vec<Cursor> = Vec::new();
    let mut ids = Vec::new();
    {
        let mut slots = tracks.lock().unwrap_or_else(|e| e.into_inner());
        for track in movie.tracks {
            ids.push(track.id);
            let quota = if track.kind == Kind::Video {
                VIDEO_QUOTA
            } else {
                AUDIO_QUOTA
            };
            let mut buffer = TrackBuffer {
                generation: Some(0),
                ..TrackBuffer::new(track.kind, quota)
            };
            buffer.codec = track.codec.clone();
            slots.push(TrackSlot {
                kind: track.kind,
                codec: track.codec.clone().map(Arc::new),
                turn: track.turn,
                buffer: buffer.into(),
            });
            cursors.push(Cursor { track, next: 0 });
        }
    }
    if !has_audio {
        shared.audio_done.store(true, Ordering::Release);
    }
    if let Some(moov) = moov {
        let first = moov_offset + moov_len;
        return fetch_fragments(shared, tracks, signal, loader, &moov, first, &ids);
    }

    let mut loaded = false;
    let mut last_progress = 0u64;
    let mut seen_seek = 0;
    shared.read_for(seen_seek);
    loop {
        if shared.stop() {
            return Ok(());
        }
        let generation = shared.seek_generation();
        if generation != seen_seek {
            seen_seek = generation;
            shared.read_for(generation);
            let target = shared.seek_target();
            if keep(
                &mut tracks.lock().unwrap_or_else(|e| e.into_inner()),
                generation,
                target,
            ) {
                signal.notify();
                continue;
            }
            // Played samples left the buffers: restart each track at its sync
            // sample at or before the target and refetch from there (a
            // backward seek or `loop` restart sat at 0:00 forever).
            for cursor in &mut cursors {
                let video = cursor.track.kind == Kind::Video;
                let mut start = 0;
                for (i, sample) in cursor.track.samples.iter().enumerate() {
                    if cursor.track.sample_time(sample).0 > target + 1e-3 {
                        break;
                    }
                    if !video || sample.keyframe {
                        start = i;
                    }
                }
                cursor.next = start;
            }
            let mut slots = tracks.lock().unwrap_or_else(|e| e.into_inner());
            for slot in slots.iter_mut() {
                let quota = if slot.kind == Kind::Video {
                    VIDEO_QUOTA
                } else {
                    AUDIO_QUOTA
                };
                let codec = slot.buffer.file().codec.take();
                slot.buffer = Buffer::File(TrackBuffer {
                    generation: Some(generation),
                    ..TrackBuffer::new(slot.kind, quota)
                });
                slot.buffer.file().codec = codec;
                slot.buffer.file().playhead = target;
            }
            drop(slots);
            if loaded {
                loaded = false;
                shared.loading.store(true, Ordering::Release);
            }
            signal.notify();
        }
        if loaded {
            loader.rest();
            signal.wait(&mut woken, IDLE_WAIT);
            continue;
        }

        // Pick the track with the earliest next sample.
        let mut pick: Option<(usize, usize)> = None;
        let mut min_offset = u64::MAX;
        for (index, cursor) in cursors.iter().enumerate() {
            if cursor.next < cursor.track.samples.len() {
                let sample = &cursor.track.samples[cursor.next];
                min_offset = min_offset.min(sample.offset);
                let dts = cursor.track.sample_time(sample).0;
                let better = match pick {
                    Some((best, best_index)) => {
                        let best_dts = cursors[best]
                            .track
                            .sample_time(&cursors[best].track.samples[best_index])
                            .0;
                        dts < best_dts
                    }
                    None => true,
                };
                if better {
                    pick = Some((index, cursor.next));
                }
            }
        }
        let Some((track_index, sample_index)) = pick else {
            // Everything fetched.
            let mut slots = tracks.lock().unwrap_or_else(|e| e.into_inner());
            for slot in slots.iter_mut() {
                slot.buffer.set_eos();
            }
            drop(slots);
            loaded = true;
            shared.loading.store(false, Ordering::Release);
            shared.push_event(PlayerEvent::Loaded);
            shared.wake();
            continue;
        };

        // Bound the coded-sample buffers (the fetch thread waits here).
        let full = if cursors[track_index].track.kind == Kind::Video {
            shared.video_read_enough(tracks)
        } else {
            let slots = tracks.lock().unwrap_or_else(|e| e.into_inner());
            let audio = slots.iter().find(|s| s.kind == Kind::Audio);
            audio.is_some_and(
                |s| matches!(&s.buffer, Buffer::File(b) if b.bytes >= AUDIO_FETCH_AHEAD),
            )
        };
        if full {
            loader.rest();
            signal.wait(&mut woken, FULL_WAIT);
            continue;
        }

        let entry = cursors[track_index].track.samples[sample_index];
        let (dts, pts) = cursors[track_index].track.sample_time(&entry);
        let dur = cursors[track_index]
            .track
            .sample_duration_seconds(sample_index);
        if entry.size > MAX_SAMPLE {
            return Err(lumen_common::Error::Decode(
                "MP4 sample too large".to_owned(),
            ));
        }
        let crypt = match &cursors[track_index].track.crypts {
            Some(table) => read!(shared, sample_crypt(table, sample_index, &mut loader)),
            None => None,
        };
        let data = read!(shared, loader.read(entry.offset, entry.size as usize));
        if data.len() != entry.size as usize {
            return Err(lumen_common::Error::Network(
                "short read from media range".to_owned(),
            ));
        }
        let sample = crate::track_buffer::Sample {
            dts,
            pts,
            dur,
            keyframe: entry.keyframe,
            data,
            codec: None,
            span: None,
            crypt,
            alpha: None,
        };
        {
            let mut slots = tracks.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(slot) = slots
                .iter_mut()
                .find(|s| s.kind == cursors[track_index].track.kind)
            {
                let buffer = slot.buffer.file();
                shared.advance(buffer);
                buffer
                    .insert([sample])
                    .map_err(|_| lumen_common::Error::Other("media buffer quota".to_owned()))?;
                buffer.evict_older();
            }
        }
        cursors[track_index].next += 1;
        // Drop network chunks that no remaining sample needs.
        if min_offset != u64::MAX {
            loader.drop_before(min_offset);
        }
        let fetched = loader.fetched_bytes();
        if fetched.saturating_sub(last_progress) >= 1 << 20 {
            last_progress = fetched;
            shared.push_event(PlayerEvent::Progress);
        }
        signal.notify();
    }
}

/// What a reading loop waited for; the loop starts again when it was for a
/// position that is not wanted any more.
macro_rules! read {
    ($shared:expr, $result:expr) => {
        match $result {
            Err(lumen_common::Error::Cancelled) if !$shared.stop() => continue,
            result => result?,
        }
    };
}
use read;

/// Auxiliary encryption data of a file read at once.
const MAX_AUX: u64 = 8 << 20;

/// How sample `index` of a file is encrypted.
fn sample_crypt(
    table: &mp4::crypt::CryptTable,
    index: usize,
    loader: &mut RangeLoader,
) -> lumen_common::Result<Option<Arc<crate::crypt::Crypt>>> {
    use mp4::crypt::{Look, with_aux};
    let bad = |e: String| lumen_common::Error::Decode(format!("MP4 encryption: {e}"));
    let crypt = match table.look(index).map_err(bad)? {
        Look::Clear => return Ok(None),
        Look::Known(crypt) => crypt,
        Look::Aux {
            protection,
            at,
            len,
        } => with_aux(protection, &loader.read(at, len)?).map_err(bad)?,
    };
    Ok(Some(Arc::new(crypt)))
}

/// A file of fragments that does not say how long it is is looked at for
/// that: in its index, or from fragment to fragment. That is all of a file no
/// longer than this (bytes)…
const LOOK_THROUGH: u64 = 8 << 20;
/// …and this many boxes of a longer one, where each costs a request.
const LOOK_AT: usize = 128;

/// Where the fragments from `first` on end (seconds), as Chromium finds out
/// before it plays.
fn fragments_end(
    loader: &mut RangeLoader,
    moov: &[u8],
    first: u64,
) -> lumen_common::Result<Option<f64>> {
    let init = mp4::SegmentParser::new().append(moov).ok();
    let (Some(init), Some(total)) = (init.and_then(|a| a.init), loader.total()?) else {
        return Ok(None);
    };
    // The last box says how long the index is.
    let tail = loader.read(total.saturating_sub(16).max(first), 16)?;
    let mut place = None;
    if let Some(size) = tail.strip_prefix(b"\0\0\0\x10mfro\0\0\0\0")
        && let Ok(size) = size.try_into().map(u32::from_be_bytes)
        && u64::from(size) <= MAX_MOOV.min(total - first)
    {
        let index = loader.read(total - u64::from(size), size as usize)?;
        place = mp4::fragment::last_indexed(&index).filter(|at| (first..total).contains(at));
    }
    let short = total <= LOOK_THROUGH;
    if place.is_none() && !short && !loader.jumps() {
        return Ok(None);
    }
    let mut place = place.unwrap_or(first);
    let mut next = std::collections::HashMap::new();
    let mut end = None::<f64>;
    let mut looked = 0;
    while let Some(header) = mp4::boxes::read_header(&loader.read(place, 16)?, 0) {
        looked += 1;
        if looked > LOOK_AT && !short {
            return Ok(None);
        }
        if &header.kind == b"sidx" && header.size <= MAX_MOOV {
            let index = loader.read(place, header.size as usize)?;
            if let Some((end, rest)) = mp4::fragment::indexed_end(&index)
                && place + header.size + rest == total
            {
                return Ok(Some(end));
            }
        }
        if &header.kind == b"moof" && header.size <= MAX_MOOV {
            let moof = loader.read(place, header.size as usize)?;
            let ends = mp4::fragment::end_time(&moof, &init, &mut next);
            end = end.into_iter().chain(ends).reduce(f64::max);
        }
        place = place.saturating_add(header.size);
    }
    Ok(end.filter(|&end| end > 0.0))
}

/// So much of a fragment's media is read before its samples go on.
const FRAGMENT_PIECE: u64 = 256 << 10;

/// Progressive fragmented MP4: stream the `moof`/`mdat` pairs behind the
/// `moov` box through the bounded range loader into the track buffers. Seeks
/// walk the fragments' headers up to the target (each found one is
/// remembered). Only the tracks with these `ids` are played.
fn fetch_fragments(
    shared: &Arc<Shared>,
    tracks: &Tracks,
    signal: &Arc<Signal>,
    mut loader: RangeLoader,
    moov: &[u8],
    first: u64,
    ids: &[u32],
) -> lumen_common::Result<()> {
    let bad = |what: &str| lumen_common::Error::Decode(format!("fragmented MP4: {what}"));
    let mut parser = mp4::SegmentParser::new();
    let init = parser
        .append(moov)
        .ok()
        .and_then(|a| a.init)
        .ok_or_else(|| bad("moov"))?;
    parser.jump(first);
    let mut woken = 0;
    let mut cursor = first;
    // Fragment time → offset, in file order.
    let mut index: Vec<(f64, u64)> = Vec::new();
    // Skip fragments until the one with this time.
    let mut target: Option<f64> = None;
    let mut seen_seek = 0;
    let mut at_end = false;
    let mut last_progress = 0;
    shared.read_for(seen_seek);
    'boxes: loop {
        if shared.stop() {
            return Ok(());
        }
        let generation = shared.seek_generation();
        if generation != seen_seek {
            seen_seek = generation;
            shared.read_for(generation);
            let time = shared.seek_target();
            if keep(
                &mut tracks.lock().unwrap_or_else(|e| e.into_inner()),
                generation,
                time,
            ) {
                signal.notify();
                continue;
            }
            target = Some(time);
            at_end = false;
            let known = index.iter().rfind(|(t, _)| *t <= time + 1e-3);
            cursor = known.map_or(first, |&(_, offset)| offset);
            let mut slots = tracks.lock().unwrap_or_else(|e| e.into_inner());
            for slot in slots.iter_mut() {
                let quota = if slot.kind == Kind::Video {
                    VIDEO_QUOTA
                } else {
                    AUDIO_QUOTA
                };
                slot.buffer = Buffer::File(TrackBuffer {
                    generation: Some(generation),
                    ..TrackBuffer::new(slot.kind, quota)
                });
                slot.buffer.file().playhead = time;
            }
        }
        if at_end {
            loader.rest();
            signal.wait(&mut woken, IDLE_WAIT);
            continue;
        }
        let full = {
            shared.video_read_enough(tracks) || {
                let slots = tracks.lock().unwrap_or_else(|e| e.into_inner());
                let audio = slots.iter().find(|s| s.kind == Kind::Audio);
                audio.is_some_and(
                    |s| matches!(&s.buffer, Buffer::File(b) if b.bytes >= AUDIO_FETCH_AHEAD),
                )
            }
        };
        if full {
            loader.rest();
            signal.wait(&mut woken, FULL_WAIT);
            continue;
        }

        let head = read!(shared, loader.read(cursor, 16));
        let header = mp4::boxes::read_header(&head, 0);
        let end = header.map_or(cursor, |h| cursor + h.size);
        let Some(header) = header else {
            if let Some(start) = target.take()
                && let Some(&(_, offset)) = index.iter().rfind(|(t, _)| *t <= start + 1e-3)
                && head.is_empty()
            {
                // The target lies in the last fragment.
                cursor = offset;
                parser.jump(cursor);
                continue;
            }
            finish_fetch(shared, tracks);
            at_end = true;
            continue;
        };
        match &header.kind {
            b"moof" if header.size <= MAX_MOOV => {
                let moof = read!(shared, loader.read(cursor, header.size as usize));
                let times = mp4::fragment::times(&moof, &init);
                let start = times.map(|(start, _)| start);
                if let Some(start) = start
                    && index.last().is_none_or(|&(_, last)| cursor > last)
                {
                    index.push((start, cursor));
                }
                if let Some(time) = target
                    && times.is_some_and(|(start, end)| (start..end).contains(&time))
                {
                    // It is this one. (The next one may be long in coming.)
                    target = None;
                    parser.jump(cursor);
                }
                if let Some(time) = target {
                    if start.is_none_or(|s| s <= time + 1e-3) {
                        cursor = end;
                        continue;
                    }
                    // One too far: back to the fragment with the target.
                    target = None;
                    let place = index.iter().rfind(|(t, _)| *t <= time + 1e-3);
                    cursor = place.map_or(first, |&(_, offset)| offset);
                    parser.jump(cursor);
                    continue;
                }
                let parsed = parser.append(&moof).map_err(|e| bad(&e))?;
                for (kind, data) in parsed.init_data {
                    shared.push_event(PlayerEvent::Encrypted(kind, data));
                    shared.wake();
                }
            }
            b"mdat" if target.is_none() => {
                if header.size > MAX_MOOV {
                    return Err(lumen_common::Error::TooLarge);
                }
                // (Samples play as they arrive: a fragment may take seconds.)
                let mut at = cursor;
                while at < end {
                    if shared.stop() {
                        return Ok(());
                    }
                    let generation = shared.seek_generation();
                    if generation != seen_seek {
                        let time = shared.seek_target();
                        let mut slots = tracks.lock().unwrap_or_else(|e| e.into_inner());
                        if !keep(&mut slots, generation, time) {
                            forget(&mut slots);
                            continue 'boxes;
                        }
                        // (In the middle of the fragment.)
                        seen_seek = generation;
                        shared.read_for(generation);
                    }
                    let piece = (end - at).min(FRAGMENT_PIECE) as usize;
                    let bytes = read!(shared, loader.read(at, piece));
                    if bytes.is_empty() {
                        break;
                    }
                    at += bytes.len() as u64;
                    let parsed = parser.append(&bytes).map_err(|e| bad(&e))?;
                    let mut slots = tracks.lock().unwrap_or_else(|e| e.into_inner());
                    for sample in parsed.samples {
                        let track = init.tracks.iter().find(|t| t.id == sample.track_id);
                        let kind = track.filter(|t| ids.contains(&t.id));
                        let Some(slot) = slots
                            .iter_mut()
                            .find(|s| kind.is_some_and(|t| t.kind == s.kind))
                        else {
                            continue;
                        };
                        let buffer = slot.buffer.file();
                        shared.advance(buffer);
                        buffer
                            .insert([crate::track_buffer::Sample {
                                dts: sample.dts,
                                pts: sample.pts,
                                dur: sample.dur,
                                keyframe: sample.keyframe,
                                data: sample.data,
                                codec: None,
                                span: None,
                                crypt: sample.crypt,
                                alpha: sample.alpha,
                            }])
                            .map_err(|_| {
                                lumen_common::Error::Other("media buffer quota".to_owned())
                            })?;
                        buffer.evict_older();
                    }
                    drop(slots);
                    signal.notify();
                }
            }
            // `sidx`, `styp`, `mfra`, …
            _ => parser.jump(end),
        }
        cursor = end;
        loader.drop_before(cursor);
        let fetched = loader.fetched_bytes();
        if fetched.saturating_sub(last_progress) >= 1 << 20 {
            last_progress = fetched;
            shared.push_event(PlayerEvent::Progress);
        }
        signal.notify();
    }
}

/// Progressive WebM: scan the header, then stream clusters through the
/// bounded range loader into the track buffers. Seeks reposition the cluster
/// cursor (via cues and the cluster index built while reading).
fn fetch_webm(
    shared: &Arc<Shared>,
    tracks: &Tracks,
    signal: &Arc<Signal>,
    mut loader: RangeLoader,
    video: bool,
) -> lumen_common::Result<()> {
    let mut woken = 0;
    let total = loader.total()?;
    // The EBML header + Info/Tracks/SeekHead/Cues usually fit in a few KiB;
    // grow the prefix read only while a header element is still incomplete.
    let mut prefix = 64usize << 10;
    let scan = loop {
        let data = loader.read(0, prefix)?;
        let scan = crate::webm::scan(&data)
            .map_err(|e| lumen_common::Error::Decode(format!("WebM header: {e}")))?;
        if scan.first_cluster.is_some() {
            break scan;
        }
        let at_eof = total.is_some_and(|total| data.len() as u64 >= total) || data.len() < prefix;
        if at_eof || prefix >= 4 << 20 {
            break scan;
        }
        prefix *= 2;
    };
    let header = &scan.header;
    // Cues usually sit at the end: read the SeekHead's pointer once.
    let mut cues = scan.cues.clone();
    if let Some(seek) = scan
        .seeks
        .iter()
        .find(|seek| seek.id == crate::webm::ID_CUES)
    {
        let position = scan.segment_start.saturating_add(seek.position);
        if total.is_none_or(|total| position < total)
            && let Ok(data) = loader.read(position, 1 << 20)
            && let Some(element) = crate::webm::ebml::read_element(&data, 0)
            && element.id == crate::webm::ID_CUES
            && let Some(size) = element.size
        {
            let start = element.header;
            let end = start + size as usize;
            if size <= 1 << 20 && end <= data.len() {
                crate::webm::parse_cues(&data[start..end], header, scan.segment_start, &mut cues);
            }
        }
    }
    if header.tracks.is_empty() {
        return Err(lumen_common::Error::Decode("WebM has no tracks".to_owned()));
    }
    let codecs: Vec<Option<Codec>> = header
        .tracks
        .iter()
        .map(|track| {
            let shown = track.kind != Kind::Video || (track.width > 0 && track.height > 0);
            shown.then(|| track.codec()).flatten()
        })
        .collect();
    let [video_track, audio_track] = choose(codecs.iter().map(Option::as_ref), video)?
        .map(|index| index.map(|index| &header.tracks[index]));

    for track in [audio_track, video_track].into_iter().flatten() {
        if let Some(id) = &track.key_id {
            shared.encrypted.store(true, Ordering::Release);
            shared.push_event(PlayerEvent::Encrypted("webm", id.to_vec()));
        }
    }
    if let Some(track) = video_track {
        let (width, height) = track.display_size();
        shared.has_video.store(true, Ordering::Release);
        shared.set_video_size(width.max(1), height.max(1));
        shared.push_event(PlayerEvent::VideoSize(width.max(1), height.max(1)));
    }
    shared
        .has_audio
        .store(audio_track.is_some(), Ordering::Release);
    if audio_track.is_some() {
        shared.audio_done.store(false, Ordering::Release);
    } else {
        shared.audio_done.store(true, Ordering::Release);
    }
    let start = WebmPlace {
        offset: scan.first_cluster.unwrap_or(scan.segment_start),
        cluster: None,
    };
    let stated = header.duration.filter(|d| d.is_finite() && *d > 0.0);
    let duration = match stated {
        Some(duration) => Some(duration),
        None => short_webm_end(&mut loader, header, start)?,
    };
    match duration {
        Some(duration) => {
            shared.set_duration(duration);
            shared.push_event(PlayerEvent::Duration(duration));
        }
        // A live recording: it does not say how long it is.
        None => shared.push_event(PlayerEvent::Duration(f64::INFINITY)),
    }
    shared.metadata_ready.store(true, Ordering::Release);
    shared.advance_ready(ReadyState::HaveMetadata, shared.seek_generation());
    shared.sync_controls();
    shared.wake();

    {
        let mut slots = tracks.lock().unwrap_or_else(|e| e.into_inner());
        for track in [video_track, audio_track].into_iter().flatten() {
            let quota = if track.kind == Kind::Video {
                VIDEO_QUOTA
            } else {
                AUDIO_QUOTA
            };
            let mut buffer = TrackBuffer {
                generation: Some(0),
                ..TrackBuffer::new(track.kind, quota)
            };
            buffer.codec = track.codec();
            slots.push(TrackSlot {
                kind: track.kind,
                codec: track.codec().map(Arc::new),
                turn: track.turn,
                buffer: buffer.into(),
            });
        }
    }

    let video_number = video_track.map(|track| track.number);
    let audio_number = audio_track.map(|track| track.number);
    let mut place = start;
    // Time → where to read from, built while reading (bounded).
    let mut index: Vec<(f64, WebmPlace)> = Vec::new();
    // The end of what was read, for a file that does not state its duration.
    let mut end_time = 0.0f64;
    let mut endless = duration.is_none();
    let mut seen_seek = 0;
    let mut video_floor = 0.0f64;
    let mut audio_floor = 0.0f64;
    let mut at_end = false;
    let mut last_progress = 0u64;

    shared.read_for(seen_seek);
    loop {
        if shared.stop() {
            return Ok(());
        }
        let generation = shared.seek_generation();
        if generation != seen_seek {
            seen_seek = generation;
            shared.read_for(generation);
            let target = shared.seek_target();
            if keep(
                &mut tracks.lock().unwrap_or_else(|e| e.into_inner()),
                generation,
                target,
            ) {
                signal.notify();
                continue;
            }
            at_end = false;
            video_floor = (target - 2.0).max(0.0);
            audio_floor = target;
            // Nearest cluster at or before the target (index, then cues).
            let from_index = index
                .iter()
                .rev()
                .find(|(time, _)| *time <= video_floor)
                .copied();
            let from_cues = cues
                .iter()
                .rev()
                .find(|cue| cue.time <= target + 0.5)
                .map(|cue| {
                    let offset = cue.cluster.max(start.offset);
                    let cluster = None;
                    (cue.time, WebmPlace { offset, cluster })
                });
            let selected = match (from_index, from_cues) {
                (Some(a), Some(b)) => {
                    if a.0 >= b.0 {
                        a
                    } else {
                        b
                    }
                }
                (Some(a), None) => a,
                (None, Some(b)) => b,
                (None, None) => (0.0, start),
            };
            place = selected.1;
            // Keep the keyframe the cue/index points at, even when the GOP is
            // longer than the preroll window; the decoder drops frames until
            // the seek target.
            video_floor = video_floor.min(selected.0 - 0.05).max(0.0);
            // Drop the old position's coded frames so insertion stays in
            // decode order from the new cluster.
            let mut slots = tracks.lock().unwrap_or_else(|e| e.into_inner());
            for slot in slots.iter_mut() {
                let quota = if slot.kind == Kind::Video {
                    VIDEO_QUOTA
                } else {
                    AUDIO_QUOTA
                };
                slot.buffer = Buffer::File(TrackBuffer {
                    generation: Some(generation),
                    ..TrackBuffer::new(slot.kind, quota)
                });
                slot.buffer.file().playhead = target;
            }
        }
        if at_end && endless && learns_end(shared, end_time) {
            endless = false;
        }
        if at_end {
            loader.rest();
            signal.wait(&mut woken, IDLE_WAIT);
            continue;
        }

        // Bounded coded-frame buffers (the fetch thread waits here).
        let full = shared.video_read_enough(tracks) || {
            let slots = tracks.lock().unwrap_or_else(|e| e.into_inner());
            let audio = slots.iter().find(|s| s.kind == Kind::Audio);
            audio.is_some_and(
                |s| matches!(&s.buffer, Buffer::File(b) if b.bytes >= AUDIO_FETCH_AHEAD),
            )
        };
        if full {
            loader.rest();
            signal.wait(&mut woken, FULL_WAIT);
            continue;
        }

        let step = read!(shared, read_webm(&mut loader, header, video_number, place));
        let first = step.frames.iter().find(|frame| match video_number {
            Some(number) => frame.track == number,
            None => audio_number == Some(frame.track),
        });
        // (Where a seek can start again.)
        let start = first.filter(|frame| frame.keyframe).map(|frame| frame.time);
        for frame in &step.frames {
            end_time = end_time.max(frame.time + frame.duration);
        }

        let mut quota_hit = false;
        {
            let mut slots = tracks.lock().unwrap_or_else(|e| e.into_inner());
            for frame in step.frames {
                if let Some(track) = header.track(frame.track) {
                    // Frames of tracks without a decoder or without a
                    // selected track slot are skipped.
                    let selected = match track.kind {
                        Kind::Video => video_number == Some(track.number),
                        Kind::Audio => audio_number == Some(track.number),
                    };
                    if !selected {
                        continue;
                    }
                    let floor = if track.kind == Kind::Video {
                        video_floor
                    } else {
                        audio_floor
                    };
                    if frame.time + frame.duration.max(0.0) <= floor {
                        continue;
                    }
                    if let Some(slot) = slots.iter_mut().find(|slot| slot.kind == track.kind) {
                        let buffer = slot.buffer.file();
                        shared.advance(buffer);
                        let sample = crate::track_buffer::Sample {
                            dts: frame.time,
                            pts: frame.time,
                            dur: frame.duration,
                            keyframe: frame.keyframe,
                            data: frame.data,
                            codec: None,
                            span: None,
                            crypt: frame.crypt,
                            alpha: frame.alpha,
                        };
                        if buffer.insert([sample]).is_err() {
                            // Buffer quota: keep the fetch ahead bounded
                            // and retry this cluster after the decoder
                            // catches up.
                            quota_hit = true;
                            break;
                        }
                    }
                }
            }
        }
        if quota_hit {
            loader.rest();
            signal.wait(&mut woken, IDLE_WAIT);
            continue;
        }
        if let Some(time) = start.filter(|&t| index.last().is_none_or(|&(last, _)| last < t)) {
            index.push((time, place));
            if index.len() > 100_000 {
                index.drain(..index.len() - 100_000);
            }
        }
        place = step.next;
        loader.drop_before(place.offset.saturating_sub(1 << 20));
        let fetched = loader.fetched_bytes();
        if fetched.saturating_sub(last_progress) >= 1 << 20 {
            last_progress = fetched;
            shared.push_event(PlayerEvent::Progress);
        }
        signal.notify();
        if step.end {
            // (Before the player finds that a seek beyond the end is done.)
            if endless && learns_end(shared, end_time) {
                endless = false;
            }
            finish_fetch(shared, tracks);
            at_end = true;
        }
    }
}

/// A file that did not state its duration was read to its `end`. Chromium finds
/// that as it plays or seeks, not before. Whether it is known now.
fn learns_end(shared: &Shared, end: f64) -> bool {
    let known = end > 0.0 && (shared.seek_generation() != 0 || shared.playing());
    if known {
        shared.set_duration(end);
        shared.push_event(PlayerEvent::Duration(end));
        shared.sync_controls();
        shared.wake();
    }
    known
}

/// A position in a WebM file.
#[derive(Clone, Copy, Debug)]
struct WebmPlace {
    offset: u64,
    /// Between the elements of a cluster of unknown size: its time.
    cluster: Option<i64>,
}

struct WebmStep {
    frames: Vec<crate::webm::BlockFrame>,
    next: WebmPlace,
    /// Nothing follows.
    end: bool,
}

/// Bytes read at once of a cluster of unknown size. (A recorder may write all
/// of an hour into one.)
const WEBM_PIECE: u64 = 256 << 10;

/// Read the element at `at`: the frames of a cluster, or, if nobody knows how
/// long that is, of its next piece, which ends before a keyframe of the track
/// `video`.
fn read_webm(
    loader: &mut RangeLoader,
    header: &crate::webm::Header,
    video: Option<u64>,
    at: WebmPlace,
) -> lumen_common::Result<WebmStep> {
    use crate::webm::{ID_CLUSTER, MAX_ELEMENT, ebml::read_element, ends_cluster};
    let invalid = |what: String| lumen_common::Error::Decode(what);
    let element_at = |loader: &mut RangeLoader, offset: u64| {
        let head = loader.read(offset, 16)?;
        if head.len() < 2 {
            return Ok(None);
        }
        match read_element(&head, 0) {
            Some(element) => Ok(Some((element, head))),
            // (Cut off in the middle of a header.)
            None if head.len() < 12 => Ok(None),
            None => Err(invalid("invalid WebM element header".to_owned())),
        }
    };
    let step = |offset: u64, cluster: Option<i64>| WebmStep {
        frames: Vec::new(),
        next: WebmPlace { offset, cluster },
        end: false,
    };
    let Some(mut time) = at.cluster else {
        let Some((element, _)) = element_at(loader, at.offset)? else {
            return Ok(WebmStep {
                end: true,
                ..step(at.offset, None)
            });
        };
        let start = at.offset + element.header as u64;
        let cluster = element.id == ID_CLUSTER;
        return match element.size {
            None if cluster => Ok(step(start, Some(0))),
            Some(size) if size > MAX_ELEMENT && cluster => {
                Err(invalid("WebM cluster too large".to_owned()))
            }
            Some(size) if cluster => {
                let payload = loader.read(start, size as usize)?;
                let mut out = step(start + size, None);
                out.end = payload.len() < size as usize;
                crate::webm::parse_cluster(&payload, header, &mut out.frames);
                Ok(out)
            }
            // Metadata (Cues at the end, Tags, …).
            Some(size) if size <= MAX_ELEMENT => Ok(step(start + size, None)),
            _ => Err(invalid(format!(
                "unexpected WebM element 0x{:X} at {}",
                element.id, at.offset
            ))),
        };
    };
    let mut end = at.offset;
    let mut closed = false;
    while end < at.offset + WEBM_PIECE {
        let Some((element, head)) = element_at(loader, end)? else {
            break;
        };
        if ends_cluster(element.id) {
            closed = true;
            break;
        }
        let size = element.size.filter(|&size| size <= MAX_ELEMENT);
        let size = size.ok_or_else(|| {
            invalid(format!(
                "unexpected WebM element 0x{:X} at {end}",
                element.id
            ))
        })?;
        if end > at.offset && video.is_some_and(|n| crate::webm::starts_keyframe(&head, n)) {
            break;
        }
        end += element.header as u64 + size;
    }
    if end == at.offset {
        return Ok(WebmStep {
            end: !closed,
            ..step(end, None)
        });
    }
    let payload = loader.read(at.offset, (end - at.offset) as usize)?;
    let mut frames = Vec::new();
    crate::webm::parse_piece(&payload, &mut time, header, &mut frames);
    Ok(WebmStep {
        frames,
        next: WebmPlace {
            offset: end,
            cluster: (!closed).then_some(time),
        },
        end: (payload.len() as u64) < end - at.offset,
    })
}

/// How long a recording is that does not say so, if it is so short that
/// Chromium knows when it has read the start.
fn short_webm_end(
    loader: &mut RangeLoader,
    header: &crate::webm::Header,
    mut place: WebmPlace,
) -> lumen_common::Result<Option<f64>> {
    let mut end = 0.0f64;
    while end <= 5.0 && place.offset < 5_000_000 {
        let step = read_webm(loader, header, None, place)?;
        for frame in &step.frames {
            end = end.max(frame.time + frame.duration);
        }
        if step.end {
            return Ok((0.0 < end && end <= 5.0).then_some(end));
        }
        place = step.next;
    }
    Ok(None)
}

/// Progressive Ogg, FLAC, WAV, MP3 and ADTS: stream the demuxer's samples into the audio
/// buffer. A seek repositions the demuxer.
fn fetch_audio(
    shared: &Arc<Shared>,
    tracks: &Tracks,
    signal: &Arc<Signal>,
    mut loader: RangeLoader,
    mut file: Box<dyn crate::audio::Demuxer>,
) -> lumen_common::Result<()> {
    let mut woken = 0;
    shared.has_audio.store(true, Ordering::Release);
    shared.audio_done.store(false, Ordering::Release);
    // `play()` may have come before the file.
    shared.begin_audio_wait(shared.playing());
    let set_duration = |seconds: f64| {
        shared.set_duration(seconds);
        shared.push_event(PlayerEvent::Duration(seconds));
    };
    set_duration(file.duration().unwrap_or(f64::INFINITY));
    shared
        .media_start_us
        .store(secs_to_us(file.start()), Ordering::Release);
    tracks
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(TrackSlot {
            kind: Kind::Audio,
            codec: Some(file.codec()),
            turn: Turn::default(),
            buffer: Buffer::File(TrackBuffer {
                generation: Some(0),
                ..TrackBuffer::new(Kind::Audio, AUDIO_QUOTA)
            }),
        });
    shared.metadata_ready.store(true, Ordering::Release);
    shared.advance_ready(ReadyState::HaveMetadata, shared.seek_generation());
    shared.sync_controls();
    shared.wake();

    let mut at_end = false;
    let mut last_progress = 0u64;
    let mut seen_seek = 0;
    shared.read_for(seen_seek);
    loop {
        if shared.stop() {
            return Ok(());
        }
        let generation = shared.seek_generation();
        if generation != seen_seek {
            seen_seek = generation;
            shared.read_for(generation);
            let target = shared.seek_target();
            {
                let mut slots = tracks.lock().unwrap_or_else(|e| e.into_inner());
                for slot in slots.iter_mut() {
                    slot.buffer = Buffer::File(TrackBuffer {
                        generation: Some(generation),
                        playhead: target,
                        ..TrackBuffer::new(Kind::Audio, AUDIO_QUOTA)
                    });
                }
            }
            read!(shared, file.seek(&mut loader, target));
            if at_end {
                at_end = false;
                shared.loading.store(true, Ordering::Release);
            }
        }
        if at_end {
            loader.rest();
            signal.wait(&mut woken, IDLE_WAIT);
            continue;
        }

        // Bounded coded-frame buffer (the fetch thread waits here).
        let playing = shared.playing();
        let full = {
            let mut slots = tracks.lock().unwrap_or_else(|e| e.into_inner());
            slots.first_mut().is_some_and(|slot| {
                let buffer = slot.buffer.file();
                let end = buffer.samples.back().map_or(0.0, |s| s.pts + s.dur);
                buffer.bytes >= AUDIO_FETCH_MOST
                    || (buffer.bytes >= AUDIO_FETCH_AHEAD
                        && end - shared.clock() >= AUDIO_SECONDS_AHEAD)
            })
        };
        if full {
            loader.rest();
            signal.wait(&mut woken, if playing { FULL_WAIT } else { IDLE_WAIT });
            continue;
        }

        let samples = read!(shared, file.next(&mut loader));
        // The media is as long as what there is to play.
        let end = file.end_time();
        if shared
            .duration_opt()
            .map_or(samples.is_none(), |d| end > d + 1e-3)
        {
            set_duration(end);
        }
        match samples {
            Some(samples) => {
                let mut slots = tracks.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(slot) = slots.first_mut() {
                    let buffer = slot.buffer.file();
                    shared.advance(buffer);
                    buffer.push(samples);
                }
            }
            None => {
                if end > 0.0 {
                    shared
                        .media_end_us
                        .store(secs_to_us(end), Ordering::Release);
                }
                finish_fetch(shared, tracks);
                at_end = true;
            }
        }
        loader.drop_before(file.offset().saturating_sub(1 << 20));
        let fetched = loader.fetched_bytes();
        if fetched.saturating_sub(last_progress) >= 1 << 20 {
            last_progress = fetched;
            shared.push_event(PlayerEvent::Progress);
        }
        signal.notify();
    }
}

/// Publish end-of-stream for every track of a progressive file.
fn finish_fetch(shared: &Shared, tracks: &Tracks) {
    {
        let mut slots = tracks.lock().unwrap_or_else(|e| e.into_inner());
        for slot in slots.iter_mut() {
            slot.buffer.set_eos();
        }
    }
    shared.loading.store(false, Ordering::Release);
    shared.push_event(PlayerEvent::Loaded);
    shared.wake();
}

/// Locate `moov` by walking the top-level box headers (handles moov-at-end
/// without downloading the media data).
fn find_moov(loader: &mut RangeLoader) -> lumen_common::Result<(u64, u64)> {
    let total = loader.total()?;
    let mut position = 0u64;
    loop {
        let head = loader.read(position, 16)?;
        if head.len() < 8 {
            return Err(lumen_common::Error::Decode(
                "media file has no moov box".to_owned(),
            ));
        }
        let size32 = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as u64;
        let kind = [head[4], head[5], head[6], head[7]];
        let (size, header) = if size32 == 1 {
            if head.len() < 16 {
                return Err(lumen_common::Error::Decode(
                    "truncated largesize".to_owned(),
                ));
            }
            let size = u64::from_be_bytes(head[8..16].try_into().unwrap_or_default());
            (size, 16u64)
        } else if size32 == 0 {
            let size = total.unwrap_or(position).saturating_sub(position);
            (size, 8u64)
        } else {
            (size32, 8u64)
        };
        if &kind == b"moov" {
            if size <= header {
                return Err(lumen_common::Error::Decode("empty moov".to_owned()));
            }
            return Ok((position + header, size - header));
        }
        if size < 8 {
            return Err(lumen_common::Error::Decode(
                "invalid MP4 box size".to_owned(),
            ));
        }
        position = position
            .checked_add(size)
            .ok_or_else(|| lumen_common::Error::Decode("MP4 box overflow".to_owned()))?;
        if let Some(total) = total
            && position >= total
        {
            return Err(lumen_common::Error::Decode(
                "media file has no moov box".to_owned(),
            ));
        }
    }
}

#[cfg(test)]
#[path = "../tests/common/fetcher.rs"]
mod one_file;

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::webm::{ID_CLUSTER, ID_CLUSTER_TIMECODE, ID_SEGMENT, ID_SIMPLE_BLOCK};

    /// Blocks of five bytes with 256 empty packets each.
    #[test]
    fn packets_without_bytes_do_not_fill_the_memory() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/tiny-vp9-opus.webm");
        let mut file = std::fs::read(path).expect("fixture");
        // (With a stated duration they would replace each other.)
        while let Some(at) = file.windows(3).position(|w| w == [0x23, 0xE3, 0x83]) {
            file[at + 2] = 0x84;
        }
        let scan = crate::webm::scan(&file).expect("scan");
        let sound = scan.header.tracks.iter().find(|t| t.kind == Kind::Audio);
        let number = sound.expect("sound").number as u8;
        let from = scan.segment_start as usize;
        let id = file.windows(4).position(|w| w == ID_SEGMENT.to_be_bytes());
        // A segment without a size.
        let mut data = file[..id.expect("a segment") + 4].to_vec();
        data.extend([0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
        data.extend_from_slice(&file[from..scan.first_cluster.expect("clusters") as usize]);
        for time in 1..=150u8 {
            let mut body = vec![ID_CLUSTER_TIMECODE as u8, 0x81, time];
            for _ in 0..40 {
                let block = [ID_SIMPLE_BLOCK as u8, 0x85, 0x80 | number, 0, 0, 0x84, 255];
                body.extend(block);
            }
            data.extend(ID_CLUSTER.to_be_bytes());
            data.extend((body.len() as u32 | 0x1000_0000).to_be_bytes());
            data.extend(body);
        }
        let fetcher = Arc::new(one_file::FixtureFetcher {
            data,
            calls: Mutex::new(0),
        });
        let url = lumen_common::Url::parse("http://127.0.0.1/a.webm").expect("url");
        let request = Request::from_browser(url, lumen_common::net::Destination::Other);
        let player = Player::open(request, fetcher, true, None);
        let count = || {
            let tracks = player.tracks.lock().unwrap();
            let sound = tracks.iter().find(|slot| slot.kind == Kind::Audio);
            sound.map_or(0, |slot| match &slot.buffer {
                Buffer::File(buffer) => buffer.len(),
                Buffer::Script(_) => 0,
            })
        };
        // Until no more of them come.
        let (mut before, mut same) = (0, 0);
        let began = Instant::now();
        while same < 10 && began.elapsed() < Duration::from_secs(60) {
            std::thread::sleep(Duration::from_millis(100));
            let now = count();
            same = if now > 0 && now == before {
                same + 1
            } else {
                0
            };
            before = now;
        }
        assert!((1..200_000).contains(&before), "{before}");
    }
}
