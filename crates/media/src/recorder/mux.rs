//! What the containers have in common.

use super::h264::Parameters;

/// An audio track's coding, at 48 kHz.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AudioCoding {
    /// `config`: AudioSpecificConfig.
    Aac { config: Vec<u8> },
    /// 32-bit float, little endian.
    Pcm,
    /// `delay`: frames the encoder puts in front.
    Opus { delay: u16 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioTrack {
    pub coding: AudioCoding,
    pub channels: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VideoCoding {
    H264(Parameters),
    Vp8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VideoTrack {
    pub width: u32,
    pub height: u32,
    pub coding: VideoCoding,
}

/// The tracks of a file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tracks {
    pub video: Option<VideoTrack>,
    pub audio: Option<AudioTrack>,
}

/// One coded frame. Times count from the start of the file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub video: bool,
    pub key: bool,
    pub time_us: i64,
    pub duration_us: i64,
    pub data: Vec<u8>,
}

/// Writes one file, piece by piece.
pub trait Muxer: Send {
    /// The beginning of the file. `duration_us`: known, since the whole file
    /// is written at once.
    fn header(&self, duration_us: Option<i64>) -> Vec<u8>;
    /// The next frames, video and audio each in order.
    fn fragment(&mut self, frames: Vec<Frame>) -> Vec<u8>;
    /// The end of a file whose header stated the duration.
    fn trailer(&self) -> Vec<u8>;
}
