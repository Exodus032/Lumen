//! Scheduling of source nodes and `AudioBufferSourceNode` playback.

use std::sync::Arc;

use lumen_common::media::AudioBufferData;

use super::bus::{Block, QUANTUM};
use super::param::Clock;

/// A time as a frame number, to 1/1024 of a frame.
fn sample_frame(time: f64, rate: f64, round: fn(f64) -> f64) -> u64 {
    round((time * rate * 1024.0).round() / 1024.0) as u64
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum State {
    Unscheduled,
    Scheduled,
    Playing,
    Finished,
}

/// `start()`/`stop()` of an `AudioScheduledSourceNode`.
#[derive(Clone, Copy, Debug)]
pub struct Schedule {
    state: State,
    start: f64,
    stop: Option<f64>,
}

/// The audible part of a quantum.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Span {
    pub offset: usize,
    pub frames: usize,
    /// Start time relative to the frame it was rounded up to (−1 to 0), in
    /// the first quantum of a source; else 0.
    pub start: f64,
}

impl Schedule {
    pub const NEW: Schedule = Schedule {
        state: State::Unscheduled,
        start: 0.0,
        stop: None,
    };

    pub fn start(&mut self, when: f64, clock: Clock) {
        if self.state == State::Unscheduled {
            self.start = when.max(clock.time());
            self.state = State::Scheduled;
        }
    }

    pub fn stop(&mut self, when: f64) {
        self.stop = Some(when.max(0.0));
    }

    pub fn finish(&mut self) {
        self.state = State::Finished;
    }

    pub fn finished(&self) -> bool {
        self.state == State::Finished
    }

    /// Started and not over.
    pub fn active(&self) -> bool {
        matches!(self.state, State::Scheduled | State::Playing)
    }

    pub fn start_time(&self) -> f64 {
        self.start
    }

    /// The stop time has come (for sources nothing renders).
    pub fn stop_due(&self, time: f64) -> bool {
        self.stop.is_some_and(|stop| time >= stop)
    }

    /// The frames of this quantum that sound; finishes the source when its
    /// stop time falls into the quantum.
    pub fn span(&mut self, clock: Clock) -> Option<Span> {
        let first = clock.frame;
        let last = first + QUANTUM as u64;
        let begin = sample_frame(self.start, clock.rate, f64::ceil);
        let end = self.stop.map(|t| sample_frame(t, clock.rate, f64::ceil));
        if end.is_some_and(|end| end <= first) && self.active() {
            self.finish();
        }
        if !self.active() || begin >= last {
            return None;
        }
        let mut start = 0.0;
        if self.state == State::Scheduled {
            self.state = State::Playing;
            start = self.start * clock.rate - begin as f64;
        }
        let offset = begin.saturating_sub(first) as usize;
        let mut frames = QUANTUM - offset;
        if let Some(end) = end.filter(|&end| end <= last) {
            frames = ((end - first) as usize).saturating_sub(offset);
            self.finish();
        }
        (frames > 0).then_some(Span {
            offset,
            frames,
            start,
        })
    }
}

pub struct BufferSource {
    pub schedule: Schedule,
    pub buffer: Option<Arc<AudioBufferData>>,
    pub looped: bool,
    pub loop_start: f64,
    pub loop_end: f64,
    /// `start(when, offset, duration)`.
    offset: f64,
    duration: Option<f64>,
    /// Read position in buffer frames.
    position: f64,
    /// Buffer frames played so far (against `duration`).
    played: f64,
    /// The lowest speed so far, at most 1.
    slowest: f64,
}

/// Buffer frames per output frame are limited to this.
const MAX_RATE: f64 = 1024.0;

impl BufferSource {
    pub fn new() -> BufferSource {
        BufferSource {
            schedule: Schedule::NEW,
            buffer: None,
            looped: false,
            loop_start: 0.0,
            loop_end: 0.0,
            offset: 0.0,
            duration: None,
            position: 0.0,
            played: 0.0,
            slowest: 1.0,
        }
    }

    pub fn channels(&self) -> usize {
        self.buffer.as_ref().map_or(1, |b| b.channels.len().max(1))
    }

    /// `natural`: the parameters play the buffer at its own speed.
    pub fn set_buffer(&mut self, buffer: Option<Arc<AudioBufferData>>, natural: bool) {
        self.buffer = buffer;
        self.position = 0.0;
        self.played = 0.0;
        if self.schedule.active() {
            self.seek(natural);
        }
    }

    pub fn start(
        &mut self,
        when: f64,
        offset: f64,
        duration: Option<f64>,
        natural: bool,
        clock: Clock,
    ) {
        if self.schedule.active() || self.schedule.finished() {
            return;
        }
        self.schedule.start(when, clock);
        self.offset = offset.max(0.0);
        self.duration = duration.map(|d| d.max(0.0));
        self.seek(natural);
    }

    fn seek(&mut self, natural: bool) {
        if let Some(buffer) = &self.buffer {
            let offset = self.offset.min(buffer.duration());
            let rate = buffer.sample_rate;
            self.position = if natural {
                sample_frame(offset, rate, f64::round) as f64
            } else {
                offset * rate
            };
        }
    }

    /// The played range in buffer frames.
    fn range(&self, buffer: &AudioBufferData) -> (f64, f64) {
        let (whole, rate, duration) = (
            (0.0, buffer.frames() as f64),
            buffer.sample_rate,
            buffer.duration(),
        );
        if !self.looped {
            return whole;
        }
        // Loop points computed in seconds land on their frame.
        let frame = |time: f64| {
            let frame = time * rate;
            let round = frame.round();
            if (frame - round).abs() <= 4.0 * f64::EPSILON * round.max(1.0) {
                round
            } else {
                frame
            }
        };
        let start = frame(self.loop_start.clamp(0.0, duration));
        let end = if self.loop_end == 0.0 || self.loop_end >= duration {
            whole.1
        } else {
            frame(self.loop_end.max(0.0))
        };
        if start < end { (start, end) } else { whole }
    }

    /// Finish a source that would be over by now, whether it was rendered or
    /// not. Like Chrome this counts the rate conversion as slower playback,
    /// so buffers above the context's rate can end early.
    pub fn expire(&mut self, clock: Clock) {
        let Some(buffer) = &self.buffer else {
            return;
        };
        let finite = !self.looped || self.duration.is_some();
        if finite && self.slowest > 0.0 {
            let length = self.duration.unwrap_or(buffer.duration());
            let margin = 256.0 / clock.rate;
            if clock.time() > self.schedule.start_time() + length / self.slowest + margin {
                self.schedule.finish();
            }
        }
    }

    /// Render `span` into `output` (silent on entry, one block per buffer
    /// channel) at `speed` times the buffer's own rate.
    pub fn render(&mut self, span: Span, speed: f64, clock: Clock, output: &mut [Block]) {
        let Some(buffer) = self.buffer.clone() else {
            return;
        };
        let length = buffer.frames();
        let (start, end) = self.range(&buffer);
        let extent = end - start;
        if length == 0 || extent <= 0.0 {
            self.schedule.finish();
            return;
        }
        let step = (speed * buffer.sample_rate / clock.rate).clamp(-MAX_RATE, MAX_RATE);
        self.slowest = self.slowest.min(step);
        if step.abs() > extent {
            return;
        }
        let looped = self.looped;
        let mut at = span.offset;
        let last = span.offset + span.frames;
        let mut position = self.position;
        if step >= 0.0 {
            if looped && position >= end {
                position = start.min((length - 1) as f64);
            }
            if span.start < 0.0 {
                position -= span.start * step;
                self.played -= span.start * step;
            }
        } else {
            if looped && position < start {
                position = start;
            }
            if span.start < 0.0 {
                position -= span.start * step;
                self.played += span.start * step;
            }
            // Beyond the end the buffer is silent.
            while at < last && position >= length as f64 {
                position += step;
                at += 1;
            }
        }
        let mut frames = last - at;
        let mut over = false;
        if let Some(duration) = self.duration {
            let left = duration * buffer.sample_rate - self.played;
            if left <= 0.0 {
                (frames, over) = (0, true);
            } else if step != 0.0 {
                let until = (left / step.abs()).ceil();
                if until < frames as f64 {
                    (frames, over) = (until as usize, true);
                }
            }
        }
        if !looped && (position >= length as f64 || position < 0.0) {
            position = position.clamp(0.0, length as f64);
            (frames, over) = (0, true);
        }
        let begin = at;
        let stop = at + frames;
        let whole = |v: f64| v == v.floor();
        if step == 1.0 && whole(position) && whole(start) && whole(end) {
            // Copy whole runs.
            let (start, end) = (start as usize, end as usize);
            let mut read = position as usize;
            while at < stop {
                let run = end.saturating_sub(read).min(stop - at);
                for (out, channel) in output.iter_mut().zip(&buffer.channels) {
                    out[at..at + run].copy_from_slice(&channel[read..read + run]);
                }
                at += run;
                read += run;
                if read >= end {
                    if !looped {
                        over = true;
                        break;
                    }
                    read = start;
                }
            }
            position = read as f64;
        } else {
            while at < stop {
                let i = (position as usize).min(length - 1);
                let t = position - i as f64;
                let mut j = i + 1;
                if looped && (i as f64) < end && j as f64 >= end {
                    let wrapped = if extent >= 1.0 {
                        position + 1.0 - extent
                    } else {
                        start + (position + 1.0 - start) % extent
                    };
                    j = wrapped.max(0.0) as usize;
                } else if j >= length {
                    j = i;
                }
                for (out, channel) in output.iter_mut().zip(&buffer.channels) {
                    out[at] = if i == j && i >= 1 {
                        // Past the last frame: extend the line.
                        let (a, b) = (channel[i - 1] as f64, channel[i] as f64);
                        b + (b - a) * t
                    } else {
                        (1.0 - t) * channel[i] as f64 + t * channel[j.min(length - 1)] as f64
                    } as f32;
                }
                at += 1;
                position += step;
                if step >= 0.0 && position >= end {
                    if !looped {
                        over = true;
                        break;
                    }
                    position = start + (position - end) % extent;
                } else if step < 0.0 && position < start {
                    if !looped {
                        over = true;
                        break;
                    }
                    position = end - (start - position) % extent;
                }
            }
        }
        self.position = position;
        self.played += (at - begin) as f64 * step.abs();
        if over {
            self.schedule.finish();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLOCK: Clock = Clock {
        frame: 0,
        rate: 1000.0,
    };

    fn play(source: &mut BufferSource, speed: f64, quanta: u64) -> Vec<f32> {
        let mut out = Vec::new();
        for q in 0..quanta {
            let clock = Clock {
                frame: q * QUANTUM as u64,
                ..CLOCK
            };
            let mut block = [[0.0; QUANTUM]];
            if let Some(span) = source.schedule.span(clock) {
                source.render(span, speed, clock, &mut block);
            }
            out.extend_from_slice(&block[0]);
        }
        out
    }

    fn source(frames: usize) -> BufferSource {
        let mut s = BufferSource::new();
        let ramp = (0..frames).map(|i| i as f32 + 1.0).collect();
        s.buffer = Some(Arc::new(AudioBufferData {
            sample_rate: 1000.0,
            channels: vec![ramp],
        }));
        s
    }

    #[test]
    fn plays_from_start_time_to_the_end() {
        let mut s = source(200);
        s.start(0.010, 0.0, None, true, CLOCK);
        let out = play(&mut s, 1.0, 3);
        assert_eq!(out[9], 0.0);
        assert_eq!(out[10], 1.0);
        assert_eq!(out[209], 200.0);
        assert_eq!(out[210], 0.0);
        assert!(s.schedule.finished());
    }

    #[test]
    fn loops_between_its_loop_points() {
        let mut s = source(100);
        (s.looped, s.loop_start, s.loop_end) = (true, 0.020, 0.025);
        s.start(0.0, 0.0, None, true, CLOCK);
        let out = play(&mut s, 1.0, 1);
        assert_eq!(out[..3], [1.0, 2.0, 3.0]);
        assert_eq!(
            out[20..31],
            [21., 22., 23., 24., 25., 21., 22., 23., 24., 25., 21.]
        );
    }

    #[test]
    fn duration_counts_buffer_time() {
        let mut s = source(500);
        s.start(0.0, 0.1, Some(0.05), false, CLOCK);
        let out = play(&mut s, 2.0, 1);
        assert_eq!((out[0], out[24], out[25]), (101.0, 149.0, 0.0));
        assert!(s.schedule.finished());
    }

    #[test]
    fn stop_ends_a_source_between_quantum_borders() {
        let mut s = source(500);
        s.start(0.0, 0.0, None, true, CLOCK);
        s.schedule.stop(0.140);
        let out = play(&mut s, 1.0, 2);
        assert_eq!((out[139], out[140]), (140.0, 0.0));
        assert!(s.schedule.finished());
    }
}
