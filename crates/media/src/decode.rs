//! Decoder entry points: the Media Foundation wrappers used by the player and
//! by the platform decode tests. Empty off Windows (nothing is supported).
//!
//! [`VideoDecoder`] and [`AudioDecoder`] dispatch over the container's codec
//! family so the player's decode threads stay codec-agnostic: H.264/VP8/VP9
//! video and AAC/Opus audio.

#[cfg(windows)]
pub use crate::sys::{AacDecoder, H264Decoder, OpusDecoder, VpxDecoder, VpxKind};

use lumen_common::Error;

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

/// One audio decoder for the track's codec family.
#[cfg(windows)]
pub enum AudioDecoder {
    Aac(AacDecoder),
    Opus(OpusDecoder),
}

#[cfg(windows)]
impl AudioDecoder {
    pub fn push(&mut self, data: &[u8], pts: f64) -> Result<(), Error> {
        match self {
            AudioDecoder::Aac(decoder) => decoder.push(data, pts),
            AudioDecoder::Opus(decoder) => decoder.push(data, pts),
        }
    }

    pub fn pull(&mut self) -> Result<Option<Vec<f32>>, Error> {
        match self {
            AudioDecoder::Aac(decoder) => decoder.pull(),
            AudioDecoder::Opus(decoder) => decoder.pull(),
        }
    }

    pub fn sample_rate(&self) -> u32 {
        match self {
            AudioDecoder::Aac(decoder) => decoder.sample_rate(),
            AudioDecoder::Opus(decoder) => decoder.sample_rate(),
        }
    }

    pub fn channels(&self) -> u16 {
        match self {
            AudioDecoder::Aac(decoder) => decoder.channels(),
            AudioDecoder::Opus(decoder) => decoder.channels(),
        }
    }

    pub fn signal_eos(&mut self) -> Result<(), Error> {
        match self {
            AudioDecoder::Aac(decoder) => decoder.signal_eos(),
            AudioDecoder::Opus(decoder) => decoder.signal_eos(),
        }
    }

    pub fn flush(&mut self) {
        match self {
            AudioDecoder::Aac(decoder) => decoder.flush(),
            AudioDecoder::Opus(decoder) => decoder.flush(),
        }
    }
}
