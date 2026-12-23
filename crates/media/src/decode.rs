//! Decoder entry points: the Media Foundation wrappers used by the player and
//! by the platform decode tests. Empty off Windows (nothing is supported).
//!
//! [`VideoDecoder`] and [`AudioDecoder`] dispatch over the container's codec
//! family so the player's decode threads stay codec-agnostic: H.264/VP8/VP9
//! video; AAC, Opus, FLAC, Vorbis and PCM audio.

#[cfg(windows)]
pub use crate::sys::{AacDecoder, H264Decoder, OpusDecoder, VpxDecoder, VpxKind};

use lumen_common::Error;

use crate::audio::flac::FlacDecoder;
#[cfg(windows)]
use crate::audio::opus::{Layout, MultistreamDecoder};
use crate::audio::vorbis::VorbisDecoder;
use crate::audio::wav::PcmFormat;
use crate::mp4::Codec;

/// Start Media Foundation once for the MIME probes (idempotent; production
/// starts it in `MediaEngine` and never shuts it down).
#[cfg(windows)]
fn ensure_media_foundation() {
    use std::sync::LazyLock;
    static START: LazyLock<()> = LazyLock::new(|| {
        let _ = crate::sys::com::mf_startup();
    });
    *START;
}

/// Whether a VP8/VP9 decoder exists at runtime (`canPlayType` honesty).
pub fn vp9_available() -> bool {
    #[cfg(windows)]
    {
        ensure_media_foundation();
        crate::sys::vpx::available()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Whether an Opus decoder exists at runtime.
pub fn opus_available() -> bool {
    #[cfg(windows)]
    {
        ensure_media_foundation();
        crate::sys::opus::available()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// One video decoder for the track's codec family.
#[cfg(windows)]
pub enum VideoDecoder {
    H264(H264Decoder),
    Vpx(VpxDecoder),
}

#[cfg(windows)]
impl VideoDecoder {
    /// Feed one coded frame. `keyframe` is meaningful for H.264 (SPS/PPS
    /// prefix); VP8/VP9 keyframes are self-describing.
    pub fn push(&mut self, data: &[u8], pts: f64, dur: f64, keyframe: bool) -> Result<(), Error> {
        match self {
            VideoDecoder::H264(decoder) => decoder.push(data, pts, dur, keyframe),
            VideoDecoder::Vpx(decoder) => decoder.push(data, pts, dur, keyframe),
        }
    }

    pub fn pull(&mut self) -> Result<Option<crate::convert::Nv12Frame>, Error> {
        match self {
            VideoDecoder::H264(decoder) => decoder.pull(),
            VideoDecoder::Vpx(decoder) => decoder.pull(),
        }
    }

    /// A frame the caller is done with: its memory serves the next one.
    pub fn recycle(&mut self, frame: crate::convert::Nv12Frame) {
        match self {
            VideoDecoder::H264(decoder) => decoder.recycle(frame),
            VideoDecoder::Vpx(decoder) => decoder.recycle(frame),
        }
    }

    pub fn signal_eos(&mut self) -> Result<(), Error> {
        match self {
            VideoDecoder::H264(decoder) => decoder.signal_eos(),
            VideoDecoder::Vpx(decoder) => decoder.signal_eos(),
        }
    }

    pub fn flush(&mut self) {
        match self {
            VideoDecoder::H264(decoder) => decoder.flush(),
            VideoDecoder::Vpx(decoder) => decoder.flush(),
        }
    }
}

/// One audio decoder for the track's codec family. Except for AAC, the PCM
/// of a packet is complete before the next one is fed.
#[allow(clippy::large_enum_variant)] // one per audio thread, never moved around
pub enum AudioDecoder {
    #[cfg(windows)]
    Aac(AacDecoder),
    #[cfg(windows)]
    Opus(OpusDecoder),
    /// More than two channels. The PCM of the last packet waits in the
    /// second field.
    #[cfg(windows)]
    OpusSurround(MultistreamDecoder, Option<Vec<f32>>),
    /// As with surround Opus.
    Vorbis(VorbisDecoder, Option<Vec<f32>>),
    /// As with surround Opus.
    Flac(FlacDecoder, Option<Vec<f32>>),
    Pcm {
        format: PcmFormat,
        rate: u32,
        channels: u16,
        ready: Option<Vec<f32>>,
    },
}

impl AudioDecoder {
    pub fn new(codec: &Codec) -> Result<AudioDecoder, Error> {
        #[cfg(windows)]
        ensure_media_foundation();
        match codec {
            #[cfg(windows)]
            Codec::Aac {
                asc,
                rate,
                channels,
            } => AacDecoder::new(asc, *rate, *channels).map(AudioDecoder::Aac),
            #[cfg(windows)]
            Codec::Opus {
                codec_private,
                rate,
                channels,
            } => match Layout::parse(codec_private) {
                Some(layout) => MultistreamDecoder::new(layout, codec_private)
                    .map(|decoder| AudioDecoder::OpusSurround(decoder, None)),
                None => {
                    OpusDecoder::new(codec_private, *rate, *channels).map(AudioDecoder::Opus)
                }
            },
            Codec::Flac {
                rate,
                channels,
                bits,
            } => Ok(AudioDecoder::Flac(
                FlacDecoder::new(*rate, *channels, *bits),
                None,
            )),
            Codec::Vorbis { codec_private, .. } => {
                VorbisDecoder::new(codec_private).map(|decoder| AudioDecoder::Vorbis(decoder, None))
            }
            Codec::Pcm {
                format,
                rate,
                channels,
            } => Ok(AudioDecoder::Pcm {
                format: *format,
                rate: *rate,
                channels: *channels,
                ready: None,
            }),
            _ => Err(Error::Decode("no decoder for this audio codec".to_owned())),
        }
    }

    pub fn push(&mut self, data: &[u8], pts: f64) -> Result<(), Error> {
        let _ = pts;
        match self {
            #[cfg(windows)]
            AudioDecoder::Aac(decoder) => decoder.push(data, pts)?,
            #[cfg(windows)]
            AudioDecoder::Opus(decoder) => decoder.push(data, pts)?,
            #[cfg(windows)]
            AudioDecoder::OpusSurround(decoder, ready) => {
                *ready = None;
                *ready = Some(decoder.decode(data)?);
            }
            AudioDecoder::Vorbis(decoder, ready) => *ready = Some(decoder.decode(data)),
            AudioDecoder::Flac(decoder, ready) => {
                *ready = None;
                *ready = Some(decoder.decode(data)?);
            }
            AudioDecoder::Pcm { format, ready, .. } => *ready = Some(format.decode(data)),
        }
        Ok(())
    }

    pub fn pull(&mut self) -> Result<Option<Vec<f32>>, Error> {
        match self {
            #[cfg(windows)]
            AudioDecoder::Aac(decoder) => decoder.pull(),
            #[cfg(windows)]
            AudioDecoder::Opus(decoder) => decoder.pull(),
            #[cfg(windows)]
            AudioDecoder::OpusSurround(_, ready) => Ok(ready.take()),
            AudioDecoder::Vorbis(_, ready)
            | AudioDecoder::Flac(_, ready)
            | AudioDecoder::Pcm { ready, .. } => Ok(ready.take()),
        }
    }

    pub fn sample_rate(&self) -> u32 {
        match self {
            #[cfg(windows)]
            AudioDecoder::Aac(decoder) => decoder.sample_rate(),
            #[cfg(windows)]
            AudioDecoder::Opus(decoder) => decoder.sample_rate(),
            #[cfg(windows)]
            AudioDecoder::OpusSurround(decoder, _) => decoder.sample_rate(),
            AudioDecoder::Vorbis(decoder, _) => decoder.sample_rate(),
            AudioDecoder::Flac(decoder, _) => decoder.sample_rate(),
            AudioDecoder::Pcm { rate, .. } => *rate,
        }
    }

    pub fn channels(&self) -> u16 {
        match self {
            #[cfg(windows)]
            AudioDecoder::Aac(decoder) => decoder.channels(),
            #[cfg(windows)]
            AudioDecoder::Opus(decoder) => decoder.channels(),
            #[cfg(windows)]
            AudioDecoder::OpusSurround(decoder, _) => decoder.channels(),
            AudioDecoder::Vorbis(decoder, _) => decoder.channels(),
            AudioDecoder::Flac(decoder, _) => decoder.channels(),
            AudioDecoder::Pcm { channels, .. } => *channels,
        }
    }

    pub fn signal_eos(&mut self) -> Result<(), Error> {
        match self {
            #[cfg(windows)]
            AudioDecoder::Aac(decoder) => decoder.signal_eos(),
            #[cfg(windows)]
            AudioDecoder::Opus(decoder) => decoder.signal_eos(),
            _ => Ok(()),
        }
    }
}
