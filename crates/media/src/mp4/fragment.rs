//! MSE segment parser: an incremental (bytes may be split arbitrarily) ISO
//! BMFF box parser that turns `moof`+`mdat` pairs into coded samples.
//!
//! The parser keeps only the bytes of the currently incomplete box; completed
//! `moof`/`mdat` boxes are consumed immediately. Sample data is copied into
//! [`ParsedSample`]s, which the player moves into its track buffers.

use std::collections::HashMap;
use std::sync::Arc;

use super::boxes::{self, Reader};
use super::crypt::{self, CryptTable, Look, SampleInfo, TrackCrypt};
use super::moov::{self, Codec, Kind, Trex};
use crate::convert::Turn;
use crate::crypt::Crypt;

/// Samples accepted from the `moof`s of one append: hours of audio.
/// A `trun` states its count without spending bytes on each sample.
pub(crate) const MAX_SAMPLES: usize = 1 << 20;

/// Codec configuration of one fragment track (from the init segment).
#[derive(Clone, Debug)]
pub struct FragTrack {
    pub id: u32,
    pub kind: Kind,
    pub timescale: u32,
    pub codec: Option<Codec>,
    pub width: u32,
    pub height: u32,
    /// From the stored picture to the shown one.
    pub turn: Turn,
    pub trex: Trex,
    /// Its encryption (MP4).
    pub crypt: Option<Arc<TrackCrypt>>,
    /// Some of its samples are encrypted.
    pub encrypted: bool,
    /// First edit's `media_time` (ticks presentation starts at).
    pub edit_start: i64,
}

/// Tracks announced by an initialization segment (`moov`).
#[derive(Clone, Debug, Default)]
pub struct Init {
    pub tracks: Vec<FragTrack>,
    /// Seconds, when stated.
    pub duration: Option<f64>,
}

/// One coded frame.
#[derive(Clone, Debug, PartialEq)]
pub struct ParsedSample {
    pub track_id: u32,
    pub dts: f64,
    pub pts: f64,
    pub dur: f64,
    pub keyframe: bool,
    pub data: Vec<u8>,
    pub crypt: Option<Arc<Crypt>>,
    /// See [`Sample::alpha`](crate::track_buffer::Sample::alpha).
    pub alpha: Option<Vec<u8>>,
}

/// The result of feeding bytes to [`SegmentParser::append`].
#[derive(Clone, Debug, Default)]
pub struct Append {
    pub init: Option<Init>,
    pub samples: Vec<ParsedSample>,
    /// Initialization data for a key system: its type and the data.
    pub init_data: Vec<(&'static str, Vec<u8>)>,
}

#[derive(Clone, Copy, Debug)]
enum DataOffset {
    /// Relative to the start of the enclosing `moof` box.
    MoofRel(i64),
    /// Absolute byte offset in the appended byte stream.
    Absolute(u64),
    /// Right after the previous sequential sample in the `mdat`.
    Sequential,
}

#[derive(Clone, Copy, Debug)]
struct PendingSample {
    track_id: u32,
    dts: u64,
    cts: i64,
    dur: u32,
    keyframe: bool,
    size: u32,
    offset: DataOffset,
    /// Its place in the table of its run, if that has encrypted samples.
    crypt: Option<(u32, u32)>,
}

/// How the samples of a `traf` are encrypted.
struct Encrypted {
    table: CryptTable,
    /// Auxiliary data outside the `moof` counts from here.
    base: u64,
}

/// What a `moof` states.
#[derive(Default)]
struct Fragment {
    samples: Vec<PendingSample>,
    encrypted: Vec<Encrypted>,
    pssh: Vec<u8>,
}

/// Incremental parser state (one per `SourceBuffer`).
#[derive(Default)]
pub struct SegmentParser {
    pending: Vec<u8>,
    /// Absolute byte offset of `pending[0]` in the appended byte stream.
    stream_pos: u64,
    init: Option<Init>,
    pending_samples: Vec<PendingSample>,
    encrypted: Vec<Encrypted>,
    /// Absolute start of the `moof` that produced `pending_samples`.
    pending_moof_start: u64,
    /// Bytes of the current `mdat` that `pending_samples` had so far: all,
    /// and those of samples that state no offset.
    taken: usize,
    sequential: u64,
    next_dts: HashMap<u32, u64>,
}

impl SegmentParser {
    pub fn new() -> SegmentParser {
        SegmentParser::default()
    }

    pub fn init(&self) -> Option<&Init> {
        self.init.as_ref()
    }

    /// Whether the bytes so far end inside a media segment.
    pub fn in_segment(&self) -> bool {
        self.init.is_some() && !(self.pending.is_empty() && self.pending_samples.is_empty())
    }

    /// Number of buffered bytes of an incomplete box (diagnostics/tests).
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    /// `SourceBuffer.abort()`: discard the partial box and any unparsed
    /// `moof` data, keep the initialization segment.
    pub fn reset(&mut self) {
        self.pending.clear();
        self.pending_samples.clear();
        self.encrypted.clear();
        self.taken = 0;
        self.sequential = 0;
        self.stream_pos = 0;
        self.next_dts.clear();
    }

    /// Continue at another place of a file, whose bytes from `position` on
    /// come next.
    pub fn jump(&mut self, position: u64) {
        self.reset();
        self.stream_pos = position;
    }

    /// Drop the initialization segment (`SourceBuffer.changeType`).
    pub fn clear_init(&mut self) {
        self.init = None;
    }

    /// Feed bytes; returns the init segment (if this append completed one) and
    /// every sample whose data was completed.
    pub fn append(&mut self, bytes: &[u8]) -> Result<Append, String> {
        if bytes.is_empty() {
            return Ok(Append::default());
        }
        self.pending.extend_from_slice(bytes);
        let mut out = Append::default();
        let mut at = 0;
        let result = self.complete_boxes(&mut at, &mut out);
        // (Once per append: a segment may consist of eight-byte boxes.)
        crate::segment::consumed(&mut self.pending, at);
        self.stream_pos += at as u64;
        result.map(|()| out)
    }

    /// Parse the complete boxes of `pending` from `at` on, moving it behind
    /// each one.
    fn complete_boxes(&mut self, at: &mut usize, out: &mut Append) -> Result<(), String> {
        let mut samples_left = MAX_SAMPLES;
        let mut uniform_left = moov::MAX_UNIFORM_SAMPLES;
        while self.pending.len() - *at >= 8 {
            let pending = &self.pending[*at..];
            let header = boxes::read_header(pending, 0)
                .ok_or_else(|| "invalid box header in segment".to_owned())?;
            if header.size > boxes::MAX_BOX {
                return Err("segment box too large".to_owned());
            }
            let size = header.size as usize;
            // The samples of an `mdat` do not wait for its end.
            let complete = pending.len() >= size;
            if !complete && (&header.kind != b"mdat" || pending.len() < header.header) {
                break;
            }
            if !may_stand_alone(pending, &header.kind) {
                return Err("no box of a segment".to_owned());
            }
            let start_abs = self.stream_pos + *at as u64;
            match &header.kind {
                b"moov" => {
                    let movie = moov::parse_init(&pending[header.header..size], &mut uniform_left)?;
                    let tracks: Vec<FragTrack> = movie
                        .tracks
                        .iter()
                        .map(|t| {
                            let (width, height) = t.display_size();
                            FragTrack {
                                id: t.id,
                                kind: t.kind,
                                timescale: t.timescale.max(1),
                                codec: t.codec.clone(),
                                width,
                                height,
                                turn: t.turn,
                                trex: t.trex,
                                encrypted: t.crypt.as_ref().is_some_and(TrackCrypt::encrypted),
                                crypt: t.crypt.clone().map(Arc::new),
                                edit_start: t.edit_start,
                            }
                        })
                        .collect();
                    if !movie.pssh.is_empty() {
                        out.init_data.push(("cenc", movie.pssh));
                    }
                    let init = Init {
                        tracks,
                        duration: Some(movie.duration).filter(|&d| d > 0.0),
                    };
                    self.init = Some(init.clone());
                    out.init = Some(init);
                }
                b"moof" => {
                    let init = self
                        .init
                        .as_ref()
                        .ok_or_else(|| "moof without init segment".to_owned())?;
                    // (A million small ones weigh 80 MB: not twice.)
                    self.pending_samples = Vec::new();
                    let next_dts = &mut self.next_dts;
                    let fragment =
                        parse_moof(&pending[..size], start_abs, init, next_dts, samples_left)?;
                    samples_left -= fragment.samples.len();
                    if !fragment.pssh.is_empty() {
                        out.init_data.push(("cenc", fragment.pssh));
                    }
                    self.pending_moof_start = start_abs;
                    self.pending_samples = fragment.samples;
                    self.encrypted = fragment.encrypted;
                    self.taken = 0;
                    self.sequential = 0;
                }
                b"mdat" => {
                    let payload_abs = start_abs + header.header as u64;
                    let payload = &pending[header.header..size.min(pending.len())];
                    if let Some(init) = self.init.as_ref() {
                        resolve_mdat(
                            payload,
                            size - header.header,
                            payload_abs,
                            self.pending_moof_start,
                            (&mut self.pending_samples, &self.encrypted),
                            (&mut self.taken, &mut self.sequential),
                            init,
                            &mut out.samples,
                        )?;
                    }
                }
                _ => {}
            }
            if !complete {
                break;
            }
            self.taken = 0;
            self.sequential = 0;
            *at += size;
        }
        Ok(())
    }
}

/// When the samples of a `moof` box begin and end (seconds): the video's, if
/// it has any.
pub fn times(moof: &[u8], init: &Init) -> Option<(f64, f64)> {
    let fragment = parse_moof(moof, 0, init, &mut HashMap::new(), MAX_SAMPLES).ok()?;
    let samples = fragment.samples;
    let times = |kind: Kind| {
        let track = init.tracks.iter().find(|t| t.kind == kind)?;
        let mut samples = samples.iter().filter(|s| s.track_id == track.id);
        let first = samples.next()?;
        let end = |s: &PendingSample| presented(s, track.edit_start).saturating_add(s.dur.into());
        let last = samples.map(end).fold(end(first), i64::max);
        let seconds = |ticks: i64| ticks as f64 / f64::from(track.timescale);
        Some((seconds(presented(first, track.edit_start)), seconds(last)))
    };
    times(Kind::Video).or_else(|| times(Kind::Audio))
}

/// When the last sample of a `moof` box ends (seconds). `next`: where each
/// track goes on, for a `moof` that does not say.
pub fn end_time(moof: &[u8], init: &Init, next: &mut HashMap<u32, u64>) -> Option<f64> {
    let fragment = parse_moof(moof, 0, init, next, MAX_SAMPLES).ok()?;
    let ends = fragment.samples.iter().filter_map(|sample| {
        let track = init.tracks.iter().find(|t| t.id == sample.track_id)?;
        let ticks = presented(sample, track.edit_start).saturating_add(sample.dur.into());
        Some(ticks as f64 / f64::from(track.timescale))
    });
    ends.reduce(f64::max)
}

/// The offsets a `mfra` box (the index at the end of a file) has for the last
/// `moof` of each track: the first of them.
pub fn last_indexed(mfra: &[u8]) -> Option<u64> {
    let header = boxes::read_header(mfra, 0)?;
    let tables = boxes::children(mfra, header.header, mfra.len());
    let last = tables.filter_map(|(h, body)| {
        if &h.kind != b"tfra" {
            return None;
        }
        // Version, flags, track, the sizes of three numbers, a count.
        let wide = *body.first()? == 1;
        let sizes = *body.get(11)?;
        let count = u32::from_be_bytes(body.get(12..16)?.try_into().ok()?) as usize;
        let numbers = [sizes >> 4 & 3, sizes >> 2 & 3, sizes & 3];
        let rest: usize = numbers.iter().map(|&n| usize::from(n) + 1).sum();
        let one = rest + if wide { 16 } else { 8 };
        let entry = body.get(16 + count.checked_sub(1)?.checked_mul(one)?..)?;
        Some(if wide {
            u64::from_be_bytes(entry.get(8..16)?.try_into().ok()?)
        } else {
            u32::from_be_bytes(entry.get(4..8)?.try_into().ok()?).into()
        })
    });
    last.min()
}

/// Whether Chromium takes this box outside any other one from a stream. One
/// without a size would never end there. (BBC's player appends a hundred zeros
/// and goes on when they are refused.)
fn may_stand_alone(data: &[u8], kind: &[u8; 4]) -> bool {
    const KINDS: [&[u8; 4]; 17] = [
        b"ftyp", b"styp", b"bloc", b"emsg", b"free", b"mdat", b"meco", b"meta", b"mfra", b"moof",
        b"moov", b"pdin", b"prft", b"sidx", b"skip", b"ssix", b"uuid",
    ];
    !data.starts_with(&[0; 4]) && KINDS.contains(&kind)
}

/// Of a `sidx` box: when what it lists ends (seconds), and how many bytes
/// behind the box that is.
pub fn indexed_end(sidx: &[u8]) -> Option<(f64, u64)> {
    let header = boxes::read_header(sidx, 0)?;
    let mut r = boxes::Reader::new(sidx).at(header.header);
    let version = r.u8()?;
    r.skip(3 + 4)?;
    let timescale = r.u32().filter(|&t| t > 0)?;
    let (mut time, mut bytes) = match version {
        0 => (u64::from(r.u32()?), u64::from(r.u32()?)),
        _ => (r.u64()?, r.u64()?),
    };
    r.skip(2)?;
    for _ in 0..r.u16()? {
        // (The highest bit: another index is there.)
        bytes = bytes.checked_add(u64::from(r.u32()? & 0x7fff_ffff))?;
        time = time.checked_add(r.u32()?.into())?;
        r.skip(4)?;
    }
    Some((time as f64 / f64::from(timescale), bytes))
}

/// The decode time of `sample` in ticks, moved by the edit list. (Files can
/// state any 64-bit time.)
fn decoded(sample: &PendingSample, edit: i64) -> i64 {
    (sample.dts as i64).saturating_sub(edit)
}

/// The same for the presentation time.
fn presented(sample: &PendingSample, edit: i64) -> i64 {
    (sample.dts as i64)
        .saturating_add(sample.cts)
        .saturating_sub(edit)
}

/// `start`: where the `moof` is.
fn parse_moof(
    moof: &[u8],
    start: u64,
    init: &Init,
    next_dts: &mut HashMap<u32, u64>,
    limit: usize,
) -> Result<Fragment, String> {
    let header = boxes::read_header(moof, 0).ok_or("moof truncated")?;
    let payload = &moof[header.header..];
    let mut fragment = Fragment::default();
    let out = &mut fragment.samples;
    let mut shared = None;
    for (traf_header, traf) in boxes::children(payload, 0, payload.len()) {
        if &traf_header.kind == b"pssh" {
            fragment.pssh.extend(crypt::pssh_box(traf));
        }
        if &traf_header.kind != b"traf" {
            continue;
        }
        let mut track_id = 0u32;
        let mut defaults = Trex::default();
        let mut have_defaults = false;
        let mut base_data_offset: Option<u64> = None;
        let mut default_base_is_moof = false;
        let mut base_dts: Option<u64> = None;
        let mut truns: Vec<&[u8]> = Vec::new();
        let mut info = SampleInfo::default();

        for (h, body) in boxes::children(traf, 0, traf.len()) {
            match &h.kind {
                b"tfhd" => {
                    let mut r = Reader::new(body);
                    let flags = r.u32().ok_or("tfhd truncated")? & 0x00ff_ffff;
                    track_id = r.u32().ok_or("tfhd truncated")?;
                    let trex = init
                        .tracks
                        .iter()
                        .find(|t| t.id == track_id)
                        .map(|t| t.trex)
                        .unwrap_or_default();
                    defaults = trex;
                    if flags & 0x000001 != 0 {
                        base_data_offset = Some(r.u64().ok_or("tfhd truncated")?);
                    }
                    if flags & 0x000002 != 0 {
                        defaults.entry = r.u32().ok_or("tfhd truncated")?;
                    }
                    if flags & 0x000008 != 0 {
                        defaults.duration = r.u32().ok_or("tfhd truncated")?;
                    }
                    if flags & 0x000010 != 0 {
                        defaults.size = r.u32().ok_or("tfhd truncated")?;
                    }
                    if flags & 0x000020 != 0 {
                        defaults.flags = r.u32().ok_or("tfhd truncated")?;
                    }
                    default_base_is_moof = flags & 0x020000 != 0;
                    have_defaults = true;
                }
                b"tfdt" => {
                    let mut r = Reader::new(body);
                    let version = r.u8().ok_or("tfdt truncated")?;
                    r.skip(3).ok_or("tfdt truncated")?;
                    base_dts = Some(if version == 1 {
                        r.u64().ok_or("tfdt truncated")?
                    } else {
                        r.u32().ok_or("tfdt truncated")? as u64
                    });
                }
                b"trun" => truns.push(body),
                kind => info.read(kind, body)?,
            }
        }
        if !have_defaults || track_id == 0 {
            return Err("traf without tfhd".to_owned());
        }
        let mut dts = base_dts
            .or_else(|| next_dts.get(&track_id).copied())
            .unwrap_or(0);
        let mut running: i64 = 0;
        let first = out.len();
        let mut runs = Vec::with_capacity(truns.len());

        for body in truns {
            let mut r = Reader::new(body);
            let version = r.u8().ok_or("trun truncated")?;
            let flags = r.u24().ok_or("trun truncated")?;
            let count = r.u32().ok_or("trun truncated")?;
            if count as usize > limit - out.len() {
                return Err("too many samples in one append".to_owned());
            }
            runs.push((count, defaults.entry.max(1)));
            let mut data_offset: Option<i32> = None;
            if flags & 0x000001 != 0 {
                data_offset = Some(r.i32().ok_or("trun truncated")?);
            }
            let mut first_flags: Option<u32> = None;
            if flags & 0x000004 != 0 {
                first_flags = Some(r.u32().ok_or("trun truncated")?);
            }
            if let Some(off) = data_offset {
                running = off as i64;
            }
            for i in 0..count {
                let dur = if flags & 0x000100 != 0 {
                    r.u32().ok_or("trun truncated")?
                } else {
                    defaults.duration
                };
                let size = if flags & 0x000200 != 0 {
                    r.u32().ok_or("trun truncated")?
                } else {
                    defaults.size
                };
                let sample_flags = if flags & 0x000400 != 0 {
                    r.u32().ok_or("trun truncated")?
                } else if i == 0 {
                    first_flags.unwrap_or(defaults.flags)
                } else {
                    defaults.flags
                };
                let cts = if flags & 0x000800 != 0 {
                    if version == 1 {
                        r.i32().ok_or("trun truncated")? as i64
                    } else {
                        r.u32().ok_or("trun truncated")? as i64
                    }
                } else {
                    0
                };
                if size == 0 {
                    return Err("trun sample with size 0".to_owned());
                }
                let offset = match (data_offset, base_data_offset) {
                    (Some(_), Some(base)) if !default_base_is_moof => {
                        DataOffset::Absolute(base.wrapping_add_signed(running))
                    }
                    (Some(_), _) => DataOffset::MoofRel(running),
                    (None, Some(base)) => DataOffset::Absolute(base.wrapping_add_signed(running)),
                    (None, None) => DataOffset::Sequential,
                };
                let keyframe = sample_flags & 0x0001_0000 == 0;
                out.push(PendingSample {
                    track_id,
                    dts,
                    cts,
                    dur,
                    keyframe,
                    size,
                    offset,
                    crypt: None,
                });
                dts = dts.saturating_add(dur.into());
                running += size as i64;
            }
        }
        next_dts.insert(track_id, dts);
        let track = init.tracks.iter().find(|t| t.id == track_id);
        if let Some(track) = track.and_then(|t| t.crypt.as_ref())
            && let Some(mut table) = info.table(track, runs.into_iter())?
        {
            let base = base_data_offset.filter(|_| !default_base_is_moof);
            if base.is_none_or(|base| base == start) {
                table.within(moof, &mut shared);
            }
            let number = fragment.encrypted.len() as u32;
            for (i, sample) in out[first..].iter_mut().enumerate() {
                sample.crypt = Some((number, i as u32));
            }
            fragment.encrypted.push(Encrypted {
                table,
                base: base.unwrap_or(start),
            });
        }
    }
    Ok(fragment)
}

/// Hand out the `pending` samples whose bytes are in `payload`, the beginning
/// of an `mdat` with `size` bytes.
#[allow(clippy::too_many_arguments)]
fn resolve_mdat(
    payload: &[u8],
    size: usize,
    payload_abs: u64,
    moof_start: u64,
    (pending, encrypted): (&mut Vec<PendingSample>, &[Encrypted]),
    (taken, sequential): (&mut usize, &mut u64),
    init: &Init,
    out: &mut Vec<ParsedSample>,
) -> Result<(), String> {
    let mut done = 0;
    for &sample in pending.iter() {
        let abs = match sample.offset {
            DataOffset::MoofRel(rel) => {
                let abs = moof_start as i64 + rel;
                if abs < 0 {
                    return Err("negative sample offset".to_owned());
                }
                abs as u64
            }
            DataOffset::Absolute(abs) => abs,
            DataOffset::Sequential => payload_abs + *sequential,
        };
        if abs < payload_abs {
            return Err("sample data before mdat".to_owned());
        }
        let start = (abs - payload_abs) as usize;
        let end = start
            .checked_add(sample.size as usize)
            .ok_or("sample size overflow")?;
        if end > size {
            return Err("sample data outside mdat".to_owned());
        }
        let Some(data) = payload.get(start..end) else {
            break;
        };
        let crypt = match sample.crypt {
            Some((table, index)) => {
                let Encrypted { table, base } = &encrypted[table as usize];
                match table.look(index as usize)? {
                    Look::Clear => None,
                    Look::Known(crypt) => Some(Arc::new(crypt)),
                    Look::Aux {
                        protection,
                        at,
                        len,
                    } => {
                        let at = base
                            .checked_add(at)
                            .and_then(|at| at.checked_sub(payload_abs));
                        let from = at.ok_or("auxiliary data outside mdat")? as usize;
                        let to = from.checked_add(len).filter(|&to| to <= size);
                        let to = to.ok_or("auxiliary data outside mdat")?;
                        let Some(aux) = payload.get(from..to) else {
                            break;
                        };
                        Some(Arc::new(crypt::with_aux(protection, aux)?))
                    }
                }
            }
            None => None,
        };
        done += 1;
        if matches!(sample.offset, DataOffset::Sequential) {
            *sequential += u64::from(sample.size);
        }
        // Runs that read the same bytes again multiply a small segment.
        *taken += data.len();
        if *taken > size {
            return Err("overlapping sample data".to_owned());
        }

        let Some(track) = init.tracks.iter().find(|t| t.id == sample.track_id) else {
            continue;
        };
        let ts = track.timescale.max(1) as f64;
        // The init segment's edit list shifts presentation back by its
        // `media_time` (B-frame delay), like Chrome's MP4 parser.
        let edit = track.edit_start;
        out.push(ParsedSample {
            track_id: sample.track_id,
            dts: decoded(&sample, edit) as f64 / ts,
            pts: presented(&sample, edit) as f64 / ts,
            dur: sample.dur as f64 / ts,
            keyframe: sample.keyframe,
            data: data.to_vec(),
            crypt,
            alpha: None,
        });
    }
    pending.drain(..done);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Vec<u8> {
        std::fs::read(format!("{}/tests/data/{name}", env!("CARGO_MANIFEST_DIR"))).expect("fixture")
    }

    /// Chromium's answers for complete boxes, and for one still to come.
    #[test]
    fn what_is_no_box_of_a_stream_is_refused() {
        let takes = |size: u32, kind: &[u8; 4]| {
            let bytes = [&size.to_be_bytes()[..], kind, &[0; 8]].concat();
            SegmentParser::new().append(&bytes).is_ok()
        };
        for kind in [b"ftyp", b"free", b"mdat", b"sidx", b"uuid"] {
            assert!(takes(16, kind), "{kind:?}");
        }
        for kind in [b"abcd", b"trak", b"wide", b"pssh", b"mfro", b"\0\0\0\0"] {
            assert!(!takes(16, kind), "{kind:?}");
        }
        assert!(!takes(0, b"free"));
        assert!(!takes(0, b"mdat"));
        assert!(takes(500, b"abcd"));
        assert!(SegmentParser::new().append(&[0; 100]).is_err());
        assert!(SegmentParser::new().append(&[0; 7]).is_ok());
    }

    /// A page appended many segments at once: nothing of that room stays,
    /// and what came of the next box does.
    #[test]
    fn room_for_a_large_append_goes_with_it() {
        let one = fixture("tiny-frag-v.mp4");
        let mut bytes = one.repeat((1 << 20) / one.len() + 1);
        bytes.extend_from_slice(&one[..5]);
        let mut parser = SegmentParser::new();
        parser.append(&bytes).expect("append");
        assert_eq!(parser.pending, one[..5]);
        assert!(parser.pending.capacity() <= 64 << 10);
        let more = parser.append(&one[5..]).expect("the rest");
        assert!(!more.samples.is_empty());
    }

    #[test]
    fn fragmented_video_parses_in_any_slice_size() {
        let bytes = fixture("tiny-frag-v.mp4");
        let one = {
            let mut parser = SegmentParser::new();
            parser.append(&bytes).expect("one-shot append")
        };
        let mut whole = SegmentParser::new();
        let mut sliced = Append::default();
        for chunk in bytes.chunks(7) {
            let part = whole.append(chunk).expect("sliced append");
            sliced.samples.extend(part.samples);
            if part.init.is_some() {
                sliced.init = part.init;
            }
        }
        assert_eq!(one.samples.len(), sliced.samples.len());
        assert_eq!(one.samples, sliced.samples);
        assert!(one.init.is_some());
        let init = one.init.unwrap();
        let track = init
            .tracks
            .iter()
            .find(|t| t.kind == Kind::Video)
            .expect("video track");
        assert_eq!((track.width, track.height), (160, 90));
        assert!(matches!(track.codec, Some(Codec::Avc { .. })));
        assert!(!one.samples.is_empty());
        assert!(one.samples.iter().any(|s| s.keyframe));
        // 2 s at ~30 fps, within the fragment rounding.
        assert!(one.samples.len() >= 50, "{} samples", one.samples.len());
    }

    #[test]
    fn audio_fragments_parse() {
        let bytes = fixture("tiny-frag-a.mp4");
        let mut parser = SegmentParser::new();
        let out = parser.append(&bytes).expect("append");
        let init = out.init.expect("init");
        assert!(init.tracks.iter().any(|t| t.kind == Kind::Audio));
        assert!(out.samples.len() > 50, "{}", out.samples.len());
        assert!(out.samples.iter().all(|s| !s.data.is_empty()));
    }

    fn mp4_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = (payload.len() as u32 + 8).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(payload);
        out
    }

    /// `moof` with runs of `counts` samples of `size` bytes, each run
    /// starting at the front of the `mdat` of `data` bytes behind it.
    fn uniform_runs(track: u32, size: u32, counts: &[u32], data: usize) -> Vec<u8> {
        // Default size and default-base-is-moof.
        let tfhd = [0x02_0010u32, track, size].map(u32::to_be_bytes).concat();
        let moof_len = 8 + 8 + (8 + tfhd.len()) + counts.len() * 20;
        let mut traf = mp4_box(b"tfhd", &tfhd);
        for &count in counts {
            let trun = [1u32, count, moof_len as u32 + 8].map(u32::to_be_bytes);
            traf.extend(mp4_box(b"trun", &trun.concat()));
        }
        let mut out = mp4_box(b"moof", &mp4_box(b"traf", &traf));
        assert_eq!(out.len(), moof_len);
        out.extend(mp4_box(b"mdat", &vec![7; data]));
        out
    }

    /// A parser holding the init segment of the audio fixture, and its track.
    fn audio_parser() -> (SegmentParser, u32) {
        let mut parser = SegmentParser::new();
        let init = parser
            .append(&fixture("tiny-frag-a.mp4"))
            .expect("append")
            .init;
        (parser, init.expect("init").tracks[0].id)
    }

    /// Frames do not wait for the end of their `mdat`.
    #[test]
    fn samples_come_as_their_data_does() {
        let (mut parser, track) = audio_parser();
        let segment = uniform_runs(track, 4, &[3], 12);
        let (most, rest) = segment.split_at(segment.len() - 3);
        assert_eq!(parser.append(most).expect("append").samples.len(), 2);
        assert_eq!(parser.append(rest).expect("append").samples.len(), 1);
        assert_eq!(parser.append(&segment).expect("append").samples.len(), 3);
    }

    #[test]
    fn field_less_runs_are_limited() {
        let (mut parser, track) = audio_parser();
        let good = parser
            .append(&uniform_runs(track, 4, &[3], 12))
            .expect("append");
        assert_eq!(good.samples.len(), 3);
        assert!(
            parser
                .append(&uniform_runs(track, 4, &[u32::MAX], 12))
                .is_err()
        );

        // Each run alone is within the limit.
        let (mut parser, track) = audio_parser();
        let half = MAX_SAMPLES as u32 / 2 + 1;
        assert!(
            parser
                .append(&uniform_runs(track, 4, &[half, half], 12))
                .is_err()
        );
    }

    #[test]
    fn runs_cannot_read_the_same_data_twice() {
        let (mut parser, track) = audio_parser();
        assert!(parser.append(&uniform_runs(track, 4, &[3, 3], 12)).is_err());
    }

    #[test]
    fn segments_of_tiny_boxes_are_walked_once() {
        let left = boxes::finishes(|| {
            let mut parser = SegmentParser::new();
            parser
                .append(&mp4_box(b"free", &[]).repeat(1 << 21))
                .expect("append");
            parser.pending_len()
        });
        assert_eq!(left, 0);
    }

    #[test]
    fn samples_of_one_append_are_limited_over_its_fragments() {
        // Each `moof` states its samples in 100 bytes and has no data.
        let (mut parser, track) = audio_parser();
        let mut moof = uniform_runs(track, 4, &[MAX_SAMPLES as u32 / 2 + 1], 0);
        moof.truncate(moof.len() - 8);
        assert!(parser.append(&moof).is_ok());
        assert!(parser.append(&moof.repeat(2)).is_err());
    }
}
