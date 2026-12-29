//! Native FLAC files: metadata, and frames cut out of the byte stream by
//! their checksummed headers; and the frame decoder (Media Foundation's
//! never returns from `ProcessInput` on some valid streams).

use std::sync::Arc;

use lumen_common::{Error, Result};

use super::search::{Mark, last_at_or_before};
use super::{Demuxer, Span};
use crate::mp4::Codec;
use crate::source::ByteSource;
use crate::track_buffer::Sample;

/// Bytes read at a time.
const WINDOW: u64 = 128 << 10;
/// No frame is longer than this (65,535 × 8 channels × 4 bytes, uncoded).
const MAX_FRAME: usize = 3 << 20;
/// Bytes searched for ends that frame headers do not have, until the rest
/// counts as damaged: each header that is there by chance or on purpose costs
/// a search. A byte of a good frame makes up for [`GAIN`] of them.
const MAX_VAIN: usize = 8 * MAX_FRAME;
const GAIN: usize = 64;

/// The STREAMINFO metadata block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamInfo {
    pub max_block: u32,
    /// Largest frame in bytes (0 = unknown).
    pub max_frame: u32,
    pub rate: u32,
    pub channels: u16,
    pub bits: u16,
    /// Frames in the stream (0 = unknown).
    pub total: u64,
}

impl StreamInfo {
    /// `block` is the 34-byte block body.
    pub fn parse(block: &[u8]) -> Option<StreamInfo> {
        let b: &[u8; 34] = block.first_chunk()?;
        let packed = u64::from_be_bytes([b[10], b[11], b[12], b[13], b[14], b[15], b[16], b[17]]);
        let info = StreamInfo {
            max_block: u16::from_be_bytes([b[2], b[3]]) as u32,
            max_frame: u32::from_be_bytes([0, b[7], b[8], b[9]]),
            rate: (packed >> 44) as u32,
            channels: ((packed >> 41) & 7) as u16 + 1,
            bits: ((packed >> 36) & 31) as u16 + 1,
            total: packed & 0xF_FFFF_FFFF,
        };
        (info.rate > 0 && info.max_block >= 16).then_some(info)
    }

    pub fn codec(&self) -> Codec {
        Codec::Flac {
            rate: self.rate,
            channels: self.channels,
            bits: self.bits,
        }
    }
}

/// A frame header that passed its CRC-8.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameHeader {
    /// Header bytes including the CRC.
    len: usize,
    /// PCM frames.
    pub block: u32,
    /// Position of the first PCM frame.
    pub first: u64,
}

const fn crc_table(width: u32, polynomial: u16) -> [u16; 256] {
    let mut table = [0u16; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = (i as u16) << (width - 8);
        let mut bit = 0;
        while bit < 8 {
            let carry = crc >> (width - 1) & 1 != 0;
            crc = (crc << 1) ^ if carry { polynomial } else { 0 };
            bit += 1;
        }
        table[i] = if width == 8 { crc & 0xFF } else { crc };
        i += 1;
    }
    table
}

static CRC8: [u16; 256] = crc_table(8, 0x07);
static CRC16: [u16; 256] = crc_table(16, 0x8005);

fn crc16(crc: u16, data: &[u8]) -> u16 {
    data.iter().fold(crc, |crc, &b| {
        crc << 8 ^ CRC16[(crc >> 8) as usize ^ b as usize]
    })
}

impl FrameHeader {
    /// The header at the start of `data`. `max_block` turns the frame number
    /// of a fixed-blocksize stream into a position.
    pub fn parse(data: &[u8], max_block: u32) -> Option<FrameHeader> {
        let &[sync, blocking, sizes, format] = data.first_chunk::<4>()?;
        if sync != 0xFF || blocking & 0xFE != 0xF8 || format & 1 != 0 {
            return None;
        }
        if format >> 4 > 10 || (format >> 1) & 7 == 3 {
            return None;
        }
        // Frame or sample number, coded like UTF-8 (up to 36 bits).
        let lead = *data.get(4)?;
        let extra = match lead.leading_ones() {
            0 => 0,
            n @ 2..=7 => n as usize - 1,
            _ => return None,
        };
        let mut number = (lead & (0x7F >> lead.leading_ones())) as u64;
        for &byte in data.get(5..5 + extra)? {
            if byte & 0xC0 != 0x80 {
                return None;
            }
            number = number << 6 | (byte & 0x3F) as u64;
        }
        let mut len = 5 + extra;
        let mut read = |bytes: usize| -> Option<u32> {
            let field = data.get(len..len + bytes)?;
            len += bytes;
            Some(field.iter().fold(0, |v, &b| v << 8 | b as u32))
        };
        let block = match sizes >> 4 {
            0 => return None,
            1 => 192,
            n @ 2..=5 => 576 << (n - 2),
            6 => read(1)? + 1,
            7 => read(2)? + 1,
            n => 256 << (n - 8),
        };
        match sizes & 15 {
            12 => drop(read(1)?),
            13 | 14 => drop(read(2)?),
            15 => return None,
            _ => {}
        }
        let crc = data[..len]
            .iter()
            .fold(0, |crc: u16, &b| CRC8[crc as usize ^ b as usize]);
        if crc != *data.get(len)? as u16 {
            return None;
        }
        Some(FrameHeader {
            len: len + 1,
            block,
            first: if blocking & 1 != 0 {
                number
            } else {
                number * max_block as u64
            },
        })
    }
}

/// Reads a frame's bit fields, highest bit first.
struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    /// The next bits, left-aligned, and how many of them are in the data (up
    /// to 57 to 64).
    fn peek(&self) -> (u64, usize) {
        let rest = self.data.get(self.at / 8..).unwrap_or_default();
        let word = match rest.first_chunk() {
            Some(bytes) => u64::from_be_bytes(*bytes),
            None => {
                let mut bytes = [0; 8];
                bytes[..rest.len()].copy_from_slice(rest);
                u64::from_be_bytes(bytes)
            }
        };
        let used = self.at % 8;
        (word << used, (rest.len().min(8) * 8).saturating_sub(used))
    }

    /// An unsigned field of up to 32 bits.
    fn take(&mut self, count: u32) -> Option<u32> {
        if count == 0 {
            return Some(0);
        }
        let (word, valid) = self.peek();
        if valid < count as usize {
            return None;
        }
        self.at += count as usize;
        Some((word >> (64 - count)) as u32)
    }

    /// A two's complement field of up to 33 bits.
    fn signed(&mut self, count: u32) -> Option<i64> {
        if count == 0 {
            return Some(0);
        }
        let high = count.saturating_sub(32);
        let value = (self.take(high)? as u64) << 32 | self.take(count - high)? as u64;
        Some((value << (64 - count)) as i64 >> (64 - count))
    }

    /// The zeros in front of the next one.
    fn unary(&mut self) -> Option<u32> {
        let mut zeros = 0;
        loop {
            let (word, valid) = self.peek();
            let leading = word.leading_zeros() as usize;
            if leading < valid {
                self.at += leading + 1;
                return Some(zeros + leading as u32);
            }
            if valid == 0 {
                return None;
            }
            self.at += valid;
            zeros += valid as u32;
        }
    }
}

/// Decodes single frames.
pub struct FlacDecoder {
    rate: u32,
    channels: u16,
    bits: u16,
}

impl FlacDecoder {
    /// With STREAMINFO's values.
    pub fn new(rate: u32, channels: u16, bits: u16) -> FlacDecoder {
        FlacDecoder {
            rate,
            channels,
            bits,
        }
    }

    pub fn sample_rate(&self) -> u32 {
        self.rate
    }

    pub fn channels(&self) -> u16 {
        self.channels
    }

    /// One frame to interleaved samples.
    pub fn decode(&self, frame: &[u8]) -> Result<Vec<f32>> {
        self.read(frame)
            .ok_or_else(|| Error::Decode("damaged FLAC frame".to_owned()))
    }

    fn read(&self, frame: &[u8]) -> Option<Vec<f32>> {
        let header = FrameHeader::parse(frame, 0)?;
        let block = header.block as usize;
        let bits = match (frame[3] >> 1) & 7 {
            0 => self.bits as u32,
            size => [8, 12, 0, 16, 20, 24, 32][size as usize - 1],
        };
        let layout = frame[3] >> 4;
        let channels = if layout < 8 { layout as usize + 1 } else { 2 };
        if channels != self.channels as usize {
            return None;
        }
        let mut fields = Bits {
            data: frame,
            at: header.len * 8,
        };
        let mut pcm = Vec::with_capacity(channels);
        for channel in 0..channels {
            // A difference of two channels has one bit more.
            let side = matches!((layout, channel), (8 | 10, 1) | (9, 0));
            pcm.push(subframe(&mut fields, bits + side as u32, block)?);
        }
        if let [left, right] = &mut pcm[..] {
            for (a, b) in left.iter_mut().zip(right) {
                match layout {
                    // Left and difference.
                    8 => *b = a.wrapping_sub(*b),
                    // Difference and right.
                    9 => *a = a.wrapping_add(*b),
                    // Average and difference, which share their lowest bit.
                    10 => {
                        let sum = a.wrapping_mul(2) | (*b & 1);
                        (*a, *b) = (sum.wrapping_add(*b) >> 1, sum.wrapping_sub(*b) >> 1);
                    }
                    _ => {}
                }
            }
        }
        let scale = 1.0 / (1u64 << (bits - 1)) as f64;
        let mut out = vec![0.0; block * channels];
        for (channel, samples) in pcm.iter().enumerate() {
            for (to, &from) in out[channel..].iter_mut().step_by(channels).zip(samples) {
                *to = (from as f64 * scale) as f32;
            }
        }
        Some(out)
    }
}

/// One channel's `block` samples of `bits` bits. Damaged frames may hold any
/// value: arithmetic on samples wraps.
fn subframe(fields: &mut Bits, mut bits: u32, block: usize) -> Option<Vec<i64>> {
    if fields.take(1)? != 0 {
        return None;
    }
    let kind = fields.take(6)?;
    let mut wasted = 0;
    if fields.take(1)? == 1 {
        wasted = fields.unary()? + 1;
        bits = bits.checked_sub(wasted)?;
    }
    let mut samples = Vec::with_capacity(block);
    match kind {
        0 => samples.resize(block, fields.signed(bits)?),
        1 => {
            for _ in 0..block {
                samples.push(fields.signed(bits)?);
            }
        }
        8..=12 | 32..=63 => {
            let fixed = kind < 32;
            let order = if fixed { kind - 8 } else { kind - 31 } as usize;
            if order > block {
                return None;
            }
            for _ in 0..order {
                samples.push(fields.signed(bits)?);
            }
            let mut coefficients = [0; 32];
            let mut shift = 0;
            if fixed {
                let known: [&[i64]; 5] = [&[], &[1], &[2, -1], &[3, -3, 1], &[4, -6, 4, -1]];
                coefficients[..order].copy_from_slice(known[order]);
            } else {
                let precision = fields.take(4)? + 1;
                shift = fields.signed(5)?;
                if precision == 16 || shift < 0 {
                    return None;
                }
                for coefficient in &mut coefficients[..order] {
                    *coefficient = fields.signed(precision)?;
                }
            }
            residual(fields, block, &mut samples)?;
            for at in order..block {
                let (past, next) = samples.split_at_mut(at);
                let sum = coefficients[..order]
                    .iter()
                    .zip(past.iter().rev())
                    .fold(0i64, |sum, (&c, &s)| sum.wrapping_add(c.wrapping_mul(s)));
                next[0] = next[0].wrapping_add(sum >> shift);
            }
        }
        _ => return None,
    }
    if wasted > 0 {
        for sample in &mut samples {
            *sample <<= wasted;
        }
    }
    Some(samples)
}

/// Append the Rice-coded prediction errors that fill `out` up to `block`.
fn residual(fields: &mut Bits, block: usize, out: &mut Vec<i64>) -> Option<()> {
    let width = match fields.take(2)? {
        0 => 4,
        1 => 5,
        _ => return None,
    };
    let order = fields.take(4)?;
    let part = block >> order;
    if part << order != block || part < out.len() {
        return None;
    }
    for index in 1..=1 << order {
        let parameter = fields.take(width)?;
        let end = part * index;
        if parameter == (1 << width) - 1 {
            // Not compressed.
            let bits = fields.take(5)?;
            while out.len() < end {
                out.push(fields.signed(bits)?);
            }
            continue;
        }
        while out.len() < end {
            let high = fields.unary()? as u64;
            let value = high << parameter | fields.take(parameter)? as u64;
            out.push((value >> 1) as i64 ^ -((value & 1) as i64));
        }
    }
    Some(())
}

/// Where the frame at the start of a buffer ends.
enum FrameEnd {
    At(usize),
    /// The frame is damaged; the next one starts here.
    Damaged(usize),
    /// Not in this buffer.
    Beyond,
}

/// Look for the end of the frame `header` starts: the next frame header
/// where the frame's CRC-16 comes out right. `last`: the data ends the file.
fn frame_end(data: &[u8], header: &FrameHeader, max_block: u32, last: bool) -> FrameEnd {
    let mut crc = 0;
    let mut checked = 0;
    let mut at = header.len;
    while let Some(skip) = data[at..].iter().position(|&b| b == 0xFF) {
        at += skip;
        if let Some(next) = FrameHeader::parse(&data[at..], max_block) {
            crc = crc16(crc, &data[checked..at]);
            checked = at;
            if crc == 0 {
                return FrameEnd::At(at);
            }
            if next.first == header.first + header.block as u64 {
                return FrameEnd::Damaged(at);
            }
        }
        at += 1;
    }
    if last && crc16(crc, &data[checked..]) == 0 {
        return FrameEnd::At(data.len());
    }
    FrameEnd::Beyond
}

/// Intact frames in `data` (read at `offset`). `vain`: see [`MAX_VAIN`].
fn frames_in(
    data: &[u8],
    offset: u64,
    max_block: u32,
    last: bool,
    vain: &mut usize,
) -> Vec<(Mark, u32)> {
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(skip) = data[at..].iter().position(|&b| b == 0xFF) {
        at += skip;
        let Some(header) = FrameHeader::parse(&data[at..], max_block) else {
            at += 1;
            continue;
        };
        match frame_end(&data[at..], &header, max_block, last) {
            FrameEnd::At(len) => {
                out.push((
                    Mark {
                        offset: offset + at as u64,
                        position: header.first as i64,
                    },
                    header.block,
                ));
                at += len;
                *vain = vain.saturating_sub(len * GAIN);
            }
            FrameEnd::Damaged(len) => at += len,
            FrameEnd::Beyond => {
                *vain += data.len() - at;
                if *vain > MAX_VAIN {
                    break;
                }
                at += 1;
            }
        }
    }
    out
}

/// Offset of the `fLaC` marker: at the start or after an ID3v2 tag.
pub fn find_marker(source: &mut dyn ByteSource, magic: &[u8]) -> Result<Option<u64>> {
    let offset = match magic {
        [b'I', b'D', b'3', _, _, _, a, b, c, d, ..] => {
            10 + [a, b, c, d]
                .iter()
                .fold(0, |v, &&b| v << 7 | (b & 0x7F) as u64)
        }
        _ => 0,
    };
    let marker = source.read_at(offset, 4)?;
    Ok((marker == b"fLaC").then_some(offset))
}

/// Reads a native FLAC file frame by frame.
pub struct FlacDemuxer {
    info: StreamInfo,
    codec: Arc<Codec>,
    /// First frame.
    data: u64,
    /// End of the last frame.
    end: Option<u64>,
    total: Option<u64>,
    /// Bytes from the next frame on.
    buffer: Vec<u8>,
    buffer_offset: u64,
    /// Read position in `buffer`.
    at: usize,
    position: u64,
    /// See [`MAX_VAIN`].
    vain: usize,
}

impl FlacDemuxer {
    /// `offset` is the `fLaC` marker's ([`find_marker`]).
    pub fn open(source: &mut dyn ByteSource, offset: u64) -> Result<FlacDemuxer> {
        let bad = || Error::Decode("invalid FLAC metadata".to_owned());
        let mut pos = offset + 4;
        let mut info = None;
        loop {
            let head = source.read_at(pos, 4)?;
            let &[kind, a, b, c] = head.first_chunk::<4>().ok_or_else(bad)?;
            if kind & 0x7F == 0 {
                info = StreamInfo::parse(&source.read_at(pos + 4, 34)?);
            }
            pos += 4 + u32::from_be_bytes([0, a, b, c]) as u64;
            if kind & 0x80 != 0 {
                break;
            }
        }
        let info = info.ok_or_else(bad)?;
        let mut end = source.size()?;
        if let Some(size) = end
            && size >= pos + 128
            && source.probe(size - 128, 3)? == b"TAG"
        {
            // ID3v1.
            end = Some(size - 128);
        }
        let mut demuxer = FlacDemuxer {
            info,
            codec: Arc::new(info.codec()),
            data: pos,
            end,
            total: (info.total > 0).then_some(info.total),
            buffer: Vec::new(),
            buffer_offset: pos,
            at: 0,
            position: 0,
            vain: 0,
        };
        if demuxer.total.is_none()
            && let Some(end) = end
        {
            let start = end.saturating_sub(demuxer.window()).max(pos);
            let tail = source.probe(start, end.saturating_sub(start) as usize)?;
            demuxer.total = frames_in(&tail, start, info.max_block, true, &mut 0)
                .last()
                .map(|(mark, block)| mark.position as u64 + *block as u64);
        }
        Ok(demuxer)
    }

    pub fn info(&self) -> &StreamInfo {
        &self.info
    }

    /// Bytes holding at least two frames.
    fn window(&self) -> u64 {
        WINDOW.max(self.info.max_frame as u64 * 3)
    }

    fn time(&self, position: u64) -> f64 {
        position as f64 / self.info.rate as f64
    }

    /// Read more bytes behind the buffer; `false` at the end of the file.
    fn fill(&mut self, source: &mut dyn ByteSource) -> Result<bool> {
        self.buffer.drain(..self.at);
        self.buffer_offset += self.at as u64;
        self.at = 0;
        let from = self.buffer_offset + self.buffer.len() as u64;
        let want = self
            .end
            .map_or(WINDOW, |end| end.saturating_sub(from).min(WINDOW));
        let more = source.read_at(from, want as usize)?;
        self.buffer.extend_from_slice(&more);
        Ok(!more.is_empty())
    }
}

impl Demuxer for FlacDemuxer {
    fn codec(&self) -> Arc<Codec> {
        self.codec.clone()
    }

    fn duration(&self) -> Option<f64> {
        Some(self.time(self.total?))
    }

    fn seek(&mut self, source: &mut dyn ByteSource, target: f64) -> Result<()> {
        let low = Mark {
            offset: self.data,
            position: 0,
        };
        let want = (target.max(0.0) * self.info.rate as f64) as i64;
        let mark = match (self.end, self.total) {
            (Some(end), Some(total)) => {
                let high = Mark {
                    offset: end,
                    position: total as i64,
                };
                let max_block = self.info.max_block;
                let mut vain = 0;
                last_at_or_before(source, low, high, want, self.window(), |data, offset| {
                    let last = offset + data.len() as u64 >= end;
                    let data = &data[..data.len().min((end - offset) as usize)];
                    let frames = frames_in(data, offset, max_block, last, &mut vain);
                    frames.into_iter().map(|(mark, _)| mark).collect()
                })?
            }
            // Frames in front of the target are dropped by their time.
            _ => low,
        };
        self.buffer.clear();
        self.buffer_offset = mark.offset;
        self.at = 0;
        self.position = mark.position as u64;
        Ok(())
    }

    fn next(&mut self, source: &mut dyn ByteSource) -> Result<Option<Vec<Sample>>> {
        let max_block = self.info.max_block;
        let mut last = false;
        loop {
            let data = &self.buffer[self.at..];
            let start = data
                .iter()
                .enumerate()
                .filter(|&(_, &b)| b == 0xFF)
                .find_map(|(i, _)| Some((i, FrameHeader::parse(&data[i..], max_block)?)));
            let Some((skip, header)) = start else {
                // A header may straddle the end of the buffer.
                self.at = self.buffer.len().saturating_sub(16).max(self.at);
                if last {
                    return Ok(None);
                }
                last = !self.fill(source)?;
                continue;
            };
            self.at += skip;
            let data = &self.buffer[self.at..];
            let len = match frame_end(data, &header, max_block, last) {
                FrameEnd::At(len) => len,
                FrameEnd::Beyond if self.vain > MAX_VAIN => return Ok(None),
                FrameEnd::Damaged(len) => {
                    self.at += len;
                    continue;
                }
                FrameEnd::Beyond if last || data.len() > MAX_FRAME => {
                    // Truncated, or a header by chance: look further on.
                    self.vain += data.len();
                    self.at += 1;
                    continue;
                }
                FrameEnd::Beyond => {
                    // (Twice as much: the search starts over.)
                    let goal = 2 * data.len();
                    self.vain += data.len();
                    while !last && self.buffer.len() - self.at < goal {
                        last = !self.fill(source)?;
                    }
                    continue;
                }
            };
            self.vain = self.vain.saturating_sub(len * GAIN);
            let frame = data[..len].to_vec();
            self.at += len;
            let pts = self.time(header.first);
            let keep = match self.info.total {
                0 => header.block,
                total => (total.saturating_sub(header.first)).min(header.block as u64) as u32,
            };
            self.position = header.first + keep as u64;
            return Ok(Some(vec![Sample {
                dts: pts,
                pts,
                dur: self.time(keep as u64),
                keyframe: true,
                data: frame,
                codec: Some(self.codec.clone()),
                crypt: None,
                alpha: None,
                span: Some(Span {
                    frames: header.block,
                    skip: 0,
                    keep,
                }),
            }]));
        }
    }

    fn offset(&self) -> u64 {
        self.buffer_offset + self.at as u64
    }

    fn end_time(&self) -> f64 {
        self.time(self.position)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Vec<u8> {
        std::fs::read(format!(
            "{}/tests/fixtures/steps-16000.flac",
            env!("CARGO_MANIFEST_DIR")
        ))
        .expect("fixture")
    }

    fn samples(file: &[u8], target: Option<f64>) -> (FlacDemuxer, Vec<Sample>) {
        let mut source = file;
        let offset = find_marker(&mut source, &file[..12]).expect("read");
        let mut demuxer = FlacDemuxer::open(&mut source, offset.expect("FLAC")).expect("opens");
        if let Some(target) = target {
            demuxer.seek(&mut source, target).expect("seek");
        }
        let mut out = Vec::new();
        while let Some(more) = demuxer.next(&mut source).expect("reads") {
            out.extend(more);
        }
        (demuxer, out)
    }

    fn kept(samples: &[Sample]) -> u32 {
        samples.iter().map(|s| s.span.expect("exact").keep).sum()
    }

    #[test]
    fn frames_cover_the_stream() {
        let file = fixture();
        let (demuxer, all) = samples(&file, None);
        assert_eq!(
            (demuxer.info.rate, demuxer.info.channels, demuxer.info.bits),
            (16_000, 1, 16)
        );
        assert_eq!(demuxer.duration(), Some(3.0));
        assert_eq!(kept(&all), 48_000);
        assert_eq!(demuxer.end_time(), 3.0);
        // The frames are the file's bytes, nothing lost between them.
        let bytes: Vec<u8> = all.iter().flat_map(|s| s.data.clone()).collect();
        assert!(file.ends_with(&bytes));
    }

    #[test]
    fn seek_starts_at_the_frame_holding_the_target() {
        let file = fixture();
        for target in [2.99, 0.0, 1.234, 0.5] {
            let (_, after) = samples(&file, Some(target));
            let first = &after[0];
            assert!(
                first.pts <= target && target < first.pts + first.dur,
                "{target}"
            );
            assert_eq!(kept(&after), 48_000 - (first.pts * 16_000.0).round() as u32);
        }
    }

    #[test]
    fn damaged_frame_is_dropped() {
        let mut file = fixture();
        let (_, all) = samples(&file, None);
        let third = file.len() - all[2..].iter().map(|s| s.data.len()).sum::<usize>();
        file[third + 200] ^= 0xFF;
        let (_, rest) = samples(&file, None);
        assert_eq!(rest.len(), all.len() - 1);
        assert_eq!((rest[1].pts, rest[2].pts), (all[1].pts, all[3].pts));
    }

    #[test]
    fn truncated_file_and_tags() {
        let file = fixture();
        let (_, all) = samples(&file, None);
        // The stated length stays, the last whole frame ends the audio.
        let (demuxer, cut) = samples(&file[..file.len() - 10], None);
        assert_eq!(cut.len(), all.len() - 1);
        assert_eq!(demuxer.duration(), Some(3.0));
        assert!(demuxer.end_time() < 3.0);

        // ID3v2 in front, ID3v1 behind.
        let mut tagged = b"ID3\x04\0\0\0\0\x01\x02".to_vec();
        tagged.resize(10 + 130, 0);
        tagged.extend_from_slice(&file);
        tagged.extend_from_slice(b"TAG");
        tagged.resize(tagged.len() + 125, b' ');
        let (_, same) = samples(&tagged, None);
        assert_eq!(kept(&same), 48_000);
    }

    #[test]
    fn unknown_length_comes_from_the_last_frame() {
        let mut file = fixture();
        // STREAMINFO's 36-bit frame count.
        file[8 + 13] &= 0xF0;
        file[8 + 14..8 + 18].fill(0);
        let (demuxer, all) = samples(&file, None);
        assert_eq!(demuxer.duration(), Some(3.0));
        assert_eq!(kept(&all), 48_000);
    }
}
