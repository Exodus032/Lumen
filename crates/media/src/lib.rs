//! # lumen-media — media playback for Lumen
//!
//! Implements the [`lumen_common::media`] contract on Windows with Media
//! Foundation (H.264/VP8/VP9 video, AAC/Opus/FLAC audio), `lewton` (Vorbis),
//! `lumen-av1` and WASAPI. Everything here is safe
//! Rust except the thin wrappers in [`sys`] (MF/WASAPI COM calls) and the calls
//! of `blit` into code for the vectors of the processor.
//!
//! Layout:
//! - [`mime`]: `canPlayType` / `MediaSource.isTypeSupported`
//! - [`mp4`]: MP4 + fMP4 demux, including the MSE segment parser
//! - [`webm`]: WebM/Matroska demux (VP8/VP9/AV1 + Opus/Vorbis), progressive and MSE
//! - [`audio`]: Ogg (Vorbis, Opus, FLAC), native FLAC and WAV demux, the
//!   Vorbis decoder
//! - [`av1`]: AV1 video in software
//! - [`segment`]: MSE segment parser dispatch (MP4/WebM)
//! - [`source`]: bounded `Range` progressive loading
//! - [`track_buffer`]: coded-frame buffers of files
//! - [`source_track`]: coded frames of a `SourceBuffer`
//! - [`convert`]: NV12 and P010 → RGBA (matrix, crop, turning, shrinking)
//! - `blit`: pictures scaled straight into the window
//! - [`colour`]: other primaries, transfer curves and high dynamic range → sRGB
//! - [`crypt`]: Common Encryption and WebM encryption
//! - [`surface`]: the shared, double-buffered video surface
//! - `capture`: cameras and microphones, real and fake
//! - `call`: H.264 and VP9 of calls
//! - `live`: playback of live tracks (`srcObject`)
//! - `recorder`: `MediaRecorder` (MP4, WebM/Matroska)
//! - [`yuv`]: pixel formats of live tracks
//! - `encode`: H.264 and AAC encoders
//! - `player`: decode/present, audio and fetch threads
//! - `webcodecs`: codec sessions for script
//! - [`webaudio`]: Web Audio render graph, AudioParam automation, offline
//!   rendering, `decodeAudioData` and the process-wide audio thread
//! - [`remote`]: the decoders in processes without rights
//! - `pdf`: the built-in PDF viewer's renderer (Windows.Data.Pdf worker)
//! - [`sys`]: Media Foundation / WASAPI / Windows.Data.Pdf wrappers
//!   (Windows only)

#![deny(unsafe_code)]

pub mod accel;
pub mod audio;
pub mod av1;
mod blit;
#[cfg(windows)]
pub mod call;
pub mod capture;
pub mod colour;
pub mod convert;
pub mod crypt;
pub mod decode;
#[cfg(windows)]
pub mod encode;
#[cfg(windows)]
mod frame_queue;
pub mod hls;
mod idle;
pub mod live;
pub mod mime;
pub mod mp4;
#[cfg(windows)]
mod pace;
#[cfg(windows)]
mod pdf;
pub mod player;
#[cfg(windows)]
pub mod recorder;
#[cfg(windows)]
mod reduce;
pub mod remote;
pub mod segment;
pub mod source;
pub mod source_track;
pub mod surface;
pub mod track_buffer;
mod track_out;
mod ts;
mod turns;
pub mod webaudio;
#[cfg(windows)]
mod webcodecs;
pub mod webm;
pub mod yuv;

use std::sync::{Arc, Mutex, OnceLock};

use lumen_common::Error;
use lumen_common::media::{
    AudioEngine, CanPlay, MediaPlayer, MediaRecorder, MediaService, PdfDocument, PdfSource,
    PlayerSource, RecorderEvent, RecorderOptions,
};

#[cfg(windows)]
mod sys;
#[cfg(windows)]
pub use sys::{enable_sound, is_audible};

/// Process-wide media engine: one per browser process (in
/// `EngineServices::media`, shared by every tab).
///
/// It owns the global frame waker (players call it whenever a new frame is
/// presented) and the one-time Media Foundation probe. Cheap to construct;
/// the probe runs on the first query.
pub struct MediaEngine {
    frame_waker: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    media_foundation: OnceLock<bool>,
    /// Web Audio engine (audio thread starts on first context).
    audio: OnceLock<Arc<dyn AudioEngine>>,
}

impl MediaEngine {
    /// Create the engine. `MFStartup` runs lazily on the first capability
    /// query so that constructing services never blocks on the media stack.
    pub fn new() -> MediaEngine {
        MediaEngine {
            frame_waker: Mutex::new(None),
            media_foundation: OnceLock::new(),
            audio: OnceLock::new(),
        }
    }

    /// Install the callback players invoke when a new video frame (or a
    /// controls-state change) is presented. The shell posts a coalesced
    /// repaint request from it. Replaces a previous waker.
    pub fn set_frame_waker(&self, waker: Arc<dyn Fn() + Send + Sync>) {
        *self.frame_waker.lock().unwrap_or_else(|e| e.into_inner()) = Some(waker);
    }

    /// The installed frame waker, if any (players hand it to their threads).
    pub fn frame_waker(&self) -> Option<Arc<dyn Fn() + Send + Sync>> {
        self.frame_waker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The process-wide Web Audio engine (starts its audio thread lazily).
    #[cfg(windows)]
    pub fn web_audio(&self) -> Arc<dyn AudioEngine> {
        self.audio
            .get_or_init(|| Arc::new(webaudio::engine::WebAudioEngine::new()))
            .clone()
    }

    /// Whether Media Foundation initialized on this machine (Windows N and
    /// Server Core lack the media components). Probed once per process.
    pub fn media_foundation_available(&self) -> bool {
        *self.media_foundation.get_or_init(mf_available)
    }
}

impl Default for MediaEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for MediaEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MediaEngine")
            .field("media_foundation", &self.media_foundation.get())
            .finish_non_exhaustive()
    }
}

impl MediaService for MediaEngine {
    fn can_play_type(&self, mime: &str) -> CanPlay {
        if !self.media_foundation_available() {
            return CanPlay::No;
        }
        crate::mime::can_play(mime)
    }

    fn is_type_supported(&self, mime: &str) -> bool {
        self.media_foundation_available() && crate::mime::is_type_supported(mime)
    }

    fn power_efficient(&self, mime: &str) -> bool {
        crate::mime::power_efficient(mime)
    }

    #[cfg(windows)]
    fn codecs(&self) -> Option<&dyn lumen_common::codecs::CodecService> {
        self.media_foundation_available()
            .then_some(&webcodecs::Codecs)
    }

    #[cfg(windows)]
    fn prepare(&self) {
        crate::mime::prepare();
    }

    #[cfg(windows)]
    fn audio_engine(&self) -> Option<Arc<dyn AudioEngine>> {
        Some(self.web_audio())
    }

    #[cfg(windows)]
    fn recorder_type(&self, mime: &str, video: bool, audio: bool) -> Option<String> {
        if !self.media_foundation_available() {
            return None;
        }
        crate::recorder::recorder_type(mime, video, audio)
    }

    #[cfg(windows)]
    fn create_recorder(
        &self,
        options: RecorderOptions,
        event: Box<dyn Fn(RecorderEvent) + Send>,
    ) -> lumen_common::Result<Box<dyn MediaRecorder>> {
        crate::recorder::start(options, event)
    }

    #[cfg(windows)]
    fn open_pdf(&self, source: &PdfSource) -> Option<lumen_common::Result<Arc<dyn PdfDocument>>> {
        Some(crate::pdf::open(source.clone()))
    }

    #[cfg(windows)]
    fn create_player(
        &self,
        source: PlayerSource,
        video: bool,
    ) -> lumen_common::Result<Box<dyn MediaPlayer>> {
        if !matches!(source, PlayerSource::Stream) && !self.media_foundation_available() {
            return Err(Error::Decode(
                "Media Foundation is not available on this system".to_owned(),
            ));
        }
        let waker = self.frame_waker();
        let player = match source {
            PlayerSource::Url { request, fetcher } => {
                crate::player::Player::open(request, fetcher, video, waker)
            }
            PlayerSource::MediaSource => crate::player::Player::open_media_source(video, waker),
            PlayerSource::Stream => return Ok(Box::new(crate::live::LivePlayer::new(waker))),
        };
        Ok(Box::new(player))
    }

    #[cfg(not(windows))]
    fn create_player(
        &self,
        _source: PlayerSource,
        _video: bool,
    ) -> lumen_common::Result<Box<dyn MediaPlayer>> {
        Err(Error::Decode(
            "media is only supported on Windows".to_owned(),
        ))
    }
}

/// Media Foundation availability on this process; `false` off Windows.
fn mf_available() -> bool {
    #[cfg(windows)]
    {
        sys::mf_startup().is_ok()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_types_stay_no() {
        let engine = MediaEngine::new();
        assert_eq!(engine.can_play_type("audio/mpeg3"), CanPlay::No);
        assert_eq!(
            engine.can_play_type("video/mp4; codecs=\"av01\""),
            CanPlay::No
        );
        // WebM containers are understood once Media Foundation is up; the
        // codec list decides (checked in the encode/decode path tests).
        let webm = if engine.media_foundation_available() {
            CanPlay::Maybe
        } else {
            CanPlay::No
        };
        assert_eq!(engine.can_play_type("video/webm"), webm);
    }

    #[test]
    fn supported_types_depend_on_media_foundation() {
        let engine = MediaEngine::new();
        let expected = if engine.media_foundation_available() {
            CanPlay::Probably
        } else {
            CanPlay::No
        };
        assert_eq!(
            engine.can_play_type("video/mp4; codecs=\"avc1.42E01E\""),
            expected
        );
        assert_eq!(
            engine.is_type_supported("video/mp4; codecs=\"avc1.64001f\""),
            engine.media_foundation_available()
        );
    }

    #[test]
    fn frame_waker_round_trips() {
        let engine = MediaEngine::new();
        assert!(engine.frame_waker().is_none());
        engine.set_frame_waker(Arc::new(|| {}));
        assert!(engine.frame_waker().is_some());
    }

    /// `windows` 0.101 links on x86_64-pc-windows-gnu and MFStartup works
    /// here: the smoke call M0 exists for.
    #[cfg(windows)]
    #[test]
    fn mf_startup_links() {
        let result = sys::mf_startup();
        assert!(result.is_ok(), "MFStartup failed: {result:?}");
        // No shutdown: the engine keeps MF alive for the process, and other
        // tests probe decoder MFTs concurrently.
    }

    #[cfg(windows)]
    #[test]
    fn media_source_player_is_created() {
        let engine = MediaEngine::new();
        if !engine.media_foundation_available() {
            return;
        }
        let mut player = engine
            .create_player(PlayerSource::MediaSource, true)
            .expect("MSE player");
        assert!(!player.active());
        assert!(
            player
                .add_source_buffer("video/mp4; codecs=\"avc1.42E01E\"")
                .is_some()
        );
        assert!(
            player
                .add_source_buffer("video/webm; codecs=\"vp9\"")
                .is_none()
        );
    }
}
