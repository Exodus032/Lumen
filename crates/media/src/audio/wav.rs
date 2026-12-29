//! WAV (RIFF/RF64): linear PCM, IEEE float, A-law and µ-law.

use std::sync::Arc;

use lumen_common::{Error, Result};

use super::{Demuxer, Span};
use crate::mp4::Codec;
use crate::source::ByteSource;
use crate::track_buffer::Sample;

/// How raw sound stores its samples (little endian if not said).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PcmFormat {
    U8,
    S16,
    S24,
    S32,
    /// Big endian, in MP4 and QuickTime.
    S16Be,
    S24Be,
    F32,
    F64,
    ALaw,
    MuLaw,
}

impl PcmFormat {
    pub fn new(tag: u16, bits: u16) -> Option<PcmFormat> {
        Some(match (tag, bits) {
            (1, 1..=8) => PcmFormat::U8,
            (1, 9..=16) => PcmFormat::S16,
            (1, 17..=24) => PcmFormat::S24,
            (1, 25..=32) => PcmFormat::S32,
            (3, 32) => PcmFormat::F32,
            (3, 64) => PcmFormat::F64,
            (6, 8) => PcmFormat::ALaw,
            (7, 8) => PcmFormat::MuLaw,
            _ => return None,
        })
    }

    pub fn bytes(self) -> usize {
        match self {
            PcmFormat::U8 | PcmFormat::ALaw | PcmFormat::MuLaw => 1,
            PcmFormat::S16 | PcmFormat::S16Be => 2,
            PcmFormat::S24 | PcmFormat::S24Be => 3,
            PcmFormat::S32 | PcmFormat::F32 => 4,
            PcmFormat::F64 => 8,
        }
    }

    /// Samples as −1..1 floats, in the order stored.
    pub fn decode(self, data: &[u8]) -> Vec<f32> {
        fn each<const N: usize>(data: &[u8], value: impl Fn([u8; N]) -> f32) -> Vec<f32> {
            data.as_chunks::<N>().0.iter().map(|b| value(*b)).collect()
        }
        match self {
            PcmFormat::U8 => each(data, |[b]| (b as f32 - 128.0) / 128.0),
            PcmFormat::S16 => each(data, |b| i16::from_le_bytes(b) as f32 / 32_768.0),
            PcmFormat::S24 => each(data, |[a, b, c]| {
                (i32::from_le_bytes([0, a, b, c]) >> 8) as f32 / 8_388_608.0
            }),
            PcmFormat::S16Be => each(data, |b| i16::from_be_bytes(b) as f32 / 32_768.0),
            PcmFormat::S24Be => each(data, |[a, b, c]| {
                (i32::from_be_bytes([a, b, c, 0]) >> 8) as f32 / 8_388_608.0
            }),
            PcmFormat::S32 => each(data, |b| i32::from_le_bytes(b) as f32 / 2_147_483_648.0),
            PcmFormat::F32 => each(data, f32::from_le_bytes),
            PcmFormat::F64 => each(data, |b| f64::from_le_bytes(b) as f32),
            PcmFormat::ALaw => each(data, |[b]| alaw(b)),
            PcmFormat::MuLaw => each(data, |[b]| mulaw(b)),
        }
    }
}

/// ITU-T G.711 A-law.
fn alaw(byte: u8) -> f32 {
    let b = byte ^ 0x55;
    let exponent = (b >> 4) & 7;
    let mantissa = ((b & 15) as i32) << 4 | 8;
    let magnitude = match exponent {
        0 => mantissa,
        e => (mantissa + 0x100) << (e - 1),
    };
    (if b & 0x80 != 0 { magnitude } else { -magnitude }) as f32 / 32_768.0
}

/// ITU-T G.711 µ-law.
fn mulaw(byte: u8) -> f32 {
    let b = !byte;
    let magnitude = ((((b & 15) as i32) << 3 | 0x84) << ((b >> 4) & 7)) - 0x84;
    (if b & 0x80 != 0 { -magnitude } else { magnitude }) as f32 / 32_768.0
}

pub fn is_wav(magic: &[u8]) -> bool {
    magic.len() >= 12
        && (magic.starts_with(b"RIFF") || magic.starts_with(b"RF64"))
        && &magic[8..12] == b"WAVE"
}

/// Packets hold this fraction of a second.
const PACKETS_PER_SECOND: u32 = 25;

/// Reads the `data` chunk in short packets.
pub struct WavDemuxer {
    format: PcmFormat,
    codec: Arc<Codec>,
    rate: u32,
    frame_bytes: u64,
    /// File offset of the first sample.
    data: u64,
    /// Whole frames in the file; `None` while its size is unknown.
    frames: Option<u64>,
    next: u64,
}

impl WavDemuxer {
    pub fn open(source: &mut dyn ByteSource) -> Result<WavDemuxer> {
        let bad = |what: &str| Error::Decode(format!("WAV: {what}"));
        let mut pos = 12u64;
        let mut described = None;
        let (data, size) = loop {
            let head = source.read_at(pos, 8)?;
            let Some((id, size)) = head.split_first_chunk::<4>() else {
                return Err(bad("no data chunk"));
            };
            let size = u32::from_le_bytes(size.try_into().map_err(|_| bad("no data chunk"))?);
            let body = pos + 8;
            if id == b"data" {
                break (body, size);
            }
            if id == b"fmt " {
                described = Some(source.read_at(body, size.min(40) as usize)?);
            }
            pos = body + size as u64 + (size & 1) as u64;
        };
        let fmt = described.ok_or_else(|| bad("no format chunk"))?;
        if fmt.len() < 16 {
            return Err(bad("short format chunk"));
        }
        let u16_at = |at: usize| u16::from_le_bytes([fmt[at], fmt[at + 1]]);
        let mut tag = u16_at(0);
        let channels = u16_at(2);
        let rate = u32::from_le_bytes([fmt[4], fmt[5], fmt[6], fmt[7]]);
        let bits = u16_at(14);
        if tag == 0xFFFE && fmt.len() >= 26 {
            // WAVE_FORMAT_EXTENSIBLE: the GUID starts with the real tag.
            tag = u16_at(24);
        }
        let format = PcmFormat::new(tag, bits)
            .ok_or_else(|| bad(&format!("unsupported format {tag} with {bits} bits")))?;
        if channels == 0 || channels > 32 || !(3_000..=768_000).contains(&rate) {
            return Err(bad("unsupported channel count or sample rate"));
        }
        let frame_bytes = format.bytes() as u64 * channels as u64;
        // Streamed files (and RF64) leave the size open.
        let stated = (size != 0 && size != u32::MAX).then_some(size as u64);
        let present = source.size()?.map(|total| total.saturating_sub(data));
        let bytes = match (stated, present) {
            (Some(stated), Some(present)) => Some(stated.min(present)),
            (stated, present) => stated.or(present),
        };
        Ok(WavDemuxer {
            format,
            codec: Arc::new(Codec::Pcm {
                format,
                rate,
                channels,
            }),
            rate,
            frame_bytes,
            data,
            frames: bytes.map(|bytes| bytes / frame_bytes),
            next: 0,
        })
    }

    pub fn format(&self) -> PcmFormat {
        self.format
    }
}

impl Demuxer for WavDemuxer {
    fn codec(&self) -> Arc<Codec> {
        self.codec.clone()
    }

    fn duration(&self) -> Option<f64> {
        Some(self.frames? as f64 / self.rate as f64)
    }

    fn seek(&mut self, _source: &mut dyn ByteSource, target: f64) -> Result<()> {
        let frame = (target.max(0.0) * self.rate as f64) as u64;
        self.next = frame.min(self.frames.unwrap_or(u64::MAX));
        Ok(())
    }

    fn next(&mut self, source: &mut dyn ByteSource) -> Result<Option<Vec<Sample>>> {
        let left = self.frames.map_or(u64::MAX, |frames| frames - self.next);
        let want = left.min((self.rate / PACKETS_PER_SECOND) as u64);
        let mut data = source.read_at(self.offset(), (want * self.frame_bytes) as usize)?;
        let frames = data.len() as u64 / self.frame_bytes;
        if frames == 0 {
            return Ok(None);
        }
        data.truncate((frames * self.frame_bytes) as usize);
        let pts = self.end_time();
        self.next += frames;
        Ok(Some(vec![Sample {
            dts: pts,
            pts,
            dur: frames as f64 / self.rate as f64,
            keyframe: true,
            data,
            codec: Some(self.codec.clone()),
            crypt: None,
            alpha: None,
            span: Some(Span {
                frames: frames as u32,
                skip: 0,
                keep: frames as u32,
            }),
        }]))
    }

    fn offset(&self) -> u64 {
        self.data
            .saturating_add(self.next.saturating_mul(self.frame_bytes))
    }

    fn end_time(&self) -> f64 {
        self.next as f64 / self.rate as f64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn g711_reference_values() {
        // G.711 tables: µ-law 0x80/0x00 are ±32124, 0xFF is zero; A-law
        // 0xAA/0x2A are ±32256, 0xD5 is the smallest positive step.
        let as_i16 = |v: f32| (v * 32_768.0) as i32;
        assert_eq!(as_i16(mulaw(0x80)), 32_124);
        assert_eq!(as_i16(mulaw(0x00)), -32_124);
        assert_eq!(as_i16(mulaw(0xFF)), 0);
        assert_eq!(as_i16(alaw(0xAA)), 32_256);
        assert_eq!(as_i16(alaw(0x2A)), -32_256);
        assert_eq!(as_i16(alaw(0xD5)), 8);
    }

    #[test]
    fn integer_formats_keep_their_sign() {
        assert_eq!(PcmFormat::S24.decode(&[0, 0, 0xC0]), [-0.5]);
        assert_eq!(PcmFormat::U8.decode(&[0, 128, 192]), [-1.0, 0.0, 0.5]);
        assert_eq!(PcmFormat::S32.decode(&[0, 0, 0, 0x40]), [0.5]);
    }
}
