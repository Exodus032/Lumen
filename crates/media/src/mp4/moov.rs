//! `moov` (non-fragmented / init segment) parsing: tracks, codec
//! configuration and the sample table.

use super::boxes::{self, Reader};
use super::sps;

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
    /// VP8 in WebM (Media Foundation's store VP9 decoder decodes VP8 too).
    Vp8 {
        width: u32,
        height: u32,
        matrix: sps::Matrix,
        range: sps::Range,
    },
    /// VP9 in WebM.
    Vp9 {
        width: u32,
        height: u32,
        matrix: sps::Matrix,
        range: sps::Range,
    },
    /// Opus in WebM (`codec_private` is the OpusHead packet).
    Opus {
        codec_private: Vec<u8>,
        rate: u32,
        channels: u16,
    },
    /// Vorbis in WebM: recognised so the container parses, but no decoder is
    /// available on this platform.
    Vorbis {
        codec_private: Vec<u8>,
        rate: u32,
        channels: u16,
    },
}

impl Codec {
    pub fn kind(&self) -> Kind {
        match self {
            Codec::Avc { .. } | Codec::Vp8 { .. } | Codec::Vp9 { .. } => Kind::Video,
            Codec::Aac { .. } | Codec::Opus { .. } | Codec::Vorbis { .. } => Kind::Audio,
        }
    }

    /// Whether a decoder for this codec exists at runtime.
    pub fn decodable(&self) -> bool {
        !matches!(self, Codec::Vorbis { .. })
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
    pub samples: Vec<SampleEntry>,
    /// `media_time` of the first edit list entry (ticks to subtract).
    pub edit_start: i64,
    pub trex: Trex,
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

    /// The `(width, height)` to lay out, based on the SPS / sample-entry
    /// dimensions when `tkhd` carries no size (common in MSE init segments).
    pub fn display_size(&self) -> (u32, u32) {
        if self.width > 0 && self.height > 0 {
            return (self.width, self.height);
        }
        if let Some(Codec::Avc { sps, .. }) = &self.codec
            && let Some(info) = sps.first().and_then(|s| sps::parse_sps(s))
        {
            return (info.width, info.height);
        }
        (self.width, self.height)
    }
}

#[derive(Clone, Debug)]
pub struct Movie {
    pub timescale: u32,
    /// Seconds, from `mvhd` (0 when unknown, e.g. a fragmented init segment).
    pub duration: f64,
    pub tracks: Vec<Track>,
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
            if &header.kind == b"moov" {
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
    let mut timescale = 1000u32;
    let mut duration = 0u64;
    let mut tracks = Vec::new();
    let mut trex_defaults = Vec::new();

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
            }
            b"trak" => tracks.push(parse_trak(body)?),
            b"mvex" => {
                for (mh, mbody) in boxes::children(body, 0, body.len()) {
                    if &mh.kind != b"trex" {
                        continue;
                    }
                    let mut r = Reader::new(mbody);
                    r.skip(4).ok_or("trex truncated")?;
                    let track_id = r.u32().ok_or("trex truncated")?;
                    let _desc = r.u32().ok_or("trex truncated")?;
                    let default_duration = r.u32().ok_or("trex truncated")?;
                    let default_size = r.u32().ok_or("trex truncated")?;
                    let default_flags = r.u32().ok_or("trex truncated")?;
                    trex_defaults.push((
                        track_id,
                        Trex {
                            duration: default_duration,
                            size: default_size,
                            flags: default_flags,
                        },
                    ));
                }
            }
            _ => {}
        }
    }

    for track in &mut tracks {
        if let Some((_, trex)) = trex_defaults.iter().find(|(id, _)| *id == track.id) {
            track.trex = *trex;
        }
    }

    let duration = if timescale > 0 {
        duration as f64 / timescale as f64
    } else {
        0.0
    };
    Ok(Movie {
        timescale,
        duration,
        tracks,
    })
}

fn parse_trak(payload: &[u8]) -> Result<Track, String> {
    let mut track = Track {
        id: 0,
        kind: Kind::Video,
        timescale: 1000,
        duration: 0,
        codec: None,
        width: 0,
        height: 0,
        samples: Vec::new(),
        edit_start: 0,
        trex: Trex::default(),
    };
    let mut handler = None;
    let mut tables: Option<Tables> = None;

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

    track.kind = handler.unwrap_or_else(|| track.codec.as_ref().map_or(Kind::Video, |c| c.kind()));
    if let Some(tables) = tables {
        track.samples = tables.build();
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
    r.skip(8 + 2 + 2 + 2 + 2 + 36).ok_or("tkhd truncated")?;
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
struct Tables {
    sample_sizes: Vec<u32>,
    uniform_size: u32,
    stts: Vec<(u32, u32)>,
    ctts: Vec<(u32, i32)>,
    stsc: Vec<(u32, u32)>,
    chunk_offsets: Vec<u64>,
    keyframes: Option<Vec<u32>>,
}

impl Tables {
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
        for (chunk, &offset) in self.chunk_offsets.iter().enumerate() {
            let chunk_number = chunk as u32 + 1;
            let spc = self
                .stsc
                .iter()
                .take_while(|(first, _)| *first <= chunk_number)
                .last()
                .map_or(0, |(_, spc)| *spc);
            let mut pos = offset;
            for _ in 0..spc {
                if sample >= self.sample_sizes.len() {
                    break;
                }
                let size = if self.uniform_size != 0 {
                    self.uniform_size
                } else {
                    self.sample_sizes[sample]
                };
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
                pos += size as u64;
                sample += 1;
            }
        }
        out
    }
}

fn parse_stbl(payload: &[u8], track: &mut Track) -> Result<Tables, String> {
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
                    let _desc = r.u32().ok_or("stsc truncated")?;
                    tables.stsc.push((first, spc));
                }
            }
            b"stsz" => {
                let mut r = Reader::new(body);
                r.skip(4).ok_or("stsz truncated")?;
                tables.uniform_size = r.u32().ok_or("stsz truncated")?;
                let count = r.u32().ok_or("stsz truncated")?;
                if tables.uniform_size == 0 {
                    tables.sample_sizes.reserve(count as usize);
                    for _ in 0..count {
                        tables.sample_sizes.push(r.u32().ok_or("stsz truncated")?);
                    }
                } else {
                    tables.sample_sizes = vec![tables.uniform_size; count as usize];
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
                let mut keys = Vec::with_capacity(count as usize);
                for _ in 0..count {
                    keys.push(r.u32().ok_or("stss truncated")?);
                }
                keys.sort_unstable();
                tables.keyframes = Some(keys);
            }
            _ => {}
        }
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
    match &header.kind {
        b"avc1" | b"avc3" => track.codec = parse_avc1(entry)?,
        b"mp4a" => track.codec = parse_mp4a(entry)?,
        _ => {}
    }
    Ok(())
}

fn parse_avc1(entry: &[u8]) -> Result<Option<Codec>, String> {
    if entry.len() < 78 {
        return Ok(None);
    }
    // VisualSampleEntry fixed fields are 78 bytes (8 header + 70).
    let Some(avcc) = boxes::child(entry, 78, entry.len(), b"avcC") else {
        return Ok(None);
    };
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
    Ok(Some(Codec::Avc { sps, pps, nal_len }))
}

fn parse_mp4a(entry: &[u8]) -> Result<Option<Codec>, String> {
    if entry.len() < 28 {
        return Ok(None);
    }
    let channels = u16::from_be_bytes([entry[16], entry[17]]);
    let rate = u32::from_be_bytes([entry[24], entry[25], entry[26], entry[27]]) >> 16;
    let Some(esds) = boxes::child(entry, 28, entry.len(), b"esds") else {
        return Ok(None);
    };
    let asc = find_asc(esds).ok_or("esds has no AudioSpecificConfig")?;
    Ok(Some(Codec::Aac {
        asc,
        rate,
        channels,
    }))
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

/// Extract the DecoderSpecificInfo (tag 5) from an `esds` payload.
fn find_asc(esds: &[u8]) -> Option<Vec<u8>> {
    // Usually after the full-box version/flags; tolerate a bare descriptor.
    let attempt = |pos: usize| -> Option<Vec<u8>> {
        let (tag, start, len) = descriptor(esds, pos)?;
        if tag == 0x03 {
            find_asc_in(esds, start, len)
        } else {
            None
        }
    };
    attempt(4).or_else(|| attempt(0))
}

fn find_asc_in(data: &[u8], start: usize, len: usize) -> Option<Vec<u8>> {
    let end = start + len;
    // ES_Descriptor: ES_ID (2), flags (1), optional fields.
    let mut p = start + 2;
    let flags = *data.get(p)?;
    p += 1;
    if flags & 0x80 != 0 {
        p += 2;
    }
    if flags & 0x40 != 0 {
        let url_len = *data.get(p)? as usize;
        p += 1 + url_len;
    }
    if flags & 0x20 != 0 {
        p += 2;
    }
    while p < end {
        let (tag, dstart, dlen) = descriptor(data, p)?;
        if tag == 0x04 {
            // DecoderConfigDescriptor: objectType(1), streamType(1),
            // bufferSize(3), maxBitrate(4), avgBitrate(4) = 13 bytes.
            let mut q = dstart + 13;
            let dend = dstart + dlen;
            while q < dend {
                let (tag, s, l) = descriptor(data, q)?;
                if tag == 0x05 {
                    return Some(data[s..s + l].to_vec());
                }
                q = s + l;
            }
        }
        p = dstart + dlen;
    }
    None
}

/// Parse a bare `moov` box payload (an initialization segment).
pub(crate) fn parse_moov_payload(payload: &[u8]) -> Result<Movie, String> {
    let mut movie = parse_moov(payload)?;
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

    fn fixture(name: &str) -> Vec<u8> {
        std::fs::read(format!("{}/tests/data/{name}", env!("CARGO_MANIFEST_DIR"))).expect("fixture")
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
}
