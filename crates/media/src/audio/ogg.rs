//! Ogg: checksummed pages, packet reassembly, and a seekable demuxer for the
//! first Vorbis, Opus or FLAC stream of a file, chained files included
//! (several complete streams one after another).

use std::sync::Arc;

use lumen_common::{Error, Result};

use super::flac::{FrameHeader, StreamInfo};
use super::search::{Mark, last_at_or_before};
use super::{Demuxer, Span, vorbis};
use crate::mp4::Codec;
use crate::source::ByteSource;
use crate::track_buffer::Sample;
use crate::webm::opus_packet_frames;

/// Longest page: header, lacing table and 255 × 255 body bytes.
const MAX_PAGE: usize = 27 + 255 + 255 * 255;
/// Probe size while searching: at least one whole page starts and ends in it.
const WINDOW: u64 = 2 * MAX_PAGE as u64;
/// How far from the end of a stream its last page is looked for.
const MAX_TAIL: u64 = 4 << 20;
/// A larger packet is a broken file, not audio.
const MAX_PACKET: usize = 16 << 20;
/// Chained streams listed when opening; later ones are found on the way.
const MAX_LINKS: usize = 256;
/// Header packets of a stream and their bytes (FLAC has pictures in them).
const MAX_HEADERS: usize = 1024;
const MAX_HEADER_BYTES: usize = 2 * MAX_PACKET;
/// Streams in a row that are entered at most.
const MAX_CHAIN: usize = 1 << 14;

const CONTINUED: u8 = 1;
const FIRST: u8 = 2;
const LAST: u8 = 4;

const fn crc_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = (i as u32) << 24;
        let mut bit = 0;
        while bit < 8 {
            crc = (crc << 1) ^ if crc >> 31 != 0 { 0x04C1_1DB7 } else { 0 };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

static CRC: [u32; 256] = crc_table();

fn crc(crc: u32, data: &[u8]) -> u32 {
    data.iter().fold(crc, |crc, &b| {
        crc << 8 ^ CRC[(crc >> 24) as usize ^ b as usize]
    })
}

/// One page whose checksum matched.
#[derive(Clone, Copy, Debug)]
pub struct Page<'a> {
    pub offset: u64,
    pub flags: u8,
    /// Codec-specific position after the last packet completed here; −1 when
    /// none is.
    pub granule: i64,
    pub serial: u32,
    pub sequence: u32,
    lacing: &'a [u8],
    body: &'a [u8],
}

impl<'a> Page<'a> {
    /// The lacing table and the body of the page that seems to be at the
    /// start of `data`, if they are there.
    fn parts(data: &[u8]) -> Option<(&[u8], &[u8])> {
        if !data.starts_with(b"OggS\0") {
            return None;
        }
        let segments = *data.get(26)? as usize;
        let lacing = data.get(27..27 + segments)?;
        let body_len = lacing.iter().map(|&l| l as usize).sum::<usize>();
        let body = data.get(27 + segments..27 + segments + body_len)?;
        Some((lacing, body))
    }

    /// The page at the start of `data`, read at `offset`. `None`: no page,
    /// a damaged one or an incomplete one.
    pub fn parse(data: &'a [u8], offset: u64) -> Option<Page<'a>> {
        let (lacing, body) = Page::parts(data)?;
        let (segments, body_len) = (lacing.len(), body.len());
        let u32_at =
            |at: usize| u32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]]);
        let sum = crc(
            crc(crc(0, &data[..22]), &[0; 4]),
            &data[26..27 + segments + body_len],
        );
        if sum != u32_at(22) {
            return None;
        }
        Some(Page {
            offset,
            flags: data[5],
            granule: (u32_at(10) as i64) << 32 | u32_at(6) as i64,
            serial: u32_at(14),
            sequence: u32_at(18),
            lacing,
            body,
        })
    }

    pub fn end(&self) -> u64 {
        self.offset + (27 + self.lacing.len() + self.body.len()) as u64
    }

    fn completes_packet(&self) -> bool {
        self.lacing.iter().any(|&l| l < 255)
    }
}

/// The intact pages in `data`, read at `offset`. It ends early when page after
/// page is none: each has to be looked at as a whole, and a large one can
/// begin every 27 bytes.
fn pages_in(data: &[u8], offset: u64) -> impl Iterator<Item = Page<'_>> {
    let mut at = 0usize;
    let mut left = 8 * data.len();
    std::iter::from_fn(move || {
        loop {
            at += data.get(at..)?.windows(4).position(|w| w == b"OggS")?;
            if let Some(page) = Page::parse(&data[at..], offset + at as u64) {
                at = (page.end() - offset) as usize;
                return Some(page);
            }
            let wasted = Page::parts(&data[at..]).map_or(0, |(_, body)| body.len());
            left = left.checked_sub(wasted)?;
            at += 1;
        }
    })
}

/// Buffered sequential page reading; damaged bytes are skipped.
struct PageReader {
    buffer: Vec<u8>,
    offset: u64,
    at: usize,
}

impl PageReader {
    fn new(offset: u64) -> PageReader {
        PageReader {
            buffer: Vec::new(),
            offset,
            at: 0,
        }
    }

    /// The next page; `None` at the end of the file.
    fn next(&mut self, source: &mut dyn ByteSource) -> Result<Option<Page<'_>>> {
        let start = loop {
            let found = pages_in(&self.buffer[self.at..], 0)
                .next()
                .map(|page| page.offset as usize);
            if let Some(start) = found {
                break self.at + start;
            }
            // Keep what may be the start of an incomplete page.
            let drop = self.at.max(self.buffer.len().saturating_sub(MAX_PAGE));
            self.buffer.drain(..drop);
            self.offset += drop as u64;
            self.at = 0;
            let from = self.offset + self.buffer.len() as u64;
            let more = source.read_at(from, MAX_PAGE)?;
            if more.is_empty() {
                return Ok(None);
            }
            self.buffer.extend_from_slice(&more);
        };
        let page = Page::parse(&self.buffer[start..], self.offset + start as u64);
        if let Some(page) = &page {
            self.at = (page.end() - self.offset) as usize;
        }
        Ok(page)
    }

    fn position(&self) -> u64 {
        self.offset + self.at as u64
    }
}

/// Joins the segments of one logical stream's pages into packets.
#[derive(Default)]
struct Packets {
    partial: Vec<u8>,
    /// `partial` holds the start of a packet the next page continues.
    open: bool,
    sequence: Option<u32>,
}

impl Packets {
    /// The packets `page` completes, and whether pages are missing in front
    /// of it.
    fn feed(&mut self, page: &Page) -> (Vec<Vec<u8>>, bool) {
        let gap = self
            .sequence
            .is_some_and(|expected| expected != page.sequence);
        self.sequence = Some(page.sequence.wrapping_add(1));
        let continued = page.flags & CONTINUED != 0;
        if gap || !continued {
            self.partial.clear();
            self.open = false;
        }
        // The tail of a packet whose start is lost.
        let mut orphan = continued && !self.open;
        let mut packets = Vec::new();
        let mut at = 0;
        for &len in page.lacing {
            let segment = &page.body[at..at + len as usize];
            at += len as usize;
            if !orphan && self.partial.len() + segment.len() <= MAX_PACKET {
                self.partial.extend_from_slice(segment);
            }
            self.open = len == 255 && !orphan;
            if len < 255 && !std::mem::take(&mut orphan) {
                packets.push(std::mem::take(&mut self.partial));
            }
        }
        (packets, gap)
    }
}

/// How a codec's packets and granule positions map to PCM frames.
enum Mapping {
    Vorbis(vorbis::Timing),
    /// Granule positions count the decoder delay (pre-skip) too.
    Opus {
        pre_skip: u32,
    },
    Flac(StreamInfo),
}

impl Mapping {
    /// Decoded frames of an audio packet.
    fn frames(&self, packet: &[u8]) -> u32 {
        match self {
            Mapping::Vorbis(timing) => timing.frames(packet),
            Mapping::Opus { .. } => opus_packet_frames(packet),
            Mapping::Flac(info) => {
                FrameHeader::parse(packet, info.max_block).map_or(0, |header| header.block)
            }
        }
    }

    /// Frames the decoder has returned beyond the granule position after
    /// `packet`.
    fn excess(&self, packet: &[u8]) -> u32 {
        match self {
            Mapping::Vorbis(timing) => timing.excess(packet),
            _ => 0,
        }
    }

    /// Frames of the stream's very first packet.
    fn first_frames(&self, packet: &[u8]) -> u32 {
        match self {
            // It only fills the overlap window.
            Mapping::Vorbis(_) => 0,
            _ => self.frames(packet),
        }
    }

    fn pre_skip(&self) -> i64 {
        match self {
            Mapping::Opus { pre_skip } => *pre_skip as i64,
            _ => 0,
        }
    }

    /// Frames to decode in front of a seek target.
    fn preroll(&self) -> i64 {
        match self {
            // RFC 7845 §4.6: 80 ms.
            Mapping::Opus { .. } => 3_840,
            // The previous packet; no packet has more frames than this.
            Mapping::Vorbis(_) => 4_096,
            Mapping::Flac(_) => 0,
        }
    }
}

/// One link of the chain. Positions are PCM frames after the pre-skip.
struct Link {
    /// Its first page.
    offset: u64,
    /// The first page with audio packets.
    data: u64,
    /// The next link's first page, or the end of the file when known.
    end: Option<u64>,
    /// Every logical stream multiplexed in this link.
    serials: Vec<u32>,
    /// The one played.
    serial: u32,
    mapping: Mapping,
    codec: Arc<Codec>,
    rate: u32,
    /// Position of the first decoded frame.
    first: i64,
    /// The position played at `base`.
    zero: i64,
    /// Position after the last frame.
    last: Option<i64>,
    /// Media time this link starts at.
    base: f64,
}

impl Link {
    fn time(&self, position: i64) -> f64 {
        self.base + position.saturating_sub(self.zero) as f64 / self.rate as f64
    }

    /// Position a page's granule stands for, when it has one.
    fn position(&self, page: &Page) -> Option<i64> {
        (page.serial == self.serial && page.granule >= 0 && page.completes_packet())
            .then(|| page.granule - self.mapping.pre_skip())
    }

    /// Read the link whose first page is at `offset`.
    fn read(source: &mut dyn ByteSource, offset: u64) -> Result<Link> {
        let mut reader = PageReader::new(offset);
        let mut serials = Vec::new();
        let mut chosen: Option<Headers> = None;
        let mut packets = Packets::default();
        // Every stream's first page comes before any other page.
        let mut link = loop {
            let Some(page) = reader.next(source)? else {
                return Err(Error::Decode("Ogg file without audio data".to_owned()));
            };
            if page.flags & FIRST != 0 {
                serials.push(page.serial);
                if chosen.is_none() {
                    packets = Packets::default();
                    chosen = packets
                        .feed(&page)
                        .0
                        .first()
                        .and_then(|packet| Headers::new(page.serial, packet));
                }
                continue;
            }
            let headers = chosen.as_mut().ok_or_else(|| {
                Error::Decode("Ogg file without a Vorbis, Opus or FLAC stream".to_owned())
            })?;
            if page.serial != headers.serial {
                continue;
            }
            headers.packets.extend(packets.feed(&page).0);
            let bytes = headers.packets.iter().map(Vec::len).sum::<usize>();
            if headers.packets.len() > MAX_HEADERS || bytes > MAX_HEADER_BYTES {
                return Err(Error::Decode("too many headers in the Ogg file".to_owned()));
            }
            if headers.complete() {
                break headers.link(offset, page.end(), serials)?;
            }
        };

        // The first page with a position tells where the audio starts.
        let mut frames = None;
        link.first = -link.mapping.pre_skip();
        while let Some(page) = reader.next(source)? {
            if page.flags & FIRST != 0 {
                break;
            }
            if page.serial != link.serial {
                continue;
            }
            let position = link.position(&page);
            let last_page = page.flags & LAST != 0;
            let (packets, _) = packets.feed(&page);
            for packet in &packets {
                frames = Some(match frames {
                    None => link.mapping.first_frames(packet) as i64,
                    Some(frames) => frames + link.mapping.frames(packet) as i64,
                });
            }
            if let (Some(position), Some(frames), Some(packet)) = (position, frames, packets.last())
            {
                let start = position
                    .saturating_add(link.mapping.excess(packet).into())
                    .saturating_sub(frames);
                // A short last page is cut at its end instead.
                if !last_page || start > link.first {
                    link.first = start;
                }
                break;
            }
        }
        Ok(link)
    }
}

/// The header packets of the stream to play.
struct Headers {
    serial: u32,
    /// Header packets in all.
    count: usize,
    packets: Vec<Vec<u8>>,
}

impl Headers {
    /// `packet` opens the logical stream `serial`; `None` when it is not an
    /// audio codec played here.
    fn new(serial: u32, packet: &[u8]) -> Option<Headers> {
        let count = if packet.starts_with(b"\x01vorbis") {
            3
        } else if packet.starts_with(b"OpusHead") && packet.len() >= 19 {
            2
        } else if packet.starts_with(b"\x7FFLAC\x01") && packet.len() >= 51 {
            1 + u16::from_be_bytes([packet[7], packet[8]]) as usize
        } else {
            return None;
        };
        Some(Headers {
            serial,
            count,
            packets: vec![packet.to_vec()],
        })
    }

    fn complete(&self) -> bool {
        if self.count == 1 {
            // FLAC left the number open: the last metadata block has its
            // top bit set.
            return match &self.packets[..] {
                [head] => head[13] & 0x80 != 0,
                [.., last] => last.first().is_none_or(|kind| kind & 0x80 != 0),
                [] => false,
            };
        }
        self.packets.len() >= self.count
    }

    fn link(&self, offset: u64, data: u64, serials: Vec<u32>) -> Result<Link> {
        let bad = |codec: &str| Error::Decode(format!("invalid {codec} headers"));
        let head = &self.packets[0];
        let (mapping, codec, rate) = if head[0] == 1 {
            let headers = self
                .packets
                .first_chunk::<3>()
                .ok_or_else(|| bad("Vorbis"))?;
            let private = vorbis::join_headers(headers);
            let timing = vorbis::Timing::new(&private).ok_or_else(|| bad("Vorbis"))?;
            let rate = u32::from_le_bytes([head[12], head[13], head[14], head[15]]);
            let codec = Codec::Vorbis {
                codec_private: private,
                rate,
                channels: head[11] as u16,
            };
            (Mapping::Vorbis(timing), codec, rate)
        } else if head[0] == b'O' {
            let pre_skip = u16::from_le_bytes([head[10], head[11]]) as u32;
            let codec = Codec::Opus {
                codec_private: head.clone(),
                rate: 48_000,
                channels: head[9] as u16,
            };
            (Mapping::Opus { pre_skip }, codec, 48_000)
        } else {
            let info = StreamInfo::parse(&head[17..]).ok_or_else(|| bad("FLAC"))?;
            (Mapping::Flac(info), info.codec(), info.rate)
        };
        if rate == 0
            || codec
                .audio_format()
                .is_none_or(|(_, channels)| channels == 0)
        {
            return Err(bad("audio"));
        }
        Ok(Link {
            offset,
            data,
            end: None,
            serials,
            serial: self.serial,
            mapping,
            codec: Arc::new(codec),
            rate,
            first: 0,
            zero: 0,
            last: None,
            base: 0.0,
        })
    }
}

/// The last page in `[from, to)` that `take` accepts.
fn last_page<T>(
    source: &mut dyn ByteSource,
    from: u64,
    to: u64,
    take: impl Fn(&Page) -> Option<T>,
) -> Result<Option<T>> {
    let mut window = WINDOW;
    loop {
        let start = to.saturating_sub(window).max(from);
        let data = source.probe(start, to.saturating_sub(start) as usize)?;
        let last = pages_in(&data, start).filter_map(|page| take(&page)).last();
        if last.is_some() || start == from || window >= MAX_TAIL {
            return Ok(last);
        }
        window *= 4;
    }
}

/// Where the link with these streams, whose audio starts at `from`, ends:
/// the first page of another stream. The page at `to` is one.
fn link_end(source: &mut dyn ByteSource, from: u64, to: u64, serials: &[u32]) -> Result<u64> {
    let (mut low, mut high, mut end) = (from, to, to);
    while low < high {
        let start = if high - low <= WINDOW {
            low
        } else {
            low + (high - low) / 2
        };
        let mut at = start;
        let mut own = None;
        let mut foreign = None;
        while own.is_none() && foreign.is_none() && at < high {
            let data = source.probe(at, WINDOW as usize)?;
            if data.is_empty() {
                break;
            }
            for page in pages_in(&data, at) {
                if serials.contains(&page.serial) {
                    own = Some(page.end());
                } else {
                    foreign = Some(page.offset);
                    break;
                }
            }
            at += WINDOW / 2;
        }
        if let Some(foreign) = foreign {
            end = foreign;
        }
        match (own, foreign) {
            (Some(_), Some(foreign)) => return Ok(foreign),
            (Some(own), None) => low = own,
            (None, _) => high = start,
        }
    }
    Ok(end)
}

/// Demuxes the audio of an Ogg file.
pub struct OggDemuxer {
    links: Vec<Link>,
    current: usize,
    reader: PageReader,
    packets: Packets,
    /// Position the next packet starts at, when known.
    position: Option<i64>,
    /// The next packet is the link's first.
    fresh: bool,
    /// Packets ending before this position are skipped (after a seek).
    floor: i64,
    end_time: f64,
}

impl OggDemuxer {
    pub fn open(source: &mut dyn ByteSource) -> Result<OggDemuxer> {
        let mut links = vec![Link::read(source, 0)?];
        if let Some(size) = source.size()? {
            Self::list_links(source, size, &mut links)?;
        }
        let first = &links[0];
        Ok(OggDemuxer {
            reader: PageReader::new(first.data),
            packets: Packets::default(),
            position: Some(first.first),
            fresh: true,
            floor: i64::MIN,
            end_time: 0.0,
            current: 0,
            links,
        })
    }

    /// Find the end of the first link and every further link.
    fn list_links(source: &mut dyn ByteSource, size: u64, links: &mut Vec<Link>) -> Result<()> {
        let tail = last_page(source, links[0].data, size, |page| {
            Some((page.serial, page.offset))
        })?;
        while let Some(link) = links.last_mut() {
            let end = match tail {
                Some((serial, offset)) if !link.serials.contains(&serial) => {
                    link_end(source, link.data, offset, &link.serials)?
                }
                _ => size,
            };
            link.last = last_page(source, link.data, end, |page| link.position(page))?;
            link.end = Some(end);
            if end == size || links.len() == MAX_LINKS {
                break;
            }
            // Damaged or without audio: the media ends in front of it.
            let Ok(next) = Link::read(source, end) else {
                break;
            };
            append_link(links, next);
        }
        Ok(())
    }

    /// Continue with the link whose first page is at `offset`; `false` when
    /// it has no playable audio.
    fn enter(&mut self, source: &mut dyn ByteSource, offset: u64) -> Result<bool> {
        match self.links.iter().position(|link| link.offset == offset) {
            Some(index) => self.current = index,
            None if self.links.len() == MAX_CHAIN => return Ok(false),
            None => {
                let link = &mut self.links[self.current];
                link.last = self.position.or(link.last);
                link.end = Some(offset);
                let Ok(next) = Link::read(source, offset) else {
                    return Ok(false);
                };
                self.links.truncate(self.current + 1);
                append_link(&mut self.links, next);
                self.current += 1;
            }
        }
        let link = &self.links[self.current];
        self.start_at(link.data, Some(link.first));
        self.floor = i64::MIN;
        Ok(true)
    }

    /// Read on at a page of the current link: its first audio page when the
    /// position is given.
    fn start_at(&mut self, offset: u64, first: Option<i64>) {
        self.reader = PageReader::new(offset);
        self.packets = Packets::default();
        self.position = first;
        self.fresh = first.is_some();
    }
}

/// Chain `next` behind the last link.
fn append_link(links: &mut Vec<Link>, mut next: Link) {
    let previous = links.last().expect("a first link");
    next.zero = next.first.max(0);
    next.base = previous.time(previous.last.unwrap_or(previous.zero));
    links.push(next);
}

impl Demuxer for OggDemuxer {
    fn codec(&self) -> Arc<Codec> {
        self.links[0].codec.clone()
    }

    fn duration(&self) -> Option<f64> {
        let link = self.links.last()?;
        let last = link.last?;
        Some(if self.links.len() == 1 {
            // Chrome reports the last granule position as it is, the Opus
            // pre-skip included.
            link.time(last + link.mapping.pre_skip())
        } else {
            link.time(last)
        })
    }

    fn start(&self) -> f64 {
        let link = &self.links[0];
        link.time(link.first.max(0))
    }

    fn seek(&mut self, source: &mut dyn ByteSource, target: f64) -> Result<()> {
        self.current = self
            .links
            .iter()
            .rposition(|link| link.base <= target)
            .unwrap_or(0);
        let link = &self.links[self.current];
        let position = ((target - link.base) * link.rate as f64) as i64;
        let want = link
            .zero
            .saturating_add(position)
            .saturating_sub(link.mapping.preroll());
        let low = Mark {
            offset: link.data,
            position: link.first,
        };
        let mark = match (link.end, link.last) {
            (Some(end), Some(last)) => {
                let high = Mark {
                    offset: end,
                    position: last,
                };
                last_at_or_before(source, low, high, want, WINDOW, |data, offset| {
                    pages_in(data, offset)
                        .filter_map(|page| {
                            Some(Mark {
                                offset: page.offset,
                                position: link.position(&page)?,
                            })
                        })
                        .collect()
                })?
            }
            // Of unknown length: read through from its start.
            _ => low,
        };
        let first = (mark.offset == link.data).then_some(link.first);
        self.start_at(mark.offset, first);
        self.floor = want;
        Ok(())
    }

    fn next(&mut self, source: &mut dyn ByteSource) -> Result<Option<Vec<Sample>>> {
        loop {
            let link = &self.links[self.current];
            let Some(page) = self.reader.next(source)? else {
                return Ok(None);
            };
            if page.flags & FIRST != 0 {
                let offset = page.offset;
                if !self.enter(source, offset)? {
                    return Ok(None);
                }
                continue;
            }
            if page.serial != link.serial {
                continue;
            }
            let granule = link.position(&page);
            let last_page = page.flags & LAST != 0;
            let (packets, gap) = self.packets.feed(&page);
            if gap {
                self.position = None;
            }
            let Some(last) = packets.last() else {
                continue;
            };
            let mut frames: Vec<u32> = packets.iter().map(|p| link.mapping.frames(p)).collect();
            if std::mem::take(&mut self.fresh) {
                frames[0] = link.mapping.first_frames(&packets[0]);
            }
            let total: i64 = frames.iter().map(|&n| n as i64).sum();
            let counted = granule.map(|end| {
                end.saturating_add(link.mapping.excess(last).into())
                    .saturating_sub(total)
            });
            // The stream's last page ends inside its last packets; every
            // other page tells exactly where it ends.
            let start = match (counted, self.position) {
                (Some(_), Some(position)) if last_page => position,
                (Some(counted), _) => counted,
                (None, Some(position)) => position,
                (None, None) => continue,
            };
            let limit = granule.filter(|_| last_page).unwrap_or(i64::MAX);
            let mut samples = Vec::with_capacity(packets.len());
            let mut from = start;
            for (data, frames) in packets.into_iter().zip(frames) {
                let to = from.saturating_add(frames.into());
                if to > self.floor && from < limit {
                    let kept = from.max(link.zero).min(to);
                    let keep = (to.min(limit) - kept).max(0) as u32;
                    let pts = link.time(kept);
                    samples.push(Sample {
                        dts: pts,
                        pts,
                        dur: keep as f64 / link.rate as f64,
                        keyframe: true,
                        data,
                        codec: Some(link.codec.clone()),
                        crypt: None,
                        alpha: None,
                        span: Some(Span {
                            frames,
                            skip: (kept - from) as u32,
                            keep,
                        }),
                    });
                }
                from = to;
            }
            self.position = Some(from.min(limit));
            self.end_time = link.time(from.min(limit).max(link.zero));
            if !samples.is_empty() {
                return Ok(Some(samples));
            }
        }
    }

    fn offset(&self) -> u64 {
        self.reader.position()
    }

    fn end_time(&self) -> f64 {
        self.end_time
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A page from its lacing values; the body holds counting bytes.
    fn page(
        flags: u8,
        granule: i64,
        serial: u32,
        sequence: u32,
        packets: &[(&[u8], bool)],
    ) -> Vec<u8> {
        let mut lacing = Vec::new();
        let mut body = Vec::new();
        for (data, ends) in packets {
            lacing.extend(std::iter::repeat_n(255u8, data.len() / 255));
            if *ends {
                lacing.push((data.len() % 255) as u8);
            }
            body.extend_from_slice(data);
        }
        let mut out = b"OggS\0".to_vec();
        out.push(flags);
        out.extend_from_slice(&granule.to_le_bytes());
        out.extend_from_slice(&serial.to_le_bytes());
        out.extend_from_slice(&sequence.to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        out.push(lacing.len() as u8);
        out.extend_from_slice(&lacing);
        out.extend_from_slice(&body);
        let sum = crc(0, &out);
        out[22..26].copy_from_slice(&sum.to_le_bytes());
        out
    }

    fn packets(file: &[u8]) -> Vec<Vec<u8>> {
        let mut source = file;
        let mut reader = PageReader::new(0);
        let mut joined = Packets::default();
        let mut out = Vec::new();
        while let Some(page) = reader.next(&mut source).expect("read") {
            out.extend(joined.feed(&page).0);
        }
        out
    }

    fn fixture(name: &str) -> Vec<u8> {
        std::fs::read(format!(
            "{}/tests/fixtures/{name}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .expect("fixture")
    }

    fn open(file: &[u8]) -> OggDemuxer {
        OggDemuxer::open(&mut &file[..]).expect("opens")
    }

    fn samples(demuxer: &mut OggDemuxer, file: &[u8]) -> Vec<Sample> {
        let mut out = Vec::new();
        while let Some(more) = demuxer.next(&mut &file[..]).expect("reads") {
            out.extend(more);
        }
        out
    }

    fn kept(samples: &[Sample]) -> u64 {
        samples
            .iter()
            .map(|s| s.span.expect("exact").keep as u64)
            .sum()
    }

    /// Consecutive samples touch each other.
    fn assert_continuous(samples: &[Sample]) {
        for pair in samples.windows(2) {
            let gap = pair[1].pts - (pair[0].pts + pair[0].dur);
            assert!(gap.abs() < 1e-9, "gap {gap} at {}", pair[1].pts);
        }
    }

    #[test]
    fn packets_join_across_segments_and_pages() {
        let long: Vec<u8> = (0..1200).map(|i| i as u8).collect();
        let exact = vec![7u8; 510];
        let file = [
            // Two packets in one page, one of them a multiple of 255 long
            // (it ends in a zero lacing value), and the start of a third.
            page(
                0,
                10,
                1,
                0,
                &[(b"ab", true), (&exact, true), (&long[..510], false)],
            ),
            // A page holding only the middle of it completes no packet.
            page(CONTINUED, -1, 1, 1, &[(&long[510..1020], false)]),
            page(
                CONTINUED,
                20,
                1,
                2,
                &[(&long[1020..], true), (b"", true), (b"z", true)],
            ),
        ]
        .concat();
        let expected: [&[u8]; 5] = [b"ab", &exact, &long, b"", b"z"];
        assert_eq!(packets(&file), expected);
    }

    #[test]
    fn damaged_page_is_skipped_with_the_packet_it_splits() {
        let long = vec![1u8; 600];
        let good = [
            page(0, 1, 1, 0, &[(b"first", true), (&long[..255], false)]),
            page(CONTINUED, 2, 1, 1, &[(&long[255..], true), (b"lost", true)]),
            page(0, 3, 1, 2, &[(b"last", true)]),
        ];
        assert_eq!(packets(&good.concat()).len(), 4);
        // One flipped bit fails the checksum.
        let mut bad = good.clone();
        bad[1][40] ^= 1;
        assert_eq!(
            packets(&bad.concat()),
            [b"first".to_vec(), b"last".to_vec()]
        );
        // A page continuing a packet whose start was lost drops its tail.
        let mut bad = good.clone();
        bad[0][30] ^= 1;
        assert_eq!(packets(&bad.concat()), [b"lost".to_vec(), b"last".to_vec()]);
        // Junk between pages is no obstacle, false capture patterns included.
        let junk = [&good[0][..], b"xxOggSOggS\0junk", &good[1], &good[2]].concat();
        assert_eq!(packets(&junk).len(), 4);
    }

    #[test]
    fn truncated_page_ends_the_file() {
        let file = [
            page(0, 1, 1, 0, &[(b"first", true)]),
            page(0, 2, 1, 1, &[(b"second", true)]),
        ]
        .concat();
        for cut in 1..30 {
            assert_eq!(packets(&file[..file.len() - cut]), [b"first".to_vec()]);
        }
    }

    #[test]
    fn granules_account_for_every_frame() {
        // (file, frames without delay and padding, rate, Chrome's duration)
        for (name, frames, rate, duration) in [
            ("steps-22050.ogg", 66_150, 22_050.0, 3.0),
            ("steps.opus", 144_000, 48_000.0, 3.0065),
            ("stereo-16000.oga", 16_000, 16_000.0, 1.0),
            ("sine-mono-48000.opus", 24_000, 48_000.0, 0.5065),
        ] {
            let file = fixture(name);
            let mut demuxer = open(&file);
            assert_eq!(demuxer.start(), 0.0, "{name}");
            let total = demuxer.duration().expect("duration");
            assert!((total - duration).abs() < 1e-9, "{name}: {total}");
            let samples = samples(&mut demuxer, &file);
            assert_eq!(kept(&samples), frames, "{name}");
            assert_eq!(samples[0].pts, 0.0);
            assert_continuous(&samples);
            let end = demuxer.end_time();
            assert!((end - frames as f64 / rate).abs() < 1e-9, "{name}: {end}");
        }
    }

    #[test]
    fn seek_lands_on_the_same_samples_as_playing_there() {
        for name in ["steps-22050.ogg", "steps.opus"] {
            let file = fixture(name);
            let mut demuxer = open(&file);
            let all = samples(&mut demuxer, &file);
            for target in [2.9, 0.0, 1.5, 0.31, 2.0, 0.05] {
                demuxer.seek(&mut &file[..], target).expect("seek");
                let after = samples(&mut demuxer, &file);
                let first = &after[0];
                let tail = &all[all.len() - after.len()..];
                for (a, b) in after.iter().zip(tail) {
                    assert_eq!(a.data, b.data, "{name} at {target}");
                    assert!((a.pts - b.pts).abs() < 1e-9, "{name} at {target}");
                }
                // Earlier packets for the decoder, but not the whole file.
                assert!(first.pts <= target, "{name} at {target}: {}", first.pts);
                assert!(
                    first.pts > target - 0.5,
                    "{name} at {target}: {}",
                    first.pts
                );
            }
        }
    }

    #[test]
    fn chained_streams_play_one_after_another() {
        let (vorbis, opus) = (fixture("steps-22050.ogg"), fixture("steps.opus"));
        let flac = fixture("stereo-16000.oga");
        let file = [&vorbis[..], &opus, &flac].concat();
        let mut demuxer = open(&file);
        assert_eq!(demuxer.links.len(), 3);
        assert!((demuxer.duration().expect("duration") - 7.0).abs() < 1e-9);
        let all = samples(&mut demuxer, &file);
        assert_continuous(&all);
        assert_eq!(kept(&all), 66_150 + 144_000 + 16_000);
        let codec_at = |time: f64| {
            let sample = all
                .iter()
                .find(|s| s.pts <= time && time < s.pts + s.dur)
                .expect("sample");
            sample.codec.clone().expect("codec")
        };
        assert!(matches!(*codec_at(2.99), Codec::Vorbis { .. }));
        assert!(matches!(*codec_at(3.01), Codec::Opus { .. }));
        assert!(matches!(*codec_at(6.5), Codec::Flac { .. }));

        // Into the second stream and back.
        for target in [4.5, 0.5, 6.2] {
            demuxer.seek(&mut &file[..], target).expect("seek");
            let after = samples(&mut demuxer, &file);
            assert_eq!(after.last().map(|s| s.pts), all.last().map(|s| s.pts));
            assert!(after[0].pts <= target && after[0].pts > target - 1.1);
            assert_eq!(after[0].codec, Some(codec_at(after[0].pts)));
        }
    }

    /// The same file twice: both streams have the same serial number.
    #[test]
    fn chain_with_equal_serials_is_found_while_reading() {
        let one = fixture("steps-22050.ogg");
        let file = [&one[..], &one].concat();
        let mut demuxer = open(&file);
        let all = samples(&mut demuxer, &file);
        assert_eq!(kept(&all), 2 * 66_150);
        assert_continuous(&all);
        assert!((demuxer.end_time() - 6.0).abs() < 1e-9);
    }

    #[test]
    fn missing_pages_leave_a_gap_not_a_shift() {
        let mut file = fixture("steps-22050.ogg");
        let offsets: Vec<usize> = pages_in(&file, 0).map(|p| p.offset as usize).collect();
        // The page with frames 12,800..19,456.
        file[offsets[4] + 60] ^= 0x10;
        let mut demuxer = open(&file);
        assert!((demuxer.duration().expect("duration") - 3.0).abs() < 1e-9);
        let all = samples(&mut demuxer, &file);
        let gap = all
            .windows(2)
            .find(|p| p[1].pts - p[0].pts - p[0].dur > 0.1)
            .expect("gap");
        assert!(
            (gap[1].pts - 19_456.0 / 22_050.0).abs() < 0.05,
            "{}",
            gap[1].pts
        );
        let last = all.last().expect("samples");
        assert!((last.pts + last.dur - 3.0).abs() < 1e-9);
    }

    #[test]
    fn truncated_file_ends_at_its_last_whole_page() {
        let file = fixture("steps.opus");
        let cut = &file[..file.len() / 2];
        let mut demuxer = open(cut);
        // Granules are multiples of 0.3 s.
        let duration = demuxer.duration().expect("duration");
        assert!((duration / 0.3 - (duration / 0.3).round()).abs() < 1e-6 && duration < 2.0);
        let all = samples(&mut demuxer, cut);
        let last = all.last().expect("samples");
        assert!((last.pts + last.dur - (duration - 0.0065)).abs() < 1e-9);
    }

    /// A recording cut out of a longer stream keeps its positions.
    #[test]
    fn first_granule_places_a_cut_recording() {
        let file = fixture("steps-22050.ogg");
        let offsets: Vec<usize> = pages_in(&file, 0).map(|p| p.offset as usize).collect();
        let cut = [&file[..offsets[2]], &file[offsets[5]..]].concat();
        let mut demuxer = open(&cut);
        assert!(
            (demuxer.start() - 19_456.0 / 22_050.0).abs() < 0.05,
            "{}",
            demuxer.start()
        );
        assert!((demuxer.duration().expect("duration") - 3.0).abs() < 1e-9);
        let all = samples(&mut demuxer, &cut);
        let last = all.last().expect("samples");
        assert!((last.pts + last.dur - 3.0).abs() < 1e-9);
    }

    #[test]
    fn files_without_playable_audio_are_errors() {
        let video = page(FIRST, 0, 1, 0, &[(b"\x80theora", true)]);
        for file in [
            b"OggS".to_vec(),
            page(FIRST, 0, 1, 0, &[(b"OpusHead\x01\x01", true)]),
            [&video[..], &page(0, 5, 1, 1, &[(b"data", true)])].concat(),
            [
                page(
                    FIRST,
                    0,
                    1,
                    0,
                    &[(b"\x01vorbis but no header at all", true)],
                ),
                page(0, 0, 1, 1, &[(b"\x03vorbis", true), (b"\x05vorbis", true)]),
            ]
            .concat(),
        ] {
            assert!(OggDemuxer::open(&mut &file[..]).is_err());
        }
    }

    fn opus_head() -> Vec<u8> {
        let mut head = b"OpusHead\x01\x01\0\0\x80\xBB\0\0\0\0\0".to_vec();
        head.resize(19, 0);
        head
    }

    /// Two bytes of the file make one, none of them the last.
    #[test]
    fn headers_without_an_end_are_refused() {
        let flac = fixture("stereo-16000.oga");
        let first = pages_in(&flac, 0).next().expect("a page");
        let mut head = first.body.to_vec();
        // The number of headers is not known, and this is not the last one.
        head[7..9].fill(0);
        head[13] &= 0x7F;
        let mut file = page(FIRST, 0, 1, 0, &[(&head, true)]);
        for i in 0..400 {
            file.extend(page(0, 0, 1, i + 1, &[(&b"\x01"[..], true); 255]));
        }
        let error = OggDemuxer::open(&mut &file[..]).err().expect("an error");
        assert!(error.to_string().contains("too many headers"), "{error}");
    }

    #[test]
    fn a_chain_of_empty_streams_has_an_end() {
        let one = [
            page(FIRST, 0, 1, 0, &[(&opus_head(), true)]),
            page(0, 0, 1, 1, &[(b"OpusTags", true)]),
        ];
        let file = one.concat().repeat(MAX_CHAIN + 1000);
        let mut demuxer = open(&file);
        assert!(samples(&mut demuxer, &file).is_empty());
        assert!(demuxer.links.len() <= MAX_CHAIN, "{}", demuxer.links.len());
    }

    /// Every 27 bytes begin a page of 56 KB with a wrong checksum.
    #[test]
    fn pages_that_are_none_end_soon() {
        let mut unit = b"OggS\0".to_vec();
        unit.resize(27, 0xFF);
        let file = [
            page(FIRST, 0, 1, 0, &[(&opus_head(), true)]),
            unit.repeat((1 << 20) / 27),
        ]
        .concat();
        let began = std::time::Instant::now();
        assert!(OggDemuxer::open(&mut &file[..]).is_err());
        assert!(began.elapsed().as_secs() < 3, "{:?}", began.elapsed());
    }

    /// Video streams in the file are passed over.
    #[test]
    fn multiplexed_streams_are_skipped() {
        let audio = fixture("steps-22050.ogg");
        let offsets: Vec<usize> = pages_in(&audio, 0).map(|p| p.offset as usize).collect();
        let mut file = page(FIRST, 0, 77, 0, &[(b"\x80theora", true)]);
        for (i, start) in offsets.iter().enumerate() {
            let end = offsets.get(i + 1).copied().unwrap_or(audio.len());
            file.extend_from_slice(&audio[*start..end]);
            file.extend(page(0, i as i64, 77, i as u32 + 1, &[(&[3; 900], true)]));
        }
        // Theora's first page comes before the Vorbis one's.
        let mut demuxer = open(&file);
        assert_eq!(demuxer.links.len(), 1);
        assert!((demuxer.duration().expect("duration") - 3.0).abs() < 1e-9);
        assert_eq!(kept(&samples(&mut demuxer, &file)), 66_150);
    }
}
