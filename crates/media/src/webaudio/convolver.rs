//! `ConvolverNode`: uniformly partitioned FFT convolution without latency.

use super::bus::{Block, QUANTUM};
use super::fft::RealFft;

const FFT: usize = 2 * QUANTUM;
const BINS: usize = QUANTUM + 1;

/// The spectrum of one block padded to twice its length.
#[derive(Clone)]
struct Spectrum {
    re: [f32; BINS],
    im: [f32; BINS],
}

impl Spectrum {
    const ZERO: Spectrum = Spectrum {
        re: [0.0; BINS],
        im: [0.0; BINS],
    };

    fn add_product(&mut self, a: &Spectrum, b: &Spectrum) {
        for k in 0..BINS {
            self.re[k] += a.re[k] * b.re[k] - a.im[k] * b.im[k];
            self.im[k] += a.re[k] * b.im[k] + a.im[k] * b.re[k];
        }
    }
}

/// An impulse response ready for convolution, with the running state.
pub struct Reverb {
    fft: RealFft,
    /// Per response channel: the spectra of its blocks.
    response: Vec<Vec<Spectrum>>,
    /// Per input channel: the spectra of the latest input blocks (a ring).
    history: [Vec<Spectrum>; 2],
    newest: usize,
    /// Mono quanta in a row. Once they fill the ring both histories are the
    /// same and only the first is kept up.
    mono: usize,
    /// Per output channel: the second half of the last inverse transform.
    overlap: [Block; 2],
    frames: usize,
}

impl Reverb {
    /// `None` without samples. The response must have the context's rate.
    pub fn new(channels: &[Vec<f32>], rate: f64, normalize: bool) -> Option<Reverb> {
        let frames = channels.first().map_or(0, Vec::len);
        if frames == 0 {
            return None;
        }
        let scale = if normalize {
            normalization(channels, frames, rate)
        } else {
            1.0
        };
        let fft = RealFft::new(FFT);
        let mut scratch = [0.0; FFT];
        let response: Vec<Vec<Spectrum>> = channels
            .iter()
            .map(|channel| {
                channel
                    .chunks(QUANTUM)
                    .map(|chunk| {
                        let mut padded = [0.0; FFT];
                        for (p, s) in padded.iter_mut().zip(chunk) {
                            *p = s * scale;
                        }
                        let mut spectrum = Spectrum::ZERO;
                        fft.forward(&padded, &mut spectrum.re, &mut spectrum.im, &mut scratch);
                        spectrum
                    })
                    .collect()
            })
            .collect();
        let blocks = response[0].len();
        Some(Reverb {
            fft,
            response,
            history: [vec![Spectrum::ZERO; blocks], vec![Spectrum::ZERO; blocks]],
            newest: 0,
            mono: blocks,
            overlap: [[0.0; QUANTUM]; 2],
            frames,
        })
    }

    pub fn response_channels(&self) -> usize {
        self.response.len()
    }

    /// Length of the response.
    pub fn frames(&self) -> usize {
        self.frames
    }

    /// Convolve one or two input channels. The output is mono for a mono
    /// input and response, else stereo; four response channels are the
    /// matrix L→L, L→R, R→L, R→R. A mono input feeds both sides, each
    /// after its own past.
    pub fn process(&mut self, input: &[Block], output: &mut [Block]) {
        let blocks = self.response[0].len();
        self.newest = (self.newest + blocks - 1) % blocks;
        let mut scratch = [0.0; FFT];
        let [left, right] = &mut self.history;
        if input.len() == 2 && self.mono >= blocks {
            right.clone_from_slice(left);
        }
        for (history, input) in [&mut *left, &mut *right].into_iter().zip(input) {
            let mut padded = [0.0; FFT];
            padded[..QUANTUM].copy_from_slice(input);
            let slot = &mut history[self.newest];
            self.fft
                .forward(&padded, &mut slot.re, &mut slot.im, &mut scratch);
        }
        let right = if input.len() == 2 {
            self.mono = 0;
            1
        } else if self.mono < blocks {
            right[self.newest].clone_from(&left[self.newest]);
            self.mono += 1;
            1
        } else {
            0
        };
        for (side, output) in output.iter_mut().enumerate() {
            // (input channel, response channel) pairs summed into this side.
            let paths: &[(usize, usize)] = match self.response.len() {
                4 => &[(0, side), (right, 2 + side)],
                2 => &[(side.min(right), side)],
                _ => &[(side.min(right), 0)],
            };
            let mut sum = Spectrum::ZERO;
            for &(from, response) in paths {
                let (newer, older) = self.history[from].split_at(self.newest);
                for (x, h) in older.iter().chain(newer).zip(&self.response[response]) {
                    sum.add_product(x, h);
                }
            }
            let mut wet = [0.0; FFT];
            self.fft.inverse(&sum.re, &sum.im, &mut wet, &mut scratch);
            let overlap = &mut self.overlap[side];
            for i in 0..QUANTUM {
                output[i] = wet[i] + overlap[i];
            }
            overlap.copy_from_slice(&wet[QUANTUM..]);
        }
    }
}

/// The scale that makes responses of any level and length sound about as
/// loud as the dry signal.
fn normalization(channels: &[Vec<f32>], frames: usize, rate: f64) -> f32 {
    let power: f64 = channels
        .iter()
        .flatten()
        .map(|&s| s as f64 * s as f64)
        .sum();
    let rms = (power / (channels.len() * frames) as f64).sqrt();
    let rms = if rms.is_finite() {
        rms.max(0.000125)
    } else {
        0.000125
    };
    let mut scale = 10f64.powf(-58.0 * 0.05) / rms * 44_100.0 / rate;
    if channels.len() == 4 {
        scale *= 0.5;
    }
    scale as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(seed: usize, n: usize) -> Vec<f32> {
        (0..n)
            .map(|i| (((i + seed) * 7919 + i * i) % 257) as f32 / 128.0 - 1.0)
            .collect()
    }

    /// The partitioned result equals the convolution sum, from frame 0 on.
    #[test]
    fn equals_direct_convolution() {
        for length in [1usize, 128, 129, 700] {
            let response = noise(3, length);
            let input = noise(11, 8 * QUANTUM);
            let mut reverb = Reverb::new(std::slice::from_ref(&response), 48_000.0, false).unwrap();
            for (q, chunk) in input.chunks(QUANTUM).enumerate() {
                let mut out = [[0.0; QUANTUM]];
                reverb.process(&[chunk.try_into().unwrap()], &mut out);
                for (i, y) in out[0].iter().enumerate() {
                    let n = q * QUANTUM + i;
                    let want: f32 = (0..length.min(n + 1))
                        .map(|k| response[k] * input[n - k])
                        .sum();
                    assert!(
                        (y - want).abs() < 2e-3,
                        "{length}: frame {n}: {y} vs {want}"
                    );
                }
            }
        }
    }

    #[test]
    fn four_channel_responses_are_a_matrix() {
        let tap = |gain: f32| vec![gain];
        let mut reverb =
            Reverb::new(&[tap(1.0), tap(2.0), tap(10.0), tap(20.0)], 48_000.0, false).unwrap();
        let mut out = [[0.0; QUANTUM]; 2];
        reverb.process(&[[1.0; QUANTUM], [0.1; QUANTUM]], &mut out);
        assert!((out[0][9] - 2.0).abs() < 1e-5);
        assert!((out[1][9] - 4.0).abs() < 1e-5);
    }
}
