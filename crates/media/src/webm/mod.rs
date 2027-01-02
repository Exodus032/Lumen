//! WebM / Matroska demuxing (EBML parsing, tracks, clusters/blocks, cues).
//!
//! Used by two paths:
//! - progressive playback ([`scan`] + [`parse_cluster`] through the bounded
//!   range loader, in `player`), and
//! - MSE ([`SegmentParser`]: init segments and media segments appended in
//!   arbitrary slices).
//!
//! VP8/VP9 decode through store decoder MFTs, Opus through the built-in
//! Opus decoder MFT (see `sys::store`/`sys::opus`), Vorbis in
//! `audio::vorbis`.

pub mod ebml;
pub mod segment;

use std::sync::Arc;

use ebml::children;
use lumen_common::Error;
use lumen_common::Result;

use crate::audio::vorbis::Timing;
use crate::audio::wav::PcmFormat;
use crate::convert::Turn;
use crate::crypt::{Crypt, Scheme, Subsample};
use crate::mp4::fragment::MAX_SAMPLES;
use crate::mp4::moov::MAX_TRACKS;
use crate::mp4::{Codec, Colour, Kind};

pub use segment::SegmentParser;

// Element IDs (with their marker bits).
pub const ID_EBML: u32 = 0x1A45_DFA3;
pub const ID_DOC_TYPE: u32 = 0x4282;
pub const ID_SEGMENT: u32 = 0x1853_8067;
pub const ID_SEEK_HEAD: u32 = 0x114D_9B74;
pub const ID_SEEK: u32 = 0x4DBB;
pub const ID_SEEK_ID: u32 = 0x53AB;
pub const ID_SEEK_POSITION: u32 = 0x53AC;
pub const ID_INFO: u32 = 0x1549_A966;
pub const ID_TIMECODE_SCALE: u32 = 0x002A_D7B1;
pub const ID_DURATION: u32 = 0x4489;
pub const ID_TRACKS: u32 = 0x1654_AE6B;
pub const ID_TRACK_ENTRY: u32 = 0xAE;
pub const ID_TRACK_NUMBER: u32 = 0xD7;
pub const ID_TRACK_TYPE: u32 = 0x83;
pub const ID_CODEC_ID: u32 = 0x86;
pub const ID_CODEC_PRIVATE: u32 = 0x63A2;
pub const ID_DEFAULT_DURATION: u32 = 0x23E383;
pub const ID_CODEC_DELAY: u32 = 0x56AA;
pub const ID_CONTENT_ENCODINGS: u32 = 0x6D80;
pub const ID_CONTENT_ENCODING: u32 = 0x6240;
pub const ID_CONTENT_ENCODING_TYPE: u32 = 0x5033;
pub const ID_CONTENT_ENCRYPTION: u32 = 0x5035;
pub const ID_CONTENT_ENC_ALGO: u32 = 0x47E1;
pub const ID_CONTENT_ENC_KEY_ID: u32 = 0x47E2;
pub const ID_VIDEO: u32 = 0xE0;
pub const ID_PIXEL_WIDTH: u32 = 0xB0;
pub const ID_PIXEL_HEIGHT: u32 = 0xBA;
pub const ID_DISPLAY_WIDTH: u32 = 0x54B0;
pub const ID_DISPLAY_HEIGHT: u32 = 0x54BA;
pub const ID_COLOUR: u32 = 0x55B0;
pub const ID_MATRIX_COEFFICIENTS: u32 = 0x55B1;
pub const ID_RANGE: u32 = 0x55B9;
pub const ID_TRANSFER: u32 = 0x55BA;
pub const ID_PRIMARIES: u32 = 0x55BB;
pub const ID_MAX_CLL: u32 = 0x55BC;
pub const ID_MASTERING: u32 = 0x55D0;
pub const ID_LUMINANCE_MAX: u32 = 0x55D9;
pub const ID_PROJECTION: u32 = 0x7670;
pub const ID_PROJECTION_TYPE: u32 = 0x7671;
pub const ID_POSE_YAW: u32 = 0x7673;
pub const ID_POSE_PITCH: u32 = 0x7674;
pub const ID_POSE_ROLL: u32 = 0x7675;
pub const ID_AUDIO: u32 = 0xE1;
pub const ID_SAMPLING_FREQUENCY: u32 = 0xB5;
pub const ID_CHANNELS: u32 = 0x9F;
pub const ID_BIT_DEPTH: u32 = 0x6264;
pub const ID_CLUSTER: u32 = 0x1F43_B675;
pub const ID_TAGS: u32 = 0x1254_C367;
pub const ID_CHAPTERS: u32 = 0x1043_A770;
pub const ID_ATTACHMENTS: u32 = 0x1941_A469;
pub const ID_CLUSTER_TIMECODE: u32 = 0xE7;
pub const ID_SIMPLE_BLOCK: u32 = 0xA3;
pub const ID_BLOCK_GROUP: u32 = 0xA0;
pub const ID_BLOCK: u32 = 0xA1;
pub const ID_BLOCK_DURATION: u32 = 0x9B;
pub const ID_BLOCK_ADDITIONS: u32 = 0x75A1;
pub const ID_BLOCK_MORE: u32 = 0xA6;
pub const ID_BLOCK_ADD_ID: u32 = 0xEE;
pub const ID_BLOCK_ADDITIONAL: u32 = 0xA5;
pub const ID_REFERENCE_BLOCK: u32 = 0xFB;
pub const ID_DISCARD_PADDING: u32 = 0x75A2;
pub const ID_CUES: u32 = 0x1C53_BB6B;
pub const ID_CUE_POINT: u32 = 0xBB;
pub const ID_CUE_TIME: u32 = 0xB3;
pub const ID_CUE_TRACK_POSITIONS: u32 = 0xB7;
pub const ID_CUE_TRACK: u32 = 0xF7;
pub const ID_CUE_CLUSTER_POSITION: u32 = 0xF1;
pub const ID_CUE_RELATIVE_POSITION: u32 = 0xF0;

/// Default `TimestampScale` (1 ms in nanoseconds).
pub const DEFAULT_TIMECODE_SCALE: u64 = 1_000_000;
/// Largest element payload accepted by the parser (a runaway size field must
/// not allocate the heap).
pub const MAX_ELEMENT: u64 = 32 << 20;
/// Largest cluster buffered while parsing (a whole cluster is one element).
pub const MAX_PENDING: usize = 32 << 20;

/// One track's configuration from `Tracks`.
#[derive(Clone, Debug, PartialEq)]
pub struct Track {
    pub number: u64,
    pub kind: Kind,
    pub codec_id: String,
    pub codec_private: Option<Vec<u8>>,
    /// `DefaultDuration` in nanoseconds (0 when absent).
    pub default_duration_ns: u64,
    /// `CodecDelay` in nanoseconds (Opus pre-roll).
    pub codec_delay_ns: u64,
    pub width: u32,
    pub height: u32,
    pub display_width: u32,
    pub display_height: u32,
    pub colour: Colour,
    /// `Projection`: from the stored picture to the shown one.
    pub turn: Turn,
    pub sample_rate: u32,
    pub channels: u16,
    /// `BitDepth` of PCM.
    pub bits: u16,
    /// Packet lengths of a Vorbis track (from its headers).
    pub vorbis: Option<Timing>,
    /// The key of an encrypted track.
    pub key_id: Option<Arc<[u8]>>,
}

impl Track {
    /// The decoder configuration for this track; `None` when no decoder for
    /// its codec exists.
    pub fn codec(&self) -> Option<Codec> {
        let of = match self.kind {
            Kind::Video => "V_",
            Kind::Audio => "A_",
        };
        if !self.codec_id.starts_with(of) {
            return None;
        }
        let colour = self.colour;
        match self.codec_id.as_str() {
            "V_VP9" => Some(Codec::Vp9 {
                width: self.width,
                height: self.height,
                colour,
            }),
            "V_VP8" => Some(Codec::Vp8 {
                width: self.width,
                height: self.height,
                colour,
            }),
            "A_OPUS" => Some(Codec::Opus {
                codec_private: self.codec_private.clone().unwrap_or_default(),
                rate: self.sample_rate.max(8000),
                channels: self.channels.max(1),
            }),
            "A_VORBIS" => Some(Codec::Vorbis {
                codec_private: self.codec_private.clone().unwrap_or_default(),
                rate: self.sample_rate.max(8000),
                channels: self.channels.max(1),
            }),
            "V_AV1" => {
                // (Early files have no record.)
                const PLAIN: [u8; 4] = [0x81, 0, 0, 0];
                let record = self.codec_private.as_deref().unwrap_or(&PLAIN);
                let mut codec = crate::mp4::av1::parse_av1c(record, self.width, self.height)?;
                codec.set_colour(colour);
                Some(codec)
            }
            "V_MPEGH/ISO/HEVC" => {
                let record = self.codec_private.as_deref()?;
                let mut codec =
                    crate::mp4::hevc::parse_hvcc(record, self.width, self.height).ok()?;
                codec.set_colour(colour);
                Some(codec)
            }
            "V_MPEG4/ISO/AVC" => crate::mp4::moov::parse_avcc(self.codec_private.as_deref()?).ok(),
            "A_AAC" => Some(Codec::Aac {
                asc: self.codec_private.clone()?,
                rate: self.sample_rate.max(8000),
                channels: self.channels.max(1),
            }),
            "A_PCM/FLOAT/IEEE" | "A_PCM/INT/LIT" => Some(Codec::Pcm {
                format: self.pcm_format()?,
                rate: self.sample_rate.max(8000),
                channels: self.channels.max(1),
            }),
            _ => None,
        }
    }

    fn pcm_format(&self) -> Option<PcmFormat> {
        let float = self.codec_id == "A_PCM/FLOAT/IEEE";
        PcmFormat::new(if float { 3 } else { 1 }, self.bits)
    }

    /// The size published for this track (display size when set, else pixels),
    /// upright.
    pub fn display_size(&self) -> (u32, u32) {
        let width = if self.display_width > 0 {
            self.display_width
        } else {
            self.width
        };
        let height = if self.display_height > 0 {
            self.display_height
        } else {
            self.height
        };
        self.turn.size((width, height))
    }

    fn frame_duration(&self, data: &[u8], encrypted: bool) -> f64 {
        if self.default_duration_ns > 0 {
            self.default_duration_ns as f64 / 1e9
        } else if encrypted && matches!(self.codec_id.as_str(), "A_OPUS" | "A_VORBIS") {
            // (Their packets say it themselves.)
            0.0
        } else if self.codec_id == "A_OPUS" {
            opus_packet_seconds(data)
        } else if let Some(timing) = &self.vorbis {
            timing.frames(data) as f64 / self.sample_rate as f64
        } else if self.codec_id.starts_with("A_PCM/") {
            let frame = (usize::from(self.bits / 8) * usize::from(self.channels)).max(1);
            (data.len() / frame) as f64 / f64::from(self.sample_rate)
        } else if self.codec_id == "A_AAC" {
            1024.0 / f64::from(self.sample_rate)
        } else {
            0.0
        }
    }
}

/// `Info` + `Tracks` of one file/init segment.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Header {
    /// `TimestampScale` in nanoseconds per tick.
    pub timecode_scale: u64,
    /// `Duration` in seconds (ticks × scale), when present.
    pub duration: Option<f64>,
    pub tracks: Vec<Track>,
}

impl Header {
    pub fn track(&self, number: u64) -> Option<&Track> {
        self.tracks.iter().find(|t| t.number == number)
    }

    fn scale(&self) -> f64 {
        let scale = if self.timecode_scale == 0 {
            DEFAULT_TIMECODE_SCALE
        } else {
            self.timecode_scale
        };
        scale as f64 / 1e9
    }
}

/// One `SeekHead/Seek` entry (`position` is relative to the Segment payload).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seek {
    pub id: u32,
    pub position: u64,
}

/// One cue: a cluster position for a presentation time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cue {
    pub time: f64,
    pub cluster: u64,
    pub relative: u64,
    pub track: u64,
}

/// One coded frame from a cluster (times in seconds).
#[derive(Clone, Debug, PartialEq)]
pub struct BlockFrame {
    pub track: u64,
    pub time: f64,
    pub duration: f64,
    pub keyframe: bool,
    pub data: Vec<u8>,
    pub crypt: Option<Arc<Crypt>>,
    /// See [`Sample::alpha`](crate::track_buffer::Sample::alpha).
    pub alpha: Option<Vec<u8>>,
}

/// What a prefix of a WebM file revealed.
#[derive(Clone, Debug, Default)]
pub struct Scan {
    pub header: Header,
    /// Absolute file offset of the first `Cluster` element header.
    pub first_cluster: Option<u64>,
    /// Absolute file offset of the Segment payload (cue positions are
    /// relative to it).
    pub segment_start: u64,
    pub seeks: Vec<Seek>,
    pub cues: Vec<Cue>,
    /// Segment payload size, when the prefix carried it.
    pub segment_size: Option<u64>,
}

/// Scan a file prefix: EBML header, Segment, Info, Tracks, SeekHead, Cues and
/// the position of the first cluster. Stops at the first cluster (or when the
/// prefix ends).
pub fn scan(data: &[u8]) -> Result<Scan> {
    let mut scan = Scan {
        header: Header {
            timecode_scale: DEFAULT_TIMECODE_SCALE,
            ..Header::default()
        },
        ..Scan::default()
    };
    let mut pos = 0usize;
    let mut in_segment = false;
    while pos + 2 <= data.len() {
        let Some(element) = ebml::read_element(data, pos) else {
            break;
        };
        if element.id == ID_EBML {
            if let Some(size) = element.size {
                let end = pos + element.header + size as usize;
                if end > data.len() {
                    break;
                }
                pos = end;
            } else {
                break;
            }
            continue;
        }
        if element.id == ID_SEGMENT {
            scan.segment_start = (pos + element.header) as u64;
            scan.segment_size = element.size;
            pos += element.header;
            in_segment = true;
            continue;
        }
        if !in_segment {
            break;
        }
        let Some(size) = element.size else {
            // Unknown-size Cluster: its header is all we need for the start.
            if element.id == ID_CLUSTER {
                scan.first_cluster = Some(pos as u64);
            }
            break;
        };
        if size > MAX_ELEMENT {
            return Err(Error::Decode(format!(
                "WebM element 0x{:X} too large",
                element.id
            )));
        }
        let start = pos + element.header;
        let end = start + size as usize;
        if end > data.len() {
            // The prefix ended inside this element; the caller reads more.
            break;
        }
        match element.id {
            ID_INFO => parse_info(&data[start..end], &mut scan.header),
            ID_TRACKS => scan.header.tracks = parse_tracks(&data[start..end]),
            ID_SEEK_HEAD => parse_seek_head(&data[start..end], &mut scan.seeks),
            ID_CUES => {
                parse_cues(
                    &data[start..end],
                    &scan.header,
                    scan.segment_start,
                    &mut scan.cues,
                );
            }
            ID_CLUSTER => {
                scan.first_cluster = Some(pos as u64);
                break;
            }
            _ => {}
        }
        pos = end;
    }
    Ok(scan)
}

/// Find the EBML document type (sanity check for the container sniffer).
pub fn doc_type(data: &[u8]) -> Option<String> {
    let pos = 0usize;
    if ebml::read_id(data, pos)? != (ID_EBML, 4) {
        return None;
    }
    let element = ebml::read_element(data, pos)?;
    let size = element.size? as usize;
    let start = element.header;
    let end = start + size;
    if end > data.len() {
        return None;
    }
    let mut doc = None;
    for child in children(&data[start..end]) {
        if child.id == ID_DOC_TYPE {
            doc = Some(ebml::string(child.payload));
        }
    }
    doc
}

pub(crate) fn parse_info(payload: &[u8], header: &mut Header) {
    for child in children(payload) {
        match child.id {
            ID_TIMECODE_SCALE => {
                let scale = ebml::uint(child.payload);
                if scale > 0 {
                    header.timecode_scale = scale;
                }
            }
            ID_DURATION => {
                if let Some(value) = ebml::float(child.payload)
                    && value.is_finite()
                    && value >= 0.0
                {
                    header.duration = Some(value * header.scale());
                }
            }
            _ => {}
        }
    }
}

fn parse_tracks(payload: &[u8]) -> Vec<Track> {
    children(payload)
        .filter(|child| child.id == ID_TRACK_ENTRY)
        .filter_map(|child| parse_track_entry(child.payload))
        // Every block looks its track up.
        .take(MAX_TRACKS)
        .collect()
}

fn parse_track_entry(payload: &[u8]) -> Option<Track> {
    let mut number = 0u64;
    let mut kind = None;
    let mut codec_id = String::new();
    let mut codec_private = None;
    let mut default_duration_ns = 0u64;
    let mut codec_delay_ns = 0u64;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut display_width = 0u32;
    let mut display_height = 0u32;
    let mut colour = Colour::default();
    let mut turn = Turn::default();
    let mut sample_rate = 0u32;
    let mut channels = 0u16;
    let mut bits = 0u16;
    let mut key_id = None;
    for child in children(payload) {
        match child.id {
            ID_TRACK_NUMBER => number = ebml::uint(child.payload),
            ID_TRACK_TYPE => {
                kind = match ebml::uint(child.payload) {
                    1 => Some(Kind::Video),
                    2 => Some(Kind::Audio),
                    _ => None,
                }
            }
            ID_CODEC_ID => codec_id = ebml::string(child.payload),
            ID_CODEC_PRIVATE => codec_private = Some(child.payload.to_vec()),
            ID_DEFAULT_DURATION => default_duration_ns = ebml::uint(child.payload),
            ID_CODEC_DELAY => codec_delay_ns = ebml::uint(child.payload),
            ID_CONTENT_ENCODINGS => key_id = parse_encryption(child.payload),
            ID_VIDEO => {
                for video in children(child.payload) {
                    match video.id {
                        ID_PIXEL_WIDTH => width = ebml::uint(video.payload) as u32,
                        ID_PIXEL_HEIGHT => height = ebml::uint(video.payload) as u32,
                        ID_DISPLAY_WIDTH => display_width = ebml::uint(video.payload) as u32,
                        ID_DISPLAY_HEIGHT => display_height = ebml::uint(video.payload) as u32,
                        ID_COLOUR => colour = parse_colour(video.payload),
                        ID_PROJECTION => turn = parse_projection(video.payload),
                        _ => {}
                    }
                }
            }
            ID_AUDIO => {
                for audio in children(child.payload) {
                    match audio.id {
                        ID_SAMPLING_FREQUENCY => {
                            if let Some(rate) = ebml::float(audio.payload) {
                                sample_rate = rate as u32;
                            }
                        }
                        ID_CHANNELS => channels = ebml::uint(audio.payload) as u16,
                        ID_BIT_DEPTH => bits = ebml::uint(audio.payload) as u16,
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    let kind = kind?;
    if number == 0 || codec_id.is_empty() {
        return None;
    }
    if kind == Kind::Audio && sample_rate == 0 {
        sample_rate = 48_000;
    }
    if kind == Kind::Audio && channels == 0 {
        channels = 1;
    }
    let vorbis = codec_private
        .as_deref()
        .filter(|_| codec_id == "A_VORBIS")
        .and_then(Timing::new);
    Some(Track {
        number,
        kind,
        vorbis,
        codec_id,
        codec_private,
        default_duration_ns,
        codec_delay_ns,
        width,
        height,
        display_width,
        display_height,
        colour,
        turn,
        sample_rate,
        channels,
        bits,
        key_id,
    })
}

fn parse_colour(payload: &[u8]) -> Colour {
    let mut codes = [2; 3];
    let mut full = None;
    let (mut brightest, mut mastered) = (None, None);
    let peak = |nits: f64| Some(nits as u16).filter(|&nits| nits > 0);
    for child in children(payload) {
        let value = || ebml::uint(child.payload);
        match child.id {
            ID_PRIMARIES => codes[0] = value() as u16,
            ID_TRANSFER => codes[1] = value() as u16,
            ID_MATRIX_COEFFICIENTS => codes[2] = value() as u16,
            ID_RANGE => full = Some(value()).filter(|r| matches!(r, 1 | 2)).map(|r| r == 2),
            ID_MAX_CLL => brightest = peak(value() as f64),
            ID_MASTERING => {
                let most = children(child.payload).find(|c| c.id == ID_LUMINANCE_MAX);
                mastered = most.and_then(|c| ebml::float(c.payload)).and_then(peak);
            }
            _ => {}
        }
    }
    Colour {
        peak: brightest.or(mastered),
        ..Colour::from_codes(codes, full)
    }
}

/// A flat picture that is turned, and mirrored if it is seen from behind.
fn parse_projection(payload: &[u8]) -> Turn {
    let (mut flat, mut yaw, mut pitch, mut roll) = (true, 0.0, 0.0, 0.0);
    for child in children(payload) {
        let degrees = || ebml::float(child.payload).unwrap_or(0.0);
        match child.id {
            ID_PROJECTION_TYPE => flat = ebml::uint(child.payload) == 0,
            ID_POSE_YAW => yaw = degrees(),
            ID_POSE_PITCH => pitch = degrees(),
            ID_POSE_ROLL => roll = degrees(),
            _ => {}
        }
    }
    let behind = yaw.abs() == 180.0;
    if !flat || pitch != 0.0 || (yaw != 0.0 && !behind) {
        return Turn::default();
    }
    Turn::from_degrees(if behind { -roll } else { roll }, behind)
}

/// The key id of a track's AES encryption (`ContentEncodings`).
fn parse_encryption(payload: &[u8]) -> Option<Arc<[u8]>> {
    let mut encodings = children(payload).filter(|c| c.id == ID_CONTENT_ENCODING);
    encodings.find_map(|encoding| {
        let child = |id| children(encoding.payload).find(|c| c.id == id);
        // (Type 0 is compression, algorithm 5 AES.)
        let encrypted = child(ID_CONTENT_ENCODING_TYPE).is_some_and(|c| ebml::uint(c.payload) == 1);
        let encryption = child(ID_CONTENT_ENCRYPTION).filter(|_| encrypted)?;
        let field = |id| children(encryption.payload).find(|c| c.id == id);
        let aes = field(ID_CONTENT_ENC_ALGO).is_some_and(|c| ebml::uint(c.payload) == 5);
        field(ID_CONTENT_ENC_KEY_ID)
            .filter(|_| aes)
            .map(|c| c.payload.into())
    })
}

/// A frame of an encrypted track: how it is encrypted (`None`: it is clear)
/// and where its data begins. (WebM encryption: a signal byte, an eight-byte
/// counter, and where clear and encrypted parts take turns.)
fn frame_encryption(key_id: &Arc<[u8]>, data: &[u8]) -> Option<(Option<Crypt>, usize)> {
    let (&signal, rest) = data.split_first()?;
    if signal & 1 == 0 {
        return Some((None, 1));
    }
    let (counter, rest) = rest.split_first_chunk::<8>()?;
    let mut iv = [0; 16];
    iv[..8].copy_from_slice(counter);
    let mut subsamples = Vec::new();
    let mut start = 9;
    if signal & 2 != 0 {
        let (&count, rest) = rest.split_first()?;
        let offsets = rest.get(..usize::from(count) * 4)?;
        start += 1 + offsets.len();
        let len = u32::try_from(data.len() - start).ok()?;
        let (offsets, _) = offsets.as_chunks::<4>();
        let mut offsets = offsets.iter().map(|&o| u32::from_be_bytes(o)).chain([len]);
        let mut at = 0;
        while at < len || subsamples.is_empty() {
            let clear = offsets.next().unwrap_or(len);
            let end = offsets.next().unwrap_or(len);
            subsamples.push(Subsample {
                clear: clear.checked_sub(at)?,
                protected: end.checked_sub(clear)?,
            });
            at = end;
        }
        if at != len {
            return None;
        }
    }
    let crypt = Crypt {
        scheme: Scheme::Cenc,
        key_id: key_id.clone(),
        iv,
        pattern: (0, 0),
        subsamples,
    };
    Some((Some(crypt), start))
}

fn parse_seek_head(payload: &[u8], out: &mut Vec<Seek>) {
    for child in children(payload) {
        if child.id != ID_SEEK {
            continue;
        }
        let mut id = None;
        let mut position = 0u64;
        for field in children(child.payload) {
            match field.id {
                ID_SEEK_ID => {
                    if let Some((value, _)) = ebml::read_id(field.payload, 0) {
                        id = Some(value);
                    }
                }
                ID_SEEK_POSITION => position = ebml::uint(field.payload),
                _ => {}
            }
        }
        if let Some(id) = id {
            out.push(Seek { id, position });
        }
    }
}

pub fn parse_cues(payload: &[u8], header: &Header, segment_start: u64, out: &mut Vec<Cue>) {
    for point in children(payload) {
        if point.id != ID_CUE_POINT {
            continue;
        }
        let mut time = 0f64;
        let mut cluster = None;
        let mut relative = 0u64;
        let mut track = 0u64;
        for field in children(point.payload) {
            match field.id {
                ID_CUE_TIME => time = ebml::uint(field.payload) as f64 * header.scale(),
                ID_CUE_TRACK_POSITIONS => {
                    for position in children(field.payload) {
                        match position.id {
                            ID_CUE_TRACK => track = ebml::uint(position.payload),
                            ID_CUE_CLUSTER_POSITION => {
                                cluster = segment_start.checked_add(ebml::uint(position.payload))
                            }
                            ID_CUE_RELATIVE_POSITION => relative = ebml::uint(position.payload),
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some(cluster) = cluster {
            out.push(Cue {
                time,
                cluster,
                relative,
                track,
            });
        }
    }
}

/// Parse one complete cluster payload into block frames. `out` takes
/// [`MAX_SAMPLES`] at most: a seven-byte block can lace 256 empty frames.
pub fn parse_cluster(payload: &[u8], header: &Header, out: &mut Vec<BlockFrame>) {
    parse_piece(payload, &mut 0, header, out);
}

/// Whether an element ends a cluster of unknown size: it is no part of one.
pub fn ends_cluster(id: u32) -> bool {
    matches!(
        id,
        ID_CLUSTER
            | ID_CUES
            | ID_SEEK_HEAD
            | ID_INFO
            | ID_TRACKS
            | ID_TAGS
            | ID_CHAPTERS
            | ID_ATTACHMENTS
            | ID_SEGMENT
            | ID_EBML
    )
}

/// Whether `head`, the start of an element, is a `SimpleBlock` with a keyframe
/// of the track `number`.
pub fn starts_keyframe(head: &[u8], number: u64) -> bool {
    let Some(element) = ebml::read_element(head, 0) else {
        return false;
    };
    let Some((track, len)) = ebml::read_vint(head, element.header) else {
        return false;
    };
    // (Two bytes of time, then the flags.)
    element.id == ID_SIMPLE_BLOCK
        && track == number
        && head
            .get(element.header + len + 2)
            .is_some_and(|flags| flags & 0x80 != 0)
}

/// The frames of some elements of a cluster whose time is `cluster_time`,
/// unless they state it themselves.
pub fn parse_piece(
    payload: &[u8],
    cluster_time: &mut i64,
    header: &Header,
    out: &mut Vec<BlockFrame>,
) {
    if let Some(child) = children(payload).find(|child| child.id == ID_CLUSTER_TIMECODE) {
        *cluster_time = ebml::uint(child.payload) as i64;
    }
    let start = out.len();
    for child in children(payload) {
        parse_blocks(child.id, child.payload, *cluster_time, header, out);
    }
    fill_durations(&mut out[start..], header);
}

/// The frames of a `SimpleBlock` or `BlockGroup`; other elements have none.
/// A duration it does not state is 0.
pub(crate) fn parse_blocks(
    id: u32,
    payload: &[u8],
    cluster_time: i64,
    header: &Header,
    out: &mut Vec<BlockFrame>,
) {
    match id {
        ID_SIMPLE_BLOCK => parse_block(payload, cluster_time, header, None, None, out),
        ID_BLOCK_GROUP => {
            let mut block: Option<&[u8]> = None;
            let mut duration: Option<f64> = None;
            let mut referenced = false;
            let mut alpha = None;
            for field in children(payload) {
                match field.id {
                    ID_BLOCK => block = Some(field.payload),
                    ID_BLOCK_DURATION => {
                        duration = Some(ebml::uint(field.payload) as f64 * header.scale())
                    }
                    ID_REFERENCE_BLOCK => referenced = true,
                    ID_BLOCK_ADDITIONS => alpha = coded_alpha(field.payload),
                    _ => {}
                }
            }
            if let Some(block) = block {
                let before = out.len();
                parse_block(
                    block,
                    cluster_time,
                    header,
                    Some(!referenced),
                    duration,
                    out,
                );
                if let (Some(alpha), [frame]) = (alpha, &mut out[before..])
                    && let Some(track) = header.track(frame.track)
                    && matches!(track.codec_id.as_str(), "V_VP8" | "V_VP9")
                {
                    frame.alpha = Some(alpha.to_vec());
                }
            }
        }
        _ => {}
    }
}

/// The addition 1 of a block: for VP8 and VP9 a picture whose brightness is
/// how opaque the block's is.
fn coded_alpha(additions: &[u8]) -> Option<&[u8]> {
    children(additions)
        .filter(|more| more.id == ID_BLOCK_MORE)
        .find_map(|more| {
            let (mut id, mut data) = (1, None);
            for field in children(more.payload) {
                match field.id {
                    ID_BLOCK_ADD_ID => id = ebml::uint(field.payload),
                    ID_BLOCK_ADDITIONAL => data = Some(field.payload),
                    _ => {}
                }
            }
            data.filter(|data| id == 1 && !data.is_empty())
        })
}

/// Video SimpleBlocks carry no duration: use the next frame's time (or the
/// track default for the last one). Laced audio already has per-frame times.
fn fill_durations(frames: &mut [BlockFrame], header: &Header) {
    let mut track_numbers: Vec<u64> = Vec::new();
    for frame in frames.iter() {
        if !track_numbers.contains(&frame.track) {
            track_numbers.push(frame.track);
        }
    }
    for number in track_numbers {
        let default = header
            .track(number)
            .map(|track| track.default_duration_ns as f64 / 1e9)
            .unwrap_or(0.0);
        let indexes: Vec<usize> = frames
            .iter()
            .enumerate()
            .filter(|(_, frame)| frame.track == number)
            .map(|(index, _)| index)
            .collect();
        for (position, &index) in indexes.iter().enumerate() {
            if frames[index].duration > 0.0 {
                continue;
            }
            let next = indexes
                .get(position + 1)
                .map(|&next| frames[next].time - frames[index].time)
                .filter(|delta| *delta > 0.0);
            frames[index].duration = next.unwrap_or(default);
        }
    }
}

/// Parse one `Block`/`SimpleBlock` body, expanding lacing into frames.
fn parse_block(
    payload: &[u8],
    cluster_time: i64,
    header: &Header,
    keyframe: Option<bool>,
    block_duration: Option<f64>,
    out: &mut Vec<BlockFrame>,
) {
    let Some((track_number, number_len)) = ebml::read_vint(payload, 0) else {
        return;
    };
    if payload.len() < number_len + 3 {
        return;
    }
    let relative = i16::from_be_bytes([payload[number_len], payload[number_len + 1]]);
    let flags = payload[number_len + 2];
    let mut pos = number_len + 3;
    let keyframe = keyframe.unwrap_or(flags & 0x80 != 0);
    let lacing = (flags >> 1) & 3;
    let remaining = payload.len() - pos;
    let sizes: Vec<usize> = match lacing {
        0 => vec![remaining],
        1 => {
            // Xiph lacing: n-1 sizes of 255-terminated bytes, last is the rest.
            let Some(&count_byte) = payload.get(pos) else {
                return;
            };
            pos += 1;
            let count = count_byte as usize + 1;
            let mut sizes = Vec::with_capacity(count);
            let mut total = 0usize;
            for _ in 0..count.saturating_sub(1) {
                let mut size = 0usize;
                loop {
                    let Some(&byte) = payload.get(pos) else {
                        return;
                    };
                    pos += 1;
                    size += byte as usize;
                    if byte != 255 {
                        break;
                    }
                }
                sizes.push(size);
                total += size;
            }
            if payload.len() < pos + total {
                return;
            }
            sizes.push(payload.len() - pos - total);
            sizes
        }
        2 => {
            // Fixed lacing: equal frames.
            let Some(&count_byte) = payload.get(pos) else {
                return;
            };
            pos += 1;
            let count = count_byte as usize + 1;
            let total = payload.len() - pos;
            if count == 0 || !total.is_multiple_of(count) {
                return;
            }
            vec![total / count; count]
        }
        _ => {
            // EBML lacing: first size, then signed deltas.
            let Some(&count_byte) = payload.get(pos) else {
                return;
            };
            pos += 1;
            let count = count_byte as usize + 1;
            let Some((first, len)) = ebml::read_vint(payload, pos) else {
                return;
            };
            pos += len;
            let mut sizes = Vec::with_capacity(count);
            let mut previous = first as i64;
            sizes.push(first as usize);
            // No frame is longer than the block, so the sum stays small.
            let fits = 0..=payload.len() as i64;
            if !fits.contains(&previous) {
                return;
            }
            for _ in 1..count.saturating_sub(1) {
                let Some((raw, len)) = ebml::read_vint(payload, pos) else {
                    return;
                };
                pos += len;
                let bias = (1i64 << (7 * len - 1)) - 1;
                previous += raw as i64 - bias;
                if !fits.contains(&previous) {
                    return;
                }
                sizes.push(previous as usize);
            }
            let total: usize = sizes.iter().sum();
            if payload.len() < pos + total {
                return;
            }
            sizes.push(payload.len() - pos - total);
            sizes
        }
    };
    let Some(track) = header.track(track_number) else {
        return;
    };
    let base = cluster_time.saturating_add(relative.into()) as f64 * header.scale();
    let mut time = base;
    for size in sizes {
        if payload.len() < pos + size || out.len() >= MAX_SAMPLES {
            return;
        }
        let mut data = &payload[pos..pos + size];
        pos += size;
        let mut crypt = None;
        if let Some(key_id) = &track.key_id {
            let Some((how, start)) = frame_encryption(key_id, data) else {
                return;
            };
            crypt = how.map(Arc::new);
            data = &data[start..];
        }
        let duration = if let Some(duration) = block_duration {
            duration
        } else {
            track.frame_duration(data, crypt.is_some())
        };
        out.push(BlockFrame {
            track: track_number,
            time,
            duration,
            keyframe,
            data: data.to_vec(),
            crypt,
            alpha: None,
        });
        // Laced frames share a block timestamp; each advances by its duration.
        time += duration;
    }
}

/// Duration of one Opus packet in seconds.
pub fn opus_packet_seconds(data: &[u8]) -> f64 {
    opus_packet_frames(data) as f64 / 48_000.0
}

/// 48 kHz frames in one Opus packet (RFC 6716 §3.1: TOC config and frame
/// count). 0 when the packet is too short to tell.
pub fn opus_packet_frames(data: &[u8]) -> u32 {
    let Some(&toc) = data.first() else {
        return 0;
    };
    let config = toc >> 3;
    let frame_samples: u32 = match config {
        0..=3 => [480, 960, 1920, 2880][(config & 3) as usize],
        4..=7 => [480, 960, 1920, 2880][(config & 3) as usize],
        8..=11 => [480, 960, 1920, 2880][(config & 3) as usize],
        12..=13 => [480, 960][(config & 1) as usize],
        14..=15 => [480, 960][(config & 1) as usize],
        _ => [120, 240, 480, 960][(config & 3) as usize],
    };
    let frames = match toc & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => data.get(1).map(|byte| (byte & 0x3F) as u32).unwrap_or(1),
    };
    frame_samples * frames
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opus_packet_durations() {
        // CELT fullband 20 ms, one frame (config 31, count 0).
        assert!((opus_packet_seconds(&[0xF8]) - 0.020).abs() < 1e-9);
        // SILK narrowband 10 ms (config 0), two frames.
        assert!((opus_packet_seconds(&[0x01]) - 0.020).abs() < 1e-9);
        // 60 ms SILK (config 3).
        assert!((opus_packet_seconds(&[0x18]) - 0.060).abs() < 1e-9);
    }

    fn opus_header() -> Header {
        Header {
            timecode_scale: DEFAULT_TIMECODE_SCALE,
            duration: None,
            tracks: vec![Track {
                number: 1,
                kind: Kind::Audio,
                codec_id: "A_OPUS".to_owned(),
                codec_private: None,
                default_duration_ns: 0,
                codec_delay_ns: 0,
                width: 0,
                height: 0,
                display_width: 0,
                display_height: 0,
                colour: Colour::default(),
                turn: Turn::default(),
                sample_rate: 48_000,
                channels: 2,
                bits: 0,
                vorbis: None,
                key_id: None,
            }],
        }
    }

    /// A picture track cannot name a sound codec: it would be decoded with a
    /// rate of zero.
    #[test]
    fn codecs_belong_to_their_kind_of_track() {
        let mut track = opus_header().tracks.remove(0);
        assert!(track.codec().is_some());
        track.kind = Kind::Video;
        assert_eq!(track.codec(), None);
        track.codec_id = "V_VP9".to_owned();
        assert!(track.codec().is_some());
        track.kind = Kind::Audio;
        assert_eq!(track.codec(), None);
    }

    #[test]
    fn pcm_frames_of_any_size_have_a_length() {
        let mut track = opus_header().tracks.remove(0);
        track.codec_id = "A_PCM/INT/LIT".to_owned();
        (track.bits, track.channels) = (u16::MAX, u16::MAX);
        assert_eq!(track.frame_duration(&[0; 100], false), 0.0);
    }

    /// Files Chromium turns the same way (ffmpeg writes the projection).
    #[test]
    fn projections_turn_the_picture() {
        let pose = |id: u32, degrees: f64| {
            let mut element = vec![(id >> 8) as u8, id as u8, 0x88];
            element.extend(degrees.to_be_bytes());
            element
        };
        let turn = |yaw: f64, roll: f64| {
            parse_projection(&[pose(ID_POSE_YAW, yaw), pose(ID_POSE_ROLL, roll)].concat())
        };
        assert_eq!(turn(0.0, 90.0), Turn::from_degrees(90.0, false));
        assert_eq!(turn(180.0, -90.0), Turn::from_degrees(90.0, true));
        assert_eq!(turn(180.0, 0.0), Turn::from_degrees(0.0, true));
        assert_eq!(turn(45.0, 90.0), Turn::default());
    }

    #[test]
    fn empty_laced_frames_are_limited() {
        // Track 1, fixed lacing, 256 frames of no bytes.
        let block = [0xA3, 0x85, 0x81, 0x00, 0x00, 0x04, 0xFF];
        let mut out = Vec::new();
        parse_cluster(&block, &opus_header(), &mut out);
        assert_eq!(out.len(), 256);
        parse_cluster(&block.repeat(5_000), &opus_header(), &mut out);
        assert_eq!(out.len(), MAX_SAMPLES);
    }

    #[test]
    fn xiph_lacing_expands_audio_frames() {
        // Block: track 1, timecode 0, flags: lacing Xiph (0x02).
        let mut block = vec![0x81, 0x00, 0x00, 0x02, 0x02];
        block.extend_from_slice(&[3, 255, 1]); // sizes: 3, 256
        block.extend_from_slice(&[1, 2, 3]);
        block.extend_from_slice(&[9u8; 256]);
        let header = opus_header();
        let mut out = Vec::new();
        // Wrap the block in a Cluster with Timecode 0.
        let mut cluster = vec![0xE7, 0x81, 0x00];
        cluster.push(ID_SIMPLE_BLOCK as u8);
        let size = block.len();
        cluster.push(0x40 | (size >> 8) as u8);
        cluster.push(size as u8);
        cluster.extend_from_slice(&block);
        parse_cluster(&cluster, &header, &mut out);
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].data.len(), 3);
        assert_eq!(out[1].data.len(), 256);
        // Times advance by each packet's own TOC duration.
        assert!(out[1].time > out[0].time);
    }
}
