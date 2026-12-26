//! Video decoders and encoders of script.

use std::collections::HashMap;
use std::sync::Arc;

use lumen_common::codecs::{
    Chunk, CodecConfig, CodecEvent, CodecJob, Family, FrameColour, FrameFormat, Hardware, Picture,
    RawFrame, StreamConfig,
};
use lumen_common::tracks::{PixelFormat, VideoFrame};
use vp8_encoder::{EncoderConfig, TemporalLayers};

use super::{
    Codec, CodecName, Colour, Failure, Nv12Frame, Outbox, Worker, classify, code_points, failure,
    half_chroma, hevc_available, keys, plain, unsupported, vp9_available,
};
use crate::decode::VideoDecoder;
use crate::encode::{H264Config, H264Encoder, Packet};
use crate::recorder::h264::{self, Parameters};

/// A codec string script may use here; the short `vp9` is not specific
/// enough.
pub fn name(codec: &str) -> Option<CodecName> {
    if codec == "vp9" {
        return None;
    }
    let name = match codec.strip_prefix("avc3.") {
        Some(rest) => classify(&format!("avc1.{rest}")),
        None => classify(codec),
    }?;
    let video = matches!(
        name,
        CodecName::Avc1 { .. }
            | CodecName::Hevc { .. }
            | CodecName::Av1 { .. }
            | CodecName::Vp8
            | CodecName::Vp9
    );
    video.then_some(name)
}

/// A codec that exists, whether or not it works here.
fn known(codec: &str) -> bool {
    const FAMILIES: [&str; 7] = [
        "avc1.", "avc3.", "hvc1.", "hev1.", "vp09.", "av01.", "mp4v.",
    ];
    codec == "vp8"
        || codec == "vp8.0"
        || codec == "theora"
        || FAMILIES.iter().any(|family| codec.starts_with(family))
}

pub fn decodes(config: &CodecConfig) -> bool {
    let CodecConfig::VideoDecoder {
        codec,
        description,
        hardware,
        ..
    } = config
    else {
        return false;
    };
    // (The preference for hardware is only a hint, as in Chromium: pages that
    // state it do not ask again without. No card decodes VP8 there.)
    let preferred = *hardware == Hardware::Prefer;
    match name(codec) {
        Some(CodecName::Avc1 { .. }) => match description {
            Some(record) => crate::mp4::moov::parse_avcc(record).is_ok(),
            None => true,
        },
        Some(CodecName::Hevc { depth, .. }) => {
            let read = |record: &Vec<u8>| crate::mp4::hevc::parse_hvcc(record, 0, 0).is_ok();
            hevc_available(depth) && description.as_ref().is_none_or(read)
        }
        Some(CodecName::Vp8) => !preferred && vp9_available(),
        Some(CodecName::Vp9) => vp9_available(),
        Some(CodecName::Av1 { .. }) => true,
        _ => false,
    }
}

pub struct Decoder {
    codec: CodecName,
    description: Option<Vec<u8>>,
    size: (u32, u32),
    /// From the next key frame on.
    decoder: Option<VideoDecoder>,
    stated: Colour,
    /// Of the chunks inside, by the time the decoder knows them under (in
    /// its units of 100 ns): timestamp and duration.
    times: HashMap<i64, (i64, Option<i64>)>,
    next: i64,
    /// The first timestamp of an HEVC stream.
    first: Option<i64>,
}

/// Between two chunks for the decoder, in units of 100 ns. (Script's
/// timestamps may be negative or all the same.)
const STEP: i64 = 10_000;
const UNITS: f64 = 1e7;
/// HEVC: where the first timestamp is on the decoder's clock, so that
/// earlier ones have room.
const HEVC_START: i64 = 3_600 * 10_000_000;

fn broken() -> Failure {
    failure("EncodingError", "Decoding error.")
}

impl Decoder {
    pub fn new(config: CodecConfig) -> Result<Decoder, Failure> {
        let works = decodes(&config);
        let CodecConfig::VideoDecoder {
            codec,
            description,
            size,
            hardware,
            ..
        } = config
        else {
            return Err(unsupported());
        };
        let Some(codec) = name(&codec).filter(|_| works) else {
            return Err(match name(&codec) {
                Some(CodecName::Vp8) if hardware == Hardware::Prefer => unsupported(),
                Some(CodecName::Avc1 { .. }) if description.is_some() => {
                    failure("NotSupportedError", "Failed to parse avcC.")
                }
                Some(CodecName::Hevc { depth, .. })
                    if description.is_some() && hevc_available(depth) =>
                {
                    failure("NotSupportedError", "Failed to parse hvcC.")
                }
                _ if known(&codec) => unsupported(),
                _ => failure("NotSupportedError", "Unknown or ambiguous codec name."),
            });
        };
        Ok(Decoder {
            codec,
            description,
            size,
            decoder: None,
            stated: Colour::default(),
            times: HashMap::new(),
            next: 0,
            first: None,
        })
    }

    /// What the decoder is made for, by the first chunk.
    fn stream(&self, first: &[u8]) -> Option<Codec> {
        let (width, height) = self.size;
        let colour = Colour::default();
        Some(match self.codec {
            CodecName::Avc1 { .. } => match &self.description {
                Some(record) => crate::mp4::moov::parse_avcc(record).ok()?,
                None => Codec::Avc {
                    sps: Vec::new(),
                    pps: Vec::new(),
                    nal_len: 0,
                },
            },
            CodecName::Hevc { depth, .. } => match &self.description {
                Some(record) => {
                    crate::mp4::hevc::parse_hvcc(record, width.max(16), height.max(16)).ok()?
                }
                None => Codec::Hevc {
                    headers: Vec::new(),
                    nal_len: 0,
                    profile: 1 + u8::from(depth > 8),
                    chroma: 1,
                    depth,
                    width: width.max(16),
                    height: height.max(16),
                    colour,
                },
            },
            CodecName::Vp8 => {
                let (width, height) = keys::vp8(first)?;
                Codec::Vp8 {
                    width,
                    height,
                    colour,
                }
            }
            CodecName::Vp9 => {
                let ((width, height), _) = keys::vp9(first)?;
                Codec::Vp9 {
                    width,
                    height,
                    colour,
                }
            }
            CodecName::Av1 { profile, depth, .. } => {
                let (width, height) = keys::av1(first)?;
                Codec::Av1 {
                    profile,
                    depth,
                    width,
                    height,
                    colour,
                }
            }
            _ => return None,
        })
    }

    fn give(&mut self, out: &Outbox) -> Result<(), Failure> {
        let Some(decoder) = &mut self.decoder else {
            return Ok(());
        };
        while let Some(frame) = decoder.pull().map_err(|_| broken())? {
            let id = (frame.pts * UNITS).round() as i64;
            let known = self.times.remove(&id).or_else(|| {
                // (The decoder of Windows moved it: pictures come in order.)
                let hevc = matches!(self.codec, CodecName::Hevc { .. });
                let next = self.times.iter().min_by_key(|(_, time)| time.0);
                let next = next.filter(|_| hevc).map(|(&id, _)| id)?;
                self.times.remove(&next)
            });
            let Some((timestamp, duration)) = known else {
                continue;
            };
            let colour = code_points(&self.stated.or(decoder.colour()));
            let crop = frame.crop;
            // (What Chromium's own decoders give out.)
            let planar = !matches!(self.codec, CodecName::Avc1 { .. } | CodecName::Hevc { .. });
            let raw = raw_frame(&frame, planar).ok_or_else(broken)?;
            decoder.recycle(frame);
            let Some(slot) = out.slot() else {
                return Ok(());
            };
            let picture = Picture {
                frame: Arc::new(raw),
                part: [crop.x, crop.y, crop.width, crop.height],
                colour,
                timestamp,
                duration,
            };
            out.send(CodecEvent::Picture(picture, slot));
        }
        Ok(())
    }
}

/// The bytes of a decoded frame, packed: NV12 or, `planar` or above 8 bits,
/// I420.
fn raw_frame(frame: &Nv12Frame, planar: bool) -> Option<RawFrame> {
    let (width, height) = (frame.width, frame.height);
    let format = FrameFormat {
        depth: if frame.deep { 10 } else { 8 },
        ..FrameFormat::new(if planar || frame.deep {
            Family::I420
        } else {
            Family::Nv12
        })
    };
    let (planes, size) = format.packed(width, height)?;
    let mut data = Vec::with_capacity(size);
    let row = |line: usize, bytes: usize| frame.data.get(line * frame.stride..)?.get(..bytes);
    let (w, h) = (width as usize, height as usize);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    if frame.deep {
        let down = |two: &[u8; 2]| (u16::from_le_bytes(*two) >> 6).to_le_bytes();
        for line in 0..h {
            data.extend(row(line, 2 * w)?.as_chunks::<2>().0.iter().flat_map(down));
        }
        for part in 0..2 {
            for line in 0..ch {
                let samples = row(h + line, 4 * cw)?.as_chunks::<2>().0;
                data.extend(samples.iter().skip(part).step_by(2).flat_map(down));
            }
        }
    } else {
        for line in 0..h {
            data.extend_from_slice(row(line, w)?);
        }
        if planar {
            for part in 0..2 {
                for line in 0..ch {
                    data.extend(row(h + line, 2 * cw)?.iter().skip(part).step_by(2));
                }
            }
        } else {
            for line in 0..ch {
                data.extend_from_slice(row(h + line, 2 * cw)?);
            }
        }
    }
    RawFrame::new(format, (width, height), planes, data)
}

impl Worker for Decoder {
    fn work(&mut self, job: CodecJob, out: &Outbox) -> Result<(), Failure> {
        let CodecJob::Decode(chunk) = job else {
            return Ok(());
        };
        if chunk.data.is_empty() {
            return Err(broken());
        }
        if self.decoder.is_none() {
            let stream = self.stream(&chunk.data).ok_or_else(broken)?;
            self.stated = crate::player::stated_colour(&stream);
            if self.stated.primaries.is_none()
                && self.stated.matrix == Some(crate::mp4::Matrix::Bt601)
            {
                // (Assumed for the screen only.)
                self.stated = declared(&stream);
            }
            let decoder = VideoDecoder::new(&stream);
            self.decoder = Some(decoder.map_err(|_| unsupported())?);
        }
        let id = if matches!(self.codec, CodecName::Hevc { .. }) {
            // Its decoder makes the times of its pictures ascend: they have
            // to be the real ones.
            let first = *self.first.get_or_insert(chunk.timestamp);
            let mut id = chunk
                .timestamp
                .saturating_sub(first)
                .saturating_mul(10)
                .saturating_add(HEVC_START)
                .max(0);
            while self.times.contains_key(&id) {
                id += 1;
            }
            id
        } else {
            self.next += STEP;
            self.next
        };
        self.times.insert(id, (chunk.timestamp, chunk.duration));
        let decoder = self.decoder.as_mut().expect("made above");
        decoder
            .push(
                &chunk.data,
                id as f64 / UNITS,
                STEP as f64 / UNITS,
                chunk.key,
            )
            .map_err(|_| broken())?;
        self.give(out)?;
        // A decoder with a thread of its own takes only a few ahead.
        while self.decoder.as_ref().is_some_and(|d| !d.takes_more()) {
            std::thread::sleep(std::time::Duration::from_millis(1));
            self.give(out)?;
        }
        Ok(())
    }

    fn flush(&mut self, out: &Outbox) -> Result<(), Failure> {
        if let Some(decoder) = &mut self.decoder {
            decoder.signal_eos().map_err(|_| broken())?;
        }
        // (The first answer may be about the output format.)
        for _ in 0..3 {
            self.give(out)?;
        }
        self.times.clear();
        self.first = None;
        if !self.decoder.as_mut().is_some_and(VideoDecoder::flush) {
            self.decoder = None;
        }
        Ok(())
    }
}

/// The colours an H.264 stream's own headers state.
fn declared(stream: &Codec) -> Colour {
    match stream {
        Codec::Avc { sps, .. } => sps
            .first()
            .and_then(|sps| crate::mp4::sps::parse_sps(sps))
            .map(|info| info.colour)
            .unwrap_or_default(),
        _ => Colour::default(),
    }
}

/// `profile_idc`; `None`: VP8.
fn encoder_profile(codec: &str) -> Option<Option<u8>> {
    match name(codec)? {
        CodecName::Vp8 => Some(None),
        CodecName::Avc1 { profile, .. } => Some(Some(profile)),
        _ => None,
    }
}

fn layers_of(name: Option<&str>) -> Option<TemporalLayers> {
    match name {
        None | Some("L1T1") => Some(TemporalLayers::L1T1),
        Some("L1T2") => Some(TemporalLayers::L1T2),
        Some("L1T3") => Some(TemporalLayers::L1T3),
        Some(_) => None,
    }
}

pub fn encodes(config: &CodecConfig) -> bool {
    let CodecConfig::VideoEncoder {
        codec,
        size: (width, height),
        framerate,
        quantizer,
        hardware,
        alpha,
        layers,
        ..
    } = config
    else {
        return false;
    };
    let rate = framerate.is_none_or(|rate| rate > 0.0 && rate <= 1000.0);
    let common = rate && !quantizer && !alpha;
    match encoder_profile(codec) {
        Some(None) => {
            let side = 1..=16_383;
            // (The encoder looks at whole pictures: a limit for its memory.)
            let area = u64::from(*width) * u64::from(*height) <= 1 << 26;
            common
                && *hardware != Hardware::Prefer
                && area
                && side.contains(width)
                && side.contains(height)
                && layers_of(layers.as_deref()).is_some()
        }
        // The limits of the encoder of Windows.
        Some(Some(_)) => {
            let even = width % 2 == 0 && height % 2 == 0;
            let small = *width <= 4096 && *height <= 2304;
            let whole = layers_of(layers.as_deref()) == Some(TemporalLayers::L1T1);
            common && even && small && *width >= 48 && *height >= 48 && whole
        }
        None => false,
    }
}

enum Coder {
    H264 {
        encoder: Box<H264Encoder>,
        parameters: Parameters,
        /// Keep the start codes.
        annexb: bool,
    },
    Vp8 {
        encoder: Box<vp8_encoder::Encoder>,
        layered: bool,
    },
}

pub struct Encoder {
    coder: Coder,
    size: (u32, u32),
    /// The last picture's: a change is announced.
    told: Option<StreamConfig>,
    durations: HashMap<i64, Option<i64>>,
}

impl Encoder {
    pub fn new(config: CodecConfig) -> Result<Encoder, Failure> {
        let works = encodes(&config);
        let CodecConfig::VideoEncoder {
            codec,
            size: (width, height),
            bitrate,
            framerate,
            layers,
            constant,
            realtime,
            annexb,
            ..
        } = config
        else {
            return Err(unsupported());
        };
        let failed = || {
            failure(
                "OperationError",
                "Encoder creation error. Try checking VideoEncoder.isConfigSupported().",
            )
        };
        let profile = match encoder_profile(&codec) {
            Some(profile) if works => profile,
            Some(_) => return Err(failed()),
            None if name(&codec).is_some() => return Err(failed()),
            None => return Err(failure("NotSupportedError", "Unsupported codec type.")),
        };
        let rate = framerate.unwrap_or(30.0).clamp(1.0, 240.0);
        // A tenth of a bit per pixel, if script names no rate.
        let usual = f64::from(width) * f64::from(height) * rate * 0.1;
        let bitrate = bitrate.unwrap_or(usual as u64).clamp(100_000, 200_000_000) as u32;
        let coder = match profile {
            Some(profile) => Coder::H264 {
                encoder: Box::new(
                    H264Encoder::new(H264Config {
                        width,
                        height,
                        rate,
                        bitrate,
                        // (Only when script asks.)
                        gop: 3600,
                        bt709: true,
                        profile,
                        live: constant || realtime,
                    })
                    .map_err(|_| failed())?,
                ),
                parameters: Parameters::default(),
                annexb,
            },
            None => {
                let layers = layers_of(layers.as_deref()).unwrap_or_default();
                let config = EncoderConfig::new(width, height, rate.round() as u32, bitrate)
                    .with_temporal_layers(layers);
                Coder::Vp8 {
                    encoder: Box::new(vp8_encoder::Encoder::new(config).map_err(|_| failed())?),
                    layered: layers != TemporalLayers::L1T1,
                }
            }
        };
        Ok(Encoder {
            coder,
            size: (width, height),
            told: None,
            durations: HashMap::new(),
        })
    }

    /// The picture as NV12 of an even size with the encoder's in its upper
    /// left corner, and its colours.
    fn input(&self, picture: &Picture) -> (VideoFrame, FrameColour) {
        let (width, height) = self.size;
        let even = (width.next_multiple_of(2), height.next_multiple_of(2));
        let format = picture.frame.format;
        let [x, y, w, h] = picture.part;
        let (mut frame, colour) = if !format.is_rgb() && format.depth == 8 && (x | y) & 1 == 0 {
            // Its samples as they are, whatever they mean.
            let nv12 = half_chroma(&picture.frame, [x, y, w, h]);
            let data = match nv12.data {
                crate::convert::FrameData::Owned(data) => data,
                other => other.to_vec(),
            };
            let frame = VideoFrame {
                width: nv12.width,
                height: nv12.height,
                format: PixelFormat::Nv12,
                bt709: true,
                timestamp_us: 0,
                data,
            };
            (frame, picture.colour)
        } else {
            use lumen_common::codecs::CodecService;
            let rgba = super::Codecs.rgba(&picture.frame, picture.part, &picture.colour, false);
            let frame = VideoFrame {
                width: w,
                height: h,
                format: PixelFormat::Rgba,
                bt709: true,
                timestamp_us: 0,
                data: rgba,
            };
            let video = plain(&picture.colour);
            let colour = FrameColour {
                transfer: Some(if format.is_rgb() || !video { 13 } else { 1 }),
                ..FrameColour::VIDEO
            };
            (frame, colour)
        };
        if (frame.width, frame.height) != even {
            frame = if (w, h) == self.size {
                padded(&frame, even)
            } else {
                frame.scale(even.0, even.1)
            };
        }
        if frame.format != PixelFormat::Nv12 {
            let mut data = Vec::new();
            crate::yuv::to_nv12(&frame, true, &mut data);
            frame = VideoFrame {
                format: PixelFormat::Nv12,
                data,
                ..frame
            };
        }
        (frame, colour)
    }

    fn give(&mut self, (packet, layer): (Packet, Option<u8>), colour: FrameColour, out: &Outbox) {
        let mut data = packet.data;
        let mut description = None;
        if let Coder::H264 {
            parameters,
            annexb: false,
            ..
        } = &mut self.coder
        {
            data = h264::split(&data, parameters);
            if parameters.sps.len() >= 4 {
                description = Some(parameters.record());
            }
        }
        let config = StreamConfig {
            description,
            colour,
        };
        let news = (self.told.as_ref() != Some(&config)).then(|| config.clone());
        self.told = Some(config);
        out.send(CodecEvent::Chunk {
            chunk: Chunk {
                data,
                key: packet.key,
                timestamp: packet.timestamp_us,
                duration: self.durations.remove(&packet.timestamp_us).flatten(),
            },
            config: news,
            layer,
        });
    }
}

/// Repeats the last column and row up to an even size.
fn padded(frame: &VideoFrame, (width, height): (u32, u32)) -> VideoFrame {
    let bytes = 4;
    debug_assert_eq!(frame.format, PixelFormat::Rgba);
    let mut data = Vec::with_capacity(PixelFormat::Rgba.size(width, height));
    for y in 0..height {
        let row = y.min(frame.height - 1) as usize * frame.width as usize * bytes;
        let row = &frame.data[row..][..frame.width as usize * bytes];
        data.extend_from_slice(row);
        if width > frame.width {
            data.extend_from_slice(&row[row.len() - bytes..]);
        }
    }
    VideoFrame {
        width,
        height,
        data,
        ..*frame
    }
}

fn coded(e: impl std::fmt::Display) -> Failure {
    ("EncodingError", format!("Encoding error. ({e})"))
}

impl Worker for Encoder {
    fn work(&mut self, job: CodecJob, out: &Outbox) -> Result<(), Failure> {
        let CodecJob::EncodePicture { picture, key } = job else {
            return Ok(());
        };
        let (frame, colour) = self.input(&picture);
        let at = picture.timestamp;
        self.durations.insert(at, picture.duration);
        let mut packets = Vec::new();
        let mut layer = None;
        let (width, height) = self.size;
        match &mut self.coder {
            Coder::H264 { encoder, .. } => {
                encoder
                    .encode(&frame.data, at, key, &mut packets)
                    .map_err(coded)?;
            }
            Coder::Vp8 { encoder, layered } => {
                let i420 = planar(&frame, width, height);
                let picture = vp8_encoder::Picture::from_i420(&i420, width, height)
                    .ok_or_else(|| coded("picture size"))?;
                // (`None`: left out to keep the bitrate, as Chromium does in
                // real time.)
                if let Some(frame) = encoder.encode(&picture, key).map_err(coded)? {
                    layer = layered.then_some(frame.temporal_id);
                    packets.push(Packet {
                        timestamp_us: at,
                        key: frame.keyframe,
                        data: frame.data,
                    });
                }
            }
        }
        for packet in packets {
            self.give((packet, layer), colour, out);
        }
        Ok(())
    }

    /// Each picture gives its output at once.
    fn flush(&mut self, _: &Outbox) -> Result<(), Failure> {
        self.durations.clear();
        Ok(())
    }
}

/// The upper left `width × height` of an NV12 frame as I420.
fn planar(frame: &VideoFrame, width: u32, height: u32) -> Vec<u8> {
    let stride = frame.width as usize;
    let luma = stride * frame.height as usize;
    let mut out = Vec::with_capacity(PixelFormat::I420.size(width, height));
    for row in frame.data[..luma]
        .chunks_exact(stride)
        .take(height as usize)
    {
        out.extend_from_slice(&row[..width as usize]);
    }
    let (cw, ch) = (width.div_ceil(2) as usize, height.div_ceil(2) as usize);
    for part in 0..2 {
        for row in frame.data[luma..].chunks_exact(stride).take(ch) {
            out.extend(row.iter().skip(part).step_by(2).take(cw));
        }
    }
    out
}
