//! `moov` (non-fragmented / init segment) parsing: tracks, codec
//! configuration and the sample table.

use super::boxes::{self, Reader};
use super::crypt::{self, CryptTable, Protection, SampleInfo, TrackCrypt};
use super::sps::{self, Colour};
use super::{av1, hevc};
use crate::audio::flac::StreamInfo;
use crate::audio::wav::PcmFormat;
use crate::convert::Turn;

/// Samples of one movie whose shared size takes no space in the file: about
/// 12 hours of AAC. Without a limit a tiny file states billions of them.
pub(crate) const MAX_UNIFORM_SAMPLES: u32 = 1 << 21;

/// Longest side of a natural size, as in Chrome.
const MAX_SIDE: f64 = 32767.0;

/// Tracks of one movie. An empty `trak` takes eight bytes, and fragments and
/// samples look their track up by id.
pub(crate) const MAX_TRACKS: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Video,
    Audio,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Codec {
    Avc {
        sps: Vec<Vec<u8>>,
        pps: Vec<Vec<u8>>,
        /// Length prefix width of the NAL units in the samples (1..=4).
        nal_len: u8,
    },
    Aac {
        /// AudioSpecificConfig bytes (what the AAC decoder MFT wants).
        asc: Vec<u8>,
        rate: u32,
        channels: u16,
    },
    Hevc {
        /// VPS, SPS and PPS with Annex B start codes.
        headers: Vec<u8>,
        /// Length prefix width of the NAL units in the samples (1..=4).
        nal_len: u8,
        /// `general_profile_idc`.
        profile: u8,
        /// `chroma_format_idc`.
        chroma: u8,
        depth: u8,
        width: u32,
        height: u32,
        colour: Colour,
    },
    Av1 {
        profile: u8,
        depth: u8,
        width: u32,
        height: u32,
        colour: Colour,
    },
    /// VP8 in WebM (Media Foundation's store VP9 decoder decodes VP8 too).
    Vp8 {
        width: u32,
        height: u32,
        colour: Colour,
    },
    /// VP9 in WebM or MP4.
    Vp9 {
        width: u32,
        height: u32,
        colour: Colour,
    },
    /// Opus (`codec_private` is the OpusHead packet).
    Opus {
        codec_private: Vec<u8>,
        rate: u32,
        channels: u16,
    },
    /// Vorbis (`codec_private` holds the three laced header packets).
    Vorbis {
        codec_private: Vec<u8>,
        rate: u32,
        channels: u16,
    },
    Flac {
        rate: u32,
        channels: u16,
        bits: u16,
    },
    Mp3 {
        rate: u32,
        channels: u16,
    },
    Pcm {
        format: PcmFormat,
        rate: u32,
        channels: u16,
    },
}

impl Codec {
    /// The size of a video's pictures.
    pub fn size(&self) -> Option<(u32, u32)> {
        match self {
            Codec::Avc { sps, .. } => {
                let info = crate::mp4::sps::parse_sps(sps.first()?)?;
                Some((info.width, info.height))
            }
            Codec::Hevc { width, height, .. }
            | Codec::Av1 { width, height, .. }
            | Codec::Vp8 { width, height, .. }
            | Codec::Vp9 { width, height, .. } => Some((*width, *height)),
            _ => None,
        }
    }

    pub fn kind(&self) -> Kind {
        match self {
            Codec::Avc { .. }
            | Codec::Hevc { .. }
            | Codec::Av1 { .. }
            | Codec::Vp8 { .. }
            | Codec::Vp9 { .. } => Kind::Video,
            Codec::Aac { .. }
            | Codec::Opus { .. }
            | Codec::Vorbis { .. }
            | Codec::Flac { .. }
            | Codec::Mp3 { .. }
            | Codec::Pcm { .. } => Kind::Audio,
        }
    }

    /// What the container states about the colours of a codec whose own
    /// description only the decoder reads.
    pub(crate) fn set_colour(&mut self, stated: Colour) {
        match self {
            Codec::Hevc { colour, .. }
            | Codec::Av1 { colour, .. }
            | Codec::Vp8 { colour, .. }
            | Codec::Vp9 { colour, .. } => *colour = stated.or(*colour),
            _ => {}
        }
    }

    /// Nominal sample rate and channel count of an audio codec.
    pub fn audio_format(&self) -> Option<(u32, u16)> {
        match *self {
            Codec::Aac { rate, channels, .. }
            | Codec::Opus { rate, channels, .. }
            | Codec::Vorbis { rate, channels, .. }
            | Codec::Flac { rate, channels, .. }
            | Codec::Mp3 { rate, channels }
            | Codec::Pcm { rate, channels, .. } => Some((rate, channels)),
            Codec::Avc { .. }
            | Codec::Hevc { .. }
            | Codec::Av1 { .. }
            | Codec::Vp8 { .. }
            | Codec::Vp9 { .. } => None,
        }
    }
}

/// One entry of the sample table (offsets are into the whole file/segment).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SampleEntry {
    pub offset: u64,
    pub size: u32,
    /// Decode time in media timescale ticks.
    pub dts: u64,
    /// Composition offset (pres_time = dts + cts) in ticks.
    pub cts: i32,
    pub keyframe: bool,
}

/// Defaults from `mvex/trex` for a fragmented track.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Trex {
    /// Sample entry, from 1 on (0: not stated).
    pub entry: u32,
    pub duration: u32,
    pub size: u32,
    pub flags: u32,
}

#[derive(Clone, Debug)]
pub struct Track {
    pub id: u32,
    pub kind: Kind,
    pub timescale: u32,
    /// Track duration in media ticks (`mdhd`; 0 for a fragmented init segment).
    pub duration: u64,
    pub codec: Option<Codec>,
    /// Display dimensions from `tkhd` (16.16 fixed → integer px).
    pub width: u32,
    pub height: u32,
    /// Stored dimensions, from the sample entry.
    pub stored: (u32, u32),
    /// Width and height of a pixel (`pasp`).
    pub pixel: Option<(u32, u32)>,
    /// From the stored picture to the shown one.
    pub turn: Turn,
    /// Of the `tkhd` alone.
    matrix: Matrix2,
    pub samples: Vec<SampleEntry>,
    /// `media_time` of the first edit list entry (ticks to subtract).
    pub edit_start: i64,
    pub trex: Trex,
    /// Its encryption, if any sample entry has one.
    pub crypt: Option<TrackCrypt>,
    /// How `samples` are encrypted.
    pub crypts: Option<CryptTable>,
}

impl Track {
    /// Decode and presentation time of a sample, in seconds.
    pub fn sample_time(&self, sample: &SampleEntry) -> (f64, f64) {
        let ts = self.timescale.max(1) as f64;
        let dts = (sample.dts as i64 - self.edit_start) as f64 / ts;
        let pts = dts + sample.cts as f64 / ts;
        (dts, pts)
    }

    /// Nominal duration of sample `index` in seconds (the gap to the next
    /// decode time; the last sample reuses the previous gap).
    pub fn sample_duration_seconds(&self, index: usize) -> f64 {
        if let Some((frame, rate)) = self.codec.as_ref().and_then(pcm_frame) {
            let bytes = self.samples.get(index).map_or(0, |s| s.size as usize);
            return (bytes / frame) as f64 / f64::from(rate);
        }
        let ticks = match (self.samples.get(index), self.samples.get(index + 1)) {
            (Some(current), Some(next)) => next.dts.saturating_sub(current.dts),
            (Some(_), None) if index > 0 => {
                let prev = &self.samples[index - 1];
                self.samples[index].dts.saturating_sub(prev.dts)
            }
            _ => 0,
        };
        if self.timescale == 0 {
            0.0
        } else if ticks == 0 {
            1.0 / 30.0
        } else {
            ticks as f64 / self.timescale as f64
        }
    }

    /// Last presentation time (seconds) if the sample table is known.
    pub fn end_time(&self) -> Option<f64> {
        let last = self.samples.last()?;
        let (_, pts) = self.sample_time(last);
        Some(pts.max(0.0))
    }

    /// Seconds of media, from `mdhd` or the sample table.
    pub fn duration_seconds(&self) -> f64 {
        if self.timescale > 0 && self.duration > 0 {
            self.duration as f64 / self.timescale as f64
        } else {
            self.end_time().map_or(0.0, |t| t + 0.033)
        }
    }

    /// The natural size: the stored one, with the longer side of its pixels
    /// scaled up (as Chrome rounds it), upright.
    pub fn display_size(&self) -> (u32, u32) {
        self.turn.size(self.lying_size())
    }

    fn lying_size(&self) -> (u32, u32) {
        let mut stored = self.stored;
        if let Some(Codec::Avc { sps, .. }) = &self.codec
            && let Some(info) = sps.first().and_then(|s| sps::parse_sps(s))
        {
            stored = (info.width, info.height);
        }
        let shown = (self.width, self.height);
        if stored.0 == 0 || stored.1 == 0 {
            return shown;
        }
        let (w, h) = (f64::from(stored.0), f64::from(stored.1));
        let aspect = match self.pixel {
            Some((x, y)) if x > 0 && y > 0 => f64::from(x) / f64::from(y),
            _ if shown.0 > 0 && shown.1 > 0 => f64::from(shown.0) * h / (f64::from(shown.1) * w),
            _ => 1.0,
        };
        let scaled = |side: f64| side.round().min(MAX_SIDE) as u32;
        if aspect > 1.0 {
            (scaled(w * aspect), stored.1)
        } else {
            (stored.0, scaled(h / aspect))
        }
    }
}

#[derive(Clone, Debug)]
pub struct Movie {
    pub timescale: u32,
    /// Seconds, from `mvhd` or `mehd` (0 when unknown, e.g. a fragmented init
    /// segment).
    pub duration: f64,
    pub tracks: Vec<Track>,
    /// Samples follow in fragments (`mvex`).
    pub fragmented: bool,
    /// The `pssh` boxes, whole and one behind the other.
    pub pssh: Vec<u8>,
}

impl Movie {
    /// Parse the top-level boxes of a complete MP4 file or an init segment.
    pub fn parse(data: &[u8]) -> Result<Movie, String> {
        let mut pos = 0;
        let mut movie = None;
        while pos + 8 <= data.len() {
            let header =
                boxes::read_header(data, pos).ok_or_else(|| "truncated box header".to_owned())?;
            let end = pos + header.size as usize;
            if end > data.len() {
                return Err("box exceeds file".to_owned());
            }
            // (Of several the first counts, as in ffmpeg.)
            if &header.kind == b"moov" && movie.is_none() {
                movie = Some(parse_moov(&data[pos + header.header..end])?);
            }
            pos = end;
        }
        let mut movie = movie.ok_or_else(|| "no moov box".to_owned())?;
        if movie.duration <= 0.0 {
            let tracks = movie
                .tracks
                .iter()
                .map(|t| t.duration_seconds())
                .fold(0.0_f64, f64::max);
            movie.duration = tracks;
        }
        Ok(movie)
    }

    pub fn video_track(&self) -> Option<&Track> {
        self.tracks.iter().find(|t| t.kind == Kind::Video)
    }

    pub fn audio_track(&self) -> Option<&Track> {
        self.tracks.iter().find(|t| t.kind == Kind::Audio)
    }
}

fn parse_moov(payload: &[u8]) -> Result<Movie, String> {
    parse_within(payload, &mut { MAX_UNIFORM_SAMPLES })
}

/// `uniform_left`: how many samples without a size of their own there may
/// still be.
fn parse_within(payload: &[u8], uniform_left: &mut u32) -> Result<Movie, String> {
    let mut timescale = 1000u32;
    let mut duration = 0u64;
    let mut tracks = Vec::new();
    let mut trex_defaults = Vec::new();
    let mut fragmented = false;
    let mut whole = 0u64;
    let mut matrix = UPRIGHT;
    let mut pssh = Vec::new();

    for (header, body) in boxes::children(payload, 0, payload.len()) {
        match &header.kind {
            b"mvhd" => {
                let mut r = Reader::new(body);
                let version = r.u8().ok_or("mvhd truncated")?;
                r.skip(3).ok_or("mvhd truncated")?;
                if version == 1 {
                    r.skip(16).ok_or("mvhd truncated")?;
                    timescale = r.u32().ok_or("mvhd truncated")?;
                    duration = r.u64().ok_or("mvhd truncated")?;
                } else {
                    r.skip(8).ok_or("mvhd truncated")?;
                    timescale = r.u32().ok_or("mvhd truncated")?;
                    duration = r.u32().ok_or("mvhd truncated")? as u64;
                }
                // Rate, volume, reserved.
                r.skip(16).ok_or("mvhd truncated")?;
                matrix = read_matrix(&mut r).ok_or("mvhd truncated")?;
            }
            b"trak" => {
                if tracks.len() == MAX_TRACKS {
                    return Err("too many tracks".to_owned());
                }
                tracks.push(parse_trak(body, uniform_left)?);
            }
            b"mvex" => {
                fragmented = true;
                for (mh, mbody) in boxes::children(body, 0, body.len()) {
                    if &mh.kind == b"mehd" {
                        let mut r = Reader::new(mbody);
                        let version = r.u8().ok_or("mehd truncated")?;
                        r.skip(3).ok_or("mehd truncated")?;
                        whole = match version {
                            1 => r.u64().ok_or("mehd truncated")?,
                            _ => u64::from(r.u32().ok_or("mehd truncated")?),
                        };
                    }
                    if &mh.kind != b"trex" {
                        continue;
                    }
                    let mut r = Reader::new(mbody);
                    r.skip(4).ok_or("trex truncated")?;
                    let track_id = r.u32().ok_or("trex truncated")?;
                    let entry = r.u32().ok_or("trex truncated")?;
                    let default_duration = r.u32().ok_or("trex truncated")?;
                    let default_size = r.u32().ok_or("trex truncated")?;
                    let default_flags = r.u32().ok_or("trex truncated")?;
                    trex_defaults.push((
                        track_id,
                        Trex {
                            entry,
                            duration: default_duration,
                            size: default_size,
                            flags: default_flags,
                        },
                    ));
                }
            }
            b"pssh" => pssh.extend(crypt::pssh_box(body)),
            _ => {}
        }
    }

    for track in &mut tracks {
        track.turn = Turn::from_matrix(product(track.matrix, matrix));
        if let Some((_, trex)) = trex_defaults.iter().find(|(id, _)| *id == track.id) {
            track.trex = *trex;
        }
    }

    let duration = if duration == 0 { whole } else { duration };
    let duration = if timescale > 0 {
        duration as f64 / timescale as f64
    } else {
        0.0
    };
    Ok(Movie {
        timescale,
        duration,
        tracks,
        fragmented,
        pssh,
    })
}

/// `[a, b, c, d]` of a transformation matrix.
type Matrix2 = [i32; 4];
const UPRIGHT: Matrix2 = [1 << 16, 0, 0, 1 << 16];

/// A 3×3 matrix; its third row and column do not matter for the turn.
fn read_matrix(r: &mut Reader<'_>) -> Option<Matrix2> {
    let (a, b, _, c, d) = (r.i32()?, r.i32()?, r.i32()?, r.i32()?, r.i32()?);
    r.skip(16)?;
    Some([a, b, c, d])
}

/// First `m`, then `n`.
fn product(m: Matrix2, n: Matrix2) -> Matrix2 {
    let sum = |x: i32, y: i32, z: i32, w: i32| {
        // (Only the signs are needed.)
        let sum = ((i64::from(x) * i64::from(y)) >> 1) + ((i64::from(z) * i64::from(w)) >> 1);
        sum.signum() as i32
    };
    [
        sum(m[0], n[0], m[1], n[2]),
        sum(m[0], n[1], m[1], n[3]),
        sum(m[2], n[0], m[3], n[2]),
        sum(m[2], n[1], m[3], n[3]),
    ]
}

/// Bytes per frame and sample rate of raw sound.
fn pcm_frame(codec: &Codec) -> Option<(usize, u32)> {
    match codec {
        Codec::Pcm {
            format,
            rate,
            channels,
        } => Some((format.bytes() * usize::from(*channels), *rate)),
        _ => None,
    }
}

fn parse_trak(payload: &[u8], uniform_left: &mut u32) -> Result<Track, String> {
    let mut track = Track {
        id: 0,
        kind: Kind::Video,
        timescale: 1000,
        duration: 0,
        codec: None,
        width: 0,
        height: 0,
        stored: (0, 0),
        pixel: None,
        turn: Turn::default(),
        matrix: UPRIGHT,
        samples: Vec::new(),
        edit_start: 0,
        trex: Trex::default(),
        crypt: None,
        crypts: None,
    };
    let mut handler = None;
    let mut tables: Option<Tables<'_>> = None;

    for (header, body) in boxes::children(payload, 0, payload.len()) {
        match &header.kind {
            b"tkhd" => parse_tkhd(body, &mut track)?,
            b"edts" => {
                if let Some(elst) = boxes::child(body, 0, body.len(), b"elst") {
                    parse_elst(elst, &mut track)?;
                }
            }
            b"mdia" => {
                for (mh, mbody) in boxes::children(body, 0, body.len()) {
                    match &mh.kind {
                        b"mdhd" => {
                            let mut r = Reader::new(mbody);
                            let version = r.u8().ok_or("mdhd truncated")?;
                            r.skip(3).ok_or("mdhd truncated")?;
                            if version == 1 {
                                r.skip(16).ok_or("mdhd truncated")?;
                                track.timescale = r.u32().ok_or("mdhd truncated")?.max(1);
                                track.duration = r.u64().ok_or("mdhd truncated")?;
                            } else {
                                r.skip(8).ok_or("mdhd truncated")?;
                                track.timescale = r.u32().ok_or("mdhd truncated")?.max(1);
                                track.duration = r.u32().ok_or("mdhd truncated")? as u64;
                            }
                        }
                        b"hdlr" => {
                            let mut r = Reader::new(mbody);
                            r.skip(8).ok_or("hdlr truncated")?;
                            let kind = r.u32().ok_or("hdlr truncated")?;
                            handler = Some(match &kind.to_be_bytes() {
                                b"vide" => Kind::Video,
                                b"soun" => Kind::Audio,
                                _ => Kind::Video,
                            });
                        }
                        b"minf" => {
                            if let Some(stbl) = boxes::child(mbody, 0, mbody.len(), b"stbl") {
                                tables = Some(parse_stbl(stbl, &mut track)?);
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    let codec_kind = track.codec.as_ref().map(Codec::kind);
    track.kind = codec_kind.or(handler).unwrap_or(Kind::Video);
    if let Some(mut tables) = tables {
        // (Encrypted samples stay as they are: each is a unit.)
        let pcm = track.codec.as_ref().and_then(pcm_frame);
        if let Some((frame, _)) = pcm.filter(|_| track.crypt.is_none()) {
            track.samples = tables.pcm(frame, uniform_left)?;
            return Ok(track);
        }
        // Some codecs without a decoder have one entry per audio frame:
        // their samples are never read.
        if tables.uniform_size != 0 && track.codec.is_some() {
            *uniform_left = uniform_left
                .checked_sub(tables.uniform_count)
                .ok_or("too many samples")?;
            tables.sample_sizes = vec![tables.uniform_size; tables.uniform_count as usize];
        }
        track.samples = tables.build();
        if let Some(crypt) = &track.crypt {
            let chunks = tables.chunks(track.samples.len());
            track.crypts = tables.info.table(crypt, chunks.into_iter())?;
        }
    }
    Ok(track)
}

fn parse_tkhd(body: &[u8], track: &mut Track) -> Result<(), String> {
    let mut r = Reader::new(body);
    let version = r.u8().ok_or("tkhd truncated")?;
    r.skip(3).ok_or("tkhd truncated")?;
    if version == 1 {
        r.skip(16).ok_or("tkhd truncated")?;
        track.id = r.u32().ok_or("tkhd truncated")?;
        r.skip(4).ok_or("tkhd truncated")?;
        let _duration = r.u64().ok_or("tkhd truncated")?;
    } else {
        r.skip(8).ok_or("tkhd truncated")?;
        track.id = r.u32().ok_or("tkhd truncated")?;
        r.skip(4).ok_or("tkhd truncated")?;
        let _duration = r.u32().ok_or("tkhd truncated")?;
    }
    r.skip(8 + 2 + 2 + 2 + 2).ok_or("tkhd truncated")?;
    track.matrix = read_matrix(&mut r).ok_or("tkhd truncated")?;
    let width = r.u32().ok_or("tkhd truncated")?;
    let height = r.u32().ok_or("tkhd truncated")?;
    track.width = width >> 16;
    track.height = height >> 16;
    Ok(())
}

fn parse_elst(body: &[u8], track: &mut Track) -> Result<(), String> {
    let mut r = Reader::new(body);
    let version = r.u8().ok_or("elst truncated")?;
    r.skip(3).ok_or("elst truncated")?;
    let count = r.u32().ok_or("elst truncated")?;
    if count == 0 {
        return Ok(());
    }
    if version == 1 {
        let _segment = r.u64().ok_or("elst truncated")?;
        let media_time = r.i64().ok_or("elst truncated")?;
        if media_time > 0 {
            track.edit_start = media_time;
        }
    } else {
        let _segment = r.u32().ok_or("elst truncated")?;
        let media_time = r.i32().ok_or("elst truncated")?;
        if media_time > 0 {
            track.edit_start = media_time as i64;
        }
    }
    Ok(())
}

#[derive(Default)]
struct Tables<'a> {
    sample_sizes: Vec<u32>,
    /// Size of all `uniform_count` samples, when not zero.
    uniform_size: u32,
    uniform_count: u32,
    stts: Vec<(u32, u32)>,
    ctts: Vec<(u32, i32)>,
    stsc: Vec<(u32, u32)>,
    /// The sample entries of the `stsc` runs.
    entries: Vec<u32>,
    chunk_offsets: Vec<u64>,
    keyframes: Option<Vec<u32>>,
    info: SampleInfo<'a>,
}

impl Tables<'_> {
    /// Raw sound has an entry per frame (of a sample per channel): packets of
    /// neighbours instead. `left` packets are allowed.
    fn pcm(&self, frame: usize, left: &mut u32) -> Result<Vec<SampleEntry>, String> {
        /// Frames in one.
        const PACKET: u32 = 2048;
        let mut rest = match self.uniform_size {
            0 => self.sample_sizes.len() as u32,
            _ => self.uniform_count,
        };
        let ticks = self.stts.first().map_or(1, |&(_, delta)| u64::from(delta));
        let mut out = Vec::new();
        let mut first = 0u64;
        let mut runs = self.stsc.iter().peekable();
        let mut per_chunk = 0;
        for (chunk, &offset) in self.chunk_offsets.iter().enumerate() {
            while let Some(&(_, count)) = runs.next_if(|(at, _)| *at <= chunk as u32 + 1) {
                per_chunk = count;
            }
            let mut offset = offset;
            let mut frames = per_chunk.min(rest);
            rest -= frames;
            while frames > 0 {
                let count = frames.min(PACKET);
                *left = left.checked_sub(1).ok_or("too many samples")?;
                let size = count * frame as u32;
                out.push(SampleEntry {
                    offset,
                    size,
                    dts: first * ticks,
                    cts: 0,
                    keyframe: true,
                });
                offset = offset.saturating_add(u64::from(size));
                first += u64::from(count);
                frames -= count;
            }
        }
        Ok(out)
    }

    /// Samples and sample entry of each chunk of `samples` samples.
    fn chunks(&self, samples: usize) -> Vec<(u32, u32)> {
        let mut left = samples as u32;
        let mut runs = self.stsc.iter().zip(&self.entries).peekable();
        let mut run = (0, 0);
        (1..=self.chunk_offsets.len() as u32)
            .map(|chunk| {
                while let Some((&(_, count), &entry)) = runs.next_if(|(r, _)| r.0 <= chunk) {
                    run = (count, entry);
                }
                let count = run.0.min(left);
                left -= count;
                (count, run.1)
            })
            .collect()
    }

    fn build(&self) -> Vec<SampleEntry> {
        if self.sample_sizes.is_empty() {
            return Vec::new();
        }
        // Decode times for every sample.
        let mut dts = Vec::with_capacity(self.sample_sizes.len());
        let mut t = 0u64;
        for &(count, delta) in &self.stts {
            for _ in 0..count {
                if dts.len() >= self.sample_sizes.len() {
                    break;
                }
                dts.push(t);
                t += delta as u64;
            }
        }
        while dts.len() < self.sample_sizes.len() {
            let last = dts.last().copied().unwrap_or(0);
            dts.push(last);
        }
        let mut cts = vec![0i32; self.sample_sizes.len()];
        let mut idx = 0;
        for &(count, offset) in &self.ctts {
            for _ in 0..count {
                if idx >= cts.len() {
                    break;
                }
                cts[idx] = offset;
                idx += 1;
            }
        }

        let mut out = Vec::with_capacity(self.sample_sizes.len());
        let mut sample = 0usize;
        // `stsc` runs start at rising chunk numbers: both tables are walked
        // once, side by side.
        let mut runs = self.stsc.iter().peekable();
        let mut spc = 0;
        for (chunk, &offset) in self.chunk_offsets.iter().enumerate() {
            let chunk_number = chunk as u32 + 1;
            while let Some(&(_, count)) = runs.next_if(|(first, _)| *first <= chunk_number) {
                spc = count;
            }
            let mut pos = offset;
            for _ in 0..spc {
                if sample >= self.sample_sizes.len() {
                    return out;
                }
                let size = self.sample_sizes[sample];
                let keyframe = self.keyframes.as_ref().is_none_or(|keys| {
                    let number = sample as u32 + 1;
                    keys.binary_search(&number).is_ok()
                });
                out.push(SampleEntry {
                    offset: pos,
                    size,
                    dts: dts[sample],
                    cts: cts[sample],
                    keyframe,
                });
                pos = pos.saturating_add(size.into());
                sample += 1;
            }
        }
        out
    }
}

fn parse_stbl<'a>(payload: &'a [u8], track: &mut Track) -> Result<Tables<'a>, String> {
    let mut tables = Tables::default();
    for (header, body) in boxes::children(payload, 0, payload.len()) {
        match &header.kind {
            b"stsd" => parse_stsd(body, track)?,
            b"stts" => {
                let mut r = Reader::new(body);
                r.skip(4).ok_or("stts truncated")?;
                let count = r.u32().ok_or("stts truncated")?;
                for _ in 0..count {
                    let n = r.u32().ok_or("stts truncated")?;
                    let delta = r.u32().ok_or("stts truncated")?;
                    tables.stts.push((n, delta));
                }
            }
            b"ctts" => {
                let mut r = Reader::new(body);
                let version = r.u8().ok_or("ctts truncated")?;
                r.skip(3).ok_or("ctts truncated")?;
                let count = r.u32().ok_or("ctts truncated")?;
                for _ in 0..count {
                    let n = r.u32().ok_or("ctts truncated")?;
                    let offset = if version == 1 {
                        r.i32().ok_or("ctts truncated")?
                    } else {
                        r.u32().ok_or("ctts truncated")? as i32
                    };
                    tables.ctts.push((n, offset));
                }
            }
            b"stsc" => {
                let mut r = Reader::new(body);
                r.skip(4).ok_or("stsc truncated")?;
                let count = r.u32().ok_or("stsc truncated")?;
                for _ in 0..count {
                    let first = r.u32().ok_or("stsc truncated")?;
                    let spc = r.u32().ok_or("stsc truncated")?;
                    tables.entries.push(r.u32().ok_or("stsc truncated")?);
                    tables.stsc.push((first, spc));
                }
            }
            b"stsz" => {
                let mut r = Reader::new(body);
                r.skip(4).ok_or("stsz truncated")?;
                tables.uniform_size = r.u32().ok_or("stsz truncated")?;
                let count = r.u32().ok_or("stsz truncated")?;
                if tables.uniform_size == 0 {
                    tables
                        .sample_sizes
                        .reserve((count as usize).min(body.len() / 4));
                    for _ in 0..count {
                        tables.sample_sizes.push(r.u32().ok_or("stsz truncated")?);
                    }
                } else {
                    tables.uniform_count = count;
                }
            }
            b"stco" => {
                let mut r = Reader::new(body);
                r.skip(4).ok_or("stco truncated")?;
                let count = r.u32().ok_or("stco truncated")?;
                for _ in 0..count {
                    tables
                        .chunk_offsets
                        .push(r.u32().ok_or("stco truncated")? as u64);
                }
            }
            b"co64" => {
                let mut r = Reader::new(body);
                r.skip(4).ok_or("co64 truncated")?;
                let count = r.u32().ok_or("co64 truncated")?;
                for _ in 0..count {
                    tables.chunk_offsets.push(r.u64().ok_or("co64 truncated")?);
                }
            }
            b"stss" => {
                let mut r = Reader::new(body);
                r.skip(4).ok_or("stss truncated")?;
                let count = r.u32().ok_or("stss truncated")?;
                let mut keys = Vec::with_capacity((count as usize).min(body.len() / 4));
                for _ in 0..count {
                    keys.push(r.u32().ok_or("stss truncated")?);
                }
                keys.sort_unstable();
                tables.keyframes = Some(keys);
            }
            kind => tables.info.read(kind, body)?,
        }
    }
    if let Some(crypt) = &mut track.crypt {
        crypt.groups = tables.info.take_groups();
    }
    Ok(tables)
}

fn parse_stsd(body: &[u8], track: &mut Track) -> Result<(), String> {
    let mut r = Reader::new(body);
    r.skip(4).ok_or("stsd truncated")?;
    let count = r.u32().ok_or("stsd truncated")?;
    if count == 0 {
        return Ok(());
    }
    let header = boxes::read_header(body, 8).ok_or("stsd entry truncated")?;
    let entry_start = 8 + header.header;
    let entry_end = (8 + header.size as usize).min(body.len());
    let entry = &body[entry_start.min(entry_end)..entry_end];
    // (The entries differ in their encryption: a film may begin clear. They
    // decode alike.)
    let mut format = header.kind;
    let mut entries = Vec::new();
    for (header, entry) in boxes::children(body, 8, body.len()) {
        // Behind the fixed fields of the entry.
        let children = match &header.kind {
            b"encv" => entry.get(VISUAL_FIXED..),
            b"enca" => entry.get(AUDIO_FIXED..),
            _ => {
                entries.push(None);
                continue;
            }
        };
        let (original, protection) = crypt::parse_sinf(children.unwrap_or(&[]))?;
        if entries.is_empty() {
            format = original;
        }
        entries.push(Some(protection));
    }
    if entries.iter().any(|e: &Option<Protection>| e.is_some()) {
        track.crypt = Some(TrackCrypt {
            entries,
            groups: Vec::new(),
        });
    }
    match &format {
        b"avc1" | b"avc3" | b"hvc1" | b"hev1" | b"av01" | b"vp09" => parse_visual(entry, track)?,
        b"mp4a" => track.codec = parse_mp4a(entry, body[0])?,
        b".mp3" | b"ms\0\x55" => {
            track.codec = Sound::parse(entry, body[0]).map(|sound| Codec::Mp3 {
                rate: sound.rate,
                channels: sound.channels,
            });
        }
        b"Opus" => track.codec = parse_opus(entry),
        b"fLaC" => track.codec = parse_flac(entry),
        kind => track.codec = parse_pcm(kind, entry, body[0]),
    }
    Ok(())
}

/// The fixed fields of a VisualSampleEntry and an AudioSampleEntry.
const VISUAL_FIXED: usize = 78;
const AUDIO_FIXED: usize = 28;

/// A VisualSampleEntry of a codec with a configuration record.
fn parse_visual(entry: &[u8], track: &mut Track) -> Result<(), String> {
    let Some(&[w0, w1, h0, h1]) = entry.get(24..28) else {
        return Ok(());
    };
    let (width, height) = (
        u32::from(u16::from_be_bytes([w0, w1])),
        u32::from(u16::from_be_bytes([h0, h1])),
    );
    track.stored = (width, height);
    let mut stated = Colour::default();
    for (header, body) in boxes::children(entry, VISUAL_FIXED, entry.len()) {
        match &header.kind {
            b"avcC" => track.codec = Some(parse_avcc(body)?),
            b"hvcC" => track.codec = Some(hevc::parse_hvcc(body, width, height)?),
            b"av1C" => track.codec = av1::parse_av1c(body, width, height),
            b"vpcC" => track.codec = parse_vpcc(body, width, height),
            b"pasp" => {
                let mut r = Reader::new(body);
                track.pixel = r.u32().zip(r.u32());
            }
            // Primaries, transfer, matrix, and in MP4 the range.
            b"colr" => {
                if let Some((b"nclx" | b"nclc", rest)) = body.split_first_chunk()
                    && let Some((codes, rest)) = rest.split_first_chunk::<6>()
                {
                    let &[p0, p1, t0, t1, m0, m1] = codes;
                    let codes = [[p0, p1], [t0, t1], [m0, m1]].map(u16::from_be_bytes);
                    let full =
                        (body[3] == b'x').then(|| rest.first().is_some_and(|r| r & 0x80 != 0));
                    stated = Colour::from_codes(codes, full).or(stated);
                }
            }
            // The brightest pixel, and failing that the mastering display.
            b"clli" => {
                let most = body.first_chunk().map(|b| u16::from_be_bytes(*b));
                stated.peak = most.filter(|&most| most > 0).or(stated.peak);
            }
            b"mdcv" if stated.peak.is_none() => {
                let most = body.get(16..20).and_then(|b| b.first_chunk());
                stated.peak = most.map(|b| {
                    let most = u32::from_be_bytes(*b) / 10_000;
                    u16::try_from(most).unwrap_or(u16::MAX)
                });
            }
            _ => {}
        }
    }
    if let Some(codec) = &mut track.codec {
        codec.set_colour(stated);
    }
    Ok(())
}

/// An AVCDecoderConfigurationRecord (also Matroska's CodecPrivate).
pub(crate) fn parse_avcc(avcc: &[u8]) -> Result<Codec, String> {
    if avcc.len() < 7 {
        return Err("avcC truncated".to_owned());
    }
    let nal_len = (avcc[4] & 3) + 1;
    let num_sps = (avcc[5] & 0x1f) as usize;
    let mut pos = 6;
    let mut sps = Vec::with_capacity(num_sps);
    for _ in 0..num_sps {
        if pos + 2 > avcc.len() {
            return Err("avcC SPS truncated".to_owned());
        }
        let len = u16::from_be_bytes([avcc[pos], avcc[pos + 1]]) as usize;
        pos += 2;
        sps.push(
            avcc.get(pos..pos + len)
                .ok_or("avcC SPS truncated")?
                .to_vec(),
        );
        pos += len;
    }
    let num_pps = *avcc.get(pos).ok_or("avcC PPS missing")? as usize;
    pos += 1;
    let mut pps = Vec::with_capacity(num_pps);
    for _ in 0..num_pps {
        if pos + 2 > avcc.len() {
            return Err("avcC PPS truncated".to_owned());
        }
        let len = u16::from_be_bytes([avcc[pos], avcc[pos + 1]]) as usize;
        pos += 2;
        pps.push(
            avcc.get(pos..pos + len)
                .ok_or("avcC PPS truncated")?
                .to_vec(),
        );
        pos += len;
    }
    Ok(Codec::Avc { sps, pps, nal_len })
}

/// The fixed part of an AudioSampleEntry, or of a QuickTime sound description
/// of version 0, 1 or 2.
struct Sound<'a> {
    rate: u32,
    channels: u16,
    bits: u32,
    /// `formatSpecificFlags` of version 2.
    flags: u32,
    /// The boxes behind it, also those inside a `wave` box.
    boxes: Vec<([u8; 4], &'a [u8])>,
}

impl Sound<'_> {
    /// `table`: version of the `stsd` box. (1 marks an AudioSampleEntry of
    /// version 1, which has no more fields.)
    fn parse(entry: &[u8], table: u8) -> Option<Sound<'_>> {
        /// More than any decoder takes.
        const MOST_CHANNELS: u32 = 32;
        let mut r = Reader::new(entry);
        r.skip(8)?;
        let version = r.u16()?;
        let version = if table == 0 { version } else { 0 };
        r.skip(6)?;
        let (mut channels, mut bits) = (u32::from(r.u16()?), u32::from(r.u16()?));
        r.skip(4)?;
        let mut rate = r.u32()? >> 16;
        let mut flags = 0;
        match version {
            1 => r.skip(16)?,
            2 => {
                r.skip(4)?;
                rate = f64::from_bits(r.u64()?) as u32;
                channels = r.u32()?;
                r.skip(4)?;
                bits = r.u32()?;
                flags = r.u32()?;
                r.skip(8)?;
            }
            _ => {}
        }
        let mut found = Vec::new();
        for (header, body) in boxes::children(entry, r.pos, entry.len()) {
            if &header.kind == b"wave" {
                let inner = boxes::children(body, 0, body.len());
                found.extend(inner.map(|(header, body)| (header.kind, body)));
            } else {
                found.push((header.kind, body));
            }
        }
        Some(Sound {
            rate,
            channels: channels.min(MOST_CHANNELS) as u16,
            bits,
            flags,
            boxes: found,
        })
    }

    fn child(&self, kind: &[u8; 4]) -> Option<&[u8]> {
        self.boxes
            .iter()
            .find(|(k, _)| k == kind)
            .map(|(_, body)| *body)
    }
}

/// Raw sound of QuickTime files and of MP4 (ISO/IEC 23003-5): what Chromium
/// plays of it. The others are silent there, too.
fn parse_pcm(kind: &[u8; 4], entry: &[u8], table: u8) -> Option<Codec> {
    const FLOAT: u32 = 1;
    const BIG_ENDIAN: u32 = 2;
    const SIGNED: u32 = 4;
    let sound = Sound::parse(entry, table)?;
    // `enda` turns the byte order of the formats that have one.
    let little = sound.child(b"enda").is_some_and(|b| b.get(1) == Some(&1));
    let mut bits = sound.bits;
    let (float, little) = match kind {
        b"sowt" => (false, true),
        b"twos" => (false, false),
        b"raw " if bits <= 8 => {
            bits = 0;
            (false, true)
        }
        b"in24" => {
            bits = 24;
            (false, little)
        }
        b"in32" => {
            bits = 32;
            (false, little)
        }
        b"fl32" => {
            bits = 32;
            (true, little)
        }
        b"lpcm" => {
            if sound.flags & (FLOAT | SIGNED) == 0 {
                bits = if bits == 8 { 0 } else { return None };
            }
            (sound.flags & FLOAT != 0, sound.flags & BIG_ENDIAN == 0)
        }
        // Version, flags, format flags (little endian), bits.
        b"ipcm" | b"fpcm" => {
            let &[_, _, _, _, order, size] = sound.child(b"pcmC")?.first_chunk()?;
            bits = u32::from(size);
            (kind == b"fpcm", order & 1 != 0)
        }
        b"alaw" | b"ulaw" => (false, false),
        _ => return None,
    };
    let format = match (kind, bits, float, little) {
        (b"alaw", ..) => PcmFormat::ALaw,
        (b"ulaw", ..) => PcmFormat::MuLaw,
        // (Unsigned; marked above.)
        (_, 0, ..) => PcmFormat::U8,
        (_, 16, false, true) => PcmFormat::S16,
        (_, 16, false, false) => PcmFormat::S16Be,
        (_, 24, false, true) => PcmFormat::S24,
        (_, 24, false, false) => PcmFormat::S24Be,
        (_, 32, false, true) => PcmFormat::S32,
        (_, 32, true, true) => PcmFormat::F32,
        _ => return None,
    };
    (sound.rate > 0 && sound.channels > 0).then_some(Codec::Pcm {
        format,
        rate: sound.rate,
        channels: sound.channels,
    })
}

fn parse_mp4a(entry: &[u8], table: u8) -> Result<Option<Codec>, String> {
    let Some(sound) = Sound::parse(entry, table) else {
        return Ok(None);
    };
    let (rate, channels) = (sound.rate, sound.channels);
    let Some(esds) = sound.child(b"esds") else {
        return Ok(None);
    };
    let config = decoder_config(esds).ok_or("esds has no decoder configuration")?;
    // MPEG-1 and MPEG-2 audio.
    if matches!(config.first(), Some(0x69 | 0x6B)) {
        return Ok(Some(Codec::Mp3 { rate, channels }));
    }
    let asc = find_asc(config).ok_or("esds has no AudioSpecificConfig")?;
    Ok(Some(Codec::Aac {
        asc,
        rate,
        channels,
    }))
}

/// A VPCodecConfigurationRecord behind its version and flags.
fn parse_vpcc(vpcc: &[u8], width: u32, height: u32) -> Option<Codec> {
    let &[_, _, _, _, _, _, format, primaries, transfer, matrix, ..] = vpcc else {
        return None;
    };
    Some(Codec::Vp9 {
        width,
        height,
        colour: Colour::from_codes(
            [primaries, transfer, matrix].map(u16::from),
            Some(format & 1 != 0),
        ),
    })
}

/// `dOps` holds the OpusHead fields after the magic, in big endian and with
/// version 0.
fn parse_opus(entry: &[u8]) -> Option<Codec> {
    let dops = boxes::child(entry, AUDIO_FIXED, entry.len(), b"dOps")?;
    let &[
        _,
        channels,
        s0,
        s1,
        r0,
        r1,
        r2,
        r3,
        g0,
        g1,
        ref mapping @ ..,
    ] = dops
    else {
        return None;
    };
    let mut head = b"OpusHead\x01".to_vec();
    head.extend_from_slice(&[channels, s1, s0, r3, r2, r1, r0, g1, g0]);
    head.extend_from_slice(mapping);
    Some(Codec::Opus {
        codec_private: head,
        rate: 48_000,
        channels: channels as u16,
    })
}

/// `dfLa` holds FLAC metadata blocks, STREAMINFO first.
fn parse_flac(entry: &[u8]) -> Option<Codec> {
    let dfla = boxes::child(entry, AUDIO_FIXED, entry.len(), b"dfLa")?;
    Some(StreamInfo::parse(dfla.get(8..)?)?.codec())
}

/// Read an MPEG-4 descriptor: `(tag, payload)`.
fn descriptor(data: &[u8], pos: usize) -> Option<(u8, usize, usize)> {
    let tag = *data.get(pos)?;
    let mut p = pos + 1;
    let mut len = 0usize;
    for _ in 0..4 {
        let b = *data.get(p)?;
        p += 1;
        len = (len << 7) | (b & 0x7f) as usize;
        if b & 0x80 == 0 {
            break;
        }
    }
    if p + len > data.len() {
        return None;
    }
    Some((tag, p, len))
}

/// The DecoderConfigDescriptor (tag 4) of an `esds` payload.
fn decoder_config(esds: &[u8]) -> Option<&[u8]> {
    // Usually after the full-box version/flags; tolerate a bare descriptor.
    [4, 0].into_iter().find_map(|pos| {
        let (tag, start, len) = descriptor(esds, pos)?;
        if tag != 0x03 {
            return None;
        }
        let end = start + len;
        // ES_Descriptor: ES_ID (2), flags (1), optional fields.
        let mut p = start + 2;
        let flags = *esds.get(p)?;
        p += 1;
        if flags & 0x80 != 0 {
            p += 2;
        }
        if flags & 0x40 != 0 {
            p += 1 + *esds.get(p)? as usize;
        }
        if flags & 0x20 != 0 {
            p += 2;
        }
        while p < end {
            let (tag, start, len) = descriptor(esds, p)?;
            if tag == 0x04 {
                return Some(&esds[start..start + len]);
            }
            p = start + len;
        }
        None
    })
}

/// The DecoderSpecificInfo (tag 5) in it.
fn find_asc(config: &[u8]) -> Option<Vec<u8>> {
    // objectType(1), streamType(1), bufferSize(3), maxBitrate(4),
    // avgBitrate(4).
    let mut p = 13;
    while p < config.len() {
        let (tag, start, len) = descriptor(config, p)?;
        if tag == 0x05 {
            return Some(config[start..start + len].to_vec());
        }
        p = start + len;
    }
    None
}

/// Parse a bare `moov` box payload.
pub(crate) fn parse_moov_payload(payload: &[u8]) -> Result<Movie, String> {
    parse_init(payload, &mut { MAX_UNIFORM_SAMPLES })
}

/// One of several initialization segments that come together. `uniform_left`
/// is for all of them, [`MAX_UNIFORM_SAMPLES`] at first.
pub(crate) fn parse_init(payload: &[u8], uniform_left: &mut u32) -> Result<Movie, String> {
    let mut movie = parse_within(payload, uniform_left)?;
    if movie.duration <= 0.0 {
        movie.duration = movie
            .tracks
            .iter()
            .map(|t| t.duration_seconds())
            .fold(0.0_f64, f64::max);
    }
    Ok(movie)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mp4::sps::{Matrix, Range as SampleRange};

    fn fixture(name: &str) -> Vec<u8> {
        std::fs::read(format!("{}/tests/data/{name}", env!("CARGO_MANIFEST_DIR"))).expect("fixture")
    }

    /// A `moov` of 300 bytes with as many samples as one may state.
    fn crowded() -> Vec<u8> {
        let boxed = |kind: &[u8; 4], body: &[u8]| {
            let size = (body.len() as u32 + 8).to_be_bytes();
            [&size[..], kind, body].concat()
        };
        let words = |words: &[u32]| -> Vec<u8> {
            words.iter().flat_map(|word| word.to_be_bytes()).collect()
        };
        let mut entry = vec![0; 28];
        entry[17] = 2;
        let mut stsd = words(&[0, 1]);
        stsd.extend(boxed(b".mp3", &entry));
        let many = MAX_UNIFORM_SAMPLES;
        let stbl = [
            boxed(b"stsd", &stsd),
            boxed(b"stsz", &words(&[0, 1, many])),
            boxed(b"stsc", &words(&[0, 1, 1, many, 1])),
            boxed(b"stco", &words(&[0, 1, 0])),
        ];
        let minf = boxed(b"minf", &boxed(b"stbl", &stbl.concat()));
        boxed(b"moov", &boxed(b"trak", &boxed(b"mdia", &minf)))
    }

    #[test]
    fn many_movies_cost_no_more_than_one() {
        let one = crowded();
        let samples = |movie: &Movie| movie.tracks[0].samples.len();
        let whole = Movie::parse(&one).expect("a movie");
        assert_eq!(samples(&whole), MAX_UNIFORM_SAMPLES as usize);
        let began = std::time::Instant::now();
        let movie = Movie::parse(&one.repeat(100)).expect("a movie");
        assert_eq!(samples(&movie), MAX_UNIFORM_SAMPLES as usize);
        // (As a stream each is an initialization segment: that is refused.)
        let mut parser = crate::mp4::SegmentParser::new();
        assert!(parser.append(&one.repeat(100)).is_err());
        assert!(began.elapsed().as_secs() < 10, "{:?}", began.elapsed());
    }

    fn check_tiny(data: &[u8]) {
        let movie = Movie::parse(data).expect("demuxes");
        assert_eq!(movie.tracks.len(), 2);
        assert!((movie.duration - 1.0).abs() < 0.15, "{}", movie.duration);
        let video = movie.video_track().expect("video track");
        assert_eq!(video.kind, Kind::Video);
        assert!((video.display_size().0 as i64 - 160).abs() <= 16);
        assert!(video.samples.len() >= 25, "{}", video.samples.len());
        assert!(video.samples[0].keyframe);
        assert!(video.samples.iter().skip(1).any(|s| !s.keyframe));
        let (_, first_pts) = video.sample_time(&video.samples[0]);
        assert!(first_pts.abs() < 0.1, "{first_pts}");
        let Codec::Avc { sps, pps, nal_len } = video.codec.clone().expect("avcC") else {
            panic!("expected AVC");
        };
        assert_eq!(nal_len, 4);
        assert!(!sps.is_empty() && !pps.is_empty());
        let info = sps::parse_sps(&sps[0]).expect("SPS");
        assert_eq!((info.width, info.height), (160, 90));
        for sample in &video.samples {
            assert!((sample.offset as usize + sample.size as usize) <= data.len());
        }

        let audio = movie.audio_track().expect("audio track");
        assert!(audio.samples.len() >= 40, "{}", audio.samples.len());
        let Codec::Aac {
            asc,
            rate,
            channels,
        } = audio.codec.clone().expect("esds")
        else {
            panic!("expected AAC");
        };
        assert!(!asc.is_empty());
        assert_eq!(rate, 48_000);
        assert_eq!(channels, 2);
        assert!((audio.duration_seconds() - 1.0).abs() < 0.15);
    }

    #[test]
    fn faststart_movie_has_two_tracks() {
        check_tiny(&fixture("tiny.mp4"));
    }

    #[test]
    fn moov_at_end_parses_identically() {
        let data = fixture("tiny-moov-end.mp4");
        // The first box is `ftyp`; the moov comes after the media data.
        let first = boxes::read_header(&data, 0).expect("first box");
        assert_eq!(&first.kind, b"ftyp");
        check_tiny(&data);
    }

    #[test]
    fn high_profile_uses_composition_offsets() {
        let movie = Movie::parse(&fixture("tiny-high.mp4")).expect("demuxes");
        let video = movie.video_track().expect("video");
        let mut reordered = false;
        for sample in &video.samples {
            let (dts, pts) = video.sample_time(sample);
            if (pts - dts).abs() > 1e-6 {
                reordered = true;
            }
        }
        assert!(reordered, "expected ctts offsets with B-frames");
    }

    fn mp4_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = (payload.len() as u32 + 8).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(payload);
        out
    }

    /// A `trak` whose sample table holds `boxes`, of an Opus track or one
    /// with an unknown codec.
    fn trak(codec: &[u8; 4], boxes: &[Vec<u8>]) -> Vec<u8> {
        let mut entry = vec![0; 28];
        entry.extend(mp4_box(b"dOps", &[0, 2, 0, 0, 0, 0, 0xBB, 0x80, 0, 0, 0]));
        let mut stsd = vec![0, 0, 0, 0, 0, 0, 0, 1];
        stsd.extend(mp4_box(codec, &entry));
        let mut stbl = mp4_box(b"stsd", &stsd);
        stbl.extend(boxes.concat());
        let minf = mp4_box(b"minf", &mp4_box(b"stbl", &stbl));
        mp4_box(b"trak", &mp4_box(b"mdia", &minf))
    }

    fn words(words: &[u32]) -> Vec<u8> {
        words.iter().flat_map(|w| w.to_be_bytes()).collect()
    }

    #[test]
    fn counts_without_data_do_not_allocate() {
        // One sample size present, 2^32 − 1 stated.
        let sizes = mp4_box(b"stsz", &words(&[0, 0, u32::MAX, 5]));
        assert!(parse_moov(&trak(b"Opus", &[sizes])).is_err());
        let keys = mp4_box(b"stss", &words(&[0, u32::MAX, 1]));
        assert!(parse_moov(&trak(b"Opus", &[keys])).is_err());
    }

    #[test]
    fn uniform_sizes_are_limited_over_the_movie() {
        let table = |count| {
            [
                mp4_box(b"stsz", &words(&[0, 100, count])),
                mp4_box(b"stts", &words(&[0, 1, count, 10])),
                mp4_box(b"stsc", &words(&[0, 1, 1, count, 1])),
                mp4_box(b"stco", &words(&[0, 1, 64])),
            ]
        };
        assert!(parse_moov(&trak(b"Opus", &table(u32::MAX))).is_err());
        // Each track alone is within the limit.
        let many = trak(b"Opus", &table(MAX_UNIFORM_SAMPLES / 2)).repeat(3);
        assert!(parse_moov(&many).is_err());

        let movie = parse_moov(&trak(b"Opus", &table(3))).expect("parses");
        let offsets: Vec<u64> = movie.tracks[0].samples.iter().map(|s| s.offset).collect();
        assert_eq!(offsets, [64, 164, 264]);

        // Sound without a decoder next to a playable track is no reason to refuse the file.
        let movie = parse_moov(&trak(b"ima4", &table(u32::MAX))).expect("parses");
        assert!(movie.tracks[0].samples.is_empty());
    }

    #[test]
    fn sample_tables_are_walked_once() {
        // Every chunk starts a new run.
        const CHUNKS: u32 = 1 << 19;
        let runs: Vec<u32> = (1..=CHUNKS).flat_map(|n| [n, 1, 1]).collect();
        let offsets = vec![64; CHUNKS as usize];
        let track = trak(
            b"Opus",
            &[
                mp4_box(b"stsz", &words(&[0, 100, CHUNKS])),
                mp4_box(b"stsc", &[words(&[0, CHUNKS]), words(&runs)].concat()),
                mp4_box(b"stco", &[words(&[0, CHUNKS]), words(&offsets)].concat()),
            ],
        );
        let samples =
            boxes::finishes(move || parse_moov(&track).expect("parses").tracks[0].samples.len());
        assert_eq!(samples, CHUNKS as usize);
    }

    #[test]
    fn chunk_runs_apply_from_their_first_chunk() {
        let boxes = [
            mp4_box(b"stsz", &words(&[0, 10, 9])),
            // Chunk 1 has no run; 2 and 3 hold two samples, the others three.
            mp4_box(b"stsc", &words(&[0, 2, 2, 2, 1, 4, 3, 1])),
            mp4_box(b"stco", &words(&[0, 5, 100, 200, 300, 400, 500])),
        ];
        let movie = parse_moov(&trak(b"Opus", &boxes)).expect("parses");
        let offsets: Vec<u64> = movie.tracks[0].samples.iter().map(|s| s.offset).collect();
        assert_eq!(offsets, [200, 210, 300, 310, 400, 410, 420, 500, 510]);
    }

    #[test]
    fn tracks_are_limited() {
        assert!(parse_moov(&mp4_box(b"trak", &[]).repeat(MAX_TRACKS)).is_ok());
        assert!(parse_moov(&mp4_box(b"trak", &[]).repeat(MAX_TRACKS + 1)).is_err());
    }

    /// A video track of the given stored and `tkhd` size.
    fn visual(kind: &[u8; 4], stored: (u16, u16), shown: (u32, u32), boxes: &[Vec<u8>]) -> Track {
        let mut entry = vec![0; 78];
        entry[24..26].copy_from_slice(&stored.0.to_be_bytes());
        entry[26..28].copy_from_slice(&stored.1.to_be_bytes());
        entry.extend(boxes.concat());
        let mut stsd = vec![0, 0, 0, 0, 0, 0, 0, 1];
        stsd.extend(mp4_box(kind, &entry));
        let stbl = mp4_box(b"stbl", &mp4_box(b"stsd", &stsd));
        let mut tkhd = vec![0; 76];
        tkhd.extend(words(&[shown.0 << 16, shown.1 << 16]));
        let mut trak = mp4_box(b"tkhd", &tkhd);
        trak.extend(mp4_box(b"mdia", &mp4_box(b"minf", &stbl)));
        let mut movie = parse_moov(&mp4_box(b"trak", &trak)).expect("parses");
        movie.tracks.remove(0)
    }

    /// Sizes measured in Chromium.
    #[test]
    fn natural_sizes_round_like_chrome() {
        let size = |stored, shown, pixel: Option<[u32; 2]>| {
            let boxes = pixel.map(|p| mp4_box(b"pasp", &words(&p)));
            visual(b"av01", stored, shown, boxes.as_slice()).display_size()
        };
        assert_eq!(
            size((2560, 1726), (2560, 1726), Some([2589, 2588])),
            (2561, 1726)
        );
        assert_eq!(size((320, 180), (426, 180), Some([4, 3])), (427, 180));
        assert_eq!(size((320, 180), (240, 180), Some([3, 4])), (320, 240));
        assert_eq!(size((320, 180), (316, 180), Some([100, 101])), (320, 182));
        // Without `pasp` the track header tells the shape, not the size.
        assert_eq!(size((320, 180), (426, 180), None), (426, 180));
        assert_eq!(size((320, 180), (640, 360), None), (320, 180));
        assert_eq!(size((320, 180), (0, 0), None), (320, 180));
        assert_eq!(size((320, 180), (320, 180), Some([1, 0])), (320, 180));
        let (width, _) = size((320, 180), (0, 0), Some([u32::MAX, 1]));
        assert_eq!(width, MAX_SIDE as u32);
    }

    #[test]
    fn av1_tracks_state_their_format() {
        let track = visual(
            b"av01",
            (64, 48),
            (64, 48),
            &[
                mp4_box(b"av1C", &[0x81, 0x04, 0x4c, 0]),
                mp4_box(b"colr", b"nclx\0\x09\0\x01\0\x09\x80"),
            ],
        );
        let expected = Codec::Av1 {
            profile: 0,
            depth: 10,
            width: 64,
            height: 48,
            colour: Colour::from_codes([9, 1, 9], Some(true)),
        };
        assert_eq!(track.codec, Some(expected));
        assert_eq!(track.kind, Kind::Video);
        assert_eq!(av1::parse_av1c(&[0x81, 0], 64, 48), None);
    }

    /// Files whose colours only the stream's own headers state.
    #[test]
    fn stream_headers_state_the_colours() {
        for name in ["hevc-8.mp4", "hevc-10.mp4", "av1-8.mp4"] {
            let movie = Movie::parse(&fixture(name)).expect("demuxes");
            let track = movie.video_track().expect("video");
            let Some(Codec::Hevc { colour, .. } | Codec::Av1 { colour, .. }) = &track.codec else {
                panic!("{name}: {:?}", track.codec);
            };
            assert_eq!(colour.matrix, Some(Matrix::Bt709), "{name}");
            assert_eq!(colour.range, Some(SampleRange::Limited), "{name}");
        }
    }
}
