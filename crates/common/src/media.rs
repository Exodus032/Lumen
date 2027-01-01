//! Media contract: `<video>`/`<audio>` playback, MSE and shared frames.
//!
//! `lumen-media` implements the decoding/playback side ([`MediaPlayer`],
//! [`VideoSurface`] and [`MediaService`]); `lumen-script` owns the players'
//! lifetime and the JS state machine; the page maps media elements to
//! surfaces through [`VideoMap`]; layout emits [`crate::layout::VideoFragment`]s,
//! paint emits [`crate::display::DisplayItem::Video`] and the shell rasterizes
//! them. Frames are shared through [`ImageRef`]; the contract never copies
//! pixel buffers.
//!
//! Threading: a [`MediaPlayer`] lives on the tab thread (it is not `Send`),
//! but its [`VideoSurface`] is `Send + Sync` and shared with layout, paint and
//! the shell. Everything else here is plain data.

use std::collections::HashMap;
use std::fmt;
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use crate::dom::{Document, NodeId};
use crate::geom::Rect;
use crate::image::ImageRef;
use crate::net::{Fetcher, Request};
use crate::tracks::{Sample, Track, TrackReader, TrackSource};

/// Largest frame a surface holds; bigger streams are refused by
/// `is_type_supported` (width/height params) or downscaled 2:1.
pub const MAX_VIDEO_FRAME: (u32, u32) = (1920, 1080);

/// `HTMLMediaElement.canPlayType` result (the empty string maps to [`No`]).
///
/// [`No`]: CanPlay::No
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CanPlay {
    No,
    Maybe,
    Probably,
}

impl CanPlay {
    pub const fn as_str(self) -> &'static str {
        match self {
            CanPlay::No => "",
            CanPlay::Maybe => "maybe",
            CanPlay::Probably => "probably",
        }
    }
}

/// `HTMLMediaElement.readyState`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ReadyState {
    #[default]
    HaveNothing,
    HaveMetadata,
    HaveCurrentData,
    HaveFutureData,
    HaveEnoughData,
}

/// `MediaError.code`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MediaErrorCode {
    Aborted = 1,
    Network = 2,
    Decode = 3,
    SrcNotSupported = 4,
}

/// Reported by a player, drained in order by `MediaPlayer::take_events`.
#[derive(Clone, Debug, PartialEq)]
pub enum PlayerEvent {
    /// Script derives `loadedmetadata`/`loadeddata`/`canplay`/`canplaythrough`/
    /// `waiting`/`playing` from the transitions.
    ReadyState(ReadyState),
    /// Seconds; `f64::INFINITY` = unbounded.
    Duration(f64),
    /// Video dimensions became known (`resize`).
    VideoSize(u32, u32),
    /// Bytes arrived (progressive).
    Progress,
    /// The whole resource was fetched → `networkState` IDLE + `suspend`.
    Loaded,
    /// The last requested seek finished.
    Seeked,
    /// The media states how it is encrypted: the type of this initialization
    /// data (`cenc`, `webm`) and the data.
    Encrypted(&'static str, Vec<u8>),
    /// Playback cannot go on without (another) key.
    WaitingForKey,
    Ended,
    Error(MediaErrorCode, String),
}

/// Snapshot of a player's playback state (`HTMLMediaElement` getters).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlayerState {
    pub current_time: f64,
    /// Seconds; NaN = unknown.
    pub duration: f64,
    pub buffered: Vec<(f64, f64)>,
    pub video_size: Option<(u32, u32)>,
    pub has_audio: bool,
    pub frames_decoded: u32,
    pub frames_dropped: u32,
    pub frames_presented: u32,
    /// Encoded bytes given to the decoders.
    pub audio_bytes_decoded: u64,
    pub video_bytes_decoded: u64,
}

/// Where a player gets its media bytes.
#[allow(clippy::large_enum_variant)] // one `Request` per player; a box would add an allocation on the tab thread for no benefit
pub enum PlayerSource {
    /// Progressive: the player fetches `request` itself on its own thread in
    /// bounded `Range` chunks (the caller sets `CacheMode::NoStore`, referrer,
    /// `top_level` and credentials).
    Url {
        request: Request,
        fetcher: Arc<dyn Fetcher>,
    },
    /// MSE: bytes arrive through `MediaPlayer::append`.
    MediaSource,
    /// `srcObject`: live tracks, set with [`MediaPlayer::set_tracks`].
    Stream,
}

/// The bytes of a pixel in memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixelOrder {
    /// Red, green, blue, 255.
    Rgba,
    /// The number `0x00RRGGBB`.
    Window,
}

/// The pixels a picture is drawn into ([`VideoSurface::draw`]).
pub struct PictureTarget<'a> {
    pub bytes: &'a mut [u8],
    /// Pixels from one row in `bytes` to the next.
    pub stride: usize,
    /// The pixel that `bytes` begins with.
    pub origin: (usize, usize),
    /// The columns and rows to draw.
    pub x: Range<usize>,
    pub y: Range<usize>,
    pub order: PixelOrder,
    /// Where all of the picture lies, in pixels.
    pub place: Rect,
}

/// The pixels of one media element, shared by the player threads, the page's
/// [`VideoMap`], layout fragments, display lists and the shell.
pub trait VideoSurface: Send + Sync {
    /// Frame to show now: premultiplied RGBA8, opaque, upright. It may be
    /// smaller than the video: large enough for [`Self::shown_at`].
    /// `None` before the first frame and for audio.
    fn current_frame(&self) -> Option<ImageRef>;
    /// The same with all of its pixels, for script.
    fn whole_frame(&self) -> Option<ImageRef> {
        self.current_frame()
    }
    /// Whether there is a frame to show.
    fn has_frame(&self) -> bool {
        false
    }
    /// Draw the current frame, scaled, over what is there: for the screen,
    /// without making an image of it. `false`: nothing was drawn; ask for
    /// [`Self::current_frame`] instead.
    fn draw(&self, to: &mut PictureTarget<'_>) -> bool {
        let _ = to;
        false
    }
    /// The size in device pixels the whole picture is painted at.
    fn shown_at(&self, width: u32, height: u32) {
        let _ = (width, height);
    }
    /// Changes whenever [`Self::current_frame`] or [`Self::controls`] changes.
    fn serial(&self) -> u64;
    /// Natural size in CSS px once metadata is known (pixel aspect applied).
    fn video_size(&self) -> Option<(u32, u32)>;
    fn controls(&self) -> ControlsState;
    /// Nothing was played and the position never moved: a poster, if there is
    /// one, still covers the frames.
    fn untouched(&self) -> bool {
        false
    }
    /// Whether the element is near the viewport. Far from it a video that
    /// does not decode may drop its picture and decode it again later;
    /// [`Self::current_frame`] waits for it if it is not back yet.
    fn set_near(&self, near: bool) {
        let _ = near;
    }
    /// The native control with keyboard focus ([`ControlsState::focused`]).
    fn set_focused_part(&self, part: Option<MediaPart>) {
        let _ = part;
    }
    /// Whether a caption track is showing ([`ControlsState::captions`]).
    fn set_captions(&self, on: bool) {
        let _ = on;
    }
    /// The picture is in a window of its own (`requestPictureInPicture()`):
    /// where the element is something else shows.
    fn set_away(&self, away: bool) {
        let _ = away;
    }
    fn is_away(&self) -> bool {
        false
    }
}

/// Which native controls bar a media element shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ControlsBar {
    #[default]
    None,
    Audio {
        speed: bool,
    },
    /// With a fullscreen button, and where there are `captions`, or the video
    /// may have a window of its own (`picture`), one for that.
    Video {
        captions: bool,
        picture: bool,
        /// `controlslist` may take these two away.
        speed: bool,
        fullscreen: bool,
    },
}

impl ControlsBar {
    /// That of a video without anything special.
    pub const VIDEO: ControlsBar = ControlsBar::Video {
        captions: false,
        picture: true,
        speed: true,
        fullscreen: true,
    };
    pub const AUDIO: ControlsBar = ControlsBar::Audio { speed: true };

    /// The bar of the `<video controls>` or `<audio controls>` `element`.
    pub fn of(doc: &Document, element: NodeId) -> ControlsBar {
        let Some(e) = doc.element(element) else {
            return ControlsBar::None;
        };
        let list = e.attr("controlslist").unwrap_or("");
        let allows = |no: &str| {
            !list
                .split_ascii_whitespace()
                .any(|word| word.eq_ignore_ascii_case(no))
        };
        let speed = allows("noplaybackrate");
        if !e.is("video") {
            return ControlsBar::Audio { speed };
        }
        let captions = doc.children(element).any(|child| {
            doc.element(child).is_some_and(|e| {
                e.is("track")
                    && e.attr("kind").is_none_or(|k| {
                        k.eq_ignore_ascii_case("subtitles") || k.eq_ignore_ascii_case("captions")
                    })
            })
        });
        ControlsBar::Video {
            captions,
            picture: !e.has_attr("disablepictureinpicture"),
            speed,
            fullscreen: allows("nofullscreen"),
        }
    }
}

/// One of the native media controls; the order is Tab's (Chrome).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaPart {
    Play,
    Timeline,
    Volume,
    Mute,
    /// How fast it plays; each press takes the next speed.
    Speed,
    Captions,
    /// A window of its own.
    Picture,
    Fullscreen,
}

impl MediaPart {
    pub const ALL: [MediaPart; 8] = [
        MediaPart::Play,
        MediaPart::Timeline,
        MediaPart::Volume,
        MediaPart::Mute,
        MediaPart::Speed,
        MediaPart::Captions,
        MediaPart::Picture,
        MediaPart::Fullscreen,
    ];
}

/// State the native controls overlay draws.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ControlsState {
    pub paused: bool,
    pub muted: bool,
    pub position: f64,
    pub duration: f64,
    /// `0.0..=1.0`, whether or not it is muted.
    pub volume: f64,
    /// 1.0: normal speed.
    pub rate: f64,
    /// A caption track is showing.
    pub captions: bool,
    /// The control drawn with a focus ring.
    pub focused: Option<MediaPart>,
    /// There is nothing to play: the bar is grey.
    pub idle: bool,
}

/// What a media element with controls shows before it has a source.
struct NoSource;

impl VideoSurface for NoSource {
    fn current_frame(&self) -> Option<ImageRef> {
        None
    }

    fn serial(&self) -> u64 {
        0
    }

    fn video_size(&self) -> Option<(u32, u32)> {
        None
    }

    fn controls(&self) -> ControlsState {
        ControlsState {
            paused: true,
            volume: 1.0,
            rate: 1.0,
            idle: true,
            ..ControlsState::default()
        }
    }
}

/// The surface of media elements without a source: only their bar shows.
pub fn no_source() -> VideoSurfaceRef {
    static SURFACE: OnceLock<VideoSurfaceRef> = OnceLock::new();
    SURFACE
        .get_or_init(|| VideoSurfaceRef(Arc::new(NoSource)))
        .clone()
}

/// `Arc<dyn VideoSurface>` with pointer equality (fragments and display items
/// derive `PartialEq`).
#[derive(Clone)]
pub struct VideoSurfaceRef(pub Arc<dyn VideoSurface>);

impl PartialEq for VideoSurfaceRef {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::addr_eq(Arc::as_ptr(&self.0), Arc::as_ptr(&other.0))
    }
}

impl fmt::Debug for VideoSurfaceRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "VideoSurface({})", self.0.serial())
    }
}

impl std::ops::Deref for VideoSurfaceRef {
    type Target = dyn VideoSurface;

    fn deref(&self) -> &Self::Target {
        &*self.0
    }
}

/// Surfaces of a document's media elements (page → layout).
pub type VideoMap = HashMap<NodeId, VideoSurfaceRef>;

/// An empty [`VideoMap`], for hosts and tests without media elements (and for
/// a document that has none yet).
pub fn empty_video_map() -> &'static VideoMap {
    static EMPTY: std::sync::LazyLock<VideoMap> = std::sync::LazyLock::new(VideoMap::new);
    &EMPTY
}

/// Identifier of one `SourceBuffer` of a player.
pub type SourceBufferId = u32;

/// Result of one `SourceBuffer.appendBuffer`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AppendResult {
    /// An initialization segment was parsed.
    pub init_segment: bool,
    /// Seconds the initialization segment states.
    pub duration: Option<f64>,
    pub buffered: Vec<(f64, f64)>,
    /// `SourceBuffer.timestampOffset`: sequence mode moves it.
    pub timestamp_offset: f64,
    /// The bytes end inside a media segment.
    pub in_segment: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum AppendError {
    QuotaExceeded,
    Decode(String),
}

/// One media element's playback engine. Owned by the script context on the tab
/// thread; `Drop` stops its threads and frees its buffers.
pub trait MediaPlayer {
    fn surface(&self) -> VideoSurfaceRef;
    fn play(&mut self);
    fn pause(&mut self);
    fn seek(&mut self, seconds: f64);
    fn set_volume(&mut self, volume: f64, muted: bool);
    fn set_rate(&mut self, rate: f64);
    /// `setSinkId()`.
    fn set_sink(&mut self, _sink: AudioSink) {}
    /// Cheap (atomics): the `currentTime` getter.
    fn current_time(&self) -> f64;
    fn state(&self) -> PlayerState;
    fn take_events(&mut self) -> Vec<PlayerEvent>;
    /// Called, on any thread, when there is an event to take. (Else whoever
    /// wants them looks now and then while the player is [`Self::active`].)
    fn set_event_waker(&mut self, _wake: Arc<dyn Fn() + Send + Sync>) {}
    /// Loading/playing/seeking or events pending → script keeps polling.
    fn active(&self) -> bool;
    /// Playing, has audio, not muted, volume > 0.
    fn audible(&self) -> bool;
    // MSE (a `Url` player answers `None` / `Err` / no-op).
    fn add_source_buffer(&mut self, mime: &str) -> Option<SourceBufferId>;
    fn remove_source_buffer(&mut self, _sb: SourceBufferId) {}
    /// Runs the segment parser synchronously (cheap) and copies samples.
    fn append(&mut self, sb: SourceBufferId, bytes: &[u8]) -> Result<AppendResult, AppendError>;
    fn remove(&mut self, sb: SourceBufferId, start: f64, end: f64) -> Vec<(f64, f64)>;
    /// `SourceBuffer.abort()`.
    fn reset_parser(&mut self, sb: SourceBufferId);
    fn set_timestamp_offset(&mut self, sb: SourceBufferId, offset: f64);
    /// `SourceBuffer.mode`: `sequence`, or `segments`.
    fn set_sequence(&mut self, _sb: SourceBufferId, _sequence: bool) {}
    fn set_append_window(&mut self, sb: SourceBufferId, start: f64, end: f64);
    fn change_type(&mut self, sb: SourceBufferId, mime: &str) -> bool;
    fn buffered(&self, sb: SourceBufferId) -> Vec<(f64, f64)>;
    fn set_duration(&mut self, seconds: f64);
    /// No more comes, unless something is appended again.
    fn end_of_stream(&mut self);
    /// Route decoded audio into a Web Audio `MediaElementAudioSourceNode`
    /// instead of the speakers (`None` detaches). Default: no-op (players
    /// without audio).
    fn set_audio_tap(&mut self, _tap: Option<Arc<AudioTap>>) {}
    /// What a [`PlayerSource::Stream`] player shows and plays (all audio
    /// tracks mixed).
    fn set_tracks(&mut self, _video: Option<Arc<Track>>, _audio: Vec<Arc<Track>>) {}
    /// False: the media came from another origin without CORS; script may not
    /// read what it plays.
    fn origin_clean(&self) -> bool {
        true
    }
    /// Whether the element is on screen. A player nobody sees may let go of
    /// what it decoded.
    fn set_visible(&mut self, _visible: bool) {}
    /// `setMediaKeys()`: where the keys of encrypted media are (`None`: it
    /// waits).
    fn set_keys(&mut self, _keys: Option<Arc<ContentKeys>>) {}
    /// `captureStream()`: also push what this player plays into these
    /// sources (`None` stops). Unreadable media is held back.
    fn set_capture(&mut self, _video: Option<Arc<TrackSource>>, _audio: Option<Arc<TrackSource>>) {}
}

/// The AES-128 keys the sessions of a `MediaKeys` object were given
/// (`org.w3.clearkey`), shared with the player that decrypts with them. They
/// are cleared with the last user.
#[derive(Default)]
pub struct ContentKeys {
    keys: Mutex<Vec<ContentKey>>,
    changes: AtomicU64,
}

struct ContentKey {
    session: u32,
    id: Vec<u8>,
    key: [u8; 16],
}

impl Drop for ContentKey {
    fn drop(&mut self) {
        self.key.fill(0);
        std::hint::black_box(&self.key);
    }
}

impl ContentKeys {
    /// `session` has this key (instead of another one with the `id`). The
    /// newest key of an `id` is used.
    pub fn insert(&self, session: u32, id: &[u8], key: [u8; 16]) {
        let mut keys = lock(&self.keys);
        keys.retain(|k| k.session != session || k.id != id);
        keys.push(ContentKey {
            session,
            id: id.to_vec(),
            key,
        });
        self.changes.fetch_add(1, Ordering::Release);
    }

    /// The session ended.
    pub fn close(&self, session: u32) {
        lock(&self.keys).retain(|k| k.session != session);
        self.changes.fetch_add(1, Ordering::Release);
    }

    pub fn get(&self, id: &[u8]) -> Option<[u8; 16]> {
        let keys = lock(&self.keys);
        keys.iter().rfind(|k| k.id == id).map(|k| k.key)
    }

    pub fn contains(&self, id: &[u8]) -> bool {
        lock(&self.keys).iter().any(|k| k.id == id)
    }

    /// Another number after every change.
    pub fn changes(&self) -> u64 {
        self.changes.load(Ordering::Acquire)
    }
}

impl fmt::Debug for ContentKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ContentKeys({})", lock(&self.keys).len())
    }
}

/// What `new MediaRecorder` and `start()` ask for.
#[derive(Clone, Debug)]
pub struct RecorderOptions {
    /// As [`MediaService::recorder_type`] accepted it.
    pub mime: String,
    pub video: Option<Arc<Track>>,
    pub audio: Option<Arc<Track>>,
    /// Bits per second.
    pub video_bitrate: u32,
    pub audio_bitrate: u32,
    /// Hand data out this often (`None`: at the end).
    pub timeslice: Option<std::time::Duration>,
}

/// What a recorder reports, from its own thread.
#[derive(Clone, Debug, PartialEq)]
pub enum RecorderEvent {
    /// The first bytes are written; the type with its real codecs.
    Started(String),
    /// Bytes of the file; one `dataavailable`.
    Data(Vec<u8>),
    Error(String),
    /// Every track ended: the recording stops by itself.
    TracksEnded,
    /// The last event: everything was handed out.
    Stopped,
}

/// A running recording. Dropping it discards what is not handed out yet.
pub trait MediaRecorder {
    fn pause(&self);
    fn resume(&self);
    /// `requestData()`: hand out what there is.
    fn flush(&self);
    /// Finish the file ([`RecorderEvent::Data`], [`RecorderEvent::Stopped`]).
    fn stop(&self);
}

/// Process-wide. Implemented by `lumen-media` (`MediaEngine`) and, for tests,
/// by [`crate::fakes::NoMedia`].
pub trait MediaService: Send + Sync {
    /// MIME + `codecs` parameter.
    fn can_play_type(&self, mime: &str) -> CanPlay;
    /// MSE `isTypeSupported`: also width/height/framerate/eotf params.
    fn is_type_supported(&self, mime: &str) -> bool;
    /// Media Capabilities: whether a supported type decodes with little work.
    fn power_efficient(&self, _mime: &str) -> bool {
        true
    }
    /// The codecs behind WebCodecs.
    fn codecs(&self) -> Option<&dyn crate::codecs::CodecService> {
        None
    }
    /// A page is about to ask for supported types: find out which decoders
    /// the system has, without making the caller wait. (Windows looks
    /// through its app packages for them, which takes 1–6 s when the package
    /// service is not running yet.)
    fn prepare(&self) {}
    fn create_player(
        &self,
        source: PlayerSource,
        video: bool,
    ) -> crate::Result<Box<dyn MediaPlayer>>;
    /// The type a recording asked for as `mime` (possibly empty) gets, for a
    /// stream with these kinds of tracks; `None`: it cannot be made.
    fn recorder_type(&self, _mime: &str, _video: bool, _audio: bool) -> Option<String> {
        None
    }
    /// Start recording. `event` runs on the recorder's thread.
    fn create_recorder(
        &self,
        _options: RecorderOptions,
        _event: Box<dyn Fn(RecorderEvent) + Send>,
    ) -> crate::Result<Box<dyn MediaRecorder>> {
        Err(crate::Error::Other("no media encoders".to_owned()))
    }
    /// The process-wide Web Audio render engine (`lumen-media`), if this
    /// service has one. Hosts without audio return `None` and the JS layer
    /// keeps its silent graph.
    fn audio_engine(&self) -> Option<Arc<dyn AudioEngine>> {
        None
    }
    /// Open a PDF for the built-in viewer (`lumen-media`: Windows.Data.Pdf).
    /// `None`: this service has no PDF renderer (PDF navigations download);
    /// `Some(Err)`: the bytes are not a PDF it can load (or need another
    /// password).
    fn open_pdf(&self, source: &PdfSource) -> Option<crate::Result<Arc<dyn PdfDocument>>> {
        let _ = source;
        None
    }
}

// ---------------------------------------------------------------------------
// PDF
// ---------------------------------------------------------------------------

/// What a PDF is loaded from.
#[derive(Clone, Default)]
pub struct PdfSource {
    pub bytes: Arc<Vec<u8>>,
    /// An incremental update that belongs after `bytes`; mostly empty.
    pub update: Arc<Vec<u8>>,
    pub password: Password,
}

/// A password as long as it is needed: it is never printed, and its memory
/// is cleared with the last copy.
#[derive(Clone, Default)]
pub struct Password(Arc<Secret>);

#[derive(Default)]
struct Secret(Vec<u8>);

impl Drop for Secret {
    fn drop(&mut self) {
        self.0.fill(0);
        std::hint::black_box(&self.0);
    }
}

impl Password {
    pub fn new(text: String) -> Password {
        Password(Arc::new(Secret(text.into_bytes())))
    }

    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0.0).unwrap_or_default()
    }
}

impl std::fmt::Debug for Password {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Password(..)")
    }
}

/// A page, or a part of one, to render.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PdfRender {
    pub page: usize,
    /// The size the whole page is scaled to (device px).
    pub width: u32,
    pub height: u32,
    /// Only this part of it: x, y, width and height.
    pub part: Option<[u32; 4]>,
}

impl PdfRender {
    /// The size of the pixels wanted.
    pub fn size(&self) -> (u32, u32) {
        self.part
            .map_or((self.width, self.height), |[_, _, w, h]| (w, h))
    }
}

/// Receives one render ([`PdfRender::size`] pixels): premultiplied RGBA8
/// bytes on an opaque white background (`None` if rendering failed).
pub type PdfRenderDone = Box<dyn FnOnce(Option<Vec<u8>>) + Send>;

/// A loaded PDF ([`MediaService::open_pdf`]). Renders run on the
/// document's own worker thread, one at a time, in submission order.
pub trait PdfDocument: Send + Sync {
    fn page_count(&self) -> usize;
    /// Page `index`'s size in CSS px at 100 % (1/96 in; points × 4/3),
    /// with the page's own `/Rotate` applied.
    fn page_size(&self, index: usize) -> crate::geom::Size;
    /// Render and hand the pixels to `done` on the worker thread. Never
    /// blocks.
    fn render(&self, request: PdfRender, done: PdfRenderDone);
}

// ---------------------------------------------------------------------------
// Web Audio
// ---------------------------------------------------------------------------

/// Decoded PCM: one `f32` vector per channel, all the same length.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AudioBufferData {
    pub sample_rate: f64,
    pub channels: Vec<Vec<f32>>,
}

impl AudioBufferData {
    pub fn frames(&self) -> usize {
        self.channels.first().map_or(0, Vec::len)
    }

    pub fn duration(&self) -> f64 {
        if self.sample_rate > 0.0 {
            self.frames() as f64 / self.sample_rate
        } else {
            0.0
        }
    }
}

/// Kind of a live render-graph node. The destination is always node `0` and
/// is created with the context.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioNodeKind {
    Gain,
    Oscillator,
    BufferSource,
    ConstantSource,
    Biquad,
    IIRFilter,
    Delay,
    StereoPanner,
    Panner,
    Splitter,
    Merger,
    Analyser,
    Convolver,
    Compressor,
    WaveShaper,
    ScriptProcessor,
    MediaElementSource,
    MediaStreamSource,
    MediaStreamDestination,
    Worklet,
}

/// `AudioNode.channelCountMode`: how an input's channel count follows from
/// its connections.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChannelCountMode {
    /// The largest count of any connection.
    Max,
    /// The same, at most `channelCount`.
    ClampedMax,
    /// Always `channelCount`.
    Explicit,
}

/// `AudioNode.channelInterpretation`: how connections are mixed to an
/// input's channel count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChannelInterpretation {
    /// By speaker position (mono, stereo, quad, 5.1).
    Speakers,
    /// Channel by channel.
    Discrete,
}

/// One automation point on an [`AudioParam`] timeline.
#[derive(Clone, Debug, PartialEq)]
pub enum AudioParamEvent {
    SetValue {
        time: f64,
        value: f64,
    },
    LinearRamp {
        time: f64,
        value: f64,
    },
    ExponentialRamp {
        time: f64,
        value: f64,
    },
    SetTarget {
        time: f64,
        target: f64,
        time_constant: f64,
    },
    ValueCurve {
        time: f64,
        duration: f64,
        curve: Vec<f32>,
    },
    Cancel {
        time: f64,
    },
    CancelAndHold {
        time: f64,
    },
}

/// Render commands sent from the tab thread to the audio thread (online
/// contexts) or consumed by an offline render (never on the device thread).
/// Where sound goes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum AudioSink {
    /// The system's default device.
    #[default]
    Default,
    /// A [`crate::permissions::MediaDevice::id`].
    Device(String),
    /// Nowhere: rendered all the same.
    None,
}

#[derive(Clone, Debug)]
pub enum AudioCommand {
    /// `node` / `kind`; `count` is the number of splitter outputs or merger
    /// inputs (ignored by other kinds).
    CreateNode {
        node: u32,
        kind: AudioNodeKind,
        count: u32,
        /// `AnalyserNode` window shared with the tab thread.
        ring: Option<Arc<AnalyserRing>>,
    },
    /// The page cannot reach the node any more: it is freed once nothing
    /// can make it sound again, and its id is given out again.
    ReleaseNode {
        node: u32,
    },
    /// `param < 255` connects to parameter `param` of `dst` (the output is
    /// then not audible as a node input). `param == 255` connects to node
    /// input `input`.
    Connect {
        src: u32,
        dst: u32,
        output: u8,
        input: u8,
        param: u8,
    },
    /// Undo a [`AudioCommand::Connect`] with the same indices.
    Disconnect {
        src: u32,
        dst: u32,
        output: u8,
        input: u8,
        param: u8,
    },
    /// `channelCount`, `channelCountMode` and `channelInterpretation`.
    SetChannels {
        node: u32,
        count: u32,
        mode: ChannelCountMode,
        interpretation: ChannelInterpretation,
    },
    /// The AudioParam `value` setter.
    SetParam {
        node: u32,
        param: u8,
        value: f64,
    },
    /// The value a node is constructed with (not an automation event).
    InitParam {
        node: u32,
        param: u8,
        value: f64,
    },
    /// `AudioParam.automationRate`.
    SetParamRate {
        node: u32,
        param: u8,
        k_rate: bool,
    },
    Schedule {
        node: u32,
        param: u8,
        event: AudioParamEvent,
    },
    SetBuffer {
        node: u32,
        buffer: Option<AudioBufferData>,
    },
    /// Numeric node option (see the JS chunk's `OPT` table).
    SetOption {
        node: u32,
        option: u8,
        value: f64,
    },
    /// `OscillatorNode.setPeriodicWave`.
    SetWave {
        node: u32,
        real: Vec<f32>,
        imag: Vec<f32>,
        normalize: bool,
    },
    /// `WaveShaperNode.curve` (empty: none).
    SetCurve {
        node: u32,
        curve: Vec<f32>,
    },
    /// `createIIRFilter(feedforward, feedback)`.
    SetIIR {
        node: u32,
        feedforward: Vec<f64>,
        feedback: Vec<f64>,
    },
    Start {
        node: u32,
        when: f64,
        offset: f64,
        /// `None`: to the end of the buffer.
        duration: Option<f64>,
    },
    Stop {
        node: u32,
        when: f64,
    },
    /// Route a media element player's decoded PCM into a
    /// `MediaElementSource` node.
    SetTap {
        node: u32,
        tap: Option<Arc<AudioTap>>,
    },
    /// Send what reaches a `MediaStreamDestination` node to `source`.
    SetTrackSource {
        node: u32,
        source: Arc<TrackSource>,
    },
    /// The graph has no more work until a new command arrives (all sources
    /// ended); the online engine may stop rendering.
    SetState {
        state: AudioContextState,
    },
    /// Where the context plays.
    SetSink {
        sink: AudioSink,
    },
    /// The user muted the page: it plays on, unheard.
    SetMuted {
        muted: bool,
    },
    /// Attach a `ScriptProcessorNode`'s block exchange with the page.
    SetScriptProcessor {
        node: u32,
        bridge: Arc<ScriptBridge>,
    },
    /// Attach an `AudioWorkletNode`'s quantum exchange with its worklet
    /// thread (reshapes the node's inputs, outputs and parameters).
    SetWorklet {
        node: u32,
        bridge: Arc<WorkletBridge>,
    },
}

/// `BaseAudioContext.state`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioContextState {
    Suspended,
    Running,
    Closed,
}

impl AudioContextState {
    pub fn as_str(self) -> &'static str {
        match self {
            AudioContextState::Suspended => "suspended",
            AudioContextState::Running => "running",
            AudioContextState::Closed => "closed",
        }
    }
}

/// Analyser read mode (`AnalyserNode.get*Data`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnalyserMode {
    ByteTimeDomain,
    FloatTimeDomain,
    ByteFrequency,
    FloatFrequency,
}

/// How to create a context through [`AudioEngine::create_context`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AudioContextDesc {
    pub offline: bool,
    /// Requested rate; for online contexts the engine uses the device rate
    /// when this is `0.0`.
    pub sample_rate: f64,
    /// Offline framecount.
    pub length: u32,
    /// Channel count of the destination node.
    pub channels: u16,
    /// Online only: start running (the caller has sticky activation).
    pub running: bool,
}

/// One context as seen by the JS layer.
pub trait AudioContextHandle: Send + Sync {
    /// Queue a graph/state command (never blocks).
    fn send(&self, command: AudioCommand);
    fn state(&self) -> AudioContextState;
    /// It has made a sound within the last second. `changed` is called on
    /// another thread whenever that changes ([`Self::watch_sound`]).
    fn audible(&self) -> bool {
        false
    }
    fn watch_sound(&self, _changed: Arc<dyn Fn() + Send + Sync>) {}
    /// Output-clock time in seconds; frozen while suspended or closed.
    fn current_time(&self) -> f64;
    fn sample_rate(&self) -> f64;
    /// An unused node id: a freed node's or a new one.
    fn node_id(&self) -> u32;
    /// Free what the graph has let go of and have the audio thread look for
    /// more. Call again until it returns false: nothing is on its way then.
    fn reap(&self) -> bool;
    /// The value of a parameter after the last rendered quantum; `None`
    /// while a `value` set on the way to the graph has not arrived.
    fn param_value(&self, node: u32, param: u8) -> Option<f32>;
    /// Render an offline context to completion, once (`None` for online
    /// contexts and later calls). Waits while suspended.
    fn render_offline(&self) -> Option<AudioBufferData>;
    /// Stop an offline render ahead of `frame` (a quantum boundary); false
    /// when it is past that frame.
    fn suspend_at(&self, frame: u64) -> bool;
    /// The frame at which an offline render stopped, once per stop.
    fn take_suspended(&self) -> Option<u64>;
    /// Go on with a suspended offline render.
    fn resume_offline(&self);
    /// Latest analyser window, in the requested representation. Byte modes
    /// return values in `0..=255`. The analyser's current options are passed
    /// in (the engine does not duplicate the JS-side setters).
    fn analyser_data(
        &self,
        node: u32,
        mode: AnalyserMode,
        fft_size: u32,
        min_db: f64,
        max_db: f64,
        smoothing: f64,
    ) -> Option<Vec<f32>>;
    /// Nodes that ended since the last call (`onended` bookkeeping).
    fn take_ended(&self) -> Vec<u32>;
    /// Seconds until what is rendered now is heard; 0 while nothing plays.
    fn output_latency(&self) -> f64 {
        0.0
    }
    /// `DynamicsCompressorNode.reduction` in dB.
    fn reduction(&self, node: u32) -> f32;
}

/// Process-wide Web Audio engine (one audio thread, one WASAPI stream).
/// Implemented by `lumen-media`; `None` from
/// [`MediaService::audio_engine`] means the JS layer keeps its silent graph.
pub trait AudioEngine: Send + Sync {
    /// Default output device rate (fallback 48 kHz).
    fn device_sample_rate(&self) -> f64;
    /// Channels of the default output device (fallback 2).
    fn device_channels(&self) -> u32;
    /// Seconds of sound rendered at once, ahead of the output device's queue.
    fn base_latency(&self) -> f64;
    fn create_context(&self, desc: AudioContextDesc) -> Option<Arc<dyn AudioContextHandle>>;
    /// Decode a media file to PCM at `sample_rate` (WAV in Rust; MP3/AAC via
    /// Media Foundation). Blocking: callers run it on a helper thread.
    fn decode(&self, bytes: &[u8], sample_rate: f64) -> Result<AudioBufferData, String>;
    /// `BiquadFilterNode.getFrequencyResponse`: magnitudes and phases at
    /// `frequencies` (Hz). `params` holds frequency, detune, Q and gain,
    /// `kind` is the node's type option.
    fn biquad_response(
        &self,
        kind: u8,
        params: [f32; 4],
        sample_rate: f64,
        frequencies: &[f32],
    ) -> (Vec<f32>, Vec<f32>);
    /// `IIRFilterNode.getFrequencyResponse`.
    fn iir_response(
        &self,
        feedforward: &[f64],
        feedback: &[f64],
        sample_rate: f64,
        frequencies: &[f32],
    ) -> (Vec<f32>, Vec<f32>);
}

/// Latest time-domain window of an `AnalyserNode`, written by the render
/// graph once per quantum and read by the tab thread (FFT happens there).
pub struct AnalyserRing {
    inner: Mutex<AnalyserRingInner>,
}

struct AnalyserRingInner {
    data: Vec<f32>,
    pos: usize,
}

impl Default for AnalyserRing {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for AnalyserRing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AnalyserRing").finish_non_exhaustive()
    }
}

impl AnalyserRing {
    /// Largest `AnalyserNode.fftSize`.
    pub const CAPACITY: usize = 32768;

    pub fn new() -> AnalyserRing {
        AnalyserRing {
            inner: Mutex::new(AnalyserRingInner {
                data: vec![0.0; Self::CAPACITY],
                pos: 0,
            }),
        }
    }

    /// Append one render quantum.
    pub fn push(&self, samples: &[f32; RENDER_QUANTUM]) {
        const { assert!(AnalyserRing::CAPACITY.is_multiple_of(RENDER_QUANTUM)) };
        let mut inner = lock(&self.inner);
        let pos = inner.pos;
        inner.data[pos..pos + RENDER_QUANTUM].copy_from_slice(samples);
        inner.pos = (pos + RENDER_QUANTUM) % Self::CAPACITY;
    }

    /// The most recent `n` samples in time order (zero-padded while the ring
    /// has not wrapped yet).
    pub fn latest(&self, n: usize) -> Vec<f32> {
        let n = n.min(Self::CAPACITY);
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = vec![0.0f32; n];
        let start = (inner.pos + Self::CAPACITY - n) % Self::CAPACITY;
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = inner.data[(start + i) % Self::CAPACITY];
        }
        out
    }
}

/// Interleaved PCM produced by a media element's audio thread and consumed by
/// a `MediaElementAudioSourceNode`. One tap per element; the player pushes,
/// the render graph reads (both sides are cheap, lock-guarded deque ops).
pub struct AudioTap {
    /// A live tap's subscription ([`AudioTap::live`]).
    reader: std::sync::OnceLock<TrackReader>,
    inner: Mutex<TapInner>,
    /// The element is playing (paused/ended elements feed silence).
    playing: std::sync::atomic::AtomicBool,
}

struct TapInner {
    samples: std::collections::VecDeque<f32>,
    rate: u32,
    channels: u16,
}

impl Default for AudioTap {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for AudioTap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AudioTap").finish_non_exhaustive()
    }
}

impl AudioTap {
    /// Capacity in source frames (~2 s at 48 kHz).
    const CAPACITY: usize = 96_000;

    /// Sound that waits before a live tap catches up, and what then stays
    /// (frames; 150 and 40 ms).
    const LATE: usize = 7_200;
    const CUSHION: usize = 1_920;

    /// A tap fed by a live track, for as long as the tap exists. It stops
    /// playing when the track ends.
    pub fn live(track: &Arc<Track>) -> Arc<AudioTap> {
        let tap = Arc::new(AudioTap::new());
        tap.set_playing(track.live());
        let weak = Arc::downgrade(&tap);
        let reader = track.reader(
            50,
            Some(Arc::new(move || {
                if let Some(tap) = weak.upgrade() {
                    tap.drain();
                }
            })),
        );
        let _ = tap.reader.set(reader);
        tap.drain();
        tap
    }

    /// Take over what the track delivered.
    fn drain(&self) {
        let Some(reader) = self.reader.get() else {
            return;
        };
        while let Some(Sample::Audio(block)) = reader.try_next() {
            self.push(&block.samples, crate::tracks::AUDIO_RATE, block.channels);
        }
        self.catch_up(Self::LATE, Self::CUSHION);
        if !reader.track().live() {
            self.set_playing(false);
        }
    }

    pub fn new() -> AudioTap {
        AudioTap {
            reader: std::sync::OnceLock::new(),
            inner: Mutex::new(TapInner {
                samples: std::collections::VecDeque::new(),
                rate: 0,
                channels: 0,
            }),
            playing: std::sync::atomic::AtomicBool::new(false),
        }
    }

    pub fn set_playing(&self, playing: bool) {
        self.playing
            .store(playing, std::sync::atomic::Ordering::Release);
    }

    pub fn playing(&self) -> bool {
        self.playing.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Append interleaved samples. A format change clears the tap.
    pub fn push(&self, samples: &[f32], rate: u32, channels: u16) {
        if samples.is_empty() || rate == 0 || channels == 0 {
            return;
        }
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.rate != rate || inner.channels != channels {
            inner.samples.clear();
            inner.rate = rate;
            inner.channels = channels;
        }
        let cap = Self::CAPACITY * channels as usize;
        let free = cap.saturating_sub(inner.samples.len());
        let take = free.min(samples.len());
        inner.samples.extend(samples[..take].iter().copied());
    }

    /// Live sound: once more than `max` frames wait, only the newest `keep`
    /// stay, so a graph that started late does not lag behind for good.
    pub fn catch_up(&self, max: usize, keep: usize) {
        let mut inner = lock(&self.inner);
        let channels = usize::from(inner.channels.max(1));
        let frames = inner.samples.len() / channels;
        if frames > max {
            inner.samples.drain(..(frames - keep) * channels);
        }
    }

    pub fn clear(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.samples.clear();
    }

    pub fn source_rate(&self) -> u32 {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).rate
    }

    /// Channels of the element's audio (2 until it is known).
    pub fn channels(&self) -> usize {
        match lock(&self.inner).channels {
            0 => 2,
            n => n as usize,
        }
    }

    /// Fill one quantum by resampling the tap to `out_rate`; `pos` is the
    /// fractional source-frame position (all channels). A mono tap fills
    /// every output channel. Returns `false` (and writes silence) when the
    /// tap has no data.
    pub fn read_quantum(
        &self,
        pos: &mut f64,
        out_rate: f64,
        out: &mut [[f32; RENDER_QUANTUM]],
    ) -> bool {
        out.fill([0.0; RENDER_QUANTUM]);
        if !self.playing() {
            return false;
        }
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let channels = inner.channels.max(1) as usize;
        let frames = inner.samples.len() / channels;
        if frames < 2 || inner.rate == 0 {
            return false;
        }
        let step = inner.rate as f64 / out_rate.max(1.0);
        let mut read = *pos;
        let mut wrote = false;
        for i in 0..RENDER_QUANTUM {
            let i0 = read.floor();
            let frac = (read - i0) as f32;
            if i0 < 0.0 || i0 as usize + 1 >= frames {
                break;
            }
            let a = i0 as usize * channels;
            let s = &inner.samples;
            for (c, out) in out.iter_mut().enumerate() {
                let a = a + if channels == 1 { 0 } else { c };
                if c < channels || channels == 1 {
                    out[i] = s[a] + (s[a + channels] - s[a]) * frac;
                }
            }
            read += step;
            wrote = true;
        }
        // Drop consumed frames so the deque does not grow.
        let drop = (read.floor().max(0.0) as usize)
            .saturating_sub(1)
            .min(frames);
        if drop > 0 {
            inner.samples.drain(..drop * channels);
            read -= drop as f64;
        }
        *pos = read;
        wrote
    }
}

/// Wakes another thread (the page's event loop, a worklet thread).
pub type AudioNotify = Arc<dyn Fn() + Send + Sync>;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// One `audioprocess` block collected by the render graph.
#[derive(Debug)]
pub struct ScriptBlock {
    pub seq: u64,
    /// Context time at which the output produced for this block plays.
    pub playback_time: f64,
    /// `input_channels` vectors of `buffer_size` frames.
    pub input: Vec<Vec<f32>>,
}

/// A `ScriptProcessorNode`'s exchange between the render graph and the page:
/// the graph submits each full input block and plays the output block the
/// page's `audioprocess` handler filled. Online bridges never block the
/// audio thread (a late reply is an underrun, played as silence); offline
/// bridges make the render thread wait for every reply, so offline output is
/// deterministic (exactly one buffer of latency).
pub struct ScriptBridge {
    pub buffer_size: usize,
    pub input_channels: usize,
    pub output_channels: usize,
    blocking: bool,
    notify: Option<AudioNotify>,
    inner: Mutex<ScriptInner>,
    replied: std::sync::Condvar,
    closed: std::sync::atomic::AtomicBool,
}

#[derive(Default)]
struct ScriptInner {
    next_seq: u64,
    pending: std::collections::VecDeque<ScriptBlock>,
    outputs: std::collections::VecDeque<(u64, Vec<Vec<f32>>)>,
    /// Consumed input blocks for the render graph to fill again.
    free: Vec<Vec<Vec<f32>>>,
}

impl fmt::Debug for ScriptBridge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScriptBridge")
            .field("buffer_size", &self.buffer_size)
            .field("blocking", &self.blocking)
            .finish_non_exhaustive()
    }
}

impl ScriptBridge {
    /// Queued blocks per direction before the oldest is dropped (online: a
    /// throttled or busy page must not grow memory without bound).
    const MAX_QUEUED: usize = 8;

    /// `notify` runs (on the audio thread) after each submitted block.
    pub fn new(
        buffer_size: usize,
        input_channels: usize,
        output_channels: usize,
        blocking: bool,
        notify: Option<AudioNotify>,
    ) -> ScriptBridge {
        ScriptBridge {
            buffer_size,
            input_channels,
            output_channels,
            blocking,
            notify,
            inner: Mutex::new(ScriptInner::default()),
            replied: std::sync::Condvar::new(),
            closed: std::sync::atomic::AtomicBool::new(false),
        }
    }

    pub fn blocking(&self) -> bool {
        self.blocking
    }

    /// Graph side: queue a full input block; returns its sequence number.
    pub fn submit(&self, playback_time: f64, input: Vec<Vec<f32>>) -> u64 {
        let seq = {
            let mut inner = lock(&self.inner);
            let seq = inner.next_seq;
            inner.next_seq += 1;
            if !self.blocking && inner.pending.len() >= Self::MAX_QUEUED {
                inner.pending.pop_front();
            }
            inner.pending.push_back(ScriptBlock {
                seq,
                playback_time,
                input,
            });
            seq
        };
        if let Some(notify) = &self.notify {
            notify();
        }
        seq
    }

    /// Graph side: the output for block `seq`. Blocking bridges wait for the
    /// page's reply (`None` once closed); others take the oldest queued
    /// reply (`None`: underrun).
    pub fn take_output(&self, seq: u64) -> Option<Vec<Vec<f32>>> {
        let mut inner = lock(&self.inner);
        if !self.blocking {
            return inner.outputs.pop_front().map(|(_, out)| out);
        }
        loop {
            if let Some(at) = inner.outputs.iter().position(|(s, _)| *s == seq) {
                return inner.outputs.remove(at).map(|(_, out)| out);
            }
            if self.is_closed() {
                return None;
            }
            inner = self.replied.wait(inner).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Graph side: an empty input block (`input_channels` vectors).
    pub fn take_input(&self) -> Vec<Vec<f32>> {
        let mut block = lock(&self.inner).free.pop().unwrap_or_default();
        block.resize_with(self.input_channels, || Vec::with_capacity(self.buffer_size));
        for channel in &mut block {
            channel.clear();
        }
        block
    }

    /// Page side: give a delivered input block back.
    pub fn recycle(&self, input: Vec<Vec<f32>>) {
        let mut inner = lock(&self.inner);
        if inner.free.len() < Self::MAX_QUEUED {
            inner.free.push(input);
        }
    }

    /// Page side: blocks waiting for an `audioprocess` event.
    pub fn has_pending(&self) -> bool {
        !lock(&self.inner).pending.is_empty()
    }

    pub fn take_pending(&self) -> Vec<ScriptBlock> {
        lock(&self.inner).pending.drain(..).collect()
    }

    /// Page side: the output block of `seq` (`output_channels` vectors).
    pub fn reply(&self, seq: u64, output: Vec<Vec<f32>>) {
        let mut inner = lock(&self.inner);
        if !self.blocking && inner.outputs.len() >= Self::MAX_QUEUED {
            inner.outputs.pop_front();
        }
        inner.outputs.push_back((seq, output));
        drop(inner);
        self.replied.notify_all();
    }

    /// The page is gone: blocked renders continue with silence.
    pub fn close(&self) {
        self.closed
            .store(true, std::sync::atomic::Ordering::Release);
        drop(lock(&self.inner));
        self.replied.notify_all();
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(std::sync::atomic::Ordering::Acquire)
    }
}

/// One `AudioWorkletProcessor` parameter (`parameterDescriptors` order).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WorkletParam {
    pub default: f64,
    pub min: f64,
    pub max: f64,
    /// `automationRate: 'k-rate'` (one value per quantum).
    pub k_rate: bool,
}

/// One render quantum for a worklet processor. `data` holds, in order: the
/// channel count of every input (as `f32`, `0` = unconnected), the channel
/// count of outputs without an `outputChannelCount`, each connected input's
/// channels (128 frames each), then for every parameter the number of its
/// values (1 or 128) and the values.
#[derive(Debug)]
pub struct WorkletQuantum {
    pub seq: u64,
    /// Context frame of the quantum's first sample (`currentFrame`).
    pub frame: u64,
    pub data: Vec<f32>,
}

/// Frames per Web Audio render quantum.
pub const RENDER_QUANTUM: usize = 128;

/// Exchange between the render graph and the thread running an
/// `AudioWorkletNode`'s processor. The graph hands over each quantum and
/// waits for its output, so a worklet adds no latency; online it waits only
/// until the deadline its device queue allows. An output that comes later is
/// dropped (silence, like any missed deadline) and the processor catches up.
/// Sample vectors circulate through a small pool, so steady-state rendering
/// does not allocate.
pub struct WorkletBridge {
    pub inputs: usize,
    pub outputs: usize,
    /// `outputChannelCount` (empty: computed per quantum).
    pub output_channel_count: Vec<usize>,
    pub params: Vec<WorkletParam>,
    blocking: bool,
    /// Wakes the worklet thread (requests queued).
    wake: AudioNotify,
    state: std::sync::atomic::AtomicU8,
    inner: Mutex<WorkletInner>,
    done: std::sync::Condvar,
    closed: std::sync::atomic::AtomicBool,
}

#[derive(Default)]
struct WorkletInner {
    next_seq: u64,
    requests: std::collections::VecDeque<WorkletQuantum>,
    outputs: std::collections::VecDeque<(u64, Vec<f32>)>,
    free: Vec<Vec<f32>>,
}

impl fmt::Debug for WorkletBridge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorkletBridge")
            .field("inputs", &self.inputs)
            .field("outputs", &self.outputs)
            .field("blocking", &self.blocking)
            .finish_non_exhaustive()
    }
}

impl WorkletBridge {
    const PENDING: u8 = 0;
    const READY: u8 = 1;
    const FAILED: u8 = 2;
    /// Online queue bound per direction (≈ 85 ms at 48 kHz).
    const MAX_QUEUED: usize = 32;

    pub fn new(
        inputs: usize,
        outputs: usize,
        output_channel_count: Vec<usize>,
        params: Vec<WorkletParam>,
        blocking: bool,
        wake: AudioNotify,
    ) -> WorkletBridge {
        WorkletBridge {
            inputs,
            outputs,
            output_channel_count,
            params,
            blocking,
            wake,
            state: std::sync::atomic::AtomicU8::new(Self::PENDING),
            inner: Mutex::new(WorkletInner::default()),
            done: std::sync::Condvar::new(),
            closed: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Channels of every output when the first input is mixed to `input`
    /// channels: `outputChannelCount` when given, else that count for a
    /// one-in/one-out node, else 1.
    pub fn output_channels(&self, input: usize) -> impl Iterator<Item = usize> + '_ {
        let dynamic = if self.inputs == 1 && self.outputs == 1 {
            input.max(1)
        } else {
            1
        };
        (0..self.outputs).map(move |o| {
            self.output_channel_count
                .get(o)
                .copied()
                .filter(|&c| c > 0)
                .unwrap_or(dynamic)
        })
    }

    /// An empty sample vector from the pool.
    pub fn take_buffer(&self) -> Vec<f32> {
        let mut buf = lock(&self.inner).free.pop().unwrap_or_default();
        buf.clear();
        buf
    }

    /// Return a consumed sample vector to the pool.
    pub fn recycle(&self, buf: Vec<f32>) {
        let mut inner = lock(&self.inner);
        if inner.free.len() < 2 * Self::MAX_QUEUED + 4 {
            inner.free.push(buf);
        }
    }

    /// Graph side: run one quantum (`data` laid out as in
    /// [`WorkletQuantum`]). Returns its output, laid out output by output,
    /// channel by channel; `None` when the processor is gone or (online) did
    /// not finish by `deadline`.
    pub fn process(
        &self,
        frame: u64,
        data: Vec<f32>,
        deadline: std::time::Instant,
    ) -> Option<Vec<f32>> {
        let mut inner = lock(&self.inner);
        if self.blocking {
            while self.state() == Self::PENDING && !self.is_closed() {
                inner = self.done.wait(inner).unwrap_or_else(|e| e.into_inner());
            }
        }
        if self.state() != Self::READY || self.is_closed() {
            inner.free.push(data);
            return None;
        }
        let seq = inner.next_seq;
        inner.next_seq += 1;
        if inner.requests.len() >= Self::MAX_QUEUED
            && let Some(old) = inner.requests.pop_front()
        {
            inner.free.push(old.data);
        }
        // Requests still queued: the thread has not taken the last wake-up.
        let asleep = inner.requests.is_empty();
        inner
            .requests
            .push_back(WorkletQuantum { seq, frame, data });
        drop(inner);
        if asleep {
            (self.wake)();
        }
        inner = lock(&self.inner);
        loop {
            // Outputs before this one missed their deadline.
            while let Some((done, out)) = inner.outputs.pop_front() {
                if done == seq {
                    return Some(out);
                }
                inner.free.push(out);
            }
            if self.is_closed() || self.state() != Self::READY {
                return None;
            }
            inner = if self.blocking {
                self.done.wait(inner).unwrap_or_else(|e| e.into_inner())
            } else {
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                if left.is_zero() {
                    return None;
                }
                self.done
                    .wait_timeout(inner, left)
                    .unwrap_or_else(|e| e.into_inner())
                    .0
            };
        }
    }

    /// Worklet side: queued quanta, oldest first.
    pub fn take_requests(&self, out: &mut Vec<WorkletQuantum>) {
        out.extend(lock(&self.inner).requests.drain(..));
    }

    /// Worklet side: the output of quantum `seq`; `input` goes back to the
    /// pool.
    pub fn reply(&self, seq: u64, output: Vec<f32>, input: Vec<f32>) {
        let mut inner = lock(&self.inner);
        inner.free.push(input);
        if !self.blocking
            && inner.outputs.len() >= Self::MAX_QUEUED
            && let Some((_, old)) = inner.outputs.pop_front()
        {
            inner.free.push(old);
        }
        inner.outputs.push_back((seq, output));
        drop(inner);
        self.done.notify_all();
    }

    /// The processor is still being constructed.
    pub fn is_pending(&self) -> bool {
        self.state() == Self::PENDING
    }

    /// Graph side: the processor failed or ended and stays silent.
    pub fn is_finished(&self) -> bool {
        self.state() == Self::FAILED || self.is_closed()
    }

    /// Worklet side: the processor was constructed (`true`) or it failed,
    /// threw or ended (`false`: silence from now on).
    pub fn set_ready(&self, ready: bool) {
        self.state.store(
            if ready { Self::READY } else { Self::FAILED },
            std::sync::atomic::Ordering::Release,
        );
        drop(lock(&self.inner));
        self.done.notify_all();
    }

    fn state(&self) -> u8 {
        self.state.load(std::sync::atomic::Ordering::Acquire)
    }

    /// The worklet thread or the page is gone.
    pub fn close(&self) {
        self.closed
            .store(true, std::sync::atomic::Ordering::Release);
        drop(lock(&self.inner));
        self.done.notify_all();
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(std::sync::atomic::Ordering::Acquire)
    }
}

/// Height of the native controls bar, CSS px.
pub const CONTROLS_HEIGHT: f32 = 36.0;

/// From this width on the bar has a volume slider (and, for video, a
/// fullscreen button).
const CONTROLS_WIDE: f32 = 260.0;
/// A narrower one has no button for a window of its own.
const CONTROLS_WIDEST: f32 = 340.0;
/// ... and a narrower one than this none for the speed.
const CONTROLS_SPEED: f32 = 400.0;
const VOLUME_WIDTH: f32 = 48.0;
const SPEED_WIDTH: f32 = 44.0;
/// The times make room for a timeline of this width.
const TRACK_LEAST: f32 = 60.0;
/// Of the times and the speed, CSS px.
pub const CONTROLS_FONT: f32 = 12.0;

/// `1:02:03` or `2:03`.
fn clock(seconds: f64) -> String {
    let all = if seconds.is_finite() {
        seconds.max(0.0) as u64
    } else {
        0
    };
    let (hours, minutes, seconds) = (all / 3600, all / 60 % 60, all % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// How much room the times of a film of `duration` need, whatever they are.
fn time_width(duration: f64) -> f32 {
    let one = clock(duration).len();
    // (A live one has no end to show.)
    let chars = if duration.is_infinite() {
        "0:00:00".len()
    } else {
        2 * one + 3
    };
    chars as f32 * CONTROLS_FONT * 0.56 + 6.0
}

impl ControlsState {
    /// What the bar says about the time: `0:12 / 1:02`.
    pub fn time(&self) -> String {
        if self.duration.is_infinite() {
            clock(self.position)
        } else {
            format!("{} / {}", clock(self.position), clock(self.duration))
        }
    }

    /// ... and about the speed: `1.5×`.
    pub fn speed(&self) -> String {
        format!("{}×", (self.rate * 100.0).round() / 100.0)
    }
}

/// Native controls geometry, shared by the rasterizer (drawing) and the page
/// (hit testing). All rectangles are in document px.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ControlsLayout {
    pub bar: Rect,
    pub play: Rect,
    /// Where it is and how long it takes ([`ControlsState::time`]); empty
    /// without room for it.
    pub time: Rect,
    pub track: Rect,
    /// The volume slider (empty in a narrow bar).
    pub volume: Rect,
    pub mute: Rect,
    /// Empty where `controlslist` says so and in all but a wide bar.
    pub speed: Rect,
    /// Empty without caption tracks and in a narrow bar.
    pub captions: Rect,
    /// The button for a window of its own; only in a wide bar.
    pub picture: Rect,
    /// Empty for `<audio>` and in a narrow bar.
    pub fullscreen: Rect,
}

impl ControlsLayout {
    pub fn part(&self, part: MediaPart) -> Rect {
        match part {
            MediaPart::Play => self.play,
            MediaPart::Timeline => self.track,
            MediaPart::Volume => self.volume,
            MediaPart::Mute => self.mute,
            MediaPart::Speed => self.speed,
            MediaPart::Captions => self.captions,
            MediaPart::Picture => self.picture,
            MediaPart::Fullscreen => self.fullscreen,
        }
    }

    /// The controls that are there, in Tab order.
    pub fn parts(&self) -> impl DoubleEndedIterator<Item = MediaPart> + '_ {
        MediaPart::ALL
            .into_iter()
            .filter(|&p| !self.part(p).is_empty())
    }
}

/// Controls geometry for a media element's content box.
/// `duration`: of the film, for the room its times take.
pub fn controls_layout(content: Rect, bar: ControlsBar, duration: f64) -> ControlsLayout {
    let (full, captioned, pictured, speedy) = match bar {
        ControlsBar::Video {
            captions,
            picture,
            speed,
            fullscreen,
        } => (fullscreen, captions, picture, speed),
        ControlsBar::Audio { speed } => (false, false, false, speed),
        ControlsBar::None => (false, false, false, false),
    };
    let height = CONTROLS_HEIGHT.min(content.height.max(0.0));
    let bar = Rect::new(
        content.x,
        content.y + content.height - height,
        content.width.max(0.0),
        height,
    );
    let button = height.min(36.0);
    let play = Rect::new(bar.x, bar.y, button, height);
    let wide = bar.width >= CONTROLS_WIDE && height >= CONTROLS_HEIGHT;
    let mut end = bar.x + bar.width;
    let mut take = |width: f32| {
        end -= width;
        Rect::new(end, bar.y, width, height)
    };
    let fullscreen = if wide && full {
        take(button)
    } else {
        Rect::ZERO
    };
    let picture = if wide && pictured && bar.width >= CONTROLS_WIDEST {
        take(button)
    } else {
        Rect::ZERO
    };
    let captions = if wide && captioned {
        take(button)
    } else {
        Rect::ZERO
    };
    let speed = if speedy && bar.width >= CONTROLS_SPEED && height >= CONTROLS_HEIGHT {
        take(SPEED_WIDTH)
    } else {
        Rect::ZERO
    };
    let mute = take(button);
    let volume = if wide { take(VOLUME_WIDTH) } else { Rect::ZERO };
    let inset = 8.0_f32.min((bar.width - 2.0 * button) / 2.0).max(0.0);
    let mut track_x = play.x + button + inset;
    let mut track_w = (end - inset - track_x).max(0.0);
    let mut time = Rect::new(play.x + button, bar.y, time_width(duration), height);
    if height >= CONTROLS_HEIGHT && track_w - time.width >= TRACK_LEAST {
        track_x += time.width;
        track_w -= time.width;
    } else {
        time = Rect::ZERO;
    }
    let track = Rect::new(
        track_x,
        bar.y + inset.min(height / 2.0),
        track_w,
        (height - 2.0 * inset).max(0.0),
    );
    ControlsLayout {
        bar,
        play,
        time,
        track,
        volume,
        mute,
        speed,
        captions,
        picture,
        fullscreen,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_script_bridge_waits_for_the_reply() {
        let bridge = Arc::new(ScriptBridge::new(256, 1, 1, true, None));
        let page = bridge.clone();
        let replier = std::thread::spawn(move || {
            loop {
                let blocks = page.take_pending();
                if let Some(block) = blocks.into_iter().next() {
                    let out = block.input[0].iter().map(|s| -s).collect();
                    page.reply(block.seq, vec![out]);
                    return;
                }
                std::thread::yield_now();
            }
        });
        let seq = bridge.submit(0.0, vec![vec![0.5; 256]]);
        let out = bridge.take_output(seq).expect("reply");
        replier.join().unwrap();
        assert!(out[0].iter().all(|s| *s == -0.5));
    }

    #[test]
    fn online_worklet_bridge_waits_only_until_the_deadline() {
        use std::time::{Duration, Instant};
        let bridge = WorkletBridge::new(1, 1, Vec::new(), Vec::new(), false, Arc::new(|| {}));
        let mut requests = Vec::new();
        // Not constructed yet: silence at once, no request queued.
        let later = Instant::now() + Duration::from_secs(30);
        assert!(bridge.process(0, vec![0.0], later).is_none());
        bridge.take_requests(&mut requests);
        assert!(requests.is_empty());
        bridge.set_ready(true);
        // The deadline passes; the output that comes later is dropped.
        assert!(bridge.process(0, vec![0.0], Instant::now()).is_none());
        bridge.take_requests(&mut requests);
        let q = requests.pop().expect("request");
        bridge.reply(q.seq, vec![1.0; 128], q.data);
        std::thread::scope(|s| {
            let bridge = &bridge;
            s.spawn(move || {
                let mut requests = Vec::new();
                while requests.is_empty() {
                    std::thread::yield_now();
                    bridge.take_requests(&mut requests);
                }
                let q = requests.pop().expect("request");
                assert_eq!(q.frame, 128);
                bridge.reply(q.seq, vec![2.0; 128], q.data);
            });
            assert_eq!(bridge.process(128, vec![0.0], later), Some(vec![2.0; 128]));
        });
        assert_eq!(bridge.output_channels(2).collect::<Vec<_>>(), [2]);
        assert_eq!(bridge.output_channels(0).collect::<Vec<_>>(), [1]);
    }

    #[test]
    fn controls_fit_small_and_large_boxes() {
        let l = controls_layout(
            Rect::new(10.0, 20.0, 300.0, 200.0),
            ControlsBar::VIDEO,
            62.0,
        );
        assert_eq!(l.bar, Rect::new(10.0, 184.0, 300.0, 36.0));
        assert_eq!(l.play, Rect::new(10.0, 184.0, 36.0, 36.0));
        assert_eq!(l.fullscreen, Rect::new(274.0, 184.0, 36.0, 36.0));
        assert_eq!(l.mute, Rect::new(238.0, 184.0, 36.0, 36.0));
        assert_eq!(l.volume.max_x(), l.mute.x);
        assert!(l.track.x >= l.play.max_x() && l.track.max_x() <= l.volume.x);
        assert!(l.captions.is_empty() && l.speed.is_empty());
        assert!(l.time.is_empty(), "no room beside the timeline");

        let whole = Rect::new(10.0, 20.0, 500.0, 200.0);
        let captioned = ControlsBar::Video {
            captions: true,
            picture: true,
            speed: true,
            fullscreen: true,
        };
        let l = controls_layout(whole, captioned, 62.0);
        assert_eq!(l.captions.max_x(), l.picture.x);
        assert_eq!(l.picture.max_x(), l.fullscreen.x);
        assert_eq!(l.mute.max_x(), l.speed.x);
        assert_eq!(l.speed.max_x(), l.captions.x);
        assert!(l.time.x == l.play.max_x() && l.track.x >= l.time.max_x());
        assert_eq!(l.parts().collect::<Vec<_>>(), MediaPart::ALL);

        // `<audio>` has nothing to show full screen.
        let l = controls_layout(Rect::new(10.0, 20.0, 300.0, 54.0), ControlsBar::AUDIO, 62.0);
        assert_eq!(l.mute, Rect::new(274.0, 38.0, 36.0, 36.0));
        assert_eq!(l.parts().next_back(), Some(MediaPart::Mute));
        assert!(!l.time.is_empty());

        let l = controls_layout(Rect::new(0.0, 0.0, 20.0, 10.0), ControlsBar::VIDEO, 62.0);
        assert_eq!(l.bar, Rect::new(0.0, 0.0, 20.0, 10.0));
        assert_eq!(l.track.width, 0.0);
        assert!(l.track.height >= 0.0);
        assert!(l.volume.is_empty() && l.fullscreen.is_empty());
    }
    #[test]
    fn the_bar_tells_the_time_and_the_speed() {
        let state = |position, duration, rate| {
            let s = ControlsState {
                position,
                duration,
                rate,
                ..ControlsState::default()
            };
            (s.time(), s.speed())
        };
        assert_eq!(state(12.9, 62.0, 1.0), ("0:12 / 1:02".into(), "1×".into()));
        assert_eq!(
            state(3723.0, 36_000.0, 1.25),
            ("1:02:03 / 10:00:00".into(), "1.25×".into())
        );
        assert_eq!(state(65.0, f64::INFINITY, 0.5).0, "1:05");
        assert_eq!(state(0.0, f64::NAN, 1.0).0, "0:00 / 0:00");
    }
}
