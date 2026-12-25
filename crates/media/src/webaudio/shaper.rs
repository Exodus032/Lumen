//! `WaveShaperNode`: a curve lookup, optionally at two or four times the
//! context's rate.

use super::bus::{Block, QUANTUM};

/// Taps of the half-band interpolation and decimation filters' odd phase.
const TAPS: usize = 128;

fn sinc_window(i: f64, center: f64, scale: f64, x: f64) -> f32 {
    use std::f64::consts::{PI, TAU};
    let s = scale * PI * (i - center);
    let sinc = if s == 0.0 { 1.0 } else { s.sin() / s };
    (scale * sinc * (0.42 - 0.5 * (TAU * x).cos() + 0.08 * (2.0 * TAU * x).cos())) as f32
}

/// FIR filter over blocks of `N` samples with `TAPS` coefficients.
struct Fir<const N: usize> {
    history: [f32; TAPS],
}

impl<const N: usize> Fir<N> {
    fn run(&mut self, taps: &[f32; TAPS], input: &[f32], output: &mut [f32]) {
        let mut line = [0.0f32; TAPS + 512];
        let line = &mut line[..TAPS + N];
        line[..TAPS].copy_from_slice(&self.history);
        line[TAPS..].copy_from_slice(input);
        output.fill(0.0);
        for (k, tap) in taps.iter().enumerate() {
            for (y, x) in output.iter_mut().zip(&line[TAPS - k..]) {
                *y += tap * x;
            }
        }
        self.history.copy_from_slice(&line[N..]);
    }
}

/// Doubles the rate of blocks of `N` samples: even samples are the delayed
/// input, odd ones lie half a sample later.
struct Up<const N: usize> {
    fir: Fir<N>,
    delayed: [f32; TAPS / 2],
}

impl<const N: usize> Up<N> {
    const NEW: Up<N> = Up {
        fir: Fir {
            history: [0.0; TAPS],
        },
        delayed: [0.0; TAPS / 2],
    };

    fn run(&mut self, taps: &[f32; TAPS], input: &[f32], output: &mut [f32]) {
        let mut odd = [0.0f32; 256];
        let odd = &mut odd[..N];
        self.fir.run(taps, input, odd);
        let keep = TAPS / 2;
        let even = self.delayed.iter().chain(input);
        for ((pair, even), odd) in output.chunks_exact_mut(2).zip(even).zip(&*odd) {
            pair[0] = *even;
            pair[1] = *odd;
        }
        self.delayed.copy_from_slice(&input[N - keep..]);
    }
}

/// Halves the rate to blocks of `N` samples.
struct Down<const N: usize> {
    fir: Fir<N>,
    /// The last `TAPS` input samples.
    delayed: [f32; TAPS],
}

impl<const N: usize> Down<N> {
    const NEW: Down<N> = Down {
        fir: Fir {
            history: [0.0; TAPS],
        },
        delayed: [0.0; TAPS],
    };

    fn run(&mut self, taps: &[f32; TAPS], input: &[f32], output: &mut [f32]) {
        let mut line = [0.0f32; TAPS + 512];
        let line = &mut line[..TAPS + 2 * N];
        line[..TAPS].copy_from_slice(&self.delayed);
        line[TAPS..].copy_from_slice(input);
        let mut odd = [0.0f32; 256];
        let odd = &mut odd[..N];
        for (o, pair) in odd.iter_mut().zip(line[TAPS - 1..].chunks_exact(2)) {
            *o = pair[0];
        }
        self.fir.run(taps, odd, output);
        for (y, pair) in output.iter_mut().zip(line.chunks_exact(2)) {
            *y += 0.5 * pair[0];
        }
        self.delayed.copy_from_slice(&line[2 * N..]);
    }
}

/// One channel's rate conversion state.
struct Resamplers {
    up: Up<128>,
    down: Down<128>,
    up2: Up<256>,
    down2: Down<256>,
}

pub struct Shaper {
    curve: Vec<f32>,
    /// 0 none, 1 double, 2 quadruple rate.
    oversample: u8,
    up_taps: [f32; TAPS],
    down_taps: [f32; TAPS],
    channels: Vec<Resamplers>,
}

impl Shaper {
    pub fn new() -> Shaper {
        let n = TAPS as f64;
        Shaper {
            curve: Vec::new(),
            oversample: 0,
            up_taps: std::array::from_fn(|i| {
                let i = i as f64 + 0.5;
                sinc_window(i, n / 2.0, 1.0, i / n)
            }),
            down_taps: std::array::from_fn(|i| {
                let i = (2 * i + 1) as f64;
                sinc_window(i, n, 0.5, i / (2.0 * n))
            }),
            channels: Vec::new(),
        }
    }

    pub fn set_curve(&mut self, curve: Vec<f32>) {
        self.curve = curve;
    }

    pub fn set_oversample(&mut self, oversample: u8) {
        if self.oversample != oversample {
            self.oversample = oversample;
            self.channels.clear();
        }
    }

    /// Seconds the node sounds on after its input: forever when the curve
    /// maps silence to something else.
    pub fn tail(&self, rate: f64) -> f64 {
        if !self.curve.is_empty() && self.shape(0.0) != 0.0 {
            return f64::INFINITY;
        }
        match self.oversample {
            0 => 0.0,
            1 => TAPS as f64 / rate,
            _ => 1.5 * TAPS as f64 / rate,
        }
    }

    fn shape(&self, x: f32) -> f32 {
        let last = self.curve.len() - 1;
        let v = ((x + 1.0) * (0.5 * last as f32)).clamp(0.0, last as f32);
        let i = v as usize;
        let (a, b) = (self.curve[i], self.curve[(i + 1).min(last)]);
        a + (v - i as f32) * (b - a)
    }

    pub fn process(&mut self, input: &[Block], output: &mut [Block]) {
        if self.curve.is_empty() {
            output.copy_from_slice(input);
            return;
        }
        if self.oversample == 0 {
            for (x, y) in input.iter().flatten().zip(output.iter_mut().flatten()) {
                *y = self.shape(*x);
            }
            return;
        }
        if self.channels.len() != input.len() {
            self.channels.clear();
            self.channels.resize_with(input.len(), || Resamplers {
                up: Up::NEW,
                down: Down::NEW,
                up2: Up::NEW,
                down2: Down::NEW,
            });
        }
        let mut channels = std::mem::take(&mut self.channels);
        for ((state, input), output) in channels.iter_mut().zip(input).zip(output) {
            let mut double = [0.0; 2 * QUANTUM];
            state.up.run(&self.up_taps, input, &mut double);
            if self.oversample == 1 {
                for v in &mut double {
                    *v = self.shape(*v);
                }
            } else {
                let mut quad = [0.0; 4 * QUANTUM];
                state.up2.run(&self.up_taps, &double, &mut quad);
                for v in &mut quad {
                    *v = self.shape(*v);
                }
                state.down2.run(&self.down_taps, &quad, &mut double);
            }
            state.down.run(&self.down_taps, &double, output);
        }
        self.channels = channels;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With an identity curve oversampling only delays the signal.
    #[test]
    fn oversampling_reconstructs_the_signal() {
        for (oversample, delay) in [(1u8, 128usize), (2, 192)] {
            let mut shaper = Shaper::new();
            shaper.set_curve(vec![-1.0, 0.0, 1.0]);
            shaper.set_oversample(oversample);
            let signal = |n: usize| (n as f32 * 0.11).sin() * 0.7;
            let mut out = Vec::new();
            for q in 0..8 {
                let input = [std::array::from_fn(|i| signal(q * QUANTUM + i))];
                let mut block = [[0.0; QUANTUM]];
                shaper.process(&input, &mut block);
                out.extend_from_slice(&block[0]);
            }
            for (n, got) in out.iter().enumerate().skip(512) {
                let want = signal(n - delay);
                assert!(
                    (got - want).abs() < 2e-3,
                    "{oversample}x {n}: {got} vs {want}"
                );
            }
        }
    }

    #[test]
    fn curve_is_interpolated_and_clamped() {
        let mut shaper = Shaper::new();
        shaper.set_curve(vec![-0.5, 0.0, 1.0]);
        let mut input = [[0.0; QUANTUM]];
        input[0][..4].copy_from_slice(&[-3.0, -0.5, 0.25, 2.0]);
        let mut output = [[9.0; QUANTUM]];
        shaper.process(&input, &mut output);
        assert_eq!(output[0][..5], [-0.5, -0.25, 0.25, 1.0, 0.0]);
    }
}
