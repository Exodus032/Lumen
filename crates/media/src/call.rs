//! H.264 and VP9 as calls send them: whole frames in, pictures out at once.
//! The decoders are Windows' own ([`crate::decode`]); a frame that brings
//! another picture format starts a new one.

use lumen_common::Error;
use lumen_common::tracks::{PixelFormat, VideoFrame, now_us};

use crate::convert::Nv12Frame;
use crate::decode::VideoDecoder;
use crate::mp4::Codec;
use crate::mp4::Matrix;
use crate::mp4::sps::parse_sps;

pub use crate::recorder::h264::nals;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// NAL units, each behind its length in four bytes; parameter sets come
    /// with the key frames.
    H264,
    /// One frame or superframe of profile 0.
    Vp9,
}

/// Whether H.264 can be encoded and decoded (not on Windows N).
pub fn h264_available() -> bool {
    crate::mf_available()
}

pub use crate::decode::vp9_available;

/// What a decoder was made for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Made {
    sps: Vec<Vec<u8>>,
    pps: Vec<Vec<u8>>,
    size: (u32, u32),
    bt709: bool,
}

/// Decodes one stream, on the thread that made it.
pub struct Decoder {
    format: Format,
    inner: Option<VideoDecoder>,
    made: Made,
    frames: u32,
}

impl Decoder {
    pub fn new(format: Format) -> Decoder {
        Decoder {
            format,
            inner: None,
            made: Made::default(),
            frames: 0,
        }
    }

    /// Decode a frame; `show` gets every picture that comes out. After an
    /// error only a key frame helps.
    pub fn decode(&mut self, data: &[u8], mut show: impl FnMut(VideoFrame)) -> Result<(), Error> {
        let result = self.run(data, &mut show);
        if result.is_err() {
            self.inner = None;
            self.made = Made::default();
        }
        result
    }

    fn run(&mut self, data: &[u8], show: &mut dyn FnMut(VideoFrame)) -> Result<(), Error> {
        let made = match self.format {
            Format::H264 => parameters(data),
            Format::Vp9 => vp9_key_size(data).map(|size| Made {
                size,
                // BT.601 and SMPTE 170M; the size was read, so this is there.
                bt709: !matches!(data[4] >> 5, 1 | 3),
                ..Made::default()
            }),
        };
        if let Some(made) = made.filter(|m| self.inner.is_none() || *m != self.made) {
            let codec = match self.format {
                Format::H264 => Codec::Avc {
                    sps: made.sps.clone(),
                    pps: made.pps.clone(),
                    nal_len: 4,
                },
                Format::Vp9 => Codec::Vp9 {
                    width: made.size.0,
                    height: made.size.1,
                    matrix: Default::default(),
                    range: Default::default(),
                },
            };
            self.inner = None;
            self.inner = Some(VideoDecoder::new(&codec)?);
            self.made = made;
        }
        let Some(decoder) = &mut self.inner else {
            return Err(Error::Decode("no key frame yet".to_owned()));
        };
        // (Only the order matters to the decoder.)
        self.frames += 1;
        let at = f64::from(self.frames) / 30.0;
        decoder.push(data, at, 1.0 / 30.0, false)?;
        while let Some(frame) = decoder.pull()? {
            show(tight(&frame, self.made.bt709));
            decoder.recycle(frame);
        }
        Ok(())
    }
}

/// The parameter sets of a frame that has them.
fn parameters(mut data: &[u8]) -> Option<Made> {
    let mut made = Made::default();
    while let Some((len, rest)) = data.split_first_chunk::<4>() {
        let nal = rest.get(..u32::from_be_bytes(*len) as usize)?;
        match nal.first().map(|b| b & 31) {
            Some(7) => {
                // What says nothing Chrome reads as BT.709, unlike VP8.
                let matrix = parse_sps(nal).and_then(|s| s.matrix);
                made.bt709 = matrix != Some(Matrix::Bt601);
                made.sps.push(nal.to_vec());
            }
            Some(8) => made.pps.push(nal.to_vec()),
            _ => {}
        }
        data = &rest[nal.len()..];
    }
    (!made.sps.is_empty() && !made.pps.is_empty()).then_some(made)
}

/// The picture size in a VP9 key frame of profile 0 (VP9 bitstream, §6.2).
pub fn vp9_key_size(data: &[u8]) -> Option<(u32, u32)> {
    let bits = |at: usize, n: usize| {
        (at..at + n).try_fold(0u32, |v, i| {
            Some(v << 1 | u32::from(data.get(i / 8)? >> (7 - i % 8) & 1))
        })
    };
    // Frame marker, profile 0, not an existing frame, a key frame.
    if bits(0, 6)? != 0b10_0000 || bits(8, 24)? != 0x49_8342 {
        return None;
    }
    // Color space 7 (RGB) is not for profile 0.
    if bits(32, 3)? == 7 {
        return None;
    }
    Some((bits(36, 16)? + 1, bits(52, 16)? + 1))
}

/// The shown part of `frame`, without gaps.
fn tight(frame: &Nv12Frame, bt709: bool) -> VideoFrame {
    let c = frame.crop;
    let (w, h) = (c.width as usize, c.height as usize);
    let mut data = Vec::with_capacity(PixelFormat::Nv12.size(c.width, c.height));
    let mut rows = |top: usize, left: usize, rows: usize, bytes: usize| {
        for y in top..top + rows {
            data.extend_from_slice(&frame.data[y * frame.stride + left..][..bytes]);
        }
    };
    rows(c.y as usize, c.x as usize, h, w);
    rows(
        frame.height as usize + c.y as usize / 2,
        c.x as usize & !1,
        h.div_ceil(2),
        w.div_ceil(2) * 2,
    );
    VideoFrame {
        width: c.width,
        height: c.height,
        format: PixelFormat::Nv12,
        bt709,
        timestamp_us: now_us(),
        data,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encode::{H264Config, H264Encoder};

    #[test]
    fn a_vp9_key_frame_tells_its_size() {
        // 0b1000_0010 (key, shown), sync code, color space 1, 1280 x 720.
        let mut bits = String::from("10000010");
        bits.push_str(&format!("{:024b}", 0x49_8342));
        bits.push_str("0010");
        bits.push_str(&format!("{:016b}{:016b}0000", 1279, 719));
        let data: Vec<u8> = (0..bits.len() / 8)
            .map(|i| u8::from_str_radix(&bits[8 * i..8 * i + 8], 2).unwrap())
            .collect();
        assert_eq!(vp9_key_size(&data), Some((1280, 720)));
        let mut delta = data.clone();
        delta[0] = 0b1000_0110;
        assert_eq!(vp9_key_size(&delta), None);
        for n in 0..data.len() {
            let _ = vp9_key_size(&data[..n]);
        }
    }

    #[test]
    fn what_the_encoder_makes_comes_out_picture_by_picture() {
        if !h264_available() {
            return;
        }
        let mut decoder = Decoder::new(Format::H264);
        assert!(decoder.decode(&[0, 0, 0, 1, 0x41], |_| {}).is_err());
        for (w, h) in [(320u32, 180u32), (200, 120)] {
            let mut encoder = H264Encoder::new(H264Config {
                width: w,
                height: h,
                rate: 30.0,
                bitrate: 500_000,
                gop: 1000,
                bt709: true,
                profile: 66,
                live: true,
            })
            .unwrap();
            for i in 0..5u8 {
                let mut frame = VideoFrame::black(w, h, PixelFormat::Nv12, 0);
                let level = 60 + 30 * i;
                frame.data[..(w * h) as usize].fill(level);
                let mut packets = Vec::new();
                encoder
                    .encode(&frame.data, i64::from(i) * 33_000, false, &mut packets)
                    .unwrap();
                assert_eq!(packets.len(), 1, "no delay");
                let mut data = Vec::new();
                for nal in nals(&packets[0].data) {
                    data.extend_from_slice(&(nal.len() as u32).to_be_bytes());
                    data.extend_from_slice(nal);
                }
                let mut got = Vec::new();
                decoder.decode(&data, |f| got.push(f)).unwrap();
                assert_eq!(got.len(), 1, "picture {i} of {w}x{h} at once");
                assert_eq!((got[0].width, got[0].height), (w, h));
                assert!(got[0].bt709);
                let middle = got[0].data[(w * h / 2 + w / 2) as usize];
                assert!(middle.abs_diff(level) < 12, "{middle} {level}");
            }
        }
    }
}
