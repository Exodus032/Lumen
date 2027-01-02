//! Coded-frame buffers (one per track / `SourceBuffer`): sorted samples, a
//! playback cursor, merged buffered ranges and quota-driven eviction.

use std::collections::VecDeque;
use std::sync::Arc;

use lumen_common::media::AppendError;

use crate::audio::Span;
use crate::crypt::{Crypt, Subsample};
use crate::mp4::{Codec, Kind};

/// Coded-frame quota for a video `SourceBuffer`.
pub const VIDEO_QUOTA: usize = 24 << 20;
/// Coded-frame quota for an audio `SourceBuffer`.
pub const AUDIO_QUOTA: usize = 3 << 20;
/// Samples older than this (behind the playhead) are evicted under pressure.
const RETAIN_SECONDS: f64 = 10.0;
/// Played coded video kept, to continue from its keyframe with a new decoder.
/// A longer group of pictures is not kept (and its decoder stays).
pub const REPLAY_BYTES: usize = 4 << 20;

/// One coded frame or audio access unit.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sample {
    pub dts: f64,
    pub pts: f64,
    pub dur: f64,
    pub keyframe: bool,
    pub data: Vec<u8>,
    /// Decoder configuration of the initialization segment the sample
    /// came with (`None`: the track's own). A quality switch appends a new
    /// one; the decoder is rebuilt where its frames start.
    pub codec: Option<Arc<Codec>>,
    /// Exact PCM accounting, from the audio-only containers.
    pub span: Option<Span>,
    /// How `data` is encrypted, if it is.
    pub crypt: Option<Arc<Crypt>>,
    /// The picture's transparency, coded like `data` as the brightness of a
    /// picture of its own (VP8 and VP9 in WebM).
    pub alpha: Option<Vec<u8>>,
}

impl Sample {
    /// What it counts against a quota: its bytes, but never nothing. (Files
    /// can hold any number of samples without a byte.)
    pub fn weight(&self) -> usize {
        let parts = self.crypt.as_ref().map_or(0, |c| c.subsamples.len());
        let alpha = self.alpha.as_ref().map_or(0, Vec::len);
        self.data.len().max(64) + alpha + parts * size_of::<Subsample>()
    }
}

/// Whether the picture of sample `at` would be neither shown on the way to
/// `position` nor missed by another one. (Its codec says the latter.)
pub fn needless(samples: &VecDeque<Sample>, at: usize, position: f64) -> bool {
    /// Pictures are reordered by at most sixteen.
    const AHEAD: usize = 32;
    let Some(sample) = samples.get(at) else {
        return false;
    };
    // (The last one in front of the position shows until the next one.)
    let covered = |s: &Sample| s.pts > sample.pts && s.pts <= position;
    !sample.keyframe
        && sample.crypt.is_none()
        && sample.pts < position
        && samples.iter().skip(at + 1).take(AHEAD).any(covered)
}

/// Coded samples of one track.
pub struct TrackBuffer {
    pub kind: Kind,
    pub codec: Option<Codec>,
    pub samples: VecDeque<Sample>,
    /// Index of the next sample the decoder should read.
    pub pos: usize,
    /// Last playback position, used for eviction.
    pub playhead: f64,
    /// [Weight](Sample::weight) of the samples from `pos` on.
    pub bytes: usize,
    /// That of those before: a group of pictures under way.
    pub played: usize,
    pub quota: usize,
    pub eos: bool,
    /// The seek the samples were read for; `None` when they are not refilled
    /// from the start by every seek.
    pub generation: Option<u64>,
}

impl TrackBuffer {
    pub fn new(kind: Kind, quota: usize) -> TrackBuffer {
        TrackBuffer {
            kind,
            codec: None,
            samples: VecDeque::new(),
            pos: 0,
            playhead: 0.0,
            bytes: 0,
            played: 0,
            quota,
            eos: false,
            generation: None,
        }
    }

    /// Whether the samples are from before seek `generation`: those of the
    /// new position are still to come.
    pub fn stale(&self, generation: u64) -> bool {
        self.generation.is_some_and(|own| own != generation)
    }

    pub fn len(&self) -> usize {
        self.samples.len()
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    /// Append samples (any order); returns `QuotaExceeded` when they do not
    /// fit even after evicting old frames behind the playhead. A failed append
    /// leaves the buffer unchanged.
    pub fn insert(&mut self, samples: impl IntoIterator<Item = Sample>) -> Result<(), AppendError> {
        let batch: Vec<Sample> = samples.into_iter().collect();
        let added: usize = batch.iter().map(Sample::weight).sum();
        self.evict_older();
        if self.bytes + self.played + added > self.quota {
            return Err(AppendError::QuotaExceeded);
        }
        self.replace_overlapped(&batch);
        for sample in batch {
            self.bytes += sample.weight();
            let idx = self.insertion_index(sample.dts);
            self.samples.insert(idx, sample);
        }
        Ok(())
    }

    /// Append the next samples of a file read in order. The reader limits how
    /// far it runs ahead, so there is no quota.
    pub fn push(&mut self, samples: Vec<Sample>) {
        self.evict_older();
        self.bytes += samples.iter().map(Sample::weight).sum::<usize>();
        self.samples.extend(samples);
    }

    /// MSE coded frame replacement: pending frames whose decode times fall
    /// in the new frames' span are removed (a re-append or another quality
    /// of the same time range), and the frames after them that depended on
    /// them, up to the next keyframe.
    fn replace_overlapped(&mut self, batch: &[Sample]) {
        let start = batch.iter().map(|s| s.dts).fold(f64::INFINITY, f64::min);
        let end = batch
            .iter()
            .map(|s| s.dts + s.dur.max(0.0))
            .fold(f64::NEG_INFINITY, f64::max);
        if batch.is_empty() || start >= end {
            return;
        }
        let first = batch.first().map_or(0.0, |s| s.dur.max(0.0));
        let mut i = self.pos;
        let mut removed_any = false;
        while i < self.samples.len() {
            let s = &self.samples[i];
            // Half a frame of slack: rounding between encodings of one
            // range. Of the shorter frame: a short Vorbis block in front of
            // a long one stays.
            let slack = s.dur.max(0.0).min(first) * 0.5;
            let inside = s.dts + slack >= start && s.dts + slack < end;
            let after = s.dts + slack >= end;
            if inside || (after && removed_any && !s.keyframe) {
                let s = self.samples.remove(i).expect("index in range");
                self.bytes -= s.weight();
                removed_any = true;
                continue;
            }
            if after {
                break;
            }
            i += 1;
        }
    }

    fn insertion_index(&self, dts: f64) -> usize {
        // Keep consumed samples in place (indexes < pos) and insert among the
        // pending tail, which is sorted by decode time.
        let tail = &self.samples;
        let mut lo = self.pos;
        let mut hi = tail.len();
        while lo < hi {
            let mid = (lo + hi) / 2;
            if tail[mid].dts <= dts {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }

    fn pop_front(&mut self) {
        let Some(front) = self.samples.pop_front() else {
            return;
        };
        if self.pos > 0 {
            self.pos -= 1;
            self.played -= front.weight();
        } else {
            self.bytes -= front.weight();
        }
    }

    /// `pos` moved or samples went: count again.
    fn recount(&mut self) {
        let size = |samples: &mut dyn Iterator<Item = &Sample>| samples.map(Sample::weight).sum();
        self.played = size(&mut self.samples.iter().take(self.pos));
        self.bytes = size(&mut self.samples.iter().skip(self.pos));
    }

    /// The video keyframe decoding has to start at to show `t`, if it is
    /// still here.
    fn keyframe_for(&self, t: f64) -> Option<usize> {
        self.samples
            .iter()
            .rposition(|s| s.keyframe && s.pts <= t + 1e-3)
    }

    /// Whether a new decoder can show `t` ([`Self::replay`]).
    pub fn can_replay(&self, t: f64) -> bool {
        self.keyframe_for(t).is_some()
    }

    /// Whether the samples around `t` are all here: a seek there needs
    /// nothing from the file.
    pub fn covers(&self, t: f64) -> bool {
        let begins = match self.kind {
            Kind::Video => self.can_replay(t),
            Kind::Audio => self.samples.front().is_some_and(|s| s.pts <= t),
        };
        begins && (self.eos || self.end_time().is_some_and(|end| end > t))
    }

    /// The keyframe to start with for `t`: its time.
    pub fn key_time(&self, t: f64) -> Option<f64> {
        self.keyframe_for(t).map(|at| self.samples[at].pts)
    }

    /// Whether the samples read last came after the keyframe that `t` needs:
    /// a decoder that got them only has to go on.
    pub fn goes_on(&self, t: f64) -> bool {
        self.keyframe_for(t).is_some_and(|key| key < self.pos)
    }

    /// Hand out the samples again from the keyframe a new decoder needs to
    /// show `t`; earlier ones go. (For a clock that runs on without a
    /// decoder this also skips what is over.)
    pub fn replay(&mut self, t: f64) -> bool {
        let Some(index) = self.keyframe_for(t) else {
            return false;
        };
        self.samples.drain(..index);
        self.pos = 0;
        self.recount();
        true
    }

    /// Take the next video sample; those from the keyframe that `clock` needs
    /// on stay for [`Self::replay`].
    pub fn take_video(&mut self, clock: f64) -> Option<Sample> {
        let sample = self.samples.get(self.pos)?.clone();
        self.pass_video(clock);
        Some(sample)
    }

    /// The same without the sample.
    pub fn pass_video(&mut self, clock: f64) {
        let Some(sample) = self.samples.get(self.pos) else {
            return;
        };
        self.pos += 1;
        self.bytes -= sample.weight();
        self.played += sample.weight();
        self.playhead = self.playhead.max(sample.pts + sample.dur);
        let next = |samples: &VecDeque<Sample>, pos: usize| {
            samples
                .iter()
                .take(pos)
                .skip(1)
                .position(|s| s.keyframe)
                .map(|at| at + 1)
        };
        while let Some(at) = next(&self.samples, self.pos)
            && (self.samples[at].pts <= clock || !self.samples[0].keyframe)
        {
            for _ in 0..at {
                self.pop_front();
            }
        }
        if self.played > REPLAY_BYTES || !self.samples[0].keyframe {
            while self.pos > 0 {
                self.pop_front();
            }
        }
    }

    pub fn evict_older(&mut self) -> usize {
        let cutoff = self.playhead - RETAIN_SECONDS;
        let over = |s: &Sample| s.pts + s.dur <= cutoff;
        if !self.samples.front().is_some_and(over) {
            return 0;
        }
        // (A position may lie far behind its keyframe: what leads there stays
        // until it is read.)
        let needed = match self.kind {
            Kind::Video if self.pos == 0 => self.keyframe_for(self.playhead),
            _ => None,
        };
        let mut removed = 0;
        while removed < needed.unwrap_or(usize::MAX)
            && let Some(front) = self.samples.front()
        {
            if !over(front) {
                break;
            }
            self.pop_front();
            removed += 1;
        }
        removed
    }

    /// Buffered ranges in presentation order (samples are stored in decode
    /// order; reordered B-frames must not split the ranges), merged with a
    /// one-frame gap tolerance.
    pub fn buffered(&self) -> Vec<(f64, f64)> {
        let tolerance = self
            .samples
            .front()
            .map(|s| s.dur.max(0.0))
            .unwrap_or(0.033)
            .max(0.001);
        let mut spans: Vec<(f64, f64)> = self
            .samples
            .iter()
            .map(|s| (s.pts, s.pts + s.dur.max(0.0)))
            .collect();
        spans.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut ranges: Vec<(f64, f64)> = Vec::new();
        for (start, end) in spans {
            match ranges.last_mut() {
                Some(last) if start <= last.1 + tolerance => {
                    if end > last.1 {
                        last.1 = end;
                    }
                }
                _ => ranges.push((start, end)),
            }
        }
        ranges
    }

    /// Last buffered presentation time.
    pub fn end_time(&self) -> Option<f64> {
        self.samples
            .iter()
            .map(|s| s.pts + s.dur)
            .fold(None, |acc: Option<f64>, t| {
                Some(acc.map_or(t, |a| a.max(t)))
            })
    }

    /// The next sample without consuming it.
    pub fn peek(&self) -> Option<&Sample> {
        self.samples.get(self.pos)
    }

    /// See [`needless`].
    pub fn next_is_needless(&self, position: f64) -> bool {
        needless(&self.samples, self.pos, position)
    }

    /// Move the next sample out (the data buffer is moved, not copied).
    pub fn take(&mut self) -> Option<Sample> {
        if self.pos >= self.samples.len() {
            return None;
        }
        let sample = if self.pos == 0 {
            self.samples.pop_front()?
        } else {
            self.samples.remove(self.pos)?
        };
        self.bytes -= sample.weight();
        self.playhead = self.playhead.max(sample.pts + sample.dur);
        Some(sample)
    }

    /// Position the decoder for playback from `t`.
    pub fn seek(&mut self, t: f64) {
        let target = t.max(0.0);
        self.playhead = target;
        if self.samples.is_empty() {
            self.pos = 0;
            self.recount();
            return;
        }
        let index = if self.kind == Kind::Video {
            let mut keyframe = None;
            for (i, sample) in self.samples.iter().enumerate() {
                if sample.keyframe && sample.pts <= target + 1e-3 {
                    keyframe = Some(i);
                }
            }
            keyframe.unwrap_or_else(|| {
                self.samples
                    .iter()
                    .position(|s| s.pts >= target)
                    .unwrap_or(self.samples.len())
            })
        } else {
            self.samples
                .iter()
                .rposition(|s| s.pts <= target + 1e-3)
                // A silent packet that primes the decoder starts together
                // with the next one.
                .map(|index| {
                    let pts = self.samples[index].pts;
                    let same = self.samples.iter().take(index).rev();
                    index - same.take_while(|s| s.pts == pts).count()
                })
                .unwrap_or(0)
        };
        self.pos = index;
        self.recount();
    }

    /// Remove samples overlapping `[start, end)`; returns the new ranges.
    pub fn remove(&mut self, start: f64, end: f64) -> Vec<(f64, f64)> {
        let mut removed_before = 0;
        let mut kept = VecDeque::with_capacity(self.samples.len());
        for (i, sample) in std::mem::take(&mut self.samples).into_iter().enumerate() {
            let overlaps = sample.pts < end && sample.pts + sample.dur.max(0.0) > start;
            if overlaps {
                if i < self.pos {
                    removed_before += 1;
                }
            } else {
                kept.push_back(sample);
            }
        }
        self.samples = kept;
        self.pos = self.pos.saturating_sub(removed_before);
        self.recount();
        self.buffered()
    }

    /// Samples whose presentation interval contains `t` (diagnostics/tests).
    pub fn range_containing(&self, t: f64) -> Option<(f64, f64)> {
        self.buffered()
            .into_iter()
            .find(|(start, end)| t >= *start && t < *end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(i: usize, fps: f64, size: usize, key: bool) -> Sample {
        Sample {
            dts: i as f64 / fps,
            pts: i as f64 / fps,
            dur: 1.0 / fps,
            keyframe: key,
            data: vec![0u8; size],
            codec: None,
            crypt: None,
            alpha: None,
            span: None,
        }
    }

    #[test]
    fn inserts_in_decode_order_and_merges_ranges() {
        let mut buffer = TrackBuffer::new(Kind::Video, VIDEO_QUOTA);
        let samples = (0..30).map(|i| sample(i, 30.0, 100, i % 10 == 0));
        buffer.insert(samples).expect("fits");
        assert_eq!(buffer.len(), 30);
        assert_eq!(buffer.bytes, 3000);
        let ranges = buffer.buffered();
        assert_eq!(ranges.len(), 1);
        assert!((ranges[0].0 - 0.0).abs() < 1e-9);
        assert!((ranges[0].1 - 1.0).abs() < 1e-9);

        // Out-of-order append lands in the right place.
        buffer
            .insert([Sample {
                dts: 0.5,
                pts: 0.5,
                dur: 0.05,
                keyframe: false,
                data: vec![1; 1],
                codec: None,
                crypt: None,
                alpha: None,
                span: None,
            }])
            .unwrap();
        assert!(buffer.samples.iter().any(|s| (s.dts - 0.5).abs() < 1e-9));
    }

    #[test]
    fn seek_starts_at_the_keyframe_and_audio_at_the_sample() {
        let mut video = TrackBuffer::new(Kind::Video, VIDEO_QUOTA);
        video
            .insert((0..90).map(|i| sample(i, 30.0, 10, i % 30 == 0)))
            .unwrap();
        video.seek(2.5);
        let next = video.peek().expect("sample");
        assert!(next.keyframe);
        assert!((next.pts - 2.0).abs() < 1e-9);

        let mut audio = TrackBuffer::new(Kind::Audio, AUDIO_QUOTA);
        audio
            .insert((0..90).map(|i| sample(i, 30.0, 10, true)))
            .unwrap();
        audio.seek(1.5);
        let next = audio.peek().expect("sample");
        assert!(next.pts <= 1.5 + 1e-9);
        assert!(next.pts + next.dur > 1.5);
    }

    #[test]
    fn remove_returns_the_remaining_ranges() {
        let mut buffer = TrackBuffer::new(Kind::Audio, AUDIO_QUOTA);
        buffer
            .insert((0..30).map(|i| sample(i, 10.0, 4, true)))
            .unwrap();
        let ranges = buffer.remove(1.0, 1.5);
        assert_eq!(buffer.len(), 25);
        assert_eq!(ranges.len(), 2);
        assert!((ranges[0].1 - 1.0).abs() < 1e-9);
        assert!((ranges[1].0 - 1.5).abs() < 1e-9);
    }

    #[test]
    fn quota_evicts_behind_the_playhead_then_fails() {
        let mut buffer = TrackBuffer::new(Kind::Video, 1000);
        buffer.playhead = 0.0;
        let old = [sample(100, 1.0, 800, true), sample(150, 1.0, 100, true)];
        buffer.insert(old).expect("fits");
        // Far in the future: the first of them is evicted, so this fits.
        buffer.playhead = 200.0;
        buffer
            .insert([sample(300, 1.0, 900, true)])
            .expect("evicts");
        assert_eq!(buffer.len(), 2);
        // Two large samples at the playhead cannot both fit -> quota error.
        let err = buffer
            .insert([sample(300, 1.0, 900, true), sample(301, 1.0, 900, true)])
            .expect_err("quota");
        assert_eq!(err, AppendError::QuotaExceeded);
    }

    #[test]
    fn eviction_never_removes_fresh_samples() {
        let mut buffer = TrackBuffer::new(Kind::Video, 100_000);
        buffer
            .insert((0..300).map(|i| sample(i, 30.0, 100, i % 30 == 0)))
            .unwrap();
        buffer.playhead = 2.0;
        let removed = buffer.evict_older();
        assert_eq!(removed, 0);
        // 10 s later anything before 0 s is gone.
        buffer.playhead = 11.0;
        let removed = buffer.evict_older();
        assert!(removed > 0);
        assert!(buffer.bytes < 300 * 100);
    }

    /// On the way to a position twelve seconds behind its keyframe.
    #[test]
    fn what_leads_to_a_position_stays_until_it_is_read() {
        let mut buffer = TrackBuffer::new(Kind::Video, 10_000);
        buffer.playhead = 12.0;
        for i in 0..130 {
            buffer.insert([sample(i, 10.0, 10, i == 0)]).unwrap();
        }
        assert!(buffer.peek().is_some_and(|s| s.keyframe));
        assert_eq!(buffer.len(), 130);
        assert!(buffer.covers(12.0) && !buffer.covers(13.5));
        // What nobody refers to and nobody would see.
        assert!(!buffer.next_is_needless(12.0), "a keyframe");
        buffer.pass_video(12.0);
        assert!(buffer.next_is_needless(12.0));
        assert!(!buffer.next_is_needless(0.1), "the one that shows there");
        assert!(buffer.goes_on(12.0) && !buffer.goes_on(-1.0));
    }

    #[test]
    fn take_moves_samples_out_and_updates_the_playhead() {
        let mut buffer = TrackBuffer::new(Kind::Audio, AUDIO_QUOTA);
        buffer
            .insert((0..3).map(|i| sample(i, 10.0, 100, true)))
            .unwrap();
        let first = buffer.take().expect("first");
        assert_eq!(first.data.len(), 100);
        assert_eq!(buffer.pos, 0);
        assert!((buffer.playhead - 0.1).abs() < 1e-9);
        assert_eq!(buffer.bytes, 200);
    }

    /// The group of pictures on screen stays until the clock is past the next
    /// keyframe, so a new decoder can take over at any moment.
    #[test]
    fn played_video_can_be_decoded_again_from_its_keyframe() {
        let mut buffer = TrackBuffer::new(Kind::Video, VIDEO_QUOTA);
        buffer
            .insert((0..90).map(|i| sample(i, 30.0, 100, i % 30 == 0)))
            .unwrap();
        // The decoder runs ahead of the clock, into the second group.
        for _ in 0..35 {
            buffer.take_video(0.9).expect("sample");
        }
        assert_eq!((buffer.bytes, buffer.played), (5500, 3500));
        assert!(buffer.can_replay(0.9));
        buffer.take_video(1.0).expect("sample");
        assert_eq!(
            (buffer.bytes, buffer.played),
            (5400, 600),
            "the first is over"
        );
        assert!(!buffer.can_replay(0.9));
        assert!(buffer.replay(1.1));
        let next = buffer.peek().expect("sample");
        assert!(next.keyframe && (next.pts - 1.0).abs() < 1e-9);
        assert_eq!((buffer.bytes, buffer.played), (6000, 0));
        // Without a decoder the clock runs on: what is over goes.
        assert!(buffer.replay(2.5));
        assert_eq!(buffer.bytes, 3000);
    }

    #[test]
    fn an_endless_group_of_pictures_is_not_kept() {
        let mut buffer = TrackBuffer::new(Kind::Video, VIDEO_QUOTA);
        let size = REPLAY_BYTES / 8;
        buffer
            .insert((0..20).map(|i| sample(i, 30.0, size, i == 0)))
            .unwrap();
        for _ in 0..20 {
            buffer.take_video(0.0).expect("sample");
            assert!(buffer.played <= REPLAY_BYTES);
        }
        assert!(!buffer.can_replay(0.5));
    }

    /// B-frames: decode order I P B B (presentation 0, 3, 1, 2) is one
    /// continuous range, not one range per frame.
    #[test]
    fn reordered_frames_form_one_range() {
        let mut buffer = TrackBuffer::new(Kind::Video, VIDEO_QUOTA);
        let d = 1.0 / 30.0;
        let frames = [0.0, 3.0, 1.0, 2.0, 4.0, 7.0, 5.0, 6.0];
        buffer
            .insert(frames.iter().enumerate().map(|(i, &p)| Sample {
                dts: i as f64 * d,
                pts: (p + 2.0) * d,
                dur: d,
                keyframe: i == 0,
                data: vec![0; 4],
                codec: None,
                crypt: None,
                alpha: None,
                span: None,
            }))
            .expect("fits");
        let ranges = buffer.buffered();
        assert_eq!(ranges.len(), 1, "{ranges:?}");
        assert!((ranges[0].0 - 2.0 * d).abs() < 1e-9);
        assert!((ranges[0].1 - 10.0 * d).abs() < 1e-9);
    }

    /// Re-appending a time range (another quality) replaces the pending
    /// frames there and the frames that depended on them, up to the next
    /// keyframe; frames before the range stay.
    #[test]
    fn appended_range_replaces_overlapping_frames() {
        let mut buffer = TrackBuffer::new(Kind::Video, VIDEO_QUOTA);
        buffer
            .insert((0..60).map(|i| sample(i, 30.0, 10, i % 30 == 0)))
            .expect("fits");
        // A new keyframe group over [0.5, 0.7).
        let fresh: Vec<Sample> = (15..21)
            .map(|i| Sample {
                data: vec![7; 3],
                ..sample(i, 30.0, 3, i == 15)
            })
            .collect();
        buffer.insert(fresh).expect("fits");
        let at = |t: f64| {
            buffer
                .samples
                .iter()
                .filter(|s| (s.dts - t).abs() < 1e-6)
                .count()
        };
        // One frame per time, the new ones in the range.
        assert_eq!(at(15.0 / 30.0), 1);
        assert!(
            buffer
                .samples
                .iter()
                .filter(|s| s.dts >= 0.5 - 1e-6 && s.dts < 0.7 - 1e-6)
                .all(|s| s.data == [7; 3])
        );
        // Old frames after the range depended on replaced ones: gone until
        // the next keyframe (frame 30 at 1.0 s), which stays.
        assert_eq!(at(25.0 / 30.0), 0);
        assert_eq!(at(1.0), 1);
        assert_eq!(at(10.0 / 30.0), 1);
    }
}
