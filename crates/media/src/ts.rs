//! MPEG transport streams (ISO/IEC 13818-1) as a Media Source byte stream:
//! the first program's H.264, AAC (ADTS) and MP3 streams.

use std::collections::{HashMap, VecDeque};

use crate::audio::mpeg::{Found, HEADER, Header, find};
use crate::convert::Turn;
use crate::mp4::fragment::{Append, FragTrack, Init, MAX_SAMPLES, ParsedSample};
use crate::mp4::sps::parse_sps;
use crate::mp4::{Codec, Kind};

const PACKET: usize = 188;
/// Ticks per second of the timestamps.
const CLOCK: f64 = 90_000.0;
/// Timestamps start over after this many ticks.
const WRAP: i64 = 1 << 33;
/// Bytes of one elementary stream that may wait for their end.
const WAITING: usize = 16 << 20;
/// Bytes of samples that wait until every stream has begun.
const MAX_EARLY: usize = 32 << 20;
const VIDEO_ID: u32 = 1;
const AUDIO_ID: u32 = 2;

/// A table section or a PES packet that is being put together.
#[derive(Default)]
struct Gather {
    data: Vec<u8>,
    /// Its start was seen.
    open: bool,
    counter: Option<u8>,
}

/// Timestamps without their wraps.
#[derive(Default)]
struct Clock {
    last: Option<i64>,
}

impl Clock {
    fn time(&mut self, ticks: i64) -> i64 {
        let time = self.last.map_or(ticks, |last| {
            ticks + (last - ticks + WRAP / 2).div_euclid(WRAP) * WRAP
        });
        self.last = Some(time);
        time
    }
}

/// A picture whose end was not seen yet.
struct Picture {
    dts: i64,
    pts: i64,
    key: bool,
    /// NAL units with lengths of four bytes in front.
    data: Vec<u8>,
}

#[derive(Default)]
struct Video {
    pid: u16,
    sps: Vec<u8>,
    pps: Vec<Vec<u8>>,
    /// The parameter sets the last [`Init`] had.
    told: Option<(Vec<u8>, Vec<Vec<u8>>)>,
    held: Option<Picture>,
    /// Ticks between the last two pictures.
    step: i64,
}

#[derive(Default)]
struct Audio {
    pid: u16,
    data: Vec<u8>,
    /// Where in `data` the bytes with a timestamp begin.
    marks: VecDeque<(usize, i64)>,
    /// Ticks of the next frame.
    next: Option<f64>,
    like: Option<Header>,
}

/// The incremental demuxer of one `SourceBuffer`.
pub struct StreamParser {
    /// What the `codecs` of its type name; other streams are passed over.
    wants: (bool, bool),
    pending: Vec<u8>,
    gathers: HashMap<u16, Gather>,
    program: Option<u16>,
    clock: Clock,
    video: Option<Video>,
    audio: Option<Audio>,
    init: Option<Init>,
    /// Samples from before the tracks were known, and their bytes.
    early: Vec<ParsedSample>,
    early_bytes: usize,
}

impl StreamParser {
    pub fn new(video: bool, audio: bool) -> StreamParser {
        StreamParser {
            wants: (video, audio),
            pending: Vec::new(),
            gathers: HashMap::new(),
            program: None,
            clock: Clock::default(),
            video: None,
            audio: None,
            init: None,
            early: Vec::new(),
            early_bytes: 0,
        }
    }

    pub fn wants(&self) -> (bool, bool) {
        self.wants
    }

    pub fn init(&self) -> Option<&Init> {
        self.init.as_ref()
    }

    /// Forget what is not finished; the tracks stay.
    pub fn reset(&mut self) {
        self.pending.clear();
        self.gathers.clear();
        self.early.clear();
        self.early_bytes = 0;
        self.clock = Clock::default();
        if let Some(video) = &mut self.video {
            video.held = None;
        }
        if let Some(audio) = &mut self.audio {
            audio.data.clear();
            audio.marks.clear();
            audio.next = None;
        }
    }

    pub fn clear_init(&mut self) {
        *self = StreamParser::new(self.wants.0, self.wants.1);
    }

    pub fn append(&mut self, bytes: &[u8]) -> Result<Append, String> {
        let mut out = Append::default();
        let mut data = std::mem::take(&mut self.pending);
        data.extend_from_slice(bytes);
        let mut at = 0;
        while data.len() - at >= PACKET {
            if data[at] != 0x47 {
                // To the next byte that may begin a packet.
                let skip = data[at..].iter().position(|&b| b == 0x47);
                at += skip.unwrap_or(data.len() - at);
                continue;
            }
            self.packet(&data[at..at + PACKET], &mut out)?;
            at += PACKET;
        }
        crate::segment::consumed(&mut data, at);
        self.pending = data;
        self.announce(&mut out)?;
        Ok(out)
    }

    /// Nothing follows: what waited for its successor is complete.
    pub fn finish(&mut self) -> Result<Append, String> {
        let mut out = Append::default();
        let mut pids: Vec<u16> = self.gathers.keys().copied().collect();
        pids.sort_unstable();
        for pid in pids {
            self.complete(pid, &mut out)?;
        }
        if let Some(video) = &mut self.video
            && let Some(picture) = video.held.take()
        {
            let step = if video.step > 0 { video.step } else { 3_600 };
            out.samples.push(sample(picture, step));
        }
        if let Some(audio) = &mut self.audio {
            audio.frames(true, &mut out);
        }
        self.announce(&mut out)?;
        Ok(out)
    }

    fn packet(&mut self, packet: &[u8], out: &mut Append) -> Result<(), String> {
        let start = packet[1] & 0x40 != 0;
        let pid = u16::from(packet[1] & 0x1F) << 8 | u16::from(packet[2]);
        let (field, payload, counter) =
            (packet[3] & 0x20 != 0, packet[3] & 0x10 != 0, packet[3] & 15);
        let table = pid == 0 || self.program == Some(pid);
        let stream = self.video.as_ref().is_some_and(|v| v.pid == pid)
            || self.audio.as_ref().is_some_and(|a| a.pid == pid);
        // (Damaged packets go, and so do those nobody asked for.)
        if packet[1] & 0x80 != 0 || !payload || !(table || stream) {
            return Ok(());
        }
        if packet[3] & 0xC0 != 0 {
            return Err("the stream is encrypted".to_owned());
        }
        let from = if field { 5 + usize::from(packet[4]) } else { 4 };
        let Some(body) = packet.get(from..) else {
            return Ok(());
        };
        if start && stream {
            self.complete(pid, out)?;
        }
        let gather = self.gathers.entry(pid).or_default();
        // (A packet may be sent twice.)
        let again = gather.counter.replace(counter) == Some(counter) && !field;
        if again && !start {
            return Ok(());
        }
        if table {
            return self.table(pid, start, body, out);
        }
        if start {
            gather.data.clear();
            gather.open = true;
        }
        if gather.open {
            if gather.data.len() + body.len() > WAITING {
                return Err("a packet without an end".to_owned());
            }
            gather.data.extend_from_slice(body);
            // Sound says how long its packets are.
            let whole = match gather.data[..] {
                [_, _, _, _, a, b, ..] => usize::from(u16::from_be_bytes([a, b])),
                _ => 0,
            };
            if whole > 0 && gather.data.len() >= whole + 6 {
                self.complete(pid, out)?;
            }
        }
        Ok(())
    }

    /// The program association (`pid` 0) and the program's map.
    fn table(
        &mut self,
        pid: u16,
        start: bool,
        body: &[u8],
        out: &mut Append,
    ) -> Result<(), String> {
        let gather = self.gathers.entry(pid).or_default();
        if start {
            let Some(body) = body
                .first()
                .and_then(|&skip| body.get(1 + usize::from(skip)..))
            else {
                return Ok(());
            };
            gather.data = body.to_vec();
            gather.open = true;
        } else if gather.open {
            gather.data.extend_from_slice(body);
        }
        let &[id, high, low, ..] = &gather.data[..] else {
            return Ok(());
        };
        let len = 3 + (usize::from(high & 15) << 8 | usize::from(low));
        if gather.data.len() < len {
            return Ok(());
        }
        gather.open = false;
        if len < 12 {
            gather.data.clear();
            return Ok(());
        }
        // (Without the checksum.)
        let section = std::mem::take(&mut gather.data);
        let section = &section[8..len - 4];
        if pid == 0 {
            if id == 0 {
                let programs = section.as_chunks::<4>().0.iter();
                let mut programs = programs.filter(|entry| entry[..2] != [0, 0]);
                self.program = programs.next().map(|entry| pid_of(entry[2], entry[3]));
                self.tidy();
            }
            return Ok(());
        }
        if id != 2 {
            return Ok(());
        }
        let (mut video, mut audio) = (None, None);
        let mut at = 4 + section.get(2..4).map_or(0, length_of);
        while let Some(&[kind, a, b, c, d]) = section.get(at..).and_then(|s| s.first_chunk::<5>()) {
            let pid = pid_of(a, b);
            match kind {
                0x1B if self.wants.0 && video.is_none() => video = Some(pid),
                0x03 | 0x04 | 0x0F if self.wants.1 && audio.is_none() => audio = Some(pid),
                _ => {}
            }
            at += 5 + length_of(&[c, d]);
        }
        if (video.is_some(), audio.is_some()) != self.wants {
            return Err("a stream the type names is missing".to_owned());
        }
        if self.video.as_ref().map(|v| v.pid) != video {
            self.flush_video(out);
            self.video = video.map(|pid| Video {
                pid,
                ..Video::default()
            });
        }
        if self.audio.as_ref().map(|a| a.pid) != audio {
            self.audio = audio.map(|pid| Audio {
                pid,
                ..Audio::default()
            });
        }
        self.tidy();
        Ok(())
    }

    /// Forget what was gathered for streams that are no longer read.
    fn tidy(&mut self) {
        let read = [
            Some(0),
            self.program,
            self.video.as_ref().map(|v| v.pid),
            self.audio.as_ref().map(|a| a.pid),
        ];
        self.gathers.retain(|pid, _| read.contains(&Some(*pid)));
    }

    fn flush_video(&mut self, out: &mut Append) {
        if let Some(video) = &mut self.video
            && let Some(picture) = video.held.take()
        {
            out.samples.push(sample(picture, video.step.max(1)));
        }
    }

    /// The PES packet of `pid` is whole.
    fn complete(&mut self, pid: u16, out: &mut Append) -> Result<(), String> {
        let Some(gather) = self.gathers.get_mut(&pid).filter(|g| g.open) else {
            return Ok(());
        };
        if pid == 0 || self.program == Some(pid) {
            return Ok(());
        }
        gather.open = false;
        let packet = std::mem::take(&mut gather.data);
        let Some((pts, dts, from)) = pes_header(&packet) else {
            return Ok(());
        };
        let times = pts.map(|pts| {
            let dts = self.clock.time(dts.unwrap_or(pts));
            // (Shown at or after its decoding, across a wrap too.)
            let ahead = (pts - dts).rem_euclid(WRAP);
            let ahead = if ahead > WRAP / 2 {
                ahead - WRAP
            } else {
                ahead
            };
            (dts, dts + ahead)
        });
        let body = &packet[from..];
        if let Some(video) = self.video.as_mut().filter(|v| v.pid == pid) {
            video.take(body, times, out);
        } else if let Some(audio) = self.audio.as_mut().filter(|a| a.pid == pid) {
            if let Some((_, pts)) = times {
                audio.marks.push_back((audio.data.len(), pts));
            }
            audio.data.extend_from_slice(body);
            audio.frames(false, out);
            if audio.data.len() > WAITING {
                return Err("no audio frames in the stream".to_owned());
            }
        }
        if out.samples.len() > MAX_SAMPLES {
            return Err("too many samples in one append".to_owned());
        }
        Ok(())
    }

    /// Say which tracks there are once all are known, and again when one
    /// changed. Samples wait for that.
    fn announce(&mut self, out: &mut Append) -> Result<(), String> {
        let video = self.video.as_mut();
        let sets = video.filter(|v| !v.sps.is_empty() && !v.pps.is_empty());
        let mut tracks = Vec::new();
        if let Some(video) = sets
            && let Some(info) = parse_sps(&video.sps)
        {
            video.told = Some((video.sps.clone(), video.pps.clone()));
            let codec = Codec::Avc {
                sps: vec![video.sps.clone()],
                pps: video.pps.clone(),
                nal_len: 4,
            };
            tracks.push(track(
                VIDEO_ID,
                Kind::Video,
                codec,
                (info.width, info.height),
            ));
        }
        if let Some(header) = self.audio.as_ref().and_then(|a| a.like) {
            tracks.push(track(AUDIO_ID, Kind::Audio, header.codec(), (0, 0)));
        }
        let all = tracks.len() == usize::from(self.wants.0) + usize::from(self.wants.1);
        if all {
            let same = self.init.as_ref().is_some_and(|init| {
                let codecs = init.tracks.iter().map(|t| &t.codec);
                codecs.eq(tracks.iter().map(|t| &t.codec))
            });
            if !same {
                let init = Init {
                    tracks,
                    duration: None,
                };
                self.init = Some(init.clone());
                out.init = Some(init);
            }
        }
        if self.init.is_none() {
            self.early_bytes += out.samples.iter().map(|s| s.data.len()).sum::<usize>();
            self.early.append(&mut out.samples);
            if self.early.len() > MAX_SAMPLES || self.early_bytes > MAX_EARLY {
                return Err("a stream the type names does not begin".to_owned());
            }
        } else if !self.early.is_empty() {
            let late = std::mem::take(&mut out.samples);
            out.samples = std::mem::take(&mut self.early);
            self.early_bytes = 0;
            out.samples.extend(late);
        }
        Ok(())
    }
}

impl Video {
    /// The pictures in `body`, whose first one is shown at `times`.
    fn take(&mut self, body: &[u8], times: Option<(i64, i64)>, out: &mut Append) {
        let mut times = times;
        let mut parts: Vec<&[u8]> = Vec::new();
        // Whether the current picture has a slice already.
        let mut sliced = false;
        for unit in nal_units(body) {
            let kind = unit[0] & 31;
            let begins = match kind {
                // (The first macroblock's number is 0.)
                1 | 5 => sliced && unit.get(1).is_some_and(|b| b & 0x80 != 0),
                6..=9 => sliced,
                _ => false,
            };
            if begins {
                if out.samples.len() > MAX_SAMPLES {
                    return;
                }
                self.picture(&parts, times.take(), out);
                parts.clear();
                sliced = false;
            }
            match kind {
                7 => {
                    if self.sps != unit {
                        self.sps = unit.to_vec();
                        self.pps.clear();
                    }
                }
                8 => {
                    if !self.pps.iter().any(|pps| pps == unit) {
                        // (Another one of the same number replaces it.)
                        let number = |pps: &[u8]| pps.get(1).map(|b| b.leading_zeros());
                        self.pps.retain(|pps| number(pps) != number(unit));
                        self.pps.push(unit.to_vec());
                    }
                }
                // Delimiters and filler.
                9 | 12 => {}
                _ => {
                    sliced |= matches!(kind, 1 | 5);
                    parts.push(unit);
                }
            }
        }
        self.picture(&parts, times, out);
    }

    fn picture(&mut self, parts: &[&[u8]], times: Option<(i64, i64)>, out: &mut Append) {
        if parts.is_empty() {
            return;
        }
        let key = parts.iter().any(|unit| unit[0] & 31 == 5);
        let fresh = parts.iter().any(|unit| {
            matches!(unit[0] & 31, 1 | 5) && unit.get(1).is_some_and(|b| b & 0x80 != 0)
        });
        let (dts, pts) = match (times, &mut self.held) {
            (Some(times), _) => times,
            // The rest of the picture before.
            (None, Some(held)) if !fresh => {
                add_units(&mut held.data, parts);
                return;
            }
            (None, Some(held)) => {
                let step = self.step.max(1);
                (held.dts + step, held.pts + step)
            }
            (None, None) => return,
        };
        if let Some(held) = self.held.take() {
            let step = dts - held.dts;
            // (Behind a gap the picture stays as long as the ones before.)
            if step > 0 && (self.step == 0 || step <= 10 * self.step) {
                self.step = step;
            }
            out.samples.push(sample(held, self.step.max(1)));
        }
        let mut data = Vec::with_capacity(parts.iter().map(|unit| unit.len() + 4).sum());
        add_units(&mut data, parts);
        self.held = Some(Picture {
            dts,
            pts,
            key,
            data,
        });
    }
}

impl Audio {
    /// The whole frames at hand; `last`: no bytes follow.
    fn frames(&mut self, last: bool, out: &mut Append) {
        let mut at = 0;
        while out.samples.len() <= MAX_SAMPLES {
            let data = &self.data[at..];
            let (skip, header) = match find(data, self.like.as_ref(), last) {
                Found::Frame(skip, header) => (skip, header),
                Found::More(skip) => {
                    // (What may begin a frame stays.)
                    at += skip.min(data.len().saturating_sub(HEADER));
                    break;
                }
            };
            at += skip;
            // A timestamp is the first frame's that begins behind it.
            while let Some(&(from, ticks)) = self.marks.front().filter(|m| m.0 <= at) {
                let _ = from;
                self.next = Some(ticks as f64);
                self.marks.pop_front();
            }
            let frame = &self.data[at..at + header.len];
            at += header.len;
            self.like = Some(header);
            let Some(start) = self.next else {
                continue;
            };
            let dur = f64::from(header.frames) / f64::from(header.rate);
            self.next = Some(start + dur * CLOCK);
            out.samples.push(ParsedSample {
                track_id: AUDIO_ID,
                dts: start / CLOCK,
                pts: start / CLOCK,
                dur,
                keyframe: true,
                data: frame[header.skip..].to_vec(),
                crypt: None,
                alpha: None,
            });
        }
        self.data.drain(..at);
        for mark in &mut self.marks {
            mark.0 = mark.0.saturating_sub(at);
        }
    }
}

fn track(id: u32, kind: Kind, codec: Codec, (width, height): (u32, u32)) -> FragTrack {
    FragTrack {
        id,
        kind,
        timescale: CLOCK as u32,
        codec: Some(codec),
        width,
        height,
        turn: Turn::default(),
        trex: Default::default(),
        crypt: None,
        encrypted: false,
        edit_start: 0,
    }
}

fn sample(picture: Picture, step: i64) -> ParsedSample {
    ParsedSample {
        track_id: VIDEO_ID,
        dts: picture.dts as f64 / CLOCK,
        pts: picture.pts as f64 / CLOCK,
        dur: step as f64 / CLOCK,
        keyframe: picture.key,
        data: picture.data,
        crypt: None,
        alpha: None,
    }
}

fn add_units(data: &mut Vec<u8>, units: &[&[u8]]) {
    for unit in units {
        data.extend_from_slice(&(unit.len() as u32).to_be_bytes());
        data.extend_from_slice(unit);
    }
}

fn pid_of(high: u8, low: u8) -> u16 {
    u16::from(high & 0x1F) << 8 | u16::from(low)
}

fn length_of(bytes: &[u8]) -> usize {
    usize::from(bytes[0] & 15) << 8 | usize::from(bytes[1])
}

/// Of a PES packet: when it is shown and decoded, and where its data begins.
fn pes_header(packet: &[u8]) -> Option<(Option<i64>, Option<i64>, usize)> {
    let &[0, 0, 1, _, _, _, _, flags, extra, ..] = packet else {
        return None;
    };
    let from = 9 + usize::from(extra);
    let header = packet.get(9..from)?;
    let time = |bytes: Option<&[u8]>| {
        let &[a, b, c, d, e] = bytes?.first_chunk::<5>()?;
        let [a, b, c, d, e] = [a, b, c, d, e].map(i64::from);
        Some((a >> 1 & 7) << 30 | b << 22 | (c >> 1) << 15 | d << 7 | e >> 1)
    };
    let pts = if flags & 0x80 != 0 {
        time(header.get(..5))
    } else {
        None
    };
    let dts = if flags & 0xC0 == 0xC0 {
        time(header.get(5..10))
    } else {
        None
    };
    Some((pts, dts, from))
}

/// What is between the start codes, without the zeros behind it.
fn nal_units(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    let code = |data: &[u8]| data.windows(3).position(|w| w == [0, 0, 1]);
    let mut rest = code(data).map(|at| &data[at + 3..]);
    std::iter::from_fn(move || {
        let data = rest?;
        let end = code(data);
        rest = end.map(|at| &data[at + 3..]);
        Some(&data[..end.unwrap_or(data.len())])
    })
    .map(|unit| {
        let len = unit.iter().rposition(|&b| b != 0).map_or(0, |at| at + 1);
        &unit[..len]
    })
    .filter(|unit| !unit.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Vec<u8> {
        std::fs::read(format!("{}/tests/data/{name}", env!("CARGO_MANIFEST_DIR"))).expect("fixture")
    }

    /// Start and end of a track, to a tenth of a millisecond.
    fn span(samples: &[ParsedSample], id: u32) -> (f64, f64) {
        let of = || samples.iter().filter(move |s| s.track_id == id);
        let start = of().map(|s| s.pts).fold(f64::MAX, f64::min);
        let end = of().map(|s| s.pts + s.dur).fold(0.0, f64::max);
        ((start * 1e4).round() / 1e4, (end * 1e4).round() / 1e4)
    }

    fn whole(parser: &mut StreamParser, data: &[u8], step: usize) -> Append {
        let mut all = Append::default();
        for part in data.chunks(step) {
            let out = parser.append(part).expect("append");
            all.init = out.init.or(all.init);
            all.samples.extend(out.samples);
        }
        all.samples.extend(parser.finish().expect("finish").samples);
        all
    }

    /// The times are Chrome's (`buffered` after `endOfStream`: 1.48 to
    /// 3.4853, where picture and sound both are).
    #[test]
    fn pictures_and_sound_come_with_their_times() {
        let data = fixture("tiny.ts");
        let out = whole(&mut StreamParser::new(true, true), &data, data.len());
        let init = out.init.as_ref().expect("init");
        let sizes: Vec<_> = init
            .tracks
            .iter()
            .map(|t| (t.kind, t.width, t.height))
            .collect();
        assert_eq!(sizes, [(Kind::Video, 160, 96), (Kind::Audio, 0, 0)]);
        let pictures: Vec<_> = out
            .samples
            .iter()
            .filter(|s| s.track_id == VIDEO_ID)
            .collect();
        assert_eq!(pictures.len(), 50);
        assert_eq!(pictures.iter().filter(|s| s.keyframe).count(), 2);
        assert!(pictures.windows(2).all(|w| w[0].dts < w[1].dts));
        assert_eq!(span(&out.samples, VIDEO_ID), (1.48, 3.48));
        assert_eq!(span(&out.samples, AUDIO_ID).1, 3.4853);
        // However the bytes arrive.
        for step in [1, 187, 1000] {
            let parts = whole(&mut StreamParser::new(true, true), &data, step);
            assert_eq!(parts.samples.len(), out.samples.len(), "{step}");
            for id in [VIDEO_ID, AUDIO_ID] {
                let of = |a: &Append| -> Vec<_> {
                    let own = a.samples.iter().filter(|s| s.track_id == id);
                    own.cloned().collect()
                };
                assert!(of(&parts) == of(&out), "{step}");
            }
        }
    }

    #[test]
    fn streams_the_type_does_not_name_are_passed_over() {
        let data = fixture("tiny.ts");
        let out = whole(&mut StreamParser::new(true, false), &data, data.len());
        assert_eq!(out.init.expect("init").tracks.len(), 1);
        assert!(out.samples.iter().all(|s| s.track_id == VIDEO_ID));
        // One that is missing is an error, other bytes only bring nothing.
        assert!(
            StreamParser::new(true, true)
                .append(&fixture("tiny-video.ts"))
                .is_err()
        );
        let out = StreamParser::new(true, true)
            .append(&[7; 20_000])
            .expect("append");
        assert!(out.init.is_none() && out.samples.is_empty());
    }

    /// Packets of `pid` with `data`, the last one filled up.
    fn packets(pid: u16, counter: &mut u8, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        for (i, part) in data.chunks(184).enumerate() {
            let start = if i == 0 { 0x40 } else { 0 };
            let [high, low] = pid.to_be_bytes();
            out.extend([0x47, start | high, low]);
            let fill = 184 - part.len();
            out.push(if fill > 0 { 0x30 } else { 0x10 } | *counter);
            *counter = (*counter + 1) & 15;
            if fill > 0 {
                out.push(fill as u8 - 1);
                out.extend((1..fill).map(|i| if i == 1 { 0 } else { 0xFF }));
            }
            out.extend_from_slice(part);
        }
        out
    }

    /// A table section behind its pointer; nobody looks at the checksum.
    fn section(id: u8, body: &[u8]) -> Vec<u8> {
        let len = body.len() as u8 + 9;
        let mut out = vec![0, id, 0xB0, len, 0, 1, 0xC1, 0, 0];
        out.extend_from_slice(body);
        out.extend([0; 4]);
        out
    }

    /// The tables of a program with H.264 and AAC in these streams.
    fn program(counters: &mut [u8; 2], video: u16, audio: u16) -> Vec<u8> {
        let pid = |pid: u16| [0xE0 | (pid >> 8) as u8, pid as u8];
        let (v, a) = (pid(video), pid(audio));
        let map = [
            &v[..],
            &[0xF0, 0, 0x1B],
            &v,
            &[0xF0, 0, 0x0F],
            &a,
            &[0xF0, 0],
        ]
        .concat();
        let mut out = packets(0, &mut counters[0], &section(0, &[0, 1, 0xE1, 0]));
        out.extend(packets(0x100, &mut counters[1], &section(2, &map)));
        out
    }

    #[test]
    fn a_table_too_short_does_not_grow() {
        let mut parser = StreamParser::new(true, true);
        let mut counter = 0;
        let mut data = vec![0, 0, 0xB0, 5];
        data.resize(184 * 200, 0);
        parser
            .append(&packets(0, &mut counter, &data))
            .expect("append");
        let held: usize = parser.gathers.values().map(|g| g.data.len()).sum();
        assert!(held <= 4096 + 184, "{held}");
    }

    #[test]
    fn streams_of_earlier_programs_go() {
        let mut parser = StreamParser::new(true, true);
        let mut counters = [0; 2];
        for i in 0..50 {
            let (video, audio) = (0x200 + 2 * i, 0x201 + 2 * i);
            let mut data = program(&mut counters, video, audio);
            data.extend(packets(
                video,
                &mut 0,
                &[&[0, 0, 1, 0xE0, 0, 0][..], &[1; 900]].concat(),
            ));
            parser.append(&data).expect("append");
        }
        assert!(parser.gathers.len() <= 4, "{}", parser.gathers.len());
    }

    /// Five bytes make a picture.
    #[test]
    fn pictures_of_one_append_are_limited() {
        let mut parser = StreamParser::new(true, true);
        let mut data = program(&mut [0; 2], 0x101, 0x102);
        let mut counter = 0;
        for _ in 0..2 {
            let mut packet = vec![0, 0, 1, 0xE0, 0, 0, 0x80, 0x80, 5, 0x21, 0, 1, 0, 1];
            packet.extend([0, 0, 1, 0x41, 0x80].repeat(600_000));
            data.extend(packets(0x101, &mut counter, &packet));
        }
        data.extend(packets(0x101, &mut counter, &[0, 0, 1, 0xE0, 0, 0]));
        assert!(parser.append(&data).is_err());
    }

    #[test]
    fn times_go_on_when_the_clock_starts_over() {
        let mut clock = Clock::default();
        let near = WRAP - 10;
        assert_eq!(clock.time(near), near);
        assert_eq!(clock.time(20), WRAP + 20);
        assert_eq!(clock.time(near), near);
        assert_eq!(Clock::default().time(5), 5);
    }
}
