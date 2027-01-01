//! Container-agnostic MSE segment parser: MP4 boxes, WebM EBML clusters,
//! transport streams or bare MP3 and ADTS frames, and where their samples go on the timeline of
//! the presentation.

use crate::audio::mpeg::{self, Format};
use crate::mp4::Kind;
use crate::mp4::fragment::{Append, Init, ParsedSample};

/// The first `done` bytes of what a parser waits with are read. (A page may
/// append ten megabytes at once: the room for them goes, too.)
pub(crate) fn consumed(pending: &mut Vec<u8>, done: usize) {
    const ROOM: usize = 64 << 10;
    pending.drain(..done);
    if pending.capacity() > ROOM && pending.len() < pending.capacity() / 4 {
        pending.shrink_to(ROOM);
    }
}

/// Which demuxer backs a `SourceBuffer`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Container {
    Mp4,
    Webm,
    /// A transport stream; whether its pictures and its sound are wanted.
    Ts {
        video: bool,
        audio: bool,
    },
    /// Frames without timestamps.
    Mpeg(Format),
}

enum Inner {
    Mp4(crate::mp4::SegmentParser),
    Webm(crate::webm::SegmentParser),
    Ts(Box<crate::ts::StreamParser>),
    Mpeg(mpeg::StreamParser),
}

impl Inner {
    fn new(container: Container) -> Inner {
        match container {
            Container::Mp4 => Inner::Mp4(crate::mp4::SegmentParser::new()),
            Container::Webm => Inner::Webm(crate::webm::SegmentParser::new()),
            Container::Ts { video, audio } => {
                Inner::Ts(Box::new(crate::ts::StreamParser::new(video, audio)))
            }
            Container::Mpeg(format) => Inner::Mpeg(mpeg::StreamParser::new(format)),
        }
    }
}

/// Incremental segment parser for one `SourceBuffer`.
pub struct SegmentParser {
    inner: Inner,
    timeline: Timeline,
}

impl SegmentParser {
    pub fn new(container: Container) -> SegmentParser {
        let mut parser = SegmentParser {
            inner: Inner::new(container),
            timeline: Timeline::default(),
        };
        parser.set_generated();
        parser
    }

    pub fn container(&self) -> Container {
        match &self.inner {
            Inner::Mp4(_) => Container::Mp4,
            Inner::Webm(_) => Container::Webm,
            Inner::Ts(parser) => {
                let (video, audio) = parser.wants();
                Container::Ts { video, audio }
            }
            Inner::Mpeg(parser) => Container::Mpeg(parser.format()),
        }
    }

    /// Continue with the initialization segment of another type
    /// (`SourceBuffer.changeType`).
    pub fn switch(&mut self, container: Container) {
        self.reset();
        if self.container() != container {
            self.inner = Inner::new(container);
            self.set_generated();
        }
        self.clear_init();
    }

    fn set_generated(&mut self) {
        self.timeline.generated = matches!(self.inner, Inner::Mpeg(_));
        if self.timeline.generated {
            self.set_sequence(true);
        }
    }

    pub fn init(&self) -> Option<&Init> {
        match &self.inner {
            Inner::Mp4(parser) => parser.init(),
            Inner::Webm(parser) => parser.init(),
            Inner::Ts(parser) => parser.init(),
            Inner::Mpeg(parser) => parser.init(),
        }
    }

    /// Whether the bytes so far end inside a media segment.
    pub fn in_segment(&self) -> bool {
        match &self.inner {
            Inner::Mp4(parser) => parser.in_segment(),
            Inner::Webm(parser) => parser.in_segment(),
            Inner::Ts(_) | Inner::Mpeg(_) => false,
        }
    }

    /// `SourceBuffer.abort()`.
    pub fn reset(&mut self) {
        match &mut self.inner {
            Inner::Mp4(parser) => parser.reset(),
            Inner::Webm(parser) => parser.reset(),
            Inner::Ts(parser) => parser.reset(),
            Inner::Mpeg(parser) => parser.reset(),
        }
        self.timeline.reset();
    }

    fn clear_init(&mut self) {
        match &mut self.inner {
            Inner::Mp4(parser) => parser.clear_init(),
            Inner::Webm(parser) => parser.clear_init(),
            Inner::Ts(parser) => parser.clear_init(),
            Inner::Mpeg(parser) => parser.clear_init(),
        }
    }

    pub fn timestamp_offset(&self) -> f64 {
        self.timeline.offset
    }

    /// Added to every sample timestamp (seconds); in sequence mode where the
    /// next ones begin.
    pub fn set_timestamp_offset(&mut self, offset: f64) {
        self.timeline.offset = offset;
        if self.timeline.sequence {
            self.timeline.group_start = Some(offset);
        }
    }

    /// `[start, end)` in presentation seconds; samples outside are dropped.
    pub fn set_window(&mut self, start: f64, end: f64) {
        self.timeline.window = Some((start, end));
    }

    /// `SourceBuffer.mode`: put what is appended one behind the other.
    pub fn set_sequence(&mut self, sequence: bool) {
        self.timeline.sequence = sequence;
        if sequence {
            self.timeline.group_start = Some(self.timeline.group_end);
        }
    }

    pub fn append(&mut self, bytes: &[u8]) -> Result<Append, String> {
        let out = match &mut self.inner {
            Inner::Mp4(parser) => parser.append(bytes)?,
            Inner::Webm(parser) => parser.append(bytes)?,
            Inner::Ts(parser) => parser.append(bytes)?,
            Inner::Mpeg(parser) => parser.append(bytes)?,
        };
        Ok(self.placed(out))
    }

    /// `endOfStream()`: the samples that waited for what follows them.
    pub fn finish(&mut self) -> Result<Append, String> {
        let out = match &mut self.inner {
            Inner::Ts(parser) => parser.finish()?,
            _ => return Ok(Append::default()),
        };
        Ok(self.placed(out))
    }

    fn placed(&mut self, mut out: Append) -> Append {
        let init = self.init().cloned().unwrap_or_default();
        let timeline = &mut self.timeline;
        if out.init.is_some() {
            timeline.need_keyframes();
        }
        out.samples.retain_mut(|sample| {
            let track = init.tracks.iter().find(|t| t.id == sample.track_id);
            timeline.place(sample, track.is_some_and(|t| t.kind == Kind::Audio))
        });
        out
    }
}

/// The last sample of a track.
struct Last {
    track: u32,
    /// Decode time and duration; `None` behind a gap.
    time: Option<(f64, f64)>,
    /// Samples go until a keyframe comes.
    need_keyframe: bool,
}

/// Coded frame processing (Media Source Extensions §3.5.8).
#[derive(Default)]
struct Timeline {
    offset: f64,
    window: Option<(f64, f64)>,
    sequence: bool,
    /// The samples have no timestamps of their own.
    generated: bool,
    /// Where the next sample has to go, in sequence mode.
    group_start: Option<f64>,
    group_end: f64,
    tracks: Vec<Last>,
}

/// Times come out of divisions.
const SLACK: f64 = 1e-6;

impl Timeline {
    fn reset(&mut self) {
        self.tracks.clear();
        if self.sequence {
            self.group_start = Some(self.group_end);
        }
    }

    fn need_keyframes(&mut self) {
        for track in &mut self.tracks {
            track.need_keyframe = true;
        }
    }

    /// Move the sample to its place; `false`: it has none.
    fn place(&mut self, sample: &mut ParsedSample, audio: bool) -> bool {
        let (dts, pts) = (sample.dts, sample.pts);
        let dur = sample.dur;
        if self.sequence
            && let Some(start) = self.group_start.take()
        {
            self.offset = start - pts;
            self.group_end = start;
            self.need_keyframes();
        }
        let known = self.tracks.iter().position(|t| t.track == sample.track_id);
        let index = known.unwrap_or_else(|| {
            self.tracks.push(Last {
                track: sample.track_id,
                time: None,
                need_keyframe: true,
            });
            self.tracks.len() - 1
        });
        if let Some((last, length)) = self.tracks[index].time {
            let step = dts + self.offset - last;
            if step < -SLACK || step > 2.0 * length + SLACK {
                // A jump.
                for track in &mut self.tracks {
                    track.time = None;
                    track.need_keyframe = true;
                }
                if self.sequence {
                    self.offset = self.group_end - pts;
                } else {
                    self.group_end = pts + self.offset;
                }
            }
        }
        sample.dts = dts + self.offset;
        sample.pts = pts + self.offset;
        let end = sample.pts + dur;
        if self.generated {
            self.offset = end;
        }
        let track = &mut self.tracks[index];
        if let Some((from, to)) = self.window {
            let outside = if audio {
                end <= from || sample.pts >= to
            } else {
                sample.pts < from - SLACK || end > to + SLACK
            };
            if outside {
                track.need_keyframe = true;
                return false;
            }
        }
        if track.need_keyframe && !sample.keyframe {
            return false;
        }
        track.need_keyframe = false;
        track.time = Some((sample.dts, dur));
        self.group_end = self.group_end.max(end);
        if let Some((from, to)) = self.window
            && audio
        {
            // The part inside.
            sample.pts = sample.pts.max(from);
            sample.dts = sample.dts.max(from);
            sample.dur = end.min(to) - sample.pts;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Vec<u8> {
        std::fs::read(format!("{}/tests/{name}", env!("CARGO_MANIFEST_DIR"))).expect("fixture")
    }

    fn times(out: &Append) -> (f64, f64) {
        let first = out.samples.first().expect("samples");
        let last = out.samples.last().expect("samples");
        (first.pts, last.pts + last.dur)
    }

    /// (first and last time, `timestampOffset`) after an append.
    fn append(parser: &mut SegmentParser, bytes: &[u8]) -> (f64, f64, f64) {
        let (start, end) = times(&parser.append(bytes).expect("append"));
        let round = |t: f64| (t * 1e3).round() / 1e3;
        (round(start), round(end), round(parser.timestamp_offset()))
    }

    /// The numbers are Chrome's.
    #[test]
    fn sequence_mode_appends_one_behind_the_other() {
        let bytes = fixture("data/tiny-frag-v.mp4");
        let mut parser = SegmentParser::new(Container::Mp4);
        assert_eq!(append(&mut parser, &bytes), (0.0, 2.0, 0.0));
        parser.set_sequence(true);
        assert_eq!(append(&mut parser, &bytes), (2.0, 4.0, 2.0));
        // A jump back without anything said about it.
        assert_eq!(append(&mut parser, &bytes), (4.0, 6.0, 4.0));
        parser.set_timestamp_offset(10.0);
        assert_eq!(append(&mut parser, &bytes), (10.0, 12.0, 10.0));
        parser.reset();
        assert_eq!(append(&mut parser, &bytes), (12.0, 14.0, 12.0));
        parser.set_sequence(false);
        assert_eq!(append(&mut parser, &bytes), (12.0, 14.0, 12.0));
        parser.set_timestamp_offset(0.0);
        assert_eq!(append(&mut parser, &bytes), (0.0, 2.0, 0.0));
        parser.set_sequence(true);
        assert_eq!(append(&mut parser, &bytes), (2.0, 4.0, 2.0));
    }

    #[test]
    fn sequence_mode_starts_at_zero_and_goes_on_inside_a_segment() {
        let bytes = fixture("data/tiny-frag-v.mp4");
        let mut parser = SegmentParser::new(Container::Mp4);
        parser.set_sequence(true);
        let (first, second) = bytes.split_at(bytes.len() / 2);
        assert_eq!(append(&mut parser, first).0, 0.0);
        assert!(parser.in_segment());
        assert_eq!(append(&mut parser, second).1, 2.0);
        assert!(!parser.in_segment());
        assert_eq!(parser.timestamp_offset(), 0.0);
    }

    #[test]
    fn append_window_keeps_whole_pictures_and_cuts_sound() {
        let video = fixture("data/tiny-frag-v.mp4");
        let mut parser = SegmentParser::new(Container::Mp4);
        // Pictures inside that need one outside go as well.
        parser.set_window(0.5, f64::INFINITY);
        let (start, end, _) = append(&mut parser, &video);
        assert_eq!((start, end), (1.0, 2.0));
        parser.set_window(0.0, 0.7);
        assert_eq!(append(&mut parser, &video), (0.0, 0.7, 0.0));

        let audio = fixture("data/tiny-frag-a.mp4");
        let mut parser = SegmentParser::new(Container::Mp4);
        parser.set_window(0.5, 0.7);
        assert_eq!(append(&mut parser, &audio), (0.5, 0.7, 0.0));
    }

    #[test]
    fn bare_frames_get_their_times_here() {
        for (name, format, frame, frames) in [
            ("steps-info.mp3", Format::Mp3, 1_152.0, 116),
            ("steps.aac", Format::Adts, 1_024.0, 131),
        ] {
            let bytes = fixture(&format!("fixtures/{name}"));
            let mut parser = SegmentParser::new(Container::Mpeg(format));
            parser.set_timestamp_offset(5.0);
            let mut samples = Vec::new();
            for part in bytes.chunks(333) {
                samples.extend(parser.append(part).expect("append").samples);
            }
            assert_eq!(samples.len(), frames, "{name}");
            let length = frame / 44_100.0;
            for (i, sample) in samples.iter().enumerate() {
                let at = 5.0 + i as f64 * length;
                assert!((sample.pts - at).abs() < 1e-6, "{name}: {}", sample.pts);
            }
            let end = 5.0 + frames as f64 * length;
            assert!((parser.timestamp_offset() - end).abs() < 1e-6);
            // The other format, and anything else.
            let other = match format {
                Format::Mp3 => Format::Adts,
                Format::Adts => Format::Mp3,
            };
            let mut parser = SegmentParser::new(Container::Mpeg(other));
            assert!(parser.append(&bytes).is_err(), "{name}");
            let mut parser = SegmentParser::new(Container::Mpeg(format));
            assert!(parser.append(&fixture("data/tiny-frag-a.mp4")).is_err());
        }
    }
}
