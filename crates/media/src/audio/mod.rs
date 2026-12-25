//! Audio-only files: Ogg (Vorbis, Opus, FLAC), native FLAC, WAV, MP3 and ADTS.
//!
//! A [`Demuxer`] turns a [`ByteSource`] into coded [`Sample`]s with exact PCM
//! accounting ([`Span`]). The media element feeds it the streaming range
//! loader, `decodeAudioData` the whole file in memory.

pub mod flac;
pub mod mpeg;
pub mod ogg;
pub mod opus;
mod search;
pub mod vorbis;
pub mod wav;

use std::sync::Arc;

use lumen_common::Result;

use crate::mp4::Codec;
use crate::source::ByteSource;
use crate::track_buffer::Sample;

/// One open audio file. Times are media seconds.
pub trait Demuxer: Send {
    /// Configuration of the first samples (samples carry their own).
    fn codec(&self) -> Arc<Codec>;
    /// `None` when the file does not tell (no size, no sample count).
    fn duration(&self) -> Option<f64>;
    /// Time of the first audible frame (non-zero for a recording cut out of
    /// a longer stream).
    fn start(&self) -> f64 {
        0.0
    }
    /// Continue at `target`, a little before it when the decoder needs
    /// earlier packets to converge.
    fn seek(&mut self, source: &mut dyn ByteSource, target: f64) -> Result<()>;
    /// The next coded samples in decode order; `None` at the end.
    fn next(&mut self, source: &mut dyn ByteSource) -> Result<Option<Vec<Sample>>>;
    /// Bytes before this offset are not needed to continue reading.
    fn offset(&self) -> u64;
    /// Media time after the last sample returned by [`Self::next`].
    fn end_time(&self) -> f64;
}

/// Open the file when it is one of this module's containers; `None` for any
/// other file.
pub fn open(source: &mut dyn ByteSource) -> Result<Option<Box<dyn Demuxer>>> {
    let magic = source.read_at(0, 12)?;
    if magic.starts_with(b"OggS") {
        return Ok(Some(Box::new(ogg::OggDemuxer::open(source)?)));
    }
    if wav::is_wav(&magic) {
        return Ok(Some(Box::new(wav::WavDemuxer::open(source)?)));
    }
    if let Some(offset) = flac::find_marker(source, &magic)? {
        return Ok(Some(Box::new(flac::FlacDemuxer::open(source, offset)?)));
    }
    if let Some(file) = mpeg::MpegDemuxer::open(source, &magic)? {
        return Ok(Some(Box::new(file)));
    }
    Ok(None)
}

/// PCM frames one coded packet stands for: the decoder produces `frames`, of
/// which `keep` after the first `skip` belong to the media (encoder delay
/// and end padding are cut).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Span {
    pub frames: u32,
    pub skip: u32,
    pub keep: u32,
}

impl Span {
    /// The part of `produced` decoded frames to keep, and how many of the
    /// kept frames are missing in front: a decoder without its previous
    /// packet produces less than `frames`, and what it does produce is the
    /// end of the packet.
    pub fn cut(&self, produced: usize) -> (std::ops::Range<usize>, usize) {
        let skip = self.skip as usize;
        let missing = (self.frames as usize).saturating_sub(produced);
        let end = (skip + self.keep as usize)
            .saturating_sub(missing)
            .min(produced);
        let start = skip.saturating_sub(missing).min(end);
        (start..end, missing.saturating_sub(skip))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn span_cuts_decoded_frames() {
        let span = Span {
            frames: 960,
            skip: 312,
            keep: 600,
        };
        assert_eq!(span.cut(960), (312..912, 0));
        // The first 400 frames are missing: 88 of the kept ones among them.
        assert_eq!(span.cut(560), (0..512, 88));
        assert_eq!(span.cut(0), (0..0, 648));
    }
}
