//! `BiquadFilterNode` and `IIRFilterNode`.

use super::bus::{Block, QUANTUM};

/// Seconds after which a filter's ringing counts as over.
const MAX_TAIL: f64 = 30.0;
/// Quietest ringing that still counts (16-bit resolution).
const TAIL_LEVEL: f64 = 1.0 / 32_768.0;

/// Denormal state would make every following frame slow.
fn flush(value: f64) -> f64 {
    if value.abs() < f32::MIN_POSITIVE as f64 {
        0.0
    } else {
        value
    }
}

/// Coefficients normalized to `a0 == 1`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Coefficients {
    b: [f64; 3],
    a: [f64; 2],
}

/// `BiquadFilterNode.type` option values: lowpass, highpass, bandpass,
/// lowshelf, highshelf, peaking, notch, allpass.
pub fn coefficients(
    kind: u8,
    frequency: f32,
    nyquist: f64,
    detune: f32,
    q: f32,
    gain: f32,
) -> Coefficients {
    let scale = |k: f64| Coefficients {
        b: [k, 0.0, 0.0],
        a: [0.0; 2],
    };
    let new = |b: [f64; 3], a: [f64; 3]| Coefficients {
        b: b.map(|b| b / a[0]),
        a: [a[1] / a[0], a[2] / a[0]],
    };
    let mut frequency = frequency as f64 / nyquist;
    if detune != 0.0 {
        frequency *= (detune as f64 / 1200.0).exp2();
    }
    let frequency = frequency.clamp(0.0, 1.0);
    let (q, gain) = (q as f64, gain as f64);
    let w = std::f64::consts::PI * frequency;
    let (sin, cos) = w.sin_cos();
    let inside = frequency > 0.0 && frequency < 1.0;
    let amplitude = || 10f64.powf(gain / 40.0);
    match kind {
        0 | 1 => {
            let low = kind == 0;
            if !inside {
                // The whole spectrum passes or none of it.
                return scale(((frequency == 1.0) == low) as u8 as f64);
            }
            // Q is a resonance in decibels here.
            let alpha = sin / (2.0 * 10f64.powf(q / 20.0));
            let (beta, sign) = if low {
                ((1.0 - cos) / 2.0, 1.0)
            } else {
                ((1.0 + cos) / 2.0, -1.0)
            };
            new(
                [beta, sign * 2.0 * beta, beta],
                [1.0 + alpha, -2.0 * cos, 1.0 - alpha],
            )
        }
        3 | 4 => {
            let low = kind == 3;
            let a = amplitude();
            if !inside {
                return scale(if (frequency == 1.0) == low {
                    a * a
                } else {
                    1.0
                });
            }
            let sign = if low { 1.0 } else { -1.0 };
            let k = cos * sign;
            // Shelf slope 1.
            let k2 = 2.0 * a.sqrt() * 0.5 * sin * std::f64::consts::SQRT_2;
            let (plus, minus) = (a + 1.0, a - 1.0);
            new(
                [
                    a * (plus - minus * k + k2),
                    sign * 2.0 * a * (minus - plus * k),
                    a * (plus - minus * k - k2),
                ],
                [
                    plus + minus * k + k2,
                    sign * -2.0 * (minus + plus * k),
                    plus + minus * k - k2,
                ],
            )
        }
        _ => {
            if !inside {
                return scale(if kind == 2 { 0.0 } else { 1.0 });
            }
            if q <= 0.0 {
                return scale(match kind {
                    5 => amplitude().powi(2),
                    6 => 0.0,
                    7 => -1.0,
                    _ => 1.0,
                });
            }
            let alpha = sin / (2.0 * q);
            let a = [1.0 + alpha, -2.0 * cos, 1.0 - alpha];
            match kind {
                2 => new([alpha, 0.0, -alpha], a),
                5 => {
                    let g = amplitude();
                    new(
                        [1.0 + alpha * g, -2.0 * cos, 1.0 - alpha * g],
                        [1.0 + alpha / g, -2.0 * cos, 1.0 - alpha / g],
                    )
                }
                6 => new([1.0, -2.0 * cos, 1.0], a),
                _ => new([1.0 - alpha, -2.0 * cos, 1.0 + alpha], a),
            }
        }
    }
}

impl Coefficients {
    /// Frames until the ringing has decayed.
    fn tail_frames(&self) -> f64 {
        // The slowest pole's radius sets the decay.
        let [a1, a2] = self.a;
        let discriminant = a1 * a1 - 4.0 * a2;
        let radius = if discriminant >= 0.0 {
            (a1.abs() + discriminant.sqrt()) / 2.0
        } else {
            a2.sqrt()
        };
        if radius == 0.0 {
            2.0
        } else if radius < 1.0 {
            2.0 + TAIL_LEVEL.ln() / radius.ln()
        } else {
            f64::INFINITY
        }
    }
}

/// Magnitude and phase of a rational transfer function at `frequencies`
/// (Hz); NaN outside `0..=nyquist`.
pub fn frequency_response(
    b: &[f64],
    a: &[f64],
    nyquist: f64,
    frequencies: &[f32],
) -> (Vec<f32>, Vec<f32>) {
    let evaluate = |coefficients: &[f64], (zr, zi): (f64, f64)| {
        coefficients.iter().rev().fold((0.0, 0.0), |(r, i), &c| {
            (r * zr - i * zi + c, r * zi + i * zr)
        })
    };
    frequencies
        .iter()
        .map(|&f| {
            let f = f as f64 / nyquist;
            if !(0.0..=1.0).contains(&f) {
                return (f32::NAN, f32::NAN);
            }
            let (sin, cos) = (-std::f64::consts::PI * f).sin_cos();
            let (nr, ni) = evaluate(b, (cos, sin));
            let (dr, di) = evaluate(a, (cos, sin));
            let scale = 1.0 / (dr * dr + di * di);
            let (re, im) = ((nr * dr + ni * di) * scale, (ni * dr - nr * di) * scale);
            (re.hypot(im) as f32, im.atan2(re) as f32)
        })
        .unzip()
}

impl Coefficients {
    pub fn response(&self, nyquist: f64, frequencies: &[f32]) -> (Vec<f32>, Vec<f32>) {
        let [a1, a2] = self.a;
        frequency_response(&self.b, &[1.0, a1, a2], nyquist, frequencies)
    }
}

/// `x[n-1]`, `x[n-2]`, `y[n-1]`, `y[n-2]` of one channel.
type History = [f64; 4];

pub struct Biquad {
    pub kind: u8,
    history: Vec<History>,
    /// Seconds of ringing with the last coefficients.
    pub tail: f64,
    /// Inputs of the cached coefficients.
    key: Option<(u8, [f32; 4])>,
    cached: Coefficients,
}

impl Biquad {
    pub fn new() -> Biquad {
        Biquad {
            kind: 0,
            history: Vec::new(),
            tail: MAX_TAIL,
            key: None,
            cached: coefficients(0, 350.0, 24_000.0, 0.0, 1.0, 0.0),
        }
    }

    pub fn reset(&mut self) {
        self.history.fill([0.0; 4]);
    }

    /// `values(frame)` gives frequency, detune, Q and gain; it is asked for
    /// every frame when `varying`, else once.
    pub fn process(
        &mut self,
        rate: f64,
        varying: bool,
        values: impl Fn(usize) -> [f32; 4],
        input: &[Block],
        output: &mut [Block],
    ) {
        if self.history.len() != input.len() {
            self.history.clear();
            self.history.resize(input.len(), [0.0; 4]);
        }
        let nyquist = rate / 2.0;
        let compute = |kind: u8, [f, d, q, g]: [f32; 4]| coefficients(kind, f, nyquist, d, q, g);
        if varying {
            self.key = None;
            for k in 0..QUANTUM {
                self.cached = compute(self.kind, values(k));
                for ((h, x), y) in self.history.iter_mut().zip(input).zip(&mut *output) {
                    y[k] = step(&self.cached, h, x[k]);
                }
            }
            self.tail = (self.cached.tail_frames() / rate).min(MAX_TAIL);
        } else {
            let key = (self.kind, values(0));
            if self.key != Some(key) {
                self.key = Some(key);
                self.cached = compute(self.kind, key.1);
                self.tail = (self.cached.tail_frames() / rate).min(MAX_TAIL);
            }
            let c = self.cached;
            for ((h, x), y) in self.history.iter_mut().zip(input).zip(output) {
                let mut state = *h;
                for (x, y) in x.iter().zip(y) {
                    *y = step(&c, &mut state, *x);
                }
                *h = state;
            }
        }
        for h in &mut self.history {
            *h = h.map(flush);
        }
    }
}

fn step(c: &Coefficients, h: &mut History, x: f32) -> f32 {
    let [x1, x2, y1, y2] = *h;
    let x = x as f64;
    let y = (c.b[0] * x + c.b[1] * x1 + c.b[2] * x2 - c.a[0] * y1 - c.a[1] * y2) as f32;
    *h = [x, x1, y as f64, y1];
    y
}

/// Filter coefficients of an `IIRFilterNode` (up to 20 each).
pub struct Iir {
    feedforward: Vec<f64>,
    feedback: Vec<f64>,
    /// Per channel: the last inputs and outputs, newest first.
    history: Vec<([f64; IIR_ORDER], [f64; IIR_ORDER])>,
}

const IIR_ORDER: usize = 20;

impl Iir {
    pub fn new(mut feedforward: Vec<f64>, mut feedback: Vec<f64>) -> Iir {
        let scale = feedback
            .first()
            .copied()
            .filter(|&a| a != 0.0)
            .unwrap_or(1.0);
        for c in feedforward.iter_mut().chain(&mut feedback) {
            *c /= scale;
        }
        feedforward.truncate(IIR_ORDER);
        feedback.truncate(IIR_ORDER);
        Iir {
            feedforward,
            feedback,
            history: Vec::new(),
        }
    }

    pub fn process(&mut self, input: &[Block], output: &mut [Block]) {
        if self.history.len() != input.len() {
            self.history.clear();
            self.history
                .resize(input.len(), ([0.0; IIR_ORDER], [0.0; IIR_ORDER]));
        }
        for (((xs, ys), x), y) in self.history.iter_mut().zip(input).zip(output) {
            for (x, y) in x.iter().zip(y) {
                xs.copy_within(..IIR_ORDER - 1, 1);
                xs[0] = *x as f64;
                let mut v = 0.0;
                for (b, x) in self.feedforward.iter().zip(&*xs) {
                    v += b * x;
                }
                for (a, y) in self.feedback.iter().skip(1).zip(&*ys) {
                    v -= a * y;
                }
                ys.copy_within(..IIR_ORDER - 1, 1);
                ys[0] = v;
                *y = v as f32;
            }
            for v in ys {
                *v = flush(*v);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channels_are_filtered_independently() {
        let mut filter = Biquad::new();
        let mut input = [[0.0; QUANTUM]; 3];
        input[0][0] = 1.0;
        input[2][5] = 1.0;
        let mut output = [[1.0; QUANTUM]; 3];
        filter.process(
            48_000.0,
            false,
            |_| [1000.0, 0.0, 1.0, 0.0],
            &input,
            &mut output,
        );
        assert!(output[1].iter().all(|&y| y == 0.0));
        assert!(output[0][3] > 0.0);
        assert_eq!(output[0][..100], output[2][5..105]);
    }

    /// Per-frame coefficients that do not change equal constant ones.
    #[test]
    fn varying_and_constant_paths_agree() {
        let mut input = [[0.0; QUANTUM]; 2];
        for (i, v) in input.iter_mut().flatten().enumerate() {
            *v = ((i * 37) % 19) as f32 / 9.0 - 1.0;
        }
        for kind in 0..8 {
            let run = |varying| {
                let mut filter = Biquad::new();
                filter.kind = kind;
                let mut output = [[0.0; QUANTUM]; 2];
                filter.process(
                    48_000.0,
                    varying,
                    |_| [900.0, 100.0, 2.0, 5.0],
                    &input,
                    &mut output,
                );
                output
            };
            assert_eq!(run(true), run(false), "type {kind}");
        }
    }

    #[test]
    fn response_of_a_lowpass() {
        let c = coefficients(0, 1000.0, 24_000.0, 0.0, 0.0, 0.0);
        let (mag, phase) = c.response(24_000.0, &[0.0, 1000.0, 24_000.0, 30_000.0]);
        assert!((mag[0] - 1.0).abs() < 1e-6);
        assert!((mag[1] - 1.0).abs() < 1e-3);
        assert!((phase[1] + std::f32::consts::FRAC_PI_2).abs() < 1e-3);
        assert!(mag[2] < 1e-6 && mag[3].is_nan());
    }
}
