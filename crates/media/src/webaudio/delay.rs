//! `DelayNode`: one interpolated delay line per channel.

use lumen_common::media::ChannelInterpretation;

use super::bus::{Block, QUANTUM, mix};

/// The delay of one quantum in seconds.
#[derive(Clone, Copy)]
pub enum Time<'a> {
    /// A k-rate delay: positions in double precision.
    Fixed(f32),
    /// An a-rate delay that does not change. Chrome rounds the positions of
    /// a-rate delays to `f32`, which changes the interpolation.
    Steady(f32),
    Frames(&'a Block),
}

pub struct Delay {
    max_seconds: f64,
    lines: Vec<Vec<f32>>,
    write: usize,
}

impl Delay {
    pub fn new(max_seconds: f64, rate: f64, channels: usize) -> Delay {
        let frames = QUANTUM + (max_seconds * rate).ceil() as usize;
        Delay {
            max_seconds,
            lines: vec![vec![0.0; frames]; channels],
            write: 0,
        }
    }

    pub fn max_seconds(&self) -> f64 {
        self.max_seconds
    }

    /// Follow the input's channel count: what is still in the lines is
    /// mixed over.
    pub fn set_channels(&mut self, channels: usize, interpretation: ChannelInterpretation) {
        if channels == self.lines.len() {
            return;
        }
        let mut lines = vec![vec![0.0; self.lines[0].len()]; channels];
        mix(&self.lines, &mut lines, interpretation);
        self.lines = lines;
    }

    /// Delay one channel; [`Self::advance`] ends the quantum.
    pub fn process(
        &mut self,
        channel: usize,
        rate: f64,
        time: Time<'_>,
        input: &Block,
        output: &mut Block,
    ) {
        let write = self.write;
        let line = &mut self.lines[channel];
        let len = line.len();
        let read = |frame: usize, seconds: f32| {
            let frame = (write + frame) % len;
            let mut position = frame as f32 + (len as f32 - seconds.max(0.0) * rate as f32);
            if position >= len as f32 {
                position -= len as f32;
            }
            let index = position as usize;
            (index % len, position - index as f32)
        };
        // A constant delay reads one run with one interpolation weight.
        let run = match time {
            Time::Fixed(seconds) => {
                let frames = seconds.max(0.0) as f64 * rate;
                let position = (write as f64 + len as f64 - frames) % len as f64;
                Some((position as usize, position.fract() as f32))
            }
            Time::Steady(seconds) => {
                let frames = seconds.max(0.0) * rate as f32;
                (frames.fract() == 0.0).then(|| ((write + len - frames as usize) % len, 0.0))
            }
            Time::Frames(_) => None,
        };
        // Write first: delays below a quantum read this quantum's input.
        let head = QUANTUM.min(len - write);
        let audible = |x: f32| if x.abs() < f32::MIN_POSITIVE { 0.0 } else { x };
        for (d, s) in line[write..write + head].iter_mut().zip(&input[..head]) {
            *d = audible(*s);
        }
        for (d, s) in line[..QUANTUM - head].iter_mut().zip(&input[head..]) {
            *d = audible(*s);
        }
        let line = &line[..];
        match run {
            Some((start, t)) if start + QUANTUM < len => {
                let near = &line[start..start + QUANTUM];
                let far = &line[start + 1..start + 1 + QUANTUM];
                for ((y, a), b) in output.iter_mut().zip(near).zip(far) {
                    *y = a + t * (b - a);
                }
            }
            Some((start, t)) => {
                for (i, y) in output.iter_mut().enumerate() {
                    let (a, b) = (line[(start + i) % len], line[(start + i + 1) % len]);
                    *y = a + t * (b - a);
                }
            }
            None => {
                for (i, y) in output.iter_mut().enumerate() {
                    let seconds = match time {
                        Time::Fixed(s) | Time::Steady(s) => s,
                        Time::Frames(frames) => frames[i],
                    };
                    let (index, t) = read(i, seconds);
                    let next = if index + 1 == len { 0 } else { index + 1 };
                    *y = line[index] + t * (line[next] - line[index]);
                }
            }
        }
    }

    pub fn advance(&mut self) {
        self.write = (self.write + QUANTUM) % self.lines[0].len();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ChannelInterpretation::Speakers;

    #[test]
    fn delays_by_whole_and_half_frames_across_the_wrap() {
        let rate = 1000.0;
        let mut delay = Delay::new(0.3, rate, 1);
        for q in 0..12 {
            let input = std::array::from_fn(|i| (q * QUANTUM + i) as f32 + 1.0);
            let mut a = [0.0; QUANTUM];
            let time = if q % 2 == 0 {
                Time::Fixed
            } else {
                Time::Steady
            };
            delay.process(0, rate, time(0.2005), &input, &mut a);
            delay.advance();
            for (i, y) in a.iter().enumerate() {
                let at = (q * QUANTUM + i) as f32 + 1.0 - 200.5;
                let want = if at >= 1.0 { at } else { at.max(0.0) };
                assert!(
                    (y - want).abs() < 0.51 && (at < 1.0 || (y - want).abs() < 1e-3),
                    "{q}/{i}: {y} {want}"
                );
            }
        }
    }

    /// Mono echoes keep sounding (on both sides) when the input turns stereo.
    #[test]
    fn echoes_survive_a_channel_count_change() {
        let rate = 1000.0;
        let mut delay = Delay::new(0.5, rate, 1);
        let mut out = [0.0; QUANTUM];
        delay.process(0, rate, Time::Steady(0.125), &[0.5; QUANTUM], &mut out);
        delay.advance();
        delay.set_channels(2, Speakers);
        for channel in 0..2 {
            let mut side = [0.0; QUANTUM];
            delay.process(
                channel,
                rate,
                Time::Steady(0.125),
                &[0.0; QUANTUM],
                &mut side,
            );
            assert_eq!(side[..125], [0.5; 125]);
            assert_eq!(side[125..], [0.0; 3]);
        }
    }
}
