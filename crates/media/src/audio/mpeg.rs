//! MP3 and raw AAC (ADTS): frames that follow each other without a
//! container, as a file and as a Media Source byte stream.

use std::sync::Arc;

use lumen_common::Result;
use nanomp3_core::{Decoder, MAX_SAMPLES_PER_FRAME};

use super::{Demuxer, Span};
use crate::mp4::fragment::{Append, FragTrack, Init, ParsedSample};
use crate::mp4::{Codec, Kind};
use crate::source::ByteSource;
use crate::track_buffer::Sample;

/// Bytes read at a time.
const WINDOW: usize = 64 << 10;
/// A seek reads through up to this many bytes for an exact position; beyond
/// it estimates.
const WALK: u64 = 1 << 20;
/// Bytes without a frame that show a Media Source stream to be no such audio.
const GARBAGE: usize = 8 << 10;
/// What an MP3 decoder adds in front of the encoder's delay.
const DECODER_DELAY: u32 = 529;
/// The bytes [`Header::parse`] looks at.
pub(crate) const HEADER: usize = 7;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Mp3,
    /// AAC with an ADTS header in front of each frame.
    Adts,
}

/// The header of one frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub format: Format,
    /// The whole frame's bytes.
    pub len: usize,
    /// Those in front of what the decoder takes.
    pub skip: usize,
    /// PCM frames.
    pub frames: u32,
    pub rate: u32,
    pub channels: u16,
    /// kbit/s (MP3).
    bitrate: u32,
    /// Bytes between the header and the main data (MP3).
    side: usize,
    /// AudioSpecificConfig (AAC).
    asc: [u8; 2],
}

impl Header {
    pub fn parse(data: &[u8]) -> Option<Header> {
        let &[0xFF, b1, b2, b3, ..] = data else {
            return None;
        };
        match b1 & 0b1111_0110 {
            0b1111_0000 => Header::adts(data),
            _ if b1 & 0b1110_0110 == 0b1110_0010 => Header::mp3(b1, b2, b3),
            _ => None,
        }
    }

    fn mp3(b1: u8, b2: u8, b3: u8) -> Option<Header> {
        const FULL: [u16; 14] = [
            32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
        ];
        const HALF: [u16; 14] = [8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];
        // MPEG-1; MPEG-2 and 2.5 have half the rate and half the frame.
        let (full, divide) = match b1 >> 3 & 3 {
            3 => (true, 1),
            2 => (false, 2),
            0 => (false, 4),
            _ => return None,
        };
        // (Free format, 0, does not tell its length.)
        let index = (b2 >> 4).checked_sub(1)? as usize;
        let bitrate = *(if full { &FULL } else { &HALF }).get(index)? as u32;
        let rate = [44_100, 48_000, 32_000].get((b2 >> 2 & 3) as usize)? / divide;
        // (An emphasis that does not exist.)
        if b3 & 3 == 2 {
            return None;
        }
        let frames = if full { 1_152 } else { 576 };
        let channels = if b3 >> 6 == 3 { 1 } else { 2 };
        Some(Header {
            format: Format::Mp3,
            len: (frames / 8 * bitrate * 1_000 / rate + (b2 >> 1 & 1) as u32) as usize,
            skip: 0,
            frames,
            rate,
            channels,
            bitrate,
            side: match (full, channels) {
                (true, 2) => 32,
                (false, 1) => 9,
                _ => 17,
            },
            asc: [0; 2],
        })
    }

    fn adts(data: &[u8]) -> Option<Header> {
        const RATES: [u32; 13] = [
            96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025,
            8_000, 7_350,
        ];
        let &[_, b1, b2, b3, b4, b5, b6] = data.first_chunk::<HEADER>()?;
        let index = b2 >> 2 & 15;
        let rate = *RATES.get(index as usize)?;
        let layout = (b2 & 1) << 2 | b3 >> 6;
        // (0: described inside the frame.)
        let channels = match layout {
            0 => return None,
            7 => 8,
            n => n as u16,
        };
        let len = usize::from(b3 & 3) << 11 | usize::from(b4) << 3 | usize::from(b5 >> 5);
        // With a checksum.
        let skip = if b1 & 1 == 0 { 9 } else { 7 };
        // More than one block in a frame: nobody writes them.
        if len <= skip || b6 & 3 != 0 {
            return None;
        }
        let object = (b2 >> 6) + 1;
        Some(Header {
            format: Format::Adts,
            len,
            skip,
            frames: 1_024,
            rate,
            channels,
            bitrate: 0,
            side: 0,
            asc: [object << 3 | index >> 1, (index & 1) << 7 | layout << 3],
        })
    }

    /// Whether `next` may follow in the same stream.
    fn fits(&self, next: &Header) -> bool {
        (self.format, self.rate, self.frames) == (next.format, next.rate, next.frames)
    }

    pub fn codec(&self) -> Codec {
        match self.format {
            Format::Mp3 => Codec::Mp3 {
                rate: self.rate,
                channels: self.channels,
            },
            Format::Adts => Codec::Aac {
                asc: self.asc.to_vec(),
                rate: self.rate,
                channels: self.channels,
            },
        }
    }
}

/// What [`find`] saw.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Found {
    Frame(usize, Header),
    /// Nothing complete; what may begin a frame begins here.
    More(usize),
}

/// The first whole frame in `data`: a header that fits the stream `like` at
/// the very start, or one with another behind its frame. `last`: the data ends
/// the stream.
pub(crate) fn find(data: &[u8], like: Option<&Header>, last: bool) -> Found {
    let mut at = 0;
    while let Some(skip) = data[at..].iter().position(|&b| b == 0xFF) {
        at += skip;
        if data.len() - at < HEADER && !last {
            return Found::More(at);
        }
        let header = Header::parse(&data[at..]);
        if let Some(header) = header.filter(|h| like.is_none_or(|like| like.fits(h))) {
            let rest = data.get(at + header.len..);
            if at == 0
                && let (Some(_), Some(_)) = (like, rest)
            {
                return Found::Frame(at, header);
            }
            match rest {
                Some(rest) if rest.len() >= HEADER => {
                    if Header::parse(rest).is_some_and(|next| header.fits(&next)) {
                        return Found::Frame(at, header);
                    }
                }
                // The last one, perhaps with the start of a tag behind it.
                Some(_) if last => return Found::Frame(at, header),
                None if last => {}
                _ => return Found::More(at),
            }
        }
        at += 1;
    }
    Found::More(data.len())
}

/// The length of the ID3v2 tag at the start of `data`.
fn id3v2(data: &[u8]) -> Option<u64> {
    let &[b'I', b'D', b'3', _, _, flags, a, b, c, d] = data.first_chunk::<10>()? else {
        return None;
    };
    let size = [a, b, c, d]
        .iter()
        .fold(0, |v, &b| v << 7 | (b & 0x7F) as u64);
    Some(10 + size + if flags & 0x10 != 0 { 10 } else { 0 })
}

/// What an encoder says about its file in a first frame without sound.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Info {
    frames: Option<u64>,
    bytes: Option<u64>,
    /// The part of the bytes (of 256) at each percent of the time.
    toc: Option<[u8; 100]>,
    /// PCM frames the encoder added in front and behind.
    delay: Option<(u32, u32)>,
}

impl Info {
    fn parse(header: &Header, frame: &[u8]) -> Option<Info> {
        let be = |at: usize| -> Option<u32> {
            Some(u32::from_be_bytes(*frame.get(at..)?.first_chunk()?))
        };
        if header.format != Format::Mp3 {
            return None;
        }
        if frame.get(36..40) == Some(b"VBRI") {
            return Some(Info {
                frames: Some(be(50)? as u64),
                bytes: Some(be(46)? as u64),
                ..Info::default()
            });
        }
        let mut at = 4 + header.side;
        if !matches!(frame.get(at..at + 4)?, b"Xing" | b"Info") {
            return None;
        }
        let flags = be(at + 4)?;
        at += 8;
        let mut info = Info::default();
        let mut field = |bit: u32, len: usize| {
            let here = at;
            let set = flags & bit != 0;
            at += if set { len } else { 0 };
            set.then_some(here)
        };
        let (frames, bytes, toc) = (field(1, 4), field(2, 4), field(4, 100));
        field(8, 4);
        info.frames = frames.and_then(be).filter(|&n| n > 0).map(u64::from);
        info.bytes = bytes.and_then(be).filter(|&n| n > 0).map(u64::from);
        info.toc = toc.and_then(|at| frame.get(at..)?.first_chunk().copied());
        // LAME's extension, which ffmpeg writes too.
        if matches!(frame.get(at..at + 4), Some(b"LAME" | b"Lavf" | b"Lavc"))
            && let Some(&[a, b, c]) = frame.get(at + 21..).and_then(<[u8]>::first_chunk)
        {
            let delays = u32::from_be_bytes([0, a, b, c]);
            info.delay = Some((delays >> 12, delays & 0xFFF));
        }
        Some(info)
    }
}

/// Reads an MP3 or ADTS file frame by frame.
pub struct MpegDemuxer {
    header: Header,
    codec: Arc<Codec>,
    info: Info,
    /// The first frame with sound, and the start of what `info` counts.
    first: u64,
    origin: u64,
    /// End of the last frame.
    end: Option<u64>,
    /// Bytes of a frame, on average.
    average: f64,
    /// PCM frames in front of the media, and where it ends.
    lead: u64,
    limit: Option<u64>,
    /// Bytes from the next frame on.
    buffer: Vec<u8>,
    buffer_offset: u64,
    /// Read position in `buffer`.
    at: usize,
    /// Number of the next frame; `exact` when counted from the start.
    index: u64,
    exact: bool,
    /// Frames before this one are passed over.
    floor: u64,
    /// Offsets of frames counted from the start, some way apart.
    marks: Vec<(u64, u64)>,
}

impl MpegDemuxer {
    /// `None` when the file is something else.
    pub fn open(source: &mut dyn ByteSource, magic: &[u8]) -> Result<Option<MpegDemuxer>> {
        // An MP4 box: MP3 may be in there.
        if magic
            .get(4..8)
            .is_none_or(|kind| kind.iter().all(u8::is_ascii_lowercase))
        {
            return Ok(None);
        }
        let mut pos = 0;
        while let Some(tag) = id3v2(&source.read_at(pos, 10)?) {
            pos += tag;
        }
        let data = source.read_at(pos, WINDOW)?;
        let size = source.size()?;
        let whole = data.len() < WINDOW;
        let Found::Frame(at, header) = find(&data, None, whole) else {
            return Ok(None);
        };
        let origin = pos + at as u64;
        let mut first = origin;
        let info = Info::parse(&header, &data[at..at + header.len]);
        if info.is_some() {
            first += header.len as u64;
        }
        let info = info.unwrap_or_default();
        let mut end = size;
        if let Some(size) = size
            && size >= first + 128
            && source.probe(size - 128, 3)? == b"TAG"
        {
            // ID3v1.
            end = Some(size - 128);
        }

        // The frames at hand, for those files that do not say more.
        let (mut count, mut bytes, mut constant) = (0u64, 0u64, true);
        let mut rest = &data[(first - pos) as usize..];
        while let Found::Frame(skip, frame) = find(rest, Some(&header), whole) {
            count += 1;
            bytes += frame.len as u64;
            constant &= frame.bitrate == header.bitrate;
            rest = &rest[skip + frame.len..];
        }
        if count == 0 {
            return Ok(None);
        }
        let average = match (info.frames, info.bytes) {
            (Some(frames), Some(bytes)) => {
                bytes.saturating_sub(first - origin).max(frames) as f64 / frames as f64
            }
            _ if constant && header.format == Format::Mp3 => {
                (header.frames / 8 * header.bitrate * 1_000) as f64 / header.rate as f64
            }
            _ => bytes as f64 / count as f64,
        };
        let frames = info.frames.or(if whole {
            Some(count)
        } else {
            end.map(|end| (end.saturating_sub(first) as f64 / average).round() as u64)
        });
        let pcm = frames.map(|frames| frames * header.frames as u64);
        let (lead, limit) = match info.delay {
            Some((delay, padding)) => (
                (delay + DECODER_DELAY) as u64,
                pcm.map(|pcm| pcm.saturating_sub(padding.saturating_sub(DECODER_DELAY) as u64)),
            ),
            None => (0, pcm),
        };
        Ok(Some(MpegDemuxer {
            codec: Arc::new(header.codec()),
            header,
            info,
            first,
            origin,
            end,
            average,
            lead,
            limit,
            buffer: Vec::new(),
            buffer_offset: first,
            at: 0,
            index: 0,
            exact: true,
            floor: 0,
            marks: vec![(first, 0)],
        }))
    }

    /// Media time of a PCM frame of the stream.
    fn time(&self, position: u64) -> f64 {
        position.saturating_sub(self.lead) as f64 / self.header.rate as f64
    }

    /// Where frame `index` is, more or less.
    fn estimate(&self, index: u64) -> u64 {
        if let Info {
            frames: Some(frames),
            bytes: Some(bytes),
            toc: Some(toc),
            ..
        } = &self.info
        {
            let percent = (index as f64 / *frames as f64 * 100.0).min(99.99);
            let low = percent as usize;
            let part = |i: usize| toc.get(i).map_or(256.0, |&b| b as f64);
            let part = part(low) + (part(low + 1) - part(low)) * percent.fract();
            return self
                .first
                .max(self.origin + (part / 256.0 * *bytes as f64) as u64);
        }
        self.first
            .saturating_add((index as f64 * self.average) as u64)
    }

    /// Read more bytes behind the buffer; `false` at the end of the file.
    fn fill(&mut self, source: &mut dyn ByteSource) -> Result<bool> {
        self.buffer.drain(..self.at);
        self.buffer_offset += self.at as u64;
        self.at = 0;
        let from = self.buffer_offset + self.buffer.len() as u64;
        let want = self.end.map_or(WINDOW, |end| {
            end.saturating_sub(from).min(WINDOW as u64) as usize
        });
        let more = source.read_at(from, want)?;
        self.buffer.extend_from_slice(&more);
        Ok(!more.is_empty())
    }
}

impl Demuxer for MpegDemuxer {
    fn codec(&self) -> Arc<Codec> {
        self.codec.clone()
    }

    fn duration(&self) -> Option<f64> {
        Some(self.time(self.limit?))
    }

    fn seek(&mut self, _source: &mut dyn ByteSource, target: f64) -> Result<()> {
        // Frames in front fill the decoder: an MP3 frame may begin 511 bytes
        // (in MPEG-2 255) earlier, in what small frames left over.
        let before = match (self.header.format, self.header.frames) {
            (Format::Mp3, 1_152) => 10,
            (Format::Mp3, _) => 20,
            (Format::Adts, _) => 2,
        };
        let position =
            ((target.max(0.0) * self.header.rate as f64) as u64).saturating_add(self.lead);
        let index = (position / self.header.frames as u64).saturating_sub(before);
        let known = self.marks.partition_point(|&(_, mark)| mark <= index);
        let (offset, mark) = self.marks[known - 1];
        self.floor = index;
        let guess = self.estimate(index);
        (self.buffer_offset, self.index, self.exact) =
            if known < self.marks.len() || guess < offset + WALK {
                (offset, mark, true)
            } else {
                (guess, index, false)
            };
        self.buffer.clear();
        self.at = 0;
        Ok(())
    }

    fn next(&mut self, source: &mut dyn ByteSource) -> Result<Option<Vec<Sample>>> {
        let mut last = false;
        // After a jump the stream has to be found again.
        let mut landing = !self.exact && self.buffer.is_empty();
        loop {
            let data = &self.buffer[self.at..];
            let (skip, header) = match find(data, Some(&self.header), last) {
                // (Two frames in a row are no accident.)
                Found::Frame(0, header)
                    if landing
                        && !data
                            .get(header.len..)
                            .and_then(Header::parse)
                            .is_some_and(|next| header.fits(&next)) =>
                {
                    if last || data.len() >= WINDOW {
                        self.at += 1;
                    } else {
                        last = !self.fill(source)?;
                    }
                    continue;
                }
                Found::Frame(skip, header) => (skip, header),
                Found::More(skip) => {
                    self.at += skip;
                    if last {
                        return Ok(None);
                    }
                    last = !self.fill(source)?;
                    continue;
                }
            };
            self.at += skip;
            let offset = self.buffer_offset + self.at as u64;
            if landing && self.info.toc.is_none() {
                self.index = ((offset - self.first) as f64 / self.average).round() as u64;
            }
            landing = false;
            let index = self.index;
            self.index += 1;
            let start = self.at;
            self.at += header.len;
            if self.exact
                && self
                    .marks
                    .last()
                    .is_some_and(|&(_, mark)| index >= mark + 64)
            {
                self.marks.push((offset, index));
            }
            if index < self.floor {
                continue;
            }
            let frames = header.frames;
            let from = index * frames as u64;
            let limit = self
                .limit
                .filter(|_| self.exact && self.info.delay.is_some());
            let to = (from + frames as u64).min(limit.unwrap_or(u64::MAX));
            let kept = from.max(self.lead).min(from + frames as u64);
            let keep = to.saturating_sub(kept);
            let pts = self.time(kept);
            return Ok(Some(vec![Sample {
                dts: pts,
                pts,
                dur: keep as f64 / header.rate as f64,
                keyframe: true,
                data: self.buffer[start + header.skip..self.at].to_vec(),
                codec: Some(self.codec.clone()),
                // (The AAC decoder does not answer packet by packet.)
                crypt: None,
                alpha: None,
                span: (header.format == Format::Mp3).then_some(Span {
                    frames,
                    skip: (kept - from) as u32,
                    keep: keep as u32,
                }),
            }]));
        }
    }

    fn offset(&self) -> u64 {
        self.buffer_offset + self.at as u64
    }

    fn end_time(&self) -> f64 {
        let position = self.index * self.header.frames as u64;
        // What the file says about its last frame.
        let limit = self.limit.filter(|_| self.info.delay.is_some());
        self.time(position.min(limit.unwrap_or(u64::MAX)))
    }
}

/// Decodes single MP3 frames.
pub struct Mp3Decoder {
    /// (22 KiB.)
    inner: Box<Decoder>,
    rate: u32,
    channels: u16,
}

impl Mp3Decoder {
    pub fn new(rate: u32, channels: u16) -> Mp3Decoder {
        Mp3Decoder {
            inner: Box::new(Decoder::new()),
            rate: rate.max(1),
            channels: channels.clamp(1, 2),
        }
    }

    pub fn sample_rate(&self) -> u32 {
        self.rate
    }

    pub fn channels(&self) -> u16 {
        self.channels
    }

    /// One frame to interleaved samples: silence for one that is damaged or
    /// needs another that was not decoded.
    pub fn decode(&mut self, frame: &[u8]) -> Vec<f32> {
        let mut pcm = vec![0.0; MAX_SAMPLES_PER_FRAME];
        let own = usize::from(self.channels);
        let (_, result) = self.inner.decode(frame, &mut pcm);
        let Ok(info) = result else {
            let frames = Header::parse(frame).map_or(0, |h| h.frames as usize);
            pcm.fill(0.0);
            pcm.truncate(frames * own);
            return pcm;
        };
        let frames = info.samples_produced;
        match (info.channels.num(), own) {
            (1, 2) => {
                for i in (0..frames).rev() {
                    pcm[2 * i] = pcm[i];
                    pcm[2 * i + 1] = pcm[i];
                }
            }
            (2, 1) => {
                for i in 0..frames {
                    pcm[i] = (pcm[2 * i] + pcm[2 * i + 1]) / 2.0;
                }
            }
            _ => {}
        }
        pcm.truncate(frames * own);
        pcm
    }
}

/// The byte stream formats `audio/mpeg` and `audio/aac` of Media Source: they
/// have no timestamps, the source generates them.
pub struct StreamParser {
    format: Format,
    pending: Vec<u8>,
    /// Bytes of a tag still to come.
    skip: u64,
    like: Option<Header>,
    init: Option<Init>,
}

impl StreamParser {
    pub fn new(format: Format) -> StreamParser {
        StreamParser {
            format,
            pending: Vec::new(),
            skip: 0,
            like: None,
            init: None,
        }
    }

    pub fn format(&self) -> Format {
        self.format
    }

    pub fn init(&self) -> Option<&Init> {
        self.init.as_ref()
    }

    pub fn reset(&mut self) {
        self.pending.clear();
        self.skip = 0;
        self.like = None;
    }

    pub fn clear_init(&mut self) {
        self.reset();
        self.init = None;
    }

    pub fn append(&mut self, bytes: &[u8]) -> std::result::Result<Append, String> {
        let mut out = Append::default();
        self.pending.extend_from_slice(bytes);
        let mut at = 0;
        loop {
            let tag = self.skip.min((self.pending.len() - at) as u64);
            self.skip -= tag;
            at += tag as usize;
            let data = &self.pending[at..];
            if data.starts_with(b"ID3") || (data.len() < 3 && b"ID3".starts_with(data)) {
                match id3v2(data) {
                    Some(tag) => {
                        self.skip = tag;
                        continue;
                    }
                    None => break,
                }
            }
            if data.starts_with(b"TAG") {
                self.skip = 128;
                continue;
            }
            // (The end of the bytes at hand may be the end of the stream: a
            // whole frame is enough once the stream is known.)
            match find(data, self.like.as_ref(), false) {
                Found::More(skip) => {
                    if self.like.is_none() && data.len() >= GARBAGE {
                        return Err("no audio frames in the stream".to_owned());
                    }
                    if self.like.is_some() {
                        at += skip;
                    }
                    break;
                }
                Found::Frame(skip, header) if header.format == self.format => {
                    at += skip;
                    let frame = &self.pending[at..at + header.len];
                    at += header.len;
                    let changed = self.like.is_none_or(|like| {
                        (like.rate, like.channels) != (header.rate, header.channels)
                    });
                    self.like = Some(header);
                    if changed {
                        let init = init(&header);
                        self.init = Some(init.clone());
                        out.init = Some(init);
                    }
                    if Info::parse(&header, frame).is_some() {
                        continue;
                    }
                    out.samples.push(ParsedSample {
                        track_id: 1,
                        dts: 0.0,
                        pts: 0.0,
                        dur: header.frames as f64 / header.rate as f64,
                        keyframe: true,
                        data: frame[header.skip..].to_vec(),
                        crypt: None,
                        alpha: None,
                    });
                }
                Found::Frame(..) => return Err("another audio format".to_owned()),
            }
        }
        crate::segment::consumed(&mut self.pending, at);
        Ok(out)
    }
}

fn init(header: &Header) -> Init {
    Init {
        tracks: vec![FragTrack {
            id: 1,
            kind: Kind::Audio,
            timescale: header.rate,
            codec: Some(header.codec()),
            width: 0,
            height: 0,
            turn: Default::default(),
            trex: Default::default(),
            crypt: None,
            encrypted: false,
            edit_start: 0,
        }],
        duration: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Vec<u8> {
        std::fs::read(format!(
            "{}/tests/fixtures/{name}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .expect("fixture")
    }

    fn open(mut file: &[u8]) -> MpegDemuxer {
        let magic = file[..12].to_vec();
        let opened = MpegDemuxer::open(&mut file, &magic).expect("reads");
        opened.expect("MPEG audio")
    }

    fn rest(demuxer: &mut MpegDemuxer, mut file: &[u8]) -> Vec<Sample> {
        let mut out = Vec::new();
        while let Some(more) = demuxer.next(&mut file).expect("reads") {
            out.extend(more);
        }
        out
    }

    fn kept(samples: &[Sample]) -> u32 {
        samples.iter().map(|s| s.span.expect("exact").keep).sum()
    }

    #[test]
    fn frames_and_length_of_each_kind_of_file() {
        // The frames Chrome buffers with Media Source, and its durations.
        for (name, frames, duration) in [
            ("steps-cbr.mp3", 116, 116.0 * 1_152.0 / 44_100.0),
            ("steps-info.mp3", 116, 3.0),
            ("steps-vbr.mp3", 117, 3.0),
            ("steps.aac", 131, 131.0 * 1_024.0 / 44_100.0),
        ] {
            let file = fixture(name);
            let mut demuxer = open(&file);
            let stated = demuxer.duration().expect("duration");
            assert!((stated - duration).abs() < 1e-9, "{name}: {stated}");
            let samples = rest(&mut demuxer, &file);
            assert_eq!(samples.len(), frames, "{name}");
            assert!((demuxer.end_time() - duration).abs() < 1e-9, "{name}");
            if name.ends_with("mp3") {
                let pcm = (duration * demuxer.header.rate as f64).round() as u32;
                assert_eq!(kept(&samples), pcm, "{name}");
            }
        }
    }

    #[test]
    fn seek_starts_a_little_early() {
        for name in ["steps-cbr.mp3", "steps-vbr.mp3", "steps.aac"] {
            let file = fixture(name);
            let mut demuxer = open(&file);
            let all = rest(&mut demuxer, &file);
            for target in [2.9, 0.0, 1.234] {
                demuxer.seek(&mut &file[..], target).expect("seek");
                let after = rest(&mut demuxer, &file);
                assert!(after[0].pts <= target && target - after[0].pts < 0.6);
                assert_eq!(after, all[all.len() - after.len()..], "{name} at {target}");
            }
        }
    }

    /// Two minutes, too long to read through for a seek.
    #[test]
    fn long_files_are_entered_by_estimate() {
        let one = fixture("steps-cbr.mp3");
        let file = one.repeat(100);
        let frames = 116 * 100;
        let mut demuxer = open(&file);
        let length = 1_152.0 / 44_100.0;
        let duration = frames as f64 * length;
        assert!((demuxer.duration().expect("CBR") - duration).abs() < length);
        demuxer.seek(&mut &file[..], 200.0).expect("seek");
        assert!(!demuxer.exact);
        let after = rest(&mut demuxer, &file);
        assert!((after[0].pts - 199.7).abs() < 0.1, "{}", after[0].pts);
        assert!((demuxer.end_time() - duration).abs() < 2.0 * length);
        // And back to where the frames were counted.
        demuxer.seek(&mut &file[..], 0.5).expect("seek");
        assert!(demuxer.exact);
        assert_eq!(rest(&mut demuxer, &file).len(), frames - 9);
    }

    #[test]
    fn tags_and_damage_are_passed_over() {
        let plain = fixture("steps-cbr.mp3");
        let mut file = b"ID3\x04\0\0\0\0\x01\x02".to_vec();
        // (Its picture holds what looks like a frame.)
        file.extend_from_slice(&plain[..130]);
        file.extend_from_slice(&plain[..3_000]);
        file.extend_from_slice(b"garbage \xFF\xFB\x90");
        file.extend_from_slice(&plain[3_000..]);
        file.extend_from_slice(b"TAG");
        file.resize(file.len() + 125, b' ');
        let mut demuxer = open(&file);
        let samples = rest(&mut demuxer, &file);
        assert!((115..=116).contains(&samples.len()), "{}", samples.len());

        for other in [
            &b"\0\0\0\x18ftypmp42\0\0\0\0"[..],
            &[b'x'; 5_000],
            b"ID3\x04",
        ] {
            let mut source = other;
            let magic = other[..other.len().min(12)].to_vec();
            assert!(
                MpegDemuxer::open(&mut source, &magic)
                    .expect("reads")
                    .is_none()
            );
        }
    }

    #[test]
    fn headers() {
        // 128 kbit/s, 44.1 kHz, joint stereo; with the padding byte.
        let mp3 = Header::parse(&[0xFF, 0xFB, 0x90, 0x64, 0, 0, 0]).expect("MP3");
        assert_eq!(
            (mp3.len, mp3.frames, mp3.rate, mp3.channels),
            (417, 1_152, 44_100, 2)
        );
        assert_eq!(
            Header::parse(&[0xFF, 0xFB, 0x92, 0x64]).map(|h| h.len),
            Some(418)
        );
        // MPEG-2.5, 8 kbit/s, 8 kHz, mono.
        let low = Header::parse(&[0xFF, 0xE3, 0x18, 0xC4]).expect("MP3");
        assert_eq!(
            (low.len, low.frames, low.rate, low.channels),
            (72, 576, 8_000, 1)
        );
        // Layer II, a reserved rate, no bit rate.
        for other in [
            [0xFF, 0xFD, 0x90, 0x64],
            [0xFF, 0xFB, 0x9C, 0x64],
            [0xFF, 0xFB, 0, 0x64],
        ] {
            assert_eq!(Header::parse(&other), None);
        }
        // AAC-LC, 44.1 kHz, stereo.
        let aac = Header::parse(&fixture("steps.aac")).expect("ADTS");
        assert_eq!((aac.rate, aac.channels, aac.skip), (44_100, 2, 7));
        assert_eq!(aac.asc, [0x12, 0x10]);
    }
}
