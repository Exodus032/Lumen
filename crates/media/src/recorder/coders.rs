//! The encoders of a recording. H.264 and AAC are the system's
//! (`sys::encode`), VP8 and Opus come from pure-Rust crates.

use kodecs_opus::Application;
use lumen_common::Error;
use lumen_common::tracks::{AUDIO_RATE, VideoFrame};
use vp8_encoder::{EncoderConfig, Picture};

use super::mux::AudioCoding;
use super::{GOP, RATE, frames_us};
use crate::encode::{AacEncoder, H264Config, H264Encoder, Packet};

fn failed(e: impl std::fmt::Debug) -> Error {
    Error::Other(format!("encoder: {e:?}"))
}

/// Pictures of one size into H.264 (Annex B) or VP8.
pub enum VideoCoder {
    H264(Box<H264Encoder>),
    Vp8(Box<vp8_encoder::Encoder>),
}

pub struct VideoEncoder {
    coder: VideoCoder,
    size: (u32, u32),
    bt709: bool,
    nv12: Vec<u8>,
    i420: Vec<u8>,
}

impl VideoEncoder {
    /// `profile`: H.264 `profile_idc`; `None`: VP8.
    pub fn new(
        (width, height): (u32, u32),
        bitrate: u32,
        profile: Option<u8>,
    ) -> Result<VideoEncoder, Error> {
        // (VP8 knows BT.601 only.)
        let bt709 = profile.is_some() && crate::yuv::default_bt709(height);
        let coder = match profile {
            Some(profile) => VideoCoder::H264(Box::new(H264Encoder::new(H264Config {
                width,
                height,
                rate: RATE,
                bitrate,
                gop: GOP,
                bt709,
                profile,
                live: false,
            })?)),
            None => {
                let config = EncoderConfig::new(width, height, RATE as u32, bitrate)
                    .with_keyframe_interval(Some(GOP));
                VideoCoder::Vp8(Box::new(vp8_encoder::Encoder::new(config).map_err(failed)?))
            }
        };
        Ok(VideoEncoder {
            coder,
            size: (width, height),
            bt709,
            nv12: Vec::new(),
            i420: Vec::new(),
        })
    }

    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    pub fn encode(
        &mut self,
        frame: &VideoFrame,
        at: i64,
        out: &mut Vec<Packet>,
    ) -> Result<(), Error> {
        let (width, height) = self.size;
        if (frame.width, frame.height) == self.size {
            crate::yuv::to_nv12(frame, self.bt709, &mut self.nv12);
        } else {
            let scaled = frame.crop_and_scale(width, height);
            crate::yuv::to_nv12(&scaled, self.bt709, &mut self.nv12);
        }
        match &mut self.coder {
            VideoCoder::H264(encoder) => encoder.encode(&self.nv12, at, false, out),
            VideoCoder::Vp8(encoder) => {
                let (luma, chroma) = self.nv12.split_at((width * height) as usize);
                self.i420.clear();
                self.i420.extend_from_slice(luma);
                self.i420.extend(chroma.iter().step_by(2));
                self.i420.extend(chroma.iter().skip(1).step_by(2));
                let picture = Picture::from_i420(&self.i420, width, height)
                    .ok_or_else(|| failed("picture size"))?;
                // (`None`: left out to keep the bitrate.)
                if let Some(coded) = encoder.encode(&picture, false).map_err(failed)? {
                    out.push(Packet {
                        timestamp_us: at,
                        key: coded.keyframe,
                        data: coded.data,
                    });
                }
                Ok(())
            }
        }
    }

    pub fn finish(&mut self, out: &mut Vec<Packet>) -> Result<(), Error> {
        match &mut self.coder {
            VideoCoder::H264(encoder) => encoder.finish(out),
            VideoCoder::Vp8(_) => Ok(()),
        }
    }
}

/// Interleaved 48 kHz sound into packets of [`SoundEncoder::frame`] frames.
pub enum SoundEncoder {
    Aac(Box<AacEncoder>),
    Pcm,
    Opus(Box<OpusSound>),
}

pub struct OpusSound {
    encoder: kodecs_opus::Encoder,
    channels: usize,
    /// Less than a packet.
    waiting: Vec<f32>,
}

/// Which of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SoundKind {
    Aac,
    Pcm,
    Opus,
}

impl SoundEncoder {
    /// 20 ms.
    const OPUS_FRAME: usize = AUDIO_RATE as usize / 50;
    /// The largest Opus packet of one frame.
    const OPUS_PACKET: usize = 1275;

    pub fn new(kind: SoundKind, channels: u16, bitrate: u32) -> Result<SoundEncoder, Error> {
        Ok(match kind {
            SoundKind::Aac => SoundEncoder::Aac(Box::new(AacEncoder::new(
                AacEncoder::RATE,
                channels,
                bitrate,
            )?)),
            SoundKind::Pcm => SoundEncoder::Pcm,
            SoundKind::Opus => {
                let mut encoder =
                    kodecs_opus::Encoder::new(AUDIO_RATE, channels as u8, Application::Audio)
                        .map_err(failed)?;
                let most = 256_000 * u32::from(channels);
                encoder
                    .set_bitrate(bitrate.clamp(6_000, most))
                    .map_err(failed)?;
                SoundEncoder::Opus(Box::new(OpusSound {
                    encoder,
                    channels: channels.into(),
                    waiting: Vec::new(),
                }))
            }
        })
    }

    pub fn coding(&self) -> AudioCoding {
        match self {
            SoundEncoder::Aac(encoder) => AudioCoding::Aac {
                config: encoder.config.clone(),
            },
            SoundEncoder::Pcm => AudioCoding::Pcm,
            SoundEncoder::Opus(opus) => AudioCoding::Opus {
                delay: opus.encoder.lookahead().unwrap_or(0) as u16,
            },
        }
    }

    /// Frames in each packet; `None`: as many as came in.
    pub fn frame(&self) -> Option<i64> {
        match self {
            SoundEncoder::Aac(_) => Some(AacEncoder::FRAME as i64),
            SoundEncoder::Pcm => None,
            SoundEncoder::Opus(_) => Some(SoundEncoder::OPUS_FRAME as i64),
        }
    }

    pub fn encode(&mut self, samples: &[f32], at: i64) -> Result<Vec<Vec<u8>>, Error> {
        match self {
            SoundEncoder::Aac(encoder) => {
                let mut packets = Vec::new();
                encoder.encode(samples, at, &mut packets)?;
                Ok(packets.into_iter().map(|p| p.data).collect())
            }
            SoundEncoder::Pcm => Ok(vec![samples.iter().flat_map(|s| s.to_le_bytes()).collect()]),
            SoundEncoder::Opus(opus) => opus.encode(samples),
        }
    }

    pub fn finish(&mut self) -> Result<Vec<Vec<u8>>, Error> {
        match self {
            SoundEncoder::Aac(encoder) => {
                let mut packets = Vec::new();
                encoder.finish(&mut packets)?;
                Ok(packets.into_iter().map(|p| p.data).collect())
            }
            SoundEncoder::Pcm => Ok(Vec::new()),
            SoundEncoder::Opus(opus) => {
                // What is still inside the encoder, up to a whole packet.
                let inside =
                    opus.waiting.len() / opus.channels + opus.encoder.lookahead().unwrap_or(0);
                let whole = inside.next_multiple_of(SoundEncoder::OPUS_FRAME);
                let silence = whole * opus.channels - opus.waiting.len();
                opus.encode(&vec![0.0; silence])
            }
        }
    }
}

impl OpusSound {
    fn encode(&mut self, samples: &[f32]) -> Result<Vec<Vec<u8>>, Error> {
        self.waiting.extend_from_slice(samples);
        let size = SoundEncoder::OPUS_FRAME * self.channels;
        let whole = self.waiting.len() / size * size;
        let mut packets = Vec::with_capacity(whole / size);
        for pcm in self.waiting[..whole].chunks_exact(size) {
            let mut packet = vec![0; SoundEncoder::OPUS_PACKET];
            let length = self
                .encoder
                .encode_float(pcm, &mut packet)
                .map_err(failed)?;
            packet.truncate(length);
            packets.push(packet);
        }
        self.waiting.drain(..whole);
        Ok(packets)
    }
}

/// Nanoseconds of `frames`, as Matroska states an encoder's delay.
pub fn delay_ns(frames: u16) -> u64 {
    frames_us(frames.into()) as u64 * 1000
}
