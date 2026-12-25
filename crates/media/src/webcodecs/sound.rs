//! Audio decoders and encoders of script.

use std::sync::Arc;

use kodecs_opus::Application;
use lumen_common::codecs::{
    Chunk, CodecConfig, CodecEvent, CodecJob, FrameColour, OpusSettings, RawSound, SoundFormat,
    StreamConfig,
};

use super::{
    Codec, CodecName, Failure, Outbox, Worker, classify, failure, opus_available, unsupported,
};
use crate::audio::flac::StreamInfo;
use crate::audio::mpeg::{Format, Header};
use crate::audio::wav::PcmFormat;
use crate::decode::AudioDecoder;
use crate::encode::{AacEncoder, Packet};
use crate::webaudio::decode::resample;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Aac,
    Mp3,
    Opus,
    Vorbis,
    Flac,
    Pcm(PcmFormat),
}

fn kind(codec: &str) -> Option<Kind> {
    Some(match codec {
        "pcm-u8" => Kind::Pcm(PcmFormat::U8),
        "pcm-s16" => Kind::Pcm(PcmFormat::S16),
        "pcm-s24" => Kind::Pcm(PcmFormat::S24),
        "pcm-s32" => Kind::Pcm(PcmFormat::S32),
        "pcm-f32" => Kind::Pcm(PcmFormat::F32),
        "ulaw" => Kind::Pcm(PcmFormat::MuLaw),
        "alaw" => Kind::Pcm(PcmFormat::ALaw),
        _ => match classify(codec)? {
            CodecName::Aac { .. } => Kind::Aac,
            CodecName::Mp3 => Kind::Mp3,
            CodecName::Opus => Kind::Opus,
            CodecName::Vorbis => Kind::Vorbis,
            CodecName::Flac => Kind::Flac,
            _ => return None,
        },
    })
}

impl Kind {
    /// How Chromium's decoders give out their samples.
    fn format(self) -> (SoundFormat, bool) {
        match self {
            Kind::Aac | Kind::Mp3 | Kind::Vorbis => (SoundFormat::F32, true),
            Kind::Opus | Kind::Pcm(PcmFormat::F32) => (SoundFormat::F32, false),
            Kind::Pcm(PcmFormat::U8) => (SoundFormat::U8, false),
            Kind::Flac | Kind::Pcm(PcmFormat::S24 | PcmFormat::S32) => (SoundFormat::S32, false),
            Kind::Pcm(_) => (SoundFormat::S16, false),
        }
    }
}

/// Most channels of an `AudioData`.
const MOST_CHANNELS: u32 = 32;

/// The stream a decoder is for; `None`: this needs a description, or another
/// one.
fn stream(kind: Kind, description: Option<&[u8]>, rate: u32, channels: u32) -> Option<Codec> {
    let channels = u16::try_from(channels).ok().filter(|&c| c > 0)?;
    Some(match kind {
        // (Without one its frames have ADTS headers: see `Decoder::decoder`.)
        Kind::Aac => Codec::Aac {
            asc: description.unwrap_or_default().to_vec(),
            rate,
            channels,
        },
        Kind::Mp3 => Codec::Mp3 { rate, channels },
        Kind::Opus => {
            let head = description.unwrap_or_default();
            // The layout of more channels is in the header.
            if channels > 2 && head.is_empty() {
                return None;
            }
            Codec::Opus {
                codec_private: head.to_vec(),
                rate: 48_000,
                channels,
            }
        }
        Kind::Vorbis => Codec::Vorbis {
            codec_private: description?.to_vec(),
            rate,
            channels,
        },
        Kind::Flac => {
            // With or without the `fLaC` marker; then the block's header.
            let blocks = description?;
            let block = blocks.strip_prefix(b"fLaC").map_or(blocks, |b| b);
            let info = StreamInfo::parse(block).or_else(|| StreamInfo::parse(block.get(4..)?));
            info?.codec()
        }
        Kind::Pcm(format) => Codec::Pcm {
            format,
            rate,
            channels,
        },
    })
}

pub fn decodes(config: &CodecConfig) -> bool {
    let CodecConfig::AudioDecoder {
        codec,
        description,
        rate,
        channels,
    } = config
    else {
        return false;
    };
    let Some(kind) = kind(codec) else {
        return false;
    };
    let here = kind != Kind::Opus || opus_available();
    let described = match (kind, description) {
        // What Chromium says without looking at a description.
        (Kind::Vorbis | Kind::Flac, None) => true,
        _ => stream(kind, description.as_deref(), *rate, *channels).is_some(),
    };
    here && described && *channels <= MOST_CHANNELS
}

pub struct Decoder {
    kind: Kind,
    description: Option<Vec<u8>>,
    rate: u32,
    channels: u32,
    decoder: Option<AudioDecoder>,
    /// When the sound began, and the frames given out since: as in Chromium
    /// the timestamps of later chunks do not count.
    clock: Option<(i64, u64)>,
    /// Frames an Opus stream begins with that the decoder leaves out.
    skip: u32,
}

fn broken() -> Failure {
    failure("EncodingError", "Decoding error.")
}

impl Decoder {
    pub fn new(config: CodecConfig) -> Result<Decoder, Failure> {
        let works = decodes(&config);
        let CodecConfig::AudioDecoder {
            codec,
            description,
            rate,
            channels,
        } = config
        else {
            return Err(unsupported());
        };
        let Some(kind) = kind(&codec) else {
            return Err(failure(
                "NotSupportedError",
                "Unknown or ambiguous codec name.",
            ));
        };
        let whole = stream(kind, description.as_deref(), rate, channels).is_some();
        if !works || !whole {
            return Err(unsupported());
        }
        let head = description.as_deref().unwrap_or_default();
        let skip = match (kind, head) {
            (Kind::Opus, &[b'O', b'p', b'u', b's', _, _, _, _, _, _, low, high, ..]) => {
                u32::from(u16::from_le_bytes([low, high]))
            }
            _ => 0,
        };
        Ok(Decoder {
            kind,
            description,
            rate,
            channels,
            decoder: None,
            clock: None,
            skip,
        })
    }

    fn give(&mut self, out: &Outbox) -> Result<(), Failure> {
        let Some(decoder) = &mut self.decoder else {
            return Ok(());
        };
        while let Some(pcm) = decoder.pull().map_err(|_| broken())? {
            let channels = usize::from(decoder.channels()).max(1);
            let rate = decoder.sample_rate();
            let frames = pcm.len() / channels;
            if frames == 0 {
                continue;
            }
            let (start, heard) = self.clock.get_or_insert_default();
            let at = *start + (*heard * 1_000_000 / u64::from(rate.max(1))) as i64;
            *heard += frames as u64;
            let floats = RawSound::new(
                (SoundFormat::F32, false),
                rate as f32,
                channels as u32,
                frames as u32,
                pcm.iter().flat_map(|s| s.to_ne_bytes()).collect(),
            )
            .ok_or_else(broken)?;
            let (first, count) = (0, frames as u32);
            let (format, planar) = self.kind.format();
            let data = if planar {
                (0..channels as u32)
                    .flat_map(|channel| floats.part((format, true), channel, first, count))
                    .collect()
            } else {
                floats.part((format, false), 0, first, count)
            };
            let sound = RawSound::new((format, planar), rate as f32, channels as u32, count, data);
            out.send(CodecEvent::Sound {
                sound: Arc::new(sound.ok_or_else(broken)?),
                timestamp: at,
            });
        }
        Ok(())
    }
}

impl Worker for Decoder {
    fn work(&mut self, job: CodecJob, out: &Outbox) -> Result<(), Failure> {
        let CodecJob::Decode(chunk) = job else {
            return Ok(());
        };
        let mut data = &chunk.data[..];
        let mut codec = None;
        if self.kind == Kind::Aac && self.description.is_none() {
            let header = Header::parse(data).filter(|h| h.format == Format::Adts);
            let header = header.ok_or_else(broken)?;
            data = data.get(header.skip..).ok_or_else(broken)?;
            codec = Some(header.codec());
        }
        if data.is_empty() {
            return Err(broken());
        }
        if self.decoder.is_none() {
            let description = self.description.as_deref();
            let codec = codec
                .or_else(|| stream(self.kind, description, self.rate, self.channels))
                .ok_or_else(unsupported)?;
            self.decoder = Some(AudioDecoder::new(&codec).map_err(|_| unsupported())?);
        }
        let fresh = self.clock.is_none();
        self.clock.get_or_insert_with(|| {
            let skipped = u64::from(self.skip) * 1_000_000 / 48_000;
            (chunk.timestamp + skipped as i64, 0)
        });
        let decoder = self.decoder.as_mut().expect("made above");
        decoder.push(data, 0.0).map_err(|_| broken())?;
        self.give(out)?;
        // (The first packet of Vorbis only prepares the next.)
        if fresh && self.kind == Kind::Vorbis && self.clock.is_some_and(|(_, heard)| heard == 0) {
            self.clock = None;
        }
        Ok(())
    }

    fn flush(&mut self, out: &Outbox) -> Result<(), Failure> {
        if let Some(decoder) = &mut self.decoder {
            decoder.signal_eos().map_err(|_| broken())?;
            self.give(out)?;
        }
        self.clock = None;
        self.decoder = None;
        Ok(())
    }
}

/// Sample rates the AAC encoder of Windows takes.
const AAC_RATES: [u32; 2] = [44_100, 48_000];
/// Those of Opus; other sound is resampled to the last.
const OPUS_RATES: [u32; 5] = [8_000, 12_000, 16_000, 24_000, 48_000];

fn bad_bitrate() -> Failure {
    let rates = AacEncoder::BITRATES.map(|rate| rate.to_string());
    (
        "NotSupportedError",
        format!(
            "Unsupported bitrate. Supported values: {}",
            rates.join(", ")
        ),
    )
}

pub fn encodes(config: &CodecConfig) -> bool {
    let CodecConfig::AudioEncoder {
        codec,
        rate,
        channels,
        bitrate,
        opus,
        ..
    } = config
    else {
        return false;
    };
    match kind(codec) {
        Some(Kind::Opus) => {
            let whole = [2_500, 5_000, 10_000, 20_000, 40_000, 60_000].contains(&opus.frame);
            whole && (1..=2).contains(channels) && (3_000..=384_000).contains(rate)
        }
        // (AAC-LC only: not what HE-AAC asks for.)
        Some(Kind::Aac) => {
            let known = |rate: u64| AacEncoder::BITRATES.iter().any(|&r| u64::from(r) == rate);
            codec == "mp4a.40.2"
                && AAC_RATES.contains(rate)
                && matches!(channels, 1 | 2)
                && bitrate.is_none_or(known)
        }
        _ => false,
    }
}

enum Coder {
    Opus(Box<kodecs_opus::Encoder>),
    Aac {
        encoder: Box<AacEncoder>,
        adts: bool,
    },
}

pub struct Encoder {
    coder: Coder,
    /// Of the sound script gives, and of the encoder.
    rate: u32,
    inner_rate: u32,
    channels: u32,
    /// Frames per packet, at `inner_rate`.
    packet: usize,
    /// Less than a packet, interleaved.
    waiting: Vec<f32>,
    /// The first sound's, and how many packets came out since.
    start: Option<i64>,
    packets: i64,
    description: Option<Vec<u8>>,
    told: bool,
}

/// The largest Opus packet: 60 ms in three frames.
const OPUS_PACKET: usize = 1275 * 3 + 7;

impl Encoder {
    pub fn new(config: CodecConfig) -> Result<Encoder, Failure> {
        let works = encodes(&config);
        let CodecConfig::AudioEncoder {
            codec,
            rate,
            channels,
            bitrate,
            opus,
            adts,
            ..
        } = config
        else {
            return Err(unsupported());
        };
        let failed = |_| failure("OperationError", "Encoder creation error.");
        let kind = kind(&codec);
        if !works {
            return Err(match (kind, bitrate) {
                (Some(Kind::Aac), Some(rate))
                    if !AacEncoder::BITRATES.iter().any(|&r| u64::from(r) == rate) =>
                {
                    bad_bitrate()
                }
                (Some(_), _) => failure("NotSupportedError", "Unsupported codec configuration."),
                (None, _) => failure("NotSupportedError", "Unsupported codec type."),
            });
        }
        let (coder, inner_rate, packet, description) = if kind == Some(Kind::Opus) {
            let inner = if OPUS_RATES.contains(&rate) {
                rate
            } else {
                48_000
            };
            let (encoder, description) =
                opus_encoder(inner, channels, bitrate, &opus).map_err(|()| failed(()))?;
            let packet = (u64::from(inner) * u64::from(opus.frame) / 1_000_000) as usize;
            (
                Coder::Opus(Box::new(encoder)),
                inner,
                packet,
                Some(description),
            )
        } else {
            let bitrate = bitrate.unwrap_or(128_000) as u32;
            let encoder = AacEncoder::new(rate, channels as u16, bitrate);
            let encoder = encoder.map_err(|_| failed(()))?;
            let description = (!adts).then(|| encoder.config.clone());
            let coder = Coder::Aac {
                encoder: Box::new(encoder),
                adts,
            };
            (coder, rate, AacEncoder::FRAME, description)
        };
        Ok(Encoder {
            coder,
            rate,
            inner_rate,
            channels,
            packet,
            waiting: Vec::new(),
            start: None,
            packets: 0,
            description,
            told: false,
        })
    }

    fn time(&self, packets: i64) -> i64 {
        packets * self.packet as i64 * 1_000_000 / i64::from(self.inner_rate)
    }

    fn give(&mut self, data: Vec<u8>, out: &Outbox) {
        let begin = self.start.unwrap_or_default();
        let (from, to) = (self.time(self.packets), self.time(self.packets + 1));
        self.packets += 1;
        let config = (!self.told).then(|| StreamConfig {
            description: self.description.clone(),
            colour: FrameColour::default(),
        });
        self.told = true;
        out.send(CodecEvent::Chunk {
            chunk: Chunk {
                data,
                key: true,
                timestamp: begin + from,
                duration: Some(to - from),
            },
            config,
            layer: None,
        });
    }

    fn give_all(&mut self, packets: Vec<Packet>, out: &Outbox) {
        for packet in packets {
            let data = match &self.coder {
                Coder::Aac {
                    encoder,
                    adts: true,
                } => with_header(&encoder.config, packet.data),
                _ => packet.data,
            };
            self.give(data, out);
        }
    }

    /// Encode the whole packets that wait.
    fn encode(&mut self, out: &Outbox) -> Result<(), Failure> {
        let size = self.packet * self.channels as usize;
        let whole = self.waiting.len() / size * size;
        let ready: Vec<f32> = self.waiting.drain(..whole).collect();
        let coded = |_| failure("EncodingError", "Encoding error.");
        if let Coder::Aac { encoder, .. } = &mut self.coder {
            let mut packets = Vec::new();
            encoder
                .encode(&ready, 0, &mut packets)
                .map_err(|_| coded(()))?;
            self.give_all(packets, out);
            return Ok(());
        }
        for pcm in ready.chunks_exact(size) {
            let Coder::Opus(encoder) = &mut self.coder else {
                break;
            };
            let mut packet = vec![0; OPUS_PACKET];
            let length = encoder.encode_float(pcm, &mut packet);
            packet.truncate(length.map_err(|_| coded(()))?);
            self.give(packet, out);
        }
        Ok(())
    }
}

/// An encoder and its `OpusHead`.
fn opus_encoder(
    rate: u32,
    channels: u32,
    bitrate: Option<u64>,
    settings: &OpusSettings,
) -> Result<(kodecs_opus::Encoder, Vec<u8>), ()> {
    let application = match settings.application {
        0 => Application::Voip,
        _ => Application::Audio,
    };
    let mut encoder =
        kodecs_opus::Encoder::new(rate, channels as u8, application).map_err(|_| ())?;
    if let Some(bitrate) = bitrate {
        let bitrate = bitrate.clamp(6_000, 510_000) as u32;
        encoder.set_bitrate(bitrate).map_err(|_| ())?;
    }
    encoder.set_dtx(settings.dtx).map_err(|_| ())?;
    let delay = encoder.lookahead().map_err(|_| ())?;
    let mut head = b"OpusHead\x01".to_vec();
    head.push(channels as u8);
    head.extend((delay as u16).to_le_bytes());
    head.extend(rate.to_le_bytes());
    head.extend([0; 3]);
    Ok((encoder, head))
}

/// An ADTS header (ISO/IEC 13818-7, 6.2) in front of an AAC frame.
fn with_header(config: &[u8], frame: Vec<u8>) -> Vec<u8> {
    let &[a, b, ..] = config else {
        return frame;
    };
    let (object, index, layout) = (a >> 3, (a & 7) << 1 | b >> 7, b >> 3 & 15);
    let length = frame.len() + 7;
    let mut out = vec![
        0xFF,
        0xF1,
        (object - 1) << 6 | index << 2 | layout >> 2,
        (layout & 3) << 6 | (length >> 11) as u8,
        (length >> 3) as u8,
        (length << 5) as u8 | 0x1F,
        0xFC,
    ];
    out.extend(frame);
    out
}

impl Worker for Encoder {
    fn work(&mut self, job: CodecJob, out: &Outbox) -> Result<(), Failure> {
        let CodecJob::EncodeSound { sound, timestamp } = job else {
            return Ok(());
        };
        if sound.channels != self.channels || sound.rate.round() as u32 != self.rate {
            return Err(failure(
                "EncodingError",
                "Input audio buffer is incompatible with codec parameters",
            ));
        }
        self.start.get_or_insert(timestamp);
        let samples = sound.interleaved();
        if self.rate == self.inner_rate {
            self.waiting.extend(samples);
        } else {
            let count = self.channels as usize;
            let (from, to) = (f64::from(self.rate), f64::from(self.inner_rate));
            let channels: Vec<Vec<f32>> = (0..count)
                .map(|channel| {
                    let one: Vec<f32> = samples
                        .iter()
                        .skip(channel)
                        .step_by(count)
                        .copied()
                        .collect();
                    resample(&one, from, to)
                })
                .collect();
            for frame in 0..channels[0].len() {
                self.waiting
                    .extend(channels.iter().map(|channel| channel[frame]));
            }
        }
        self.encode(out)
    }

    fn flush(&mut self, out: &Outbox) -> Result<(), Failure> {
        if self.start.is_none() {
            return Ok(());
        }
        let channels = self.channels as usize;
        let inside = match &self.coder {
            // What is still inside the encoder comes out with silence.
            Coder::Opus(encoder) => encoder.lookahead().unwrap_or(0),
            Coder::Aac { .. } => 0,
        };
        let frames = self.waiting.len() / channels + inside;
        let whole = frames.next_multiple_of(self.packet);
        self.waiting.resize(whole * channels, 0.0);
        self.encode(out)?;
        if let Coder::Aac { encoder, .. } = &mut self.coder {
            let mut packets = Vec::new();
            let coded = |_| failure("EncodingError", "Encoding error.");
            encoder.finish(&mut packets).map_err(|_| coded(()))?;
            self.give_all(packets, out);
        }
        // (The next sound starts anew.)
        self.start = None;
        self.packets = 0;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adts_headers_say_what_the_configuration_says() {
        // AAC-LC, 44.1 kHz, stereo.
        let framed = with_header(&[0x12, 0x10], vec![7; 300]);
        let header = Header::parse(&framed).expect("a header");
        assert_eq!((header.rate, header.channels), (44_100, 2));
        assert_eq!((header.len, header.skip), (307, 7));
        let Codec::Aac { asc, .. } = header.codec() else {
            panic!("AAC");
        };
        assert_eq!(asc, [0x12, 0x10]);
    }
}
