//! Live media tracks: what stands behind a `MediaStreamTrack`.
//!
//! ```text
//!  producer ──push_video/push_audio──▶ TrackSource ──▶ Track (enabled, size) ──▶ TrackReader
//!  camera, microphone, canvas,           one per        one per JS               one per consumer:
//!  AudioNode, media element,             device/…       MediaStreamTrack         <video>, recorder,
//!  WebRTC receiver                                      and clone                AudioNode, WebRTC sender
//! ```
//!
//! **Feeding** (a remote WebRTC track, a camera): create a [`TrackSource`]
//! with a callback that shuts the producer down, call
//! [`TrackSource::push_video`] or [`TrackSource::push_audio`] from any thread,
//! [`TrackSource::set_muted`] while nothing arrives and [`TrackSource::end`]
//! when nothing will arrive again. Check [`TrackSource::wanted`] *before*
//! decoding or converting: without a reader a push does nothing, so the work
//! would be wasted.
//!
//! **Consuming** (a WebRTC sender, a recorder): [`Track::reader`] gives a
//! bounded queue. A full queue drops its oldest sample, so a slow consumer
//! costs neither memory nor time in the producer. Dropping the reader
//! unsubscribes.
//!
//! Samples are shared (`Arc`), never copied, except for tracks that are
//! disabled (black frames, silence) or that asked for another picture size
//! ([`Track::set_video_format`]). A page can have any number of tracks and
//! readers, so a tab's pictures share a [`FrameBudget`] ([`Track::charge`]):
//! beyond it frames are dropped.
//!
//! **Lifetime:** the source's `on_idle` callback runs exactly once, when its
//! last live track stopped or was dropped; that is where a device is
//! released. Tracks hold their source, never the other way round.
//!
//! **Security:** every sample is readable by script. Only push frames and
//! sound the page may read (origin-clean canvases, same-origin or CORS
//! media).

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{Duration, Instant};

use crate::msg::TabId;

/// Sample rate of every [`AudioBlock`].
pub const AUDIO_RATE: u32 = 48_000;
/// Frames producers put into an [`AudioBlock`] (10 ms). Consumers must accept
/// other lengths.
pub const AUDIO_BLOCK: usize = 480;

/// Longest side and most pixels of a picture nobody but the page chose the
/// size of (a canvas, constraints).
const MAX_SIDE: u32 = 16_384;
const MAX_PIXELS: u64 = 1 << 24;

/// `width × height`, scaled down if a picture may not be that large.
pub fn picture_size(width: u32, height: u32) -> (u32, u32) {
    let (w, h) = (f64::from(width.max(1)), f64::from(height.max(1)));
    let side = (f64::from(MAX_SIDE) / w.max(h)).min(1.0);
    let (w, h) = ((w * side).max(1.0), (h * side).max(1.0));
    let area = (MAX_PIXELS as f64 / (w * h)).sqrt().min(1.0);
    (((w * area) as u32).max(1), ((h * area) as u32).max(1))
}

/// Microseconds on the clock all samples are stamped with (monotonic, one
/// for the process).
pub fn now_us() -> i64 {
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    START.elapsed().as_micros() as i64
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TrackKind {
    Audio,
    Video,
}

/// Layout of [`VideoFrame::data`]. Rows and planes follow each other without
/// padding; chroma planes are `(width + 1) / 2 × (height + 1) / 2`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PixelFormat {
    /// Planes Y, U, V (limited range).
    I420,
    /// Plane Y, then interleaved U/V (limited range).
    Nv12,
    /// Premultiplied RGBA8.
    Rgba,
}

impl PixelFormat {
    /// Bytes of a frame.
    pub fn size(self, width: u32, height: u32) -> usize {
        let (w, h) = (width as usize, height as usize);
        let luma = w.saturating_mul(h);
        match self {
            PixelFormat::I420 | PixelFormat::Nv12 => {
                let chroma = w.div_ceil(2).saturating_mul(h.div_ceil(2));
                luma.saturating_add(chroma.saturating_mul(2))
            }
            PixelFormat::Rgba => luma.saturating_mul(4),
        }
    }
}

/// One picture.
#[derive(Clone, PartialEq, Eq)]
pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    /// YUV matrix: BT.709 instead of BT.601.
    pub bt709: bool,
    /// Capture (or render) time, see [`now_us`].
    pub timestamp_us: i64,
    pub data: Vec<u8>,
}

impl fmt::Debug for VideoFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "VideoFrame({}x{} {:?} @{})",
            self.width, self.height, self.format, self.timestamp_us
        )
    }
}

impl VideoFrame {
    /// A black, opaque frame.
    pub fn black(width: u32, height: u32, format: PixelFormat, timestamp_us: i64) -> VideoFrame {
        let mut data = vec![0; format.size(width, height)];
        if format == PixelFormat::Rgba {
            for px in data.chunks_exact_mut(4) {
                px[3] = 255;
            }
        } else {
            let (y, uv) = data.split_at_mut(width as usize * height as usize);
            y.fill(16);
            uv.fill(128);
        }
        VideoFrame {
            width,
            height,
            format,
            bt709: false,
            timestamp_us,
            data,
        }
    }

    /// `(start, bytes per row, bytes per pixel, rows)` of each plane.
    fn planes(format: PixelFormat, width: u32, height: u32) -> Vec<(usize, usize, usize, usize)> {
        let (w, h) = (width as usize, height as usize);
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        match format {
            PixelFormat::I420 => vec![
                (0, w, 1, h),
                (w * h, cw, 1, ch),
                (w * h + cw * ch, cw, 1, ch),
            ],
            PixelFormat::Nv12 => vec![(0, w, 1, h), (w * h, 2 * cw, 2, ch)],
            PixelFormat::Rgba => vec![(0, 4 * w, 4, h)],
        }
    }

    /// The picture cropped around its centre to the target's aspect ratio and
    /// scaled to `width × height` (bilinear).
    pub fn crop_and_scale(&self, width: u32, height: u32) -> VideoFrame {
        let (width, height) = (width.max(1), height.max(1));
        let (sw, sh) = (u64::from(self.width), u64::from(self.height));
        let (tw, th) = (u64::from(width), u64::from(height));
        // The largest centred part of the source with the target's shape.
        let part = if sw * th > sh * tw {
            ((sh * tw).div_ceil(th).min(sw), sh)
        } else {
            (sw, (sw * th).div_ceil(tw).min(sh))
        };
        self.part_scaled(part, width, height)
    }

    /// The whole picture stretched to `width × height` (bilinear).
    pub fn scale(&self, width: u32, height: u32) -> VideoFrame {
        let whole = (u64::from(self.width), u64::from(self.height));
        self.part_scaled(whole, width.max(1), height.max(1))
    }

    /// The centred part of `cw × ch` pixels, scaled.
    fn part_scaled(&self, (cw, ch): (u64, u64), width: u32, height: u32) -> VideoFrame {
        let (sw, sh) = (u64::from(self.width), u64::from(self.height));
        let fx = (sw - cw) as f32 / 2.0 / sw as f32;
        let fy = (sh - ch) as f32 / 2.0 / sh as f32;
        let (part_x, part_y) = (cw as f32 / sw as f32, ch as f32 / sh as f32);
        let mut data = vec![0; self.format.size(width, height)];
        let from = Self::planes(self.format, self.width, self.height);
        let to = Self::planes(self.format, width, height);
        for (&(s0, s_stride, bpp, s_rows), &(d0, d_stride, _, d_rows)) in from.iter().zip(&to) {
            let (s_cols, d_cols) = (s_stride / bpp, d_stride / bpp);
            // Source position of each target sample's centre, in 1/256.
            let map = |i: usize, dst: usize, src: usize, start: f32, part: f32| {
                let at = (start + (i as f32 + 0.5) / dst as f32 * part) * src as f32 - 0.5;
                let at = (at * 256.0).clamp(0.0, (src - 1) as f32 * 256.0) as usize;
                (at >> 8, ((at >> 8) + 1).min(src - 1), (at & 255) as u32)
            };
            let columns: Vec<_> = (0..d_cols)
                .map(|x| map(x, d_cols, s_cols, fx, part_x))
                .collect();
            for y in 0..d_rows {
                let (y0, y1, wy) = map(y, d_rows, s_rows, fy, part_y);
                let top = &self.data[s0 + y0 * s_stride..][..s_stride];
                let low = &self.data[s0 + y1 * s_stride..][..s_stride];
                let row = &mut data[d0 + y * d_stride..][..d_stride];
                for (px, &(x0, x1, wx)) in row.chunks_exact_mut(bpp).zip(&columns) {
                    for (c, out) in px.iter_mut().enumerate() {
                        let mix = |r: &[u8]| {
                            u32::from(r[x0 * bpp + c]) * (256 - wx)
                                + u32::from(r[x1 * bpp + c]) * wx
                        };
                        *out = ((mix(top) * (256 - wy) + mix(low) * wy + (1 << 15)) >> 16) as u8;
                    }
                }
            }
        }
        VideoFrame {
            width,
            height,
            data,
            ..*self
        }
    }
}

/// Sound: interleaved `f32` at [`AUDIO_RATE`].
#[derive(Clone, PartialEq)]
pub struct AudioBlock {
    /// 1 or 2.
    pub channels: u16,
    /// Time of the first sample, see [`now_us`].
    pub timestamp_us: i64,
    pub samples: Vec<f32>,
}

impl fmt::Debug for AudioBlock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "AudioBlock({} x{} @{})",
            self.frames(),
            self.channels,
            self.timestamp_us
        )
    }
}

impl AudioBlock {
    pub fn frames(&self) -> usize {
        self.samples.len() / usize::from(self.channels.max(1))
    }
}

/// Frames for a producer to fill again once every reader let go of them, so
/// steady capture does not allocate.
#[derive(Default)]
pub struct FramePool {
    frames: Vec<Arc<VideoFrame>>,
}

impl FramePool {
    /// Frames kept: readers hold a few each.
    const KEPT: usize = 6;

    /// The next frame, filled by `paint` (which gets the old contents).
    pub fn frame(
        &mut self,
        width: u32,
        height: u32,
        format: PixelFormat,
        paint: impl FnOnce(&mut VideoFrame),
    ) -> Arc<VideoFrame> {
        let free = self.frames.iter().position(|f| Arc::strong_count(f) == 1);
        let mut frame = match free {
            Some(at) => self.frames.swap_remove(at),
            None => Arc::new(VideoFrame {
                width,
                height,
                format,
                bt709: false,
                timestamp_us: 0,
                data: Vec::new(),
            }),
        };
        // (It is free, so nothing is copied; a budget may still watch it.)
        let f = Arc::make_mut(&mut frame);
        (f.width, f.height, f.format) = (width, height, format);
        f.data.resize(format.size(width, height), 0);
        paint(f);
        if self.frames.len() < Self::KEPT {
            self.frames.push(Arc::clone(&frame));
        }
        frame
    }
}

/// The memory the live pictures of one tab may take, in whatever queue,
/// element or recorder they are.
#[derive(Debug, Default)]
pub struct FrameBudget {
    held: Mutex<Held>,
}

#[derive(Debug, Default)]
struct Held {
    frames: Vec<(Weak<VideoFrame>, usize)>,
    reserved: usize,
}

impl Held {
    fn room(&mut self, bytes: usize) -> bool {
        self.frames.retain(|(f, _)| f.strong_count() > 0);
        let frames: usize = self.frames.iter().map(|f| f.1).sum();
        frames + self.reserved + bytes <= FrameBudget::MAX
    }
}

/// Memory taken from a [`FrameBudget`] until this is dropped.
#[derive(Debug)]
pub struct Reserved {
    budget: Arc<FrameBudget>,
    bytes: usize,
}

impl Reserved {
    pub fn bytes(&self) -> usize {
        self.bytes
    }
}

impl Drop for Reserved {
    fn drop(&mut self) {
        lock(&self.budget.held).reserved -= self.bytes;
    }
}

impl FrameBudget {
    /// Eight of the largest pictures; a recorder that keeps up with a 4K
    /// camera has a few of 12 MB.
    const MAX: usize = 512 << 20;

    /// The budget of `tab` (pages without one share one).
    pub fn of(tab: Option<TabId>) -> Arc<FrameBudget> {
        static TABS: LazyLock<Mutex<HashMap<Option<TabId>, Weak<FrameBudget>>>> =
            LazyLock::new(Mutex::default);
        let mut tabs = lock(&TABS);
        if let Some(budget) = tabs.get(&tab).and_then(Weak::upgrade) {
            return budget;
        }
        tabs.retain(|_, b| b.strong_count() > 0);
        let budget = Arc::<FrameBudget>::default();
        tabs.insert(tab, Arc::downgrade(&budget));
        budget
    }

    /// Take `bytes` for something else than frames (a surface, an encoder).
    pub fn reserve(self: &Arc<Self>, bytes: usize) -> Option<Reserved> {
        let mut held = lock(&self.held);
        if !held.room(bytes) {
            return None;
        }
        held.reserved += bytes;
        Some(Reserved {
            budget: Arc::clone(self),
            bytes,
        })
    }

    /// The frame `make` gives, of `bytes`, if there is room for it.
    pub fn make(
        self: &Arc<Self>,
        bytes: usize,
        make: impl FnOnce() -> Arc<VideoFrame>,
    ) -> Option<Arc<VideoFrame>> {
        let reserved = self.reserve(bytes)?;
        let frame = make();
        drop(reserved);
        self.keep(&frame).then_some(frame)
    }

    /// Count a frame that exists; `false`: no room, let go of it.
    fn keep(&self, frame: &Arc<VideoFrame>) -> bool {
        let mut held = lock(&self.held);
        let ptr = Arc::as_ptr(frame);
        // (The newest is the likeliest: every track of a source gets it.)
        if held.frames.iter().rev().any(|(f, _)| f.as_ptr() == ptr) {
            return true;
        }
        let bytes = frame.data.len();
        let room = held.room(bytes);
        if room {
            held.frames.push((Arc::downgrade(frame), bytes));
        }
        room
    }
}

/// What a [`TrackReader`] receives; a track only carries samples of its kind.
#[derive(Clone, Debug, PartialEq)]
pub enum Sample {
    Video(Arc<VideoFrame>),
    Audio(Arc<AudioBlock>),
}

/// Runs on the producer's thread; must not block.
pub type TrackNotify = Arc<dyn Fn() + Send + Sync>;

/// Where a track's samples come from. Shared by a track and its clones.
pub struct TrackSource {
    kind: TrackKind,
    tracks: Mutex<Vec<Weak<Track>>>,
    readers: AtomicUsize,
    muted: AtomicBool,
    ended: AtomicBool,
    /// Last known picture size (`width << 32 | height`), 0 = unknown.
    size: AtomicU64,
    /// `None`: it has been idle.
    on_idle: Mutex<Option<Vec<OnIdle>>>,
    /// Readers there ever were.
    subscriptions: AtomicU64,
    /// Milliseconds a receiver should hold back what arrives
    /// (`jitterBufferTarget`).
    hold: AtomicU64,
    /// Told when readers come or want something else.
    stir: Mutex<Option<TrackNotify>>,
    /// Text and lines rather than scenes.
    detailed: AtomicBool,
}

type OnIdle = Box<dyn FnOnce() + Send>;

impl fmt::Debug for TrackSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TrackSource")
            .field("kind", &self.kind)
            .field("readers", &self.readers.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl TrackSource {
    /// `on_idle` runs once, when no live track is left (on the thread that
    /// stopped the last one).
    pub fn new(kind: TrackKind, on_idle: impl FnOnce() + Send + 'static) -> Arc<TrackSource> {
        Arc::new(TrackSource {
            kind,
            tracks: Mutex::default(),
            readers: AtomicUsize::new(0),
            muted: AtomicBool::new(false),
            ended: AtomicBool::new(false),
            size: AtomicU64::new(0),
            on_idle: Mutex::new(Some(vec![Box::new(on_idle)])),
            subscriptions: AtomicU64::new(0),
            hold: AtomicU64::new(0),
            stir: Mutex::new(None),
            detailed: AtomicBool::new(false),
        })
    }

    /// Also run `then` when the source goes idle (now, if it has been).
    pub fn when_idle(&self, then: impl FnOnce() + Send + 'static) {
        let mut waiting = lock(&self.on_idle);
        if let Some(waiting) = &mut *waiting {
            waiting.push(Box::new(then));
            return;
        }
        drop(waiting);
        then();
    }

    /// Counts the readers there ever were: a producer that sends only changes
    /// (a canvas) repeats its picture for a new one.
    pub fn subscriptions(&self) -> u64 {
        self.subscriptions.load(Ordering::Acquire)
    }

    pub fn kind(&self) -> TrackKind {
        self.kind
    }

    /// Call `stir` when [`subscriptions`](Self::subscriptions) or
    /// [`demand`](Self::demand) may have changed: a producer of still
    /// pictures sleeps in between.
    pub fn on_stir(&self, stir: TrackNotify) {
        *lock(&self.stir) = Some(stir);
    }

    fn stirred(&self) {
        let stir = lock(&self.stir).clone();
        if let Some(stir) = stir {
            stir();
        }
    }

    /// The pictures are of a display: sharp ones matter more than many.
    pub fn set_detailed(&self) {
        self.detailed.store(true, Ordering::Release);
    }

    /// The largest picture and the highest rate (0: any) that the tracks
    /// being read have a use for, when all of them take their pictures
    /// scaled ([`VideoFormat::fit`]).
    pub fn demand(&self) -> Option<VideoFormat> {
        let mut most: Option<VideoFormat> = None;
        for track in self.live() {
            if lock(&track.out).queues.is_empty() {
                continue;
            }
            let f = track.video_format().filter(|f| f.fit)?;
            most = Some(most.map_or(f, |m| VideoFormat {
                width: m.width.max(f.width),
                height: m.height.max(f.height),
                max_rate: if m.max_rate > 0.0 && f.max_rate > 0.0 {
                    m.max_rate.max(f.max_rate)
                } else {
                    0.0
                },
                fit: true,
            }));
        }
        most
    }

    /// For the producer that takes samples from the network: how long it
    /// should keep them, at least, against jitter.
    pub fn set_hold(&self, time: Duration) {
        self.hold.store(time.as_millis() as u64, Ordering::Release);
    }

    pub fn hold(&self) -> Duration {
        Duration::from_millis(self.hold.load(Ordering::Acquire))
    }

    /// Someone reads a track of this source.
    pub fn wanted(&self) -> bool {
        self.readers.load(Ordering::Acquire) > 0
    }

    /// More than one reads.
    pub fn shared(&self) -> bool {
        self.readers.load(Ordering::Acquire) > 1
    }

    /// A live track of this source exists.
    pub fn in_use(&self) -> bool {
        !lock(&self.tracks).is_empty()
    }

    pub fn push_video(&self, frame: Arc<VideoFrame>) {
        self.set_video_size(frame.width, frame.height);
        self.push(&Sample::Video(frame));
    }

    pub fn push_audio(&self, block: Arc<AudioBlock>) {
        self.push(&Sample::Audio(block));
    }

    fn push(&self, sample: &Sample) {
        if self.wanted() && !self.ended() {
            for track in self.live() {
                track.deliver(sample);
            }
        }
    }

    fn live(&self) -> Vec<Arc<Track>> {
        lock(&self.tracks)
            .iter()
            .filter_map(Weak::upgrade)
            .collect()
    }

    /// The size of the pictures to come (pushing frames sets it too).
    pub fn set_video_size(&self, width: u32, height: u32) {
        self.size.store(
            u64::from(width) << 32 | u64::from(height),
            Ordering::Release,
        );
    }

    pub fn video_size(&self) -> Option<(u32, u32)> {
        match self.size.load(Ordering::Acquire) {
            0 => None,
            v => Some(((v >> 32) as u32, v as u32)),
        }
    }

    /// The producer has nothing to give for now (`mute`/`unmute` events).
    pub fn set_muted(&self, muted: bool) {
        if self.muted.swap(muted, Ordering::AcqRel) != muted {
            self.changed();
        }
    }

    pub fn muted(&self) -> bool {
        self.muted.load(Ordering::Acquire)
    }

    /// The producer is gone for good (`ended` event).
    pub fn end(&self) {
        if !self.ended.swap(true, Ordering::AcqRel) {
            self.changed();
            self.idle();
        }
    }

    pub fn ended(&self) -> bool {
        self.ended.load(Ordering::Acquire)
    }

    fn changed(&self) {
        for track in self.live() {
            track.changed();
        }
    }

    fn idle(&self) {
        let waiting = lock(&self.on_idle).take();
        for then in waiting.into_iter().flatten() {
            then();
        }
    }

    fn remove(&self, track: *const Track) {
        let mut tracks = lock(&self.tracks);
        tracks.retain(|t| t.as_ptr() != track);
        let empty = tracks.is_empty();
        drop(tracks);
        if empty {
            self.idle();
        }
    }
}

/// The picture a track hands out: its source's, cropped and scaled.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VideoFormat {
    pub width: u32,
    pub height: u32,
    /// Frames above this rate are dropped (0: none).
    pub max_rate: f64,
    /// `width` × `height` only bounds the picture: it keeps its shape and
    /// never grows (a shared screen or window).
    pub fit: bool,
}

impl VideoFormat {
    /// The size a `width` × `height` picture gets.
    pub fn size(&self, width: u32, height: u32) -> (u32, u32) {
        if !self.fit {
            return (self.width, self.height);
        }
        if width <= self.width && height <= self.height {
            return (width, height);
        }
        let by = (f64::from(self.width) / f64::from(width))
            .min(f64::from(self.height) / f64::from(height));
        // (Even sides, as video wants them.)
        let side = |v: u32| (((f64::from(v) * by / 2.0).round() as u32) * 2).max(2);
        (side(width), side(height))
    }
}

/// What a track gave out ([`Track::stats`]); audio is counted in frames of
/// [`AUDIO_RATE`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TrackStats {
    pub delivered: u64,
    /// Pictures left out for the frame rate asked for.
    pub discarded: u64,
    /// All that came, also what the page had no room for.
    pub total: u64,
    /// Milliseconds between the capture of sound and its delivery: the last
    /// ones, the mean, the least and the most since they were reset.
    pub latency: f64,
    pub average: f64,
    pub least: f64,
    pub most: f64,
    count: u64,
}

impl TrackStats {
    fn late(&mut self, ms: f64) {
        self.latency = ms;
        self.count += 1;
        if self.count == 1 {
            (self.average, self.least, self.most) = (ms, ms, ms);
        } else {
            self.average += (ms - self.average) / self.count as f64;
            self.least = self.least.min(ms);
            self.most = self.most.max(ms);
        }
    }
}

/// One `MediaStreamTrack`. Stops when dropped.
pub struct Track {
    source: Arc<TrackSource>,
    enabled: AtomicBool,
    stopped: AtomicBool,
    format: Mutex<Option<VideoFormat>>,
    out: Mutex<Out>,
    watcher: Mutex<Option<TrackNotify>>,
    budget: OnceLock<Arc<FrameBudget>>,
    hint: Mutex<Hint>,
}

/// `MediaStreamTrack.contentHint` of pictures.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Hint {
    #[default]
    None,
    /// Smooth movement first.
    Motion,
    /// Sharp pictures first (`detail` and `text`).
    Detail,
}

#[derive(Default)]
struct Out {
    queues: Vec<Arc<Queue>>,
    /// The picture of a disabled track.
    black: Option<Arc<VideoFrame>>,
    /// Timestamp from which the next frame is due ([`VideoFormat::max_rate`]).
    due_us: i64,
    stats: TrackStats,
}

impl fmt::Debug for Track {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Track")
            .field("kind", &self.kind())
            .field("live", &self.live())
            .finish_non_exhaustive()
    }
}

impl Track {
    /// A new track of `source` (also how a track is cloned).
    pub fn new(source: &Arc<TrackSource>) -> Arc<Track> {
        let track = Arc::new(Track {
            source: Arc::clone(source),
            enabled: AtomicBool::new(true),
            stopped: AtomicBool::new(false),
            format: Mutex::new(None),
            out: Mutex::default(),
            watcher: Mutex::new(None),
            budget: OnceLock::new(),
            hint: Mutex::default(),
        });
        lock(&source.tracks).push(Arc::downgrade(&track));
        track
    }

    pub fn source(&self) -> &Arc<TrackSource> {
        &self.source
    }

    /// Count this track's pictures against `budget` (once, before script
    /// gets the track).
    pub fn charge(&self, budget: Arc<FrameBudget>) {
        let _ = self.budget.set(budget);
    }

    /// The budget of the page that has the track.
    pub fn budget(&self) -> Option<&Arc<FrameBudget>> {
        self.budget.get()
    }

    /// `make` a frame of this track's own, if the budget has room.
    fn own_frame(
        &self,
        bytes: usize,
        make: impl FnOnce() -> VideoFrame,
    ) -> Option<Arc<VideoFrame>> {
        let make = || Arc::new(make());
        match self.budget() {
            Some(budget) => budget.make(bytes, make),
            None => Some(make()),
        }
    }

    pub fn kind(&self) -> TrackKind {
        self.source.kind
    }

    /// A disabled track gives black frames and silence.
    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Release);
    }

    pub fn enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    pub fn muted(&self) -> bool {
        self.source.muted()
    }

    /// `readyState == "live"`.
    pub fn live(&self) -> bool {
        !self.stopped.load(Ordering::Acquire) && !self.source.ended()
    }

    /// `MediaStreamTrack.stop()`.
    pub fn stop(&self) {
        if !self.stopped.swap(true, Ordering::AcqRel) {
            self.source.remove(self);
            self.close();
        }
    }

    /// Crop and scale this track's pictures (`None`: as they come), at most
    /// to [`picture_size`].
    pub fn set_video_format(&self, format: Option<VideoFormat>) {
        *lock(&self.format) = format.map(|f| {
            if f.fit {
                return f;
            }
            let (width, height) = picture_size(f.width, f.height);
            VideoFormat { width, height, ..f }
        });
        self.source.stirred();
    }

    pub fn video_format(&self) -> Option<VideoFormat> {
        *lock(&self.format)
    }

    pub fn set_hint(&self, hint: Hint) {
        *lock(&self.hint) = hint;
    }

    pub fn hint(&self) -> Hint {
        *lock(&self.hint)
    }

    /// Whether an encoder should rather lose pictures than sharpness.
    pub fn detailed(&self) -> bool {
        match self.hint() {
            Hint::None => self.source.detailed.load(Ordering::Acquire),
            hint => hint == Hint::Detail,
        }
    }

    /// The size this track's pictures have, once known.
    pub fn video_size(&self) -> Option<(u32, u32)> {
        match *lock(&self.format) {
            Some(f) if !f.fit => Some((f.width, f.height)),
            Some(f) => self.source.video_size().map(|(w, h)| f.size(w, h)),
            None => self.source.video_size(),
        }
    }

    /// Counted while the source has a reader (it produces nothing without).
    pub fn stats(&self) -> TrackStats {
        lock(&self.out).stats
    }

    /// The latencies start anew from the last one.
    pub fn reset_latency(&self) {
        let stats = &mut lock(&self.out).stats;
        stats.count = 0;
        if stats.latency > 0.0 {
            stats.late(stats.latency);
        }
    }

    /// Called whenever `muted` or `live` changed by the source's doing.
    pub fn watch(&self, notify: Option<TrackNotify>) {
        *lock(&self.watcher) = notify;
    }

    /// Read this track. At most `capacity` samples wait (the oldest is
    /// dropped); `notify` runs after each arrival and when the track ended.
    pub fn reader(self: &Arc<Self>, capacity: usize, notify: Option<TrackNotify>) -> TrackReader {
        let queue = Arc::new(Queue {
            samples: Mutex::default(),
            arrived: Condvar::new(),
            capacity: capacity.max(1),
            notify,
            counts: Default::default(),
        });
        // Checked under the lock that `close` takes after the track ended.
        let mut out = lock(&self.out);
        if self.live() {
            self.source.readers.fetch_add(1, Ordering::AcqRel);
            self.source.subscriptions.fetch_add(1, Ordering::AcqRel);
            out.queues.push(Arc::clone(&queue));
        }
        drop(out);
        self.source.stirred();
        TrackReader {
            track: Arc::clone(self),
            queue,
        }
    }

    fn deliver(&self, sample: &Sample) {
        let mut out = lock(&self.out);
        let at = match sample {
            Sample::Video(_) => {
                out.stats.total += 1;
                0
            }
            Sample::Audio(block) => {
                let frames = block.frames() as u64;
                out.stats.total += frames;
                out.stats.delivered += frames;
                block.timestamp_us
            }
        };
        if at > 0 {
            out.stats.late((now_us() - at).max(0) as f64 / 1000.0);
        }
        if out.queues.is_empty() {
            return;
        }
        let sample = match sample {
            Sample::Video(frame) => {
                let format = *lock(&self.format);
                let rate = format.map_or(0.0, |f| f.max_rate);
                if rate > 0.0 {
                    let step = (1e6 / rate) as i64;
                    let at = frame.timestamp_us;
                    // An eighth of a frame early is on time.
                    if at + step / 8 < out.due_us && out.due_us - at <= step {
                        out.stats.discarded += 1;
                        return;
                    }
                    let late = at - out.due_us;
                    out.due_us = if (0..step).contains(&late) || (-step / 8..0).contains(&late) {
                        out.due_us + step
                    } else {
                        at + step
                    };
                }
                let (w, h) = format.map_or((frame.width, frame.height), |f| {
                    f.size(frame.width, frame.height)
                });
                let bytes = frame.format.size(w, h);
                let shown = if !self.enabled() {
                    let old = out.black.take().filter(|b| {
                        (b.width, b.height, b.format) == (w, h, frame.format)
                            && Arc::strong_count(b) == 1
                    });
                    let at = frame.timestamp_us;
                    let black = match old {
                        Some(mut old) => {
                            // Readers tell frames apart by their time.
                            // (Nobody else has it, so nothing is copied.)
                            Arc::make_mut(&mut old).timestamp_us = at;
                            let room = self.budget().is_none_or(|b| b.keep(&old));
                            room.then_some(old)
                        }
                        None => self.own_frame(bytes, || VideoFrame::black(w, h, frame.format, at)),
                    };
                    out.black.clone_from(&black);
                    black
                } else if (w, h) == (frame.width, frame.height) {
                    let room = self.budget().is_none_or(|b| b.keep(frame));
                    room.then(|| Arc::clone(frame))
                } else {
                    self.own_frame(bytes, || frame.crop_and_scale(w, h))
                };
                let Some(shown) = shown else { return };
                out.stats.delivered += 1;
                Sample::Video(shown)
            }
            Sample::Audio(block) if !self.enabled() => Sample::Audio(Arc::new(AudioBlock {
                samples: vec![0.0; block.samples.len()],
                ..**block
            })),
            Sample::Audio(_) => sample.clone(),
        };
        for queue in &out.queues {
            queue.push(sample.clone());
        }
        // Outside the lock: a consumer may drop its reader from `notify`.
        let queues = out.queues.clone();
        drop(out);
        for queue in queues {
            queue.wake();
        }
    }

    fn changed(&self) {
        let watcher = lock(&self.watcher).clone();
        if let Some(watcher) = watcher {
            watcher();
        }
        if !self.live() {
            self.close();
        }
    }

    /// Tell the readers that nothing follows.
    fn close(&self) {
        let queues = std::mem::take(&mut lock(&self.out).queues);
        self.source
            .readers
            .fetch_sub(queues.len(), Ordering::AcqRel);
        for queue in queues {
            // A waiting reader checks `live` under this lock.
            drop(lock(&queue.samples));
            queue.wake();
        }
    }
}

impl Drop for Track {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Queue {
    samples: Mutex<VecDeque<Sample>>,
    arrived: Condvar,
    capacity: usize,
    notify: Option<TrackNotify>,
    /// Samples that came, and those dropped for newer ones.
    counts: [AtomicU64; 2],
}

impl Queue {
    fn push(&self, sample: Sample) {
        let mut samples = lock(&self.samples);
        self.counts[0].fetch_add(1, Ordering::AcqRel);
        if samples.len() >= self.capacity {
            samples.pop_front();
            self.counts[1].fetch_add(1, Ordering::AcqRel);
        }
        samples.push_back(sample);
    }

    fn wake(&self) {
        self.arrived.notify_all();
        if let Some(notify) = &self.notify {
            notify();
        }
    }
}

/// A subscription to a [`Track`] (keeps the track object, not the page's
/// `stop()`, from going away).
pub struct TrackReader {
    track: Arc<Track>,
    queue: Arc<Queue>,
}

impl fmt::Debug for TrackReader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TrackReader")
            .field("track", &self.track)
            .finish_non_exhaustive()
    }
}

impl TrackReader {
    pub fn track(&self) -> &Arc<Track> {
        &self.track
    }

    /// Samples that came, and how many of them were dropped for newer ones.
    pub fn counts(&self) -> [u64; 2] {
        [0, 1].map(|at| self.queue.counts[at].load(Ordering::Acquire))
    }

    /// The oldest waiting sample.
    pub fn try_next(&self) -> Option<Sample> {
        lock(&self.queue.samples).pop_front()
    }

    /// The newest waiting sample; older ones are dropped.
    pub fn latest(&self) -> Option<Sample> {
        let mut samples = lock(&self.queue.samples);
        let last = samples.pop_back();
        samples.clear();
        last
    }

    /// Wait for a sample; `None` after `timeout` or when the track ended.
    pub fn next(&self, timeout: Duration) -> Option<Sample> {
        let samples = lock(&self.queue.samples);
        self.queue
            .arrived
            .wait_timeout_while(samples, timeout, |s| s.is_empty() && self.track.live())
            .unwrap_or_else(|e| e.into_inner())
            .0
            .pop_front()
    }

    /// The track ended and every sample was read.
    pub fn finished(&self) -> bool {
        !self.track.live() && lock(&self.queue.samples).is_empty()
    }
}

impl Drop for TrackReader {
    fn drop(&mut self) {
        let mut out = lock(&self.track.out);
        let before = out.queues.len();
        out.queues.retain(|q| !Arc::ptr_eq(q, &self.queue));
        if out.queues.len() != before {
            self.track.source.readers.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(width: u32, height: u32, at: i64) -> Arc<VideoFrame> {
        let mut f = VideoFrame::black(width, height, PixelFormat::I420, at);
        f.data.fill(100);
        Arc::new(f)
    }

    fn source(kind: TrackKind) -> (Arc<TrackSource>, Arc<AtomicUsize>) {
        let idle = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&idle);
        let s = TrackSource::new(kind, move || {
            count.fetch_add(1, Ordering::SeqCst);
        });
        (s, idle)
    }

    #[test]
    fn tracks_count_what_came_and_what_they_gave() {
        let (src, _) = source(TrackKind::Video);
        let track = Track::new(&src);
        let _reader = track.reader(8, None);
        track.set_video_format(Some(VideoFormat {
            width: 4,
            height: 4,
            max_rate: 10.0,
            fit: false,
        }));
        for i in 0..4 {
            src.push_video(frame(4, 4, 1_000_000 + i * 50_000));
        }
        let s = track.stats();
        assert_eq!((s.delivered, s.discarded, s.total), (2, 2, 4));
        let (src, _) = source(TrackKind::Audio);
        let track = Track::new(&src);
        let _reader = track.reader(8, None);
        std::thread::sleep(Duration::from_millis(3));
        for late in [2_000, 1_000] {
            src.push_audio(Arc::new(AudioBlock {
                channels: 2,
                timestamp_us: now_us() - late,
                samples: vec![0.0; 960],
            }));
        }
        let s = track.stats();
        assert_eq!((s.delivered, s.total), (960, 960));
        assert!(s.least >= 1.0 && s.most >= 2.0 && s.latency < s.most);
        track.reset_latency();
        let s = track.stats();
        assert_eq!(
            (s.least, s.average, s.most),
            (s.latency, s.latency, s.latency)
        );
    }

    #[test]
    fn samples_are_shared_and_queues_bounded() {
        let (src, _) = source(TrackKind::Video);
        let track = Track::new(&src);
        assert!(!src.wanted());
        let (a, b) = (track.reader(2, None), track.reader(8, None));
        assert!(src.wanted());
        let frames: Vec<_> = (0..4).map(|i| frame(4, 4, i)).collect();
        for f in &frames {
            src.push_video(Arc::clone(f));
        }
        let Some(Sample::Video(first)) = a.try_next() else {
            panic!("no frame");
        };
        assert!(
            Arc::ptr_eq(&first, &frames[2]),
            "oldest dropped, not copied"
        );
        assert!(matches!(b.latest(), Some(Sample::Video(f)) if Arc::ptr_eq(&f, &frames[3])));
        assert!(b.try_next().is_none());
        drop((a, b));
        assert!(!src.wanted());
    }

    #[test]
    fn pictures_stay_within_limits_whatever_the_page_asks_for() {
        for (w, h) in [
            (u32::MAX, u32::MAX),
            (u32::MAX, 1),
            (0, 0),
            (100_000, 90_000),
        ] {
            let (w, h) = picture_size(w, h);
            assert!(w > 0 && h > 0 && u64::from(w) * u64::from(h) <= MAX_PIXELS);
        }
        assert_eq!(picture_size(3840, 2160), (3840, 2160));
        assert_eq!(picture_size(100_000, 50_000), (5792, 2896));
        let (src, _) = source(TrackKind::Video);
        let track = Track::new(&src);
        track.set_video_format(Some(VideoFormat {
            width: 100_000,
            height: 100_000,
            max_rate: 0.0,
            fit: false,
        }));
        assert_eq!(track.video_size(), Some((4096, 4096)));
        assert_eq!(
            PixelFormat::Rgba.size(u32::MAX, u32::MAX),
            usize::MAX,
            "no wrapping"
        );
    }

    #[test]
    fn fitted_pictures_keep_their_shape_and_tell_the_source_what_is_wanted() {
        let bound = |width, height, max_rate| {
            Some(VideoFormat {
                width,
                height,
                max_rate,
                fit: true,
            })
        };
        let (src, _) = source(TrackKind::Video);
        let stirred = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&stirred);
        src.on_stir(Arc::new(move || {
            count.fetch_add(1, Ordering::SeqCst);
        }));
        let (a, b) = (Track::new(&src), Track::new(&src));
        a.set_video_format(bound(16, 100, 5.0));
        b.set_video_format(bound(8, 8, 30.0));
        assert_eq!(src.demand(), None, "nobody reads");
        let reader = a.reader(4, None);
        assert_eq!(src.demand(), bound(16, 100, 5.0));
        let other = b.reader(4, None);
        assert_eq!(src.demand(), bound(16, 100, 30.0));
        assert_eq!(stirred.load(Ordering::SeqCst), 4);
        src.push_video(frame(64, 32, 1));
        let size = |r: &TrackReader| match r.try_next() {
            Some(Sample::Video(f)) => (f.width, f.height),
            _ => panic!("no frame"),
        };
        assert_eq!((size(&reader), size(&other)), ((16, 8), (8, 4)));
        assert_eq!(a.video_size(), Some((16, 8)));
        src.push_video(frame(6, 4, 2_000_000));
        assert_eq!(size(&reader), (6, 4), "small ones stay");
        b.set_video_format(None);
        assert_eq!(src.demand(), None, "one takes all there is");
    }

    #[test]
    fn a_tab_has_one_budget_for_all_its_pictures() {
        let budget = FrameBudget::of(Some(TabId(77)));
        assert!(Arc::ptr_eq(&budget, &FrameBudget::of(Some(TabId(77)))));
        assert!(!Arc::ptr_eq(&budget, &FrameBudget::of(Some(TabId(78)))));
        let (src, _) = source(TrackKind::Video);
        // Copies of their own (scaled, black) and one that is shared.
        let tracks: Vec<_> = (0..6)
            .map(|i| {
                let track = Track::new(&src);
                track.charge(Arc::clone(&budget));
                track.set_enabled(i != 1);
                track.set_video_format((i > 1).then_some(VideoFormat {
                    width: 4,
                    height: 4,
                    max_rate: 0.0,
                    fit: false,
                }));
                let reader = track.reader(1, None);
                (track, reader)
            })
            .collect();
        let got = || {
            tracks
                .iter()
                .map(|t| u32::from(t.1.try_next().is_some()))
                .sum::<u32>()
        };
        src.push_video(frame(8, 8, 1));
        assert_eq!(got(), 6);
        // With all but some of it taken, only what fits is made; what is
        // free again is used again.
        let one = PixelFormat::I420.size(8, 8);
        let small = PixelFormat::I420.size(4, 4);
        let black = one; // (Kept by its track.)
        let rest = budget
            .reserve(FrameBudget::MAX - black - one - small)
            .unwrap();
        assert!(budget.reserve(FrameBudget::MAX).is_none());
        src.push_video(frame(8, 8, 2));
        assert_eq!(got(), 3, "the shared one, the black one and a small one");
        drop(rest);
        src.push_video(frame(8, 8, 3));
        assert_eq!(got(), 6);
    }

    #[test]
    fn the_source_goes_idle_once_with_its_last_track() {
        let (src, idle) = source(TrackKind::Audio);
        let track = Track::new(&src);
        let clone = Track::new(track.source());
        let reader = clone.reader(1, None);
        track.stop();
        track.stop();
        assert_eq!(idle.load(Ordering::SeqCst), 0);
        assert!(clone.live());
        clone.stop();
        assert_eq!(idle.load(Ordering::SeqCst), 1);
        assert!(reader.finished() && !src.wanted());
        assert!(
            reader.next(Duration::from_secs(60)).is_none(),
            "returns at once"
        );
        drop((track, clone, reader));
        src.end();
        assert_eq!(idle.load(Ordering::SeqCst), 1);
        let late = Arc::clone(&idle);
        src.when_idle(move || {
            late.fetch_add(1, Ordering::SeqCst);
        });
        assert_eq!(idle.load(Ordering::SeqCst), 2, "told at once");
    }

    #[test]
    fn ending_the_source_wakes_readers_and_watchers() {
        let (src, idle) = source(TrackKind::Audio);
        let track = Track::new(&src);
        let told = Arc::new(AtomicUsize::new(0));
        let t = Arc::clone(&told);
        track.watch(Some(Arc::new(move || {
            t.fetch_add(1, Ordering::SeqCst);
        })));
        src.set_muted(true);
        src.set_muted(true);
        assert_eq!(told.load(Ordering::SeqCst), 1);
        let reader = track.reader(4, None);
        std::thread::scope(|s| {
            let waiting = s.spawn(|| reader.next(Duration::from_secs(60)));
            src.end();
            assert!(waiting.join().unwrap().is_none());
        });
        assert_eq!(told.load(Ordering::SeqCst), 2);
        assert_eq!(idle.load(Ordering::SeqCst), 1);
        assert!(!track.live());
    }

    #[test]
    fn disabled_tracks_give_black_and_silence_to_their_own_readers_only() {
        let (src, _) = source(TrackKind::Video);
        let (on, off) = (Track::new(&src), Track::new(&src));
        off.set_enabled(false);
        let (r_on, r_off) = (on.reader(4, None), off.reader(4, None));
        src.push_video(frame(6, 2, 7));
        assert!(matches!(r_on.try_next(), Some(Sample::Video(f)) if f.data[0] == 100));
        let Some(Sample::Video(f)) = r_off.try_next() else {
            panic!("no frame");
        };
        assert_eq!((f.width, f.height, f.timestamp_us), (6, 2, 7));
        assert_eq!((f.data[0], *f.data.last().unwrap()), (16, 128));

        let (src, _) = source(TrackKind::Audio);
        let track = Track::new(&src);
        track.set_enabled(false);
        let reader = track.reader(4, None);
        src.push_audio(Arc::new(AudioBlock {
            channels: 1,
            timestamp_us: 3,
            samples: vec![0.5; 480],
        }));
        let Some(Sample::Audio(b)) = reader.try_next() else {
            panic!("no block");
        };
        assert_eq!((b.frames(), b.timestamp_us), (480, 3));
        assert!(b.samples.iter().all(|s| *s == 0.0));
    }

    #[test]
    fn a_track_format_scales_crops_and_limits_the_rate() {
        let (src, _) = source(TrackKind::Video);
        let track = Track::new(&src);
        track.set_video_format(Some(VideoFormat {
            width: 4,
            height: 4,
            max_rate: 10.0,
            fit: false,
        }));
        let reader = track.reader(100, None);
        // Left and right thirds bright, the middle dark: cropping to a
        // square leaves the middle.
        let mut wide = VideoFrame::black(24, 8, PixelFormat::Rgba, 0);
        for (i, px) in wide.data.chunks_exact_mut(4).enumerate() {
            let x = i % 24;
            px[0] = if (8..16).contains(&x) { 10 } else { 250 };
        }
        for i in 0..30 {
            wide.timestamp_us = i * 33_333;
            src.push_video(Arc::new(wide.clone()));
        }
        let mut count = 0;
        while let Some(Sample::Video(f)) = reader.try_next() {
            assert_eq!((f.width, f.height, f.data.len()), (4, 4, 64));
            assert!(f.data.chunks_exact(4).all(|p| p[0] == 10), "{:?}", f.data);
            count += 1;
        }
        assert_eq!(count, 10);
        assert_eq!(track.video_size(), Some((4, 4)));
        assert_eq!(src.video_size(), Some((24, 8)));
    }
}
