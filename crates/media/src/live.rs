//! Playback of live tracks (`srcObject`): the newest picture, and the sound of
//! all audio tracks mixed.
//!
//! One thread per element. It subscribes to a track only while the element
//! can show or play it: a paused, muted or finished element costs its
//! producers nothing (after the first picture, which shows before `play()`).
//! Pictures are converted for the screen only while something looks at them.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use lumen_common::image::ImageRef;
use lumen_common::media::{
    AppendError, AppendResult, AudioSink, AudioTap, ControlsState, MAX_VIDEO_FRAME, MediaPart,
    MediaPlayer, PictureTarget, PlayerEvent, PlayerState, ReadyState, SourceBufferId, VideoSurface,
    VideoSurfaceRef,
};
use lumen_common::tracks::{
    AUDIO_RATE, FrameBudget, PixelFormat, Reserved, Sample, Track, TrackNotify, TrackReader,
    VideoFrame,
};

use crate::surface::Surface;
use crate::sys::AudioOut;

/// Sound waiting per track: more than this has built up a delay…
const LATE: usize = AUDIO_RATE as usize * 3 / 20;
/// …which is cut to this.
const CUSHION: usize = AUDIO_RATE as usize / 25;
/// How often the output device is fed.
const FEED: Duration = Duration::from_millis(8);
/// Something read the surface this recently: it is on screen.
const VISIBLE_MS: u64 = 500;
/// Blocks and pictures waiting for the thread.
const QUEUE_AUDIO: usize = 50;
const QUEUE_VIDEO: usize = 2;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The element's surface; converts a picture when it is first looked at.
struct LiveSurface {
    shown: Surface,
    waiting: Mutex<Option<Arc<VideoFrame>>>,
    /// Pays for the converted pictures.
    budget: Mutex<Option<Arc<FrameBudget>>>,
    paid: Mutex<Option<Reserved>>,
}

impl LiveSurface {
    /// Whether the page may have a surface of this size.
    fn pay(&self, w: u32, h: u32) -> bool {
        let Some(budget) = lock(&self.budget).clone() else {
            return true;
        };
        // (One is shown while the next is made.)
        let bytes = 2 * PixelFormat::Rgba.size(w, h);
        let mut paid = lock(&self.paid);
        if paid.as_ref().is_some_and(|p| p.bytes() == bytes) {
            return true;
        }
        *paid = None;
        *paid = budget.reserve(bytes);
        paid.is_some()
    }

    fn convert(&self) {
        let mut waiting = lock(&self.waiting);
        if let Some(frame) = waiting.take() {
            let (w, h) = limited(frame.width, frame.height);
            if !self.pay(w, h) {
                return;
            }
            let scaled;
            let frame = if (w, h) == (frame.width, frame.height) {
                &*frame
            } else {
                scaled = frame.crop_and_scale(w, h);
                &scaled
            };
            self.shown
                .0
                .present_with(w, h, |out| crate::yuv::to_rgba(frame, out));
        }
    }
}

/// `(w, h)` halved until a surface may hold it.
fn limited(w: u32, h: u32) -> (u32, u32) {
    let fits = |s: &u32| w / s <= MAX_VIDEO_FRAME.0 && h / s <= MAX_VIDEO_FRAME.1;
    let s = [1, 2, 4, 8].into_iter().find(fits).unwrap_or(16);
    ((w / s).max(1), (h / s).max(1))
}

impl VideoSurface for LiveSurface {
    fn current_frame(&self) -> Option<ImageRef> {
        self.convert();
        self.shown.current_frame()
    }

    fn has_frame(&self) -> bool {
        self.shown.has_frame() || lock(&self.waiting).is_some()
    }

    fn draw(&self, to: &mut PictureTarget<'_>) -> bool {
        self.convert();
        self.shown.draw(to)
    }

    fn serial(&self) -> u64 {
        self.shown.serial()
    }

    fn video_size(&self) -> Option<(u32, u32)> {
        self.shown.video_size()
    }

    fn controls(&self) -> ControlsState {
        self.shown.controls()
    }

    fn untouched(&self) -> bool {
        self.shown.untouched()
    }

    fn set_focused_part(&self, part: Option<MediaPart>) {
        self.shown.set_focused_part(part);
    }

    fn set_captions(&self, on: bool) {
        self.shown.set_captions(on);
    }
}

#[derive(Default)]
struct State {
    video: Option<Arc<Track>>,
    audio: Vec<Arc<Track>>,
    playing: bool,
    volume: f32,
    muted: bool,
    sink: AudioSink,
    /// Played time before `since`.
    played: Duration,
    since: Option<Instant>,
    tap: Option<Arc<AudioTap>>,
    events: Vec<PlayerEvent>,
    ready: bool,
    size: Option<(u32, u32)>,
    stop: bool,
    /// Counts the calls that change what the thread subscribes to.
    version: u64,
    /// Something happened since the thread last looked.
    woken: bool,
}

impl State {
    fn time(&self) -> f64 {
        let running = self.since.map_or(Duration::ZERO, |s| s.elapsed());
        (self.played + running).as_secs_f64()
    }

    fn audible(&self) -> bool {
        self.playing && !self.audio.is_empty() && !self.muted && self.volume > 0.0
    }

    fn become_ready(&mut self) {
        if !self.ready {
            self.ready = true;
            self.events.push(PlayerEvent::Duration(f64::INFINITY));
            if let Some((w, h)) = self.size {
                self.events.push(PlayerEvent::VideoSize(w, h));
            }
            self.events
                .push(PlayerEvent::ReadyState(ReadyState::HaveEnoughData));
        }
    }
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    surface: LiveSurface,
    presented: AtomicU32,
    waker: Option<TrackNotify>,
}

impl Shared {
    fn change(&self, change: impl FnOnce(&mut State)) {
        let mut state = lock(&self.state);
        change(&mut state);
        state.version += 1;
        state.woken = true;
        let controls = ControlsState {
            idle: false,
            paused: !state.playing,
            muted: state.muted,
            position: state.time(),
            duration: f64::INFINITY,
            volume: f64::from(state.volume),
            rate: 1.0,
            captions: false,
            focused: None,
        };
        drop(state);
        self.wake.notify_all();
        self.surface.shown.0.set_controls(controls);
    }

    fn show(&self, frame: Arc<VideoFrame>) {
        let size = (frame.width, frame.height);
        let budget_of = |t: &Arc<Track>| t.budget().cloned();
        let budget = lock(&self.state).video.as_ref().and_then(budget_of);
        *lock(&self.surface.budget) = budget;
        self.surface.shown.0.set_size(size.0, size.1);
        *lock(&self.surface.waiting) = Some(frame);
        self.presented.fetch_add(1, Ordering::AcqRel);
        if self.surface.shown.0.read_recently(VISIBLE_MS) {
            self.surface.convert();
        } else {
            // Whoever looks next converts it.
            self.surface.shown.0.set_serial();
        }
        let mut state = lock(&self.state);
        if state.size.replace(size) != Some(size) && state.ready {
            state.events.push(PlayerEvent::VideoSize(size.0, size.1));
        }
        state.become_ready();
        drop(state);
        if let Some(waker) = &self.waker {
            waker();
        }
    }
}

/// See the module docs. Lives on the tab thread.
pub struct LivePlayer {
    shared: Arc<Shared>,
    surface: VideoSurfaceRef,
    thread: Option<JoinHandle<()>>,
}

/// [`VideoSurface`] of the shared state (the page may keep it longer than the
/// player).
struct SurfaceOf(Arc<Shared>);

impl VideoSurface for SurfaceOf {
    fn current_frame(&self) -> Option<ImageRef> {
        self.0.surface.current_frame()
    }

    fn has_frame(&self) -> bool {
        self.0.surface.has_frame()
    }

    fn draw(&self, to: &mut PictureTarget<'_>) -> bool {
        self.0.surface.draw(to)
    }

    fn serial(&self) -> u64 {
        self.0.surface.serial()
    }

    fn video_size(&self) -> Option<(u32, u32)> {
        self.0.surface.video_size()
    }

    fn controls(&self) -> ControlsState {
        self.0.surface.controls()
    }

    fn untouched(&self) -> bool {
        self.0.surface.untouched()
    }

    fn set_focused_part(&self, part: Option<MediaPart>) {
        self.0.surface.set_focused_part(part);
    }

    fn set_captions(&self, on: bool) {
        self.0.surface.set_captions(on);
    }
}

impl LivePlayer {
    pub fn new(waker: Option<TrackNotify>) -> LivePlayer {
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                volume: 1.0,
                ..State::default()
            }),
            wake: Condvar::new(),
            surface: LiveSurface {
                shown: Surface::new(),
                waiting: Mutex::new(None),
                budget: Mutex::new(None),
                paid: Mutex::new(None),
            },
            presented: AtomicU32::new(0),
            waker,
        });
        let run_shared = Arc::clone(&shared);
        LivePlayer {
            surface: VideoSurfaceRef(Arc::new(SurfaceOf(Arc::clone(&shared)))),
            shared,
            thread: std::thread::Builder::new()
                .name("lumen-live".to_owned())
                .spawn(move || run(&run_shared))
                .ok(),
        }
    }
}

impl Drop for LivePlayer {
    fn drop(&mut self) {
        self.shared.change(|s| s.stop = true);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl MediaPlayer for LivePlayer {
    fn surface(&self) -> VideoSurfaceRef {
        self.surface.clone()
    }

    fn play(&mut self) {
        self.shared.surface.shown.0.touch();
        self.shared.change(|s| {
            s.playing = true;
            s.since.get_or_insert_with(Instant::now);
        });
    }

    fn pause(&mut self) {
        self.shared.change(|s| {
            s.playing = false;
            if let Some(since) = s.since.take() {
                s.played += since.elapsed();
            }
        });
    }

    fn seek(&mut self, _seconds: f64) {}

    fn set_volume(&mut self, volume: f64, muted: bool) {
        self.shared.change(|s| {
            s.volume = volume.clamp(0.0, 1.0) as f32;
            s.muted = muted;
        });
    }

    fn set_rate(&mut self, _rate: f64) {}

    fn set_sink(&mut self, sink: AudioSink) {
        self.shared.change(|s| s.sink = sink);
    }

    fn current_time(&self) -> f64 {
        lock(&self.shared.state).time()
    }

    fn state(&self) -> PlayerState {
        let state = lock(&self.shared.state);
        let presented = self.shared.presented.load(Ordering::Acquire);
        PlayerState {
            current_time: state.time(),
            duration: f64::INFINITY,
            buffered: Vec::new(),
            video_size: state.size,
            has_audio: !state.audio.is_empty(),
            frames_decoded: presented,
            frames_dropped: 0,
            frames_presented: presented,
            audio_bytes_decoded: 0,
            video_bytes_decoded: 0,
        }
    }

    fn take_events(&mut self) -> Vec<PlayerEvent> {
        std::mem::take(&mut lock(&self.shared.state).events)
    }

    fn active(&self) -> bool {
        let state = lock(&self.shared.state);
        let expected = state.video.is_some() || !state.audio.is_empty();
        !state.events.is_empty() || (expected && (state.playing || !state.ready))
    }

    fn audible(&self) -> bool {
        lock(&self.shared.state).audible()
    }

    fn set_audio_tap(&mut self, tap: Option<Arc<AudioTap>>) {
        self.shared.change(|s| {
            if let Some(old) = std::mem::replace(&mut s.tap, tap) {
                old.set_playing(false);
                old.clear();
            }
        });
    }

    fn set_tracks(&mut self, video: Option<Arc<Track>>, audio: Vec<Arc<Track>>) {
        self.shared.change(|s| {
            if video.is_none() && !audio.is_empty() {
                s.become_ready();
            }
            s.video = video;
            s.audio = audio;
        });
    }

    // MSE.
    fn add_source_buffer(&mut self, _mime: &str) -> Option<SourceBufferId> {
        None
    }

    fn append(&mut self, _: SourceBufferId, _: &[u8]) -> Result<AppendResult, AppendError> {
        Err(AppendError::Decode("not a MediaSource".to_owned()))
    }

    fn remove(&mut self, _: SourceBufferId, _: f64, _: f64) -> Vec<(f64, f64)> {
        Vec::new()
    }

    fn reset_parser(&mut self, _: SourceBufferId) {}

    fn set_timestamp_offset(&mut self, _: SourceBufferId, _: f64) {}

    fn set_append_window(&mut self, _: SourceBufferId, _: f64, _: f64) {}

    fn change_type(&mut self, _: SourceBufferId, _: &str) -> bool {
        false
    }

    fn buffered(&self, _: SourceBufferId) -> Vec<(f64, f64)> {
        Vec::new()
    }

    fn set_duration(&mut self, _: f64) {}

    fn end_of_stream(&mut self) {}
}

/// One audio track being played.
struct Voice {
    reader: TrackReader,
    /// Interleaved stereo.
    waiting: VecDeque<f32>,
}

impl Voice {
    fn read(&mut self) {
        while let Some(Sample::Audio(block)) = self.reader.try_next() {
            match block.channels {
                1 => self
                    .waiting
                    .extend(block.samples.iter().flat_map(|&s| [s, s])),
                _ => self.waiting.extend(&block.samples),
            }
        }
        if self.waiting.len() > LATE * 2 {
            self.waiting.drain(..self.waiting.len() - CUSHION * 2);
        }
    }
}

/// Up to `limit` frames of all voices, mixed.
fn mix(voices: &mut [Voice], limit: usize, volume: f32, out: &mut Vec<f32>) {
    let longest = voices.iter().map(|v| v.waiting.len()).max().unwrap_or(0);
    out.clear();
    out.resize(longest.min(limit * 2), 0.0);
    for voice in voices {
        let n = voice.waiting.len().min(out.len());
        for (y, x) in out.iter_mut().zip(voice.waiting.drain(..n)) {
            *y += x * volume;
        }
    }
}

fn run(shared: &Arc<Shared>) {
    let notify: TrackNotify = {
        let shared = Arc::downgrade(shared);
        Arc::new(move || {
            if let Some(shared) = shared.upgrade() {
                lock(&shared.state).woken = true;
                shared.wake.notify_all();
            }
        })
    };
    let mut seen = 0;
    let mut video: Option<TrackReader> = None;
    let mut voices: Vec<Voice> = Vec::new();
    let mut device: Option<AudioOut> = None;
    let mut playing_to = AudioSink::Default;
    let mut mixed = Vec::new();
    loop {
        let state = lock(&shared.state);
        let idle = |s: &mut State| !s.woken;
        let mut state = if device.is_some() {
            shared
                .wake
                .wait_timeout_while(state, FEED, idle)
                .unwrap_or_else(|e| e.into_inner())
                .0
        } else {
            shared
                .wake
                .wait_while(state, idle)
                .unwrap_or_else(|e| e.into_inner())
        };
        state.woken = false;
        if state.stop {
            break;
        }
        let changed = state.version != seen;
        seen = state.version;
        let see = state
            .video
            .clone()
            .filter(|_| state.playing || !state.ready);
        let hear = if state.audible() {
            state.audio.clone()
        } else {
            Vec::new()
        };
        let (volume, tap) = (state.volume, state.tap.clone());
        if state.sink != playing_to {
            playing_to = state.sink.clone();
            device = None;
        }
        drop(state);
        if changed {
            let same = |r: &TrackReader, t: &Arc<Track>| Arc::ptr_eq(r.track(), t);
            if !matches!((&video, &see), (Some(r), Some(t)) if same(r, t)) {
                // (The old subscription goes last: the producer keeps going.)
                video = see
                    .as_ref()
                    .map(|t| t.reader(QUEUE_VIDEO, Some(Arc::clone(&notify))));
            }
            voices.retain(|v| hear.iter().any(|t| same(&v.reader, t)));
            for track in &hear {
                if !voices.iter().any(|v| same(&v.reader, track)) {
                    voices.push(Voice {
                        reader: track.reader(QUEUE_AUDIO, Some(Arc::clone(&notify))),
                        waiting: VecDeque::new(),
                    });
                }
            }
            if voices.is_empty() || tap.is_some() {
                device = None;
            } else if device.is_none() {
                device = open_output(&playing_to);
                if device.is_none() {
                    // No output device: do not make the producers work.
                    voices.clear();
                }
            }
            if let Some(tap) = &tap {
                tap.set_playing(!voices.is_empty());
            }
        }
        if let Some(Sample::Video(frame)) = video.as_ref().and_then(TrackReader::latest) {
            shared.show(frame);
            if see.is_some() && !lock(&shared.state).playing {
                // The first picture of an element that is not playing.
                video = None;
            }
        }
        for voice in &mut voices {
            voice.read();
        }
        if let Some(tap) = &tap {
            mix(&mut voices, usize::MAX / 2, volume, &mut mixed);
            tap.push(&mixed, AUDIO_RATE, 2);
            tap.catch_up(LATE, CUSHION);
        } else if let Some(out) = &mut device {
            let fed = out.available().and_then(|room| {
                mix(&mut voices, room as usize, volume, &mut mixed);
                out.write(&mixed)
            });
            if fed.is_err() {
                // The endpoint changed: open the new one.
                device = open_output(&playing_to);
            }
        }
    }
    if let Some(tap) = &lock(&shared.state).tap {
        tap.set_playing(false);
    }
}

fn open_output(sink: &AudioSink) -> Option<AudioOut> {
    let device = match sink {
        AudioSink::Default => None,
        AudioSink::Device(id) => Some(id.as_str()),
        AudioSink::None => return None,
    };
    AudioOut::new(AUDIO_RATE, 2, device).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_common::tracks::{AudioBlock, PixelFormat, TrackKind, TrackSource};

    fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(60);
        while !done() {
            assert!(Instant::now() < deadline, "{what}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn picture(width: u32, luma: u8) -> Arc<VideoFrame> {
        let mut f = VideoFrame::black(width, 48, PixelFormat::I420, 0);
        f.data[..(width * 48) as usize].fill(luma);
        Arc::new(f)
    }

    #[test]
    fn a_player_shows_the_first_picture_then_only_plays_while_playing() {
        let source = TrackSource::new(TrackKind::Video, || {});
        let track = Track::new(&source);
        let mut player = LivePlayer::new(None);
        assert!(!player.active());
        player.set_tracks(Some(Arc::clone(&track)), Vec::new());
        assert!(player.active());
        wait_until("subscribes", || source.wanted());
        source.push_video(picture(64, 235));
        let mut events = Vec::new();
        wait_until("first picture", || {
            events.extend(player.take_events());
            events.len() == 3
        });
        assert_eq!(
            events,
            [
                PlayerEvent::Duration(f64::INFINITY),
                PlayerEvent::VideoSize(64, 48),
                PlayerEvent::ReadyState(ReadyState::HaveEnoughData),
            ]
        );
        let frame = player.surface().current_frame().expect("frame");
        assert_eq!((frame.width, frame.pixels[0]), (64, 255));
        assert!(frame.origin_clean);
        wait_until("a paused element lets go", || !source.wanted());
        assert_eq!(player.current_time(), 0.0);
        player.play();
        wait_until("subscribes again", || source.wanted());
        source.push_video(picture(96, 16));
        wait_until("resize", || {
            player
                .take_events()
                .contains(&PlayerEvent::VideoSize(96, 48))
        });
        let surface = player.surface();
        assert_eq!(surface.current_frame().unwrap().pixels[..3], [0, 0, 0]);
        player.pause();
        wait_until("lets go", || !source.wanted());
        let at = player.current_time();
        assert!(at > 0.0);
        assert_eq!(player.current_time(), at);
        player.play();
        wait_until("plays", || source.wanted());
        drop(player);
        assert!(!source.wanted());
    }

    #[test]
    fn sound_is_mixed_into_a_tap_and_muted_elements_do_not_listen() {
        let sources = [0, 1].map(|_| TrackSource::new(TrackKind::Audio, || {}));
        let tracks = sources.each_ref().map(Track::new);
        let mut player = LivePlayer::new(None);
        player.set_volume(0.5, true);
        let tap = Arc::new(AudioTap::new());
        player.set_audio_tap(Some(Arc::clone(&tap)));
        player.set_tracks(None, tracks.to_vec());
        // Without a picture to wait for the element is ready at once.
        assert_eq!(player.take_events().len(), 2);
        player.play();
        assert!(!player.audible() && !sources[0].wanted());
        player.set_volume(0.5, false);
        assert!(player.audible());
        wait_until("listens", || sources.iter().all(|s| s.wanted()));
        let block = |channels: u16, level: f32| {
            Arc::new(AudioBlock {
                channels,
                timestamp_us: 0,
                samples: vec![level; 480 * usize::from(channels)],
            })
        };
        let mut heard = [[0.0; 128]; 2];
        let mut position = 0.0;
        wait_until("both sources sound", || {
            sources[0].push_audio(block(1, 0.5));
            sources[1].push_audio(block(2, 0.25));
            tap.read_quantum(&mut position, 48_000.0, &mut heard);
            heard.iter().flatten().any(|s| (*s - 0.375).abs() < 1e-6)
        });
    }
}
