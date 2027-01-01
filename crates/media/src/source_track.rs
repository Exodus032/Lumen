//! The coded frames of one `SourceBuffer`: script appends and removes them in
//! any order, playback reads them. What was played stays (a seek back finds
//! it, `buffered` says so) until the quota needs the space.

use std::collections::VecDeque;

use crate::mp4::Kind;
use crate::track_buffer::{Sample, TrackBuffer, needless};

/// Where a track's coded frames come from.
#[allow(clippy::large_enum_variant)] // one or two per player
pub enum Buffer {
    /// Read ahead of playback by the player itself.
    File(TrackBuffer),
    Script(SourceTrack),
}

impl Buffer {
    /// The buffer the player's own reading thread fills.
    pub fn file(&mut self) -> &mut TrackBuffer {
        match self {
            Buffer::File(buffer) => buffer,
            Buffer::Script(_) => unreachable!("a file's track"),
        }
    }

    pub fn script(&mut self) -> Option<&mut SourceTrack> {
        match self {
            Buffer::File(_) => None,
            Buffer::Script(track) => Some(track),
        }
    }

    /// [`TrackBuffer::stale`].
    pub fn stale(&self, generation: u64) -> bool {
        match self {
            Buffer::File(buffer) => buffer.stale(generation),
            // (Playback waits for the samples of a new position.)
            Buffer::Script(_) => false,
        }
    }

    pub fn is_empty(&self) -> bool {
        match self {
            Buffer::File(buffer) => buffer.is_empty(),
            Buffer::Script(track) => track.is_empty(),
        }
    }

    /// The next sample to decode.
    pub fn peek(&mut self) -> Option<&Sample> {
        match self {
            Buffer::File(buffer) => buffer.peek(),
            Buffer::Script(track) => track.peek(),
        }
    }

    /// Read the next sample while `clock` plays.
    pub fn take(&mut self, clock: f64) -> Option<Sample> {
        match self {
            Buffer::File(buffer) if buffer.kind == Kind::Video => buffer.take_video(clock),
            Buffer::File(buffer) => buffer.take(),
            Buffer::Script(track) => track.take(),
        }
    }

    /// Pass the next sample by.
    pub fn pass(&mut self) {
        match self {
            Buffer::File(buffer) => drop(buffer.take()),
            Buffer::Script(track) => track.pass(),
        }
    }

    /// Pass the next picture by while `clock` plays.
    pub fn pass_video(&mut self, clock: f64) {
        match self {
            Buffer::File(buffer) => buffer.pass_video(clock),
            Buffer::Script(track) => track.pass(),
        }
    }

    pub fn seek(&mut self, t: f64) {
        match self {
            Buffer::File(buffer) => buffer.seek(t),
            Buffer::Script(track) => track.seek(t),
        }
    }

    /// Everything was read, and nothing follows.
    pub fn finished(&mut self) -> bool {
        match self {
            Buffer::File(buffer) => buffer.eos && buffer.peek().is_none(),
            Buffer::Script(track) => track.finished(),
        }
    }

    /// No more samples come.
    pub fn eos(&self) -> bool {
        match self {
            Buffer::File(buffer) => buffer.eos,
            Buffer::Script(track) => track.eos,
        }
    }

    pub fn set_eos(&mut self) {
        match self {
            Buffer::File(buffer) => buffer.eos = true,
            Buffer::Script(track) => track.eos = true,
        }
    }

    pub fn end_time(&self) -> Option<f64> {
        match self {
            Buffer::File(buffer) => buffer.end_time(),
            Buffer::Script(track) => track.buffered().last().map(|r| r.1),
        }
    }

    pub fn buffered(&self) -> Vec<(f64, f64)> {
        match self {
            Buffer::File(buffer) => buffer.buffered(),
            Buffer::Script(track) => track.buffered().to_vec(),
        }
    }

    /// Go on to `t` without reading anything again, if what was read last came
    /// after the keyframe that `t` needs.
    pub fn go_on(&mut self, t: f64) -> bool {
        match self {
            Buffer::File(buffer) => buffer.goes_on(t),
            Buffer::Script(track) => track.go_on(t),
        }
    }

    /// The keyframe to start with for `t`: its time.
    pub fn key_time(&self, t: f64) -> Option<f64> {
        match self {
            Buffer::File(buffer) => buffer.key_time(t),
            Buffer::Script(track) => track.key_time(t),
        }
    }

    /// Whether the picture of the next sample would be neither shown on the
    /// way to `position` nor missed by another one.
    pub fn next_is_needless(&self, position: f64) -> bool {
        match self {
            Buffer::File(buffer) => buffer.next_is_needless(position),
            Buffer::Script(track) => track.next_is_needless(position),
        }
    }

    /// Whether a new decoder can show `t` ([`Self::replay`]).
    pub fn can_replay(&self, t: f64) -> bool {
        match self {
            Buffer::File(buffer) => buffer.can_replay(t),
            Buffer::Script(track) => track.can_show(t),
        }
    }

    /// Start again where a new decoder can show `t`.
    pub fn replay(&mut self, t: f64) {
        match self {
            Buffer::File(buffer) => {
                buffer.replay(t);
            }
            Buffer::Script(track) => track.seek(t),
        }
    }
}

impl From<TrackBuffer> for Buffer {
    fn from(buffer: TrackBuffer) -> Buffer {
        Buffer::File(buffer)
    }
}

/// A position this close in front of a range starts with the range (Chrome's
/// `kSeekToStartFudgeRoom`).
const LEAD: f64 = 1.0;
/// Rounding between time scales.
const EPS: f64 = 1e-3;

/// Where decoding goes on.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Cursor {
    /// At this sample, once it follows on what was read before.
    At(usize),
    /// Where this position can be shown from. Script may still have to
    /// append it.
    Want(f64),
}

pub struct SourceTrack {
    kind: Kind,
    /// By decode time.
    samples: VecDeque<Sample>,
    /// What `samples` cover in presentation time, without gaps.
    ranges: Vec<(f64, f64)>,
    cursor: Cursor,
    /// Read up to this presentation time.
    read: f64,
    /// The rest of a group of pictures whose beginning was read when script
    /// replaced it: goes on until the new frames have a keyframe.
    old: VecDeque<Sample>,
    /// The position the last [`Cursor::Want`] asked for.
    lead: f64,
    /// Frames in front of this were shown before.
    skip: Option<f64>,
    /// The longest frame.
    longest: f64,
    /// Decode time and duration of the last appended frame; `None`: the next
    /// one must be a keyframe.
    last: Option<(f64, f64)>,
    bytes: usize,
    quota: usize,
    pub eos: bool,
}

impl SourceTrack {
    pub fn new(kind: Kind, quota: usize) -> SourceTrack {
        SourceTrack {
            kind,
            samples: VecDeque::new(),
            ranges: Vec::new(),
            cursor: Cursor::Want(0.0),
            read: 0.0,
            old: VecDeque::new(),
            lead: 0.0,
            skip: None,
            longest: 0.0,
            last: None,
            bytes: 0,
            quota,
            eos: false,
        }
    }

    pub fn buffered(&self) -> &[(f64, f64)] {
        &self.ranges
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    /// The parser starts over: what comes next depends on nothing before.
    pub fn discontinue(&mut self) {
        self.last = None;
    }

    /// Free space for `added` bytes while `clock` plays; `false`: the script
    /// has to remove something first. (While there is space nothing goes: some
    /// scripts append each part once, BBC's among them, and a seek back would
    /// wait for good.)
    pub fn make_room(&mut self, clock: f64, added: usize) -> bool {
        let before = self.samples.len();
        while self.bytes + added > self.quota
            && let Some((group, end)) = self.first_group()
            && end <= clock
            && self.read_past(group)
        {
            self.cut(0, group);
        }
        // Then what does not follow on the position, farthest first.
        while self.bytes + added > self.quota
            && let Some(group) = self.samples.iter().rposition(|s| s.keyframe)
            && self
                .range_at(clock)
                .is_none_or(|near| self.samples[group].pts > near.1)
        {
            self.cut(group, self.samples.len());
        }
        if self.samples.len() != before {
            self.measure();
        }
        self.bytes + added <= self.quota
    }

    /// Length and presentation end of the first group of pictures.
    fn first_group(&self) -> Option<(usize, f64)> {
        self.samples.front()?;
        let next = self.samples.iter().skip(1).position(|s| s.keyframe);
        let len = next.map_or(self.samples.len(), |at| at + 1);
        let ends = self.samples.iter().take(len).map(|s| s.pts + s.dur);
        Some((len, ends.fold(f64::NEG_INFINITY, f64::max)))
    }

    /// The first `count` samples are not needed to go on.
    fn read_past(&self, count: usize) -> bool {
        match self.cursor {
            Cursor::At(next) => next >= count,
            Cursor::Want(_) => true,
        }
    }

    /// Drop the samples `from..to`, all read or none.
    fn cut(&mut self, from: usize, to: usize) {
        let gone: usize = self.samples.drain(from..to).map(|s| s.data.len()).sum();
        self.bytes -= gone;
        if let Cursor::At(next) = &mut self.cursor
            && *next > from
        {
            *next = next.saturating_sub(to - from).max(from);
        }
    }

    /// Append frames in decode order. They replace those of the same time
    /// (another quality, or the same again) and what depended on them.
    pub fn append(&mut self, batch: Vec<Sample>) {
        let batch = self.decodable(batch);
        let Some(first) = batch.first() else {
            return;
        };
        let fold = |value: fn(&Sample) -> f64, start: f64, pick: fn(f64, f64) -> f64| {
            batch.iter().map(value).fold(start, pick)
        };
        let start = first.dts;
        let end = fold(|s| s.dts + s.dur, f64::NEG_INFINITY, f64::max);
        let shown = fold(|s| s.pts, f64::INFINITY, f64::min);
        let shown_end = fold(|s| s.pts + s.dur, f64::NEG_INFINITY, f64::max);
        let (key, dur) = (first.keyframe.then_some(first.pts), first.dur);
        self.longest = batch.iter().map(|s| s.dur).fold(self.longest, f64::max);
        self.drop_where(true, |s| {
            // Half a frame of slack: rounding between encodings of one
            // range. Of the shorter frame: a short Vorbis block in front of
            // a long one stays.
            let slack = s.dur.min(dur) * 0.5;
            // Encodings differ in how far decoding runs ahead of what is
            // shown: keyframes compare by the latter.
            if s.keyframe {
                (key.is_some() || s.dts + slack >= start)
                    && s.pts + slack >= shown
                    && s.pts + slack < shown_end
            } else {
                s.dts + slack >= start
                    && s.dts + slack < end
                    && key.is_none_or(|key| s.pts + slack >= key)
            }
        });
        for sample in batch {
            self.bytes += sample.data.len();
            let at = self.samples.partition_point(|s| s.dts <= sample.dts);
            if let Cursor::At(next) = &mut self.cursor
                && at < *next
            {
                *next += 1;
            }
            self.samples.insert(at, sample);
        }
        self.measure();
    }

    /// The frames of `batch` a decoder can start with or go on to.
    fn decodable(&mut self, batch: Vec<Sample>) -> Vec<Sample> {
        let mut last = self.last;
        let kept = batch
            .into_iter()
            .filter(|s| {
                let follows = last.is_some_and(|(dts, dur)| {
                    s.dts >= dts && s.dts - dts <= 2.0 * dur.max(s.dur).max(0.05)
                });
                last = (follows || s.keyframe).then_some((s.dts, s.dur));
                last.is_some()
            })
            .collect();
        self.last = last;
        kept
    }

    /// Remove the frames shown in `start..end` and those that depend on them.
    pub fn remove(&mut self, start: f64, end: f64) {
        self.drop_where(false, |s| s.pts >= start && s.pts < end);
        self.measure();
    }

    /// Drop samples and those that depend on them. `keep`: what a decoder is
    /// in the middle of may go on for now.
    fn drop_where(&mut self, keep: bool, gone: impl Fn(&Sample) -> bool) {
        let next = match self.cursor {
            Cursor::At(next) => next,
            Cursor::Want(_) => 0,
        };
        // (Mostly there is nothing at the place.)
        if !self.samples.iter().any(&gone) {
            return;
        }
        let mut broken = false;
        let mut before = 0;
        // The last read one goes; the walk is still in its group.
        let (mut lost, mut group) = (false, false);
        let mut old = VecDeque::new();
        for (i, sample) in std::mem::take(&mut self.samples).into_iter().enumerate() {
            broken = gone(&sample) || broken && !sample.keyframe;
            if !broken {
                before += usize::from(i < next);
                self.samples.push_back(sample);
                continue;
            }
            self.bytes -= sample.data.len();
            if i + 1 == next {
                lost = true;
                group = true;
            } else if i >= next && keep {
                group &= !sample.keyframe;
                if group {
                    old.push_back(sample);
                }
            }
        }
        if let Cursor::At(next) = &mut self.cursor {
            *next = before;
            if lost {
                self.cursor = Cursor::Want(self.read);
                self.old = old;
            }
        }
    }

    /// The time between two frames that still follow on each other.
    fn gap(&self) -> f64 {
        2.0 * self.longest.max(EPS)
    }

    fn measure(&mut self) {
        let gap = self.gap();
        let mut spans: Vec<(f64, f64)> = self
            .samples
            .iter()
            .map(|s| (s.pts, s.pts + s.dur))
            .collect();
        // (In order but for reordered frames.)
        spans.sort_by(|a, b| a.0.total_cmp(&b.0));
        self.ranges.clear();
        for (start, end) in spans {
            match self.ranges.last_mut() {
                Some(last) if start <= last.1 + gap => last.1 = last.1.max(end),
                _ => self.ranges.push((start, end)),
            }
        }
    }

    /// The range that shows `t`.
    fn range_at(&self, t: f64) -> Option<(f64, f64)> {
        let within = |r: &&(f64, f64)| r.0 <= t + EPS && t < r.1;
        let ahead = |r: &&(f64, f64)| r.0 > t && r.0 - t <= LEAD;
        let ranges = &self.ranges;
        let end = ranges.last().filter(|r| self.eos && t >= r.1);
        let found = ranges.iter().find(within);
        found.or_else(|| ranges.iter().find(ahead)).or(end).copied()
    }

    /// The sample decoding has to start with to show `t`.
    fn locate(&self, t: f64) -> Option<usize> {
        let range = self.range_at(t)?;
        let t = t.max(range.0) + EPS;
        let starts = |s: &Sample| s.keyframe && s.pts <= t && s.pts >= range.0 - EPS;
        let at = self.samples.iter().rposition(starts)?;
        if self.kind == Kind::Video {
            return Some(at);
        }
        // A silent packet that primes the decoder starts together with the
        // next one.
        let pts = self.samples[at].pts;
        let same = self.samples.iter().take(at).rev();
        Some(at - same.take_while(|s| s.pts == pts).count())
    }

    /// Play from `t`.
    pub fn seek(&mut self, t: f64) {
        self.old.clear();
        self.skip = None;
        self.cursor = Cursor::Want(t);
        self.read = t;
        self.lead = t;
    }

    /// [`Buffer::go_on`]
    pub fn go_on(&mut self, t: f64) -> bool {
        let goes = match self.cursor {
            Cursor::At(next) => self.locate(t).is_some_and(|key| key < next),
            Cursor::Want(_) => false,
        };
        if goes {
            self.lead = t;
        }
        goes
    }

    pub fn key_time(&self, t: f64) -> Option<f64> {
        self.locate(t).map(|at| self.samples[at].pts)
    }

    /// [`Buffer::next_is_needless`]
    pub fn next_is_needless(&self, position: f64) -> bool {
        match self.cursor {
            Cursor::At(next) => needless(&self.samples, next, position),
            Cursor::Want(_) => false,
        }
    }

    /// Whether a new decoder can show `t`.
    pub fn can_show(&self, t: f64) -> bool {
        self.locate(t).is_some()
    }

    /// The decoder is gone: go on where the next one can.
    pub fn restart(&mut self) {
        if self.peek().is_some_and(|s| !s.keyframe) {
            self.old.clear();
            self.cursor = Cursor::Want(self.read);
        }
    }

    /// Frames in front of this are not to be shown (again). Once per restart.
    pub fn take_skip(&mut self) -> Option<f64> {
        self.skip.take()
    }

    /// The next sample, if script appended it.
    pub fn peek(&mut self) -> Option<&Sample> {
        if let Cursor::Want(t) = self.cursor {
            let taken_over = self.old.front().map(|front| {
                let place = self.read - EPS..=front.pts.max(self.read) + EPS;
                self.samples
                    .iter()
                    .position(|s| s.keyframe && place.contains(&s.pts))
            });
            let next = match taken_over {
                Some(None) => return self.old.front(),
                Some(at) => at,
                None => self.locate(t),
            }?;
            if self.old.is_empty() {
                self.skip = Some(t);
                self.read = self.samples[next].pts;
                self.lead = t;
            }
            self.old.clear();
            self.cursor = Cursor::At(next);
        }
        let Cursor::At(next) = self.cursor else {
            return None;
        };
        let sample = self.samples.get(next)?;
        // Not across a gap.
        let gap = self.gap();
        let range = self.ranges.iter().find(|r| sample.pts <= r.1 + EPS)?;
        (self.read >= range.0 - gap).then_some(sample)
    }

    /// Read the next sample.
    pub fn take(&mut self) -> Option<Sample> {
        let sample = self.peek()?.clone();
        self.advance(sample.pts + sample.dur);
        Some(sample)
    }

    /// Pass the next sample by.
    pub fn pass(&mut self) {
        if let Some(end) = self.peek().map(|s| s.pts + s.dur) {
            self.advance(end);
        }
    }

    fn advance(&mut self, end: f64) {
        self.read = self.read.max(end);
        match &mut self.cursor {
            Cursor::At(next) => *next += 1,
            Cursor::Want(t) => {
                self.old.pop_front();
                *t = self.read;
            }
        }
    }

    /// Everything was read, and nothing follows.
    pub fn finished(&mut self) -> bool {
        self.eos
            && match self.cursor {
                Cursor::At(next) => next >= self.samples.len(),
                Cursor::Want(_) => self.old.is_empty() && self.samples.is_empty(),
            }
    }

    /// How far playback can run from `t` without waiting for the script.
    pub fn reach(&self, t: f64) -> f64 {
        let ends = self.old.iter().map(|s| s.pts + s.dur);
        let t = ends.fold(t, f64::max);
        let last = self.ranges.last();
        if self.eos && last.is_none_or(|r| t >= r.1) {
            return f64::INFINITY;
        }
        // (The sound looks for its place a moment after the picture.)
        let led = (t - self.lead).abs() <= LEAD;
        let here = |r: &&(f64, f64)| t < r.1 && (r.0 <= t + EPS || led && r.0 <= self.lead + LEAD);
        match self.ranges.iter().find(here) {
            Some(range) if self.eos && Some(range) == last => f64::INFINITY,
            Some(range) => range.1,
            None => t,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::track_buffer::VIDEO_QUOTA;

    /// 10 frames per second, a keyframe each second; `quality` is the first
    /// byte.
    fn film(frames: std::ops::Range<usize>, quality: u8) -> Vec<Sample> {
        frames
            .map(|i| Sample {
                dts: i as f64 / 10.0,
                pts: i as f64 / 10.0,
                dur: 0.1,
                keyframe: i % 10 == 0,
                data: vec![quality; 100],
                ..Sample::default()
            })
            .collect()
    }

    fn video() -> SourceTrack {
        SourceTrack::new(Kind::Video, VIDEO_QUOTA)
    }

    /// Read until script has to append: frame number and quality.
    fn read(track: &mut SourceTrack) -> Vec<(usize, u8)> {
        std::iter::from_fn(|| track.take())
            .map(|s| ((s.pts * 10.0).round() as usize, s.data[0]))
            .collect()
    }

    fn frames(range: std::ops::Range<usize>, quality: u8) -> Vec<(usize, u8)> {
        range.map(|i| (i, quality)).collect()
    }

    fn ranges(track: &SourceTrack) -> Vec<(i32, i32)> {
        let tenth = |t: f64| (t * 10.0).round() as i32;
        let all = track.buffered().iter();
        all.map(|r| (tenth(r.0), tenth(r.1))).collect()
    }

    #[test]
    fn played_frames_stay_buffered() {
        let mut track = video();
        track.append(film(0..50, 1));
        assert_eq!(read(&mut track), frames(0..50, 1));
        assert_eq!(ranges(&track), [(0, 50)]);
        track.seek(2.35);
        assert_eq!(read(&mut track), frames(20..50, 1));
    }

    #[test]
    fn a_seek_waits_for_its_position() {
        let mut track = video();
        track.append(film(0..50, 1));
        track.seek(20.0);
        assert!(track.peek().is_none(), "nothing there yet");
        assert_eq!(track.reach(20.0), 20.0);
        track.append(film(190..195, 1));
        assert!(track.peek().is_none());
        track.append(film(195..230, 1));
        assert_eq!(read(&mut track), frames(200..230, 1));
        assert_eq!(ranges(&track), [(0, 50), (190, 230)]);
    }

    #[test]
    fn playback_does_not_cross_a_gap() {
        let mut track = video();
        track.append(film(0..20, 1));
        track.append(film(40..60, 1));
        assert_eq!(read(&mut track), frames(0..20, 1));
        assert_eq!(track.reach(1.0), 2.0);
        track.append(film(20..40, 1));
        assert_eq!(read(&mut track), frames(20..60, 1));
        assert!(!track.finished());
        track.eos = true;
        assert!(track.finished());
        assert_eq!(track.reach(1.0), f64::INFINITY);
    }

    #[test]
    fn a_position_just_in_front_of_a_range_starts_there() {
        let mut track = video();
        track.append(film(203..230, 1)[7..].to_vec());
        track.seek(20.5);
        assert_eq!(track.reach(20.5), 23.0);
        assert_eq!(track.reach(20.48), 23.0, "asked a moment before");
        assert_eq!(read(&mut track), frames(210..230, 1));
    }

    #[test]
    fn another_quality_takes_over_at_its_keyframe() {
        let mut track = video();
        track.append(film(0..40, 1));
        for i in 0..25 {
            assert_eq!(
                track.take().map(|s| (s.pts * 10.0).round()),
                Some(f64::from(i))
            );
        }
        // The group under way is replaced too: its old frames go on.
        for chunk in film(20..40, 2).chunks(3) {
            track.append(chunk.to_vec());
        }
        assert_eq!(ranges(&track), [(0, 40)]);
        let expected = [frames(25..30, 1), frames(30..40, 2)].concat();
        assert_eq!(read(&mut track), expected);
        track.seek(2.0);
        assert_eq!(read(&mut track), frames(20..40, 2));
    }

    #[test]
    fn frames_that_lost_their_keyframe_go() {
        let mut track = video();
        track.append(film(0..40, 1));
        track.remove(1.5, 1.6);
        assert_eq!(ranges(&track), [(0, 15), (20, 40)]);
        // A segment that starts in the middle is no use before its keyframe.
        track.discontinue();
        track.append(film(55..75, 1));
        assert_eq!(ranges(&track), [(0, 15), (20, 40), (60, 75)]);
    }

    #[test]
    fn removing_what_plays_waits_for_it_again() {
        let mut track = video();
        track.append(film(0..40, 1));
        for _ in 0..25 {
            track.take();
        }
        track.remove(0.0, f64::INFINITY);
        assert!(track.peek().is_none());
        track.append(film(20..40, 2));
        assert_eq!(read(&mut track), frames(20..40, 2));
        assert_eq!(track.take_skip(), Some(2.5));
    }

    /// Decode times of the new encoding run further ahead.
    #[test]
    fn a_replaced_segment_leaves_its_neighbours_alone() {
        let mut track = video();
        track.append(film(0..30, 1));
        let mut fresh = film(10..20, 2);
        for sample in &mut fresh {
            sample.dts -= 0.08;
        }
        track.append(fresh);
        assert_eq!(ranges(&track), [(0, 30)]);
        let expected = [frames(0..10, 1), frames(10..20, 2), frames(20..30, 1)].concat();
        assert_eq!(read(&mut track), expected);
    }

    #[test]
    fn space_comes_from_what_is_over_then_from_far_away() {
        let mut track = SourceTrack::new(Kind::Video, 40_000);
        track.append(film(0..200, 1));
        read(&mut track);
        assert!(track.make_room(15.0, 0));
        assert_eq!(ranges(&track), [(0, 200)], "there is room");
        // Back to where the film was: the end of it is far away now.
        track.seek(5.0);
        track.append(film(300..500, 1));
        assert!(track.make_room(5.0, 10_000));
        assert_eq!(ranges(&track), [(50, 200), (300, 450)]);
        assert!(!track.make_room(5.0, 30_000), "what plays next stays");
        assert_eq!(ranges(&track), [(50, 200)]);
    }

    #[test]
    fn sound_starts_at_the_packet_of_the_position() {
        let mut track = SourceTrack::new(Kind::Audio, 1 << 20);
        let sound = film(0..30, 1).into_iter();
        track.append(
            sound
                .map(|s| Sample {
                    keyframe: true,
                    ..s
                })
                .collect(),
        );
        track.seek(1.55);
        assert_eq!(read(&mut track), frames(15..30, 1));
    }
}
