//! `DynamicsCompressorNode`: a look-ahead compressor with a soft knee and an
//! adaptive release. The curve and envelope constants are those of Chrome's
//! implementation, which the specification describes.

use std::f32::consts::FRAC_PI_2;

use super::bus::{Block, QUANTUM};

/// Look-ahead in seconds.
const PRE_DELAY: f64 = 0.006;
/// Capacity of the look-ahead buffers in frames.
const BUFFER: usize = 1024;
const METER_RELEASE: f64 = 0.325;
/// Frames that share one envelope rate.
const DIVISION: usize = 32;
/// Polynomial of the adaptive release time over the compression difference,
/// as a factor of the `release` parameter.
const RELEASE: [f32; 5] = {
    const ZONES: [f64; 4] = [0.09, 0.16, 0.42, 0.98];
    const fn row(k: [f64; 4]) -> f32 {
        (k[0] * ZONES[0] + k[1] * ZONES[1] + k[2] * ZONES[2] + k[3] * ZONES[3]) as f32
    }
    [
        row([1.0, 0.0, 0.0, 0.0]),
        row([
            -1.5788320352845888,
            2.3305837032074286,
            -0.9141194204840429,
            0.1623677525612032,
        ]),
        row([
            0.5334142869106424,
            -1.272736789213631,
            0.9258856042207512,
            -0.18656310191776226,
        ]),
        row([
            0.08783463138207234,
            -0.1694162967925622,
            0.08588057951595272,
            -0.00429891410546283,
        ]),
        row([
            -0.042416883008123074,
            0.1115693827987602,
            -0.09764676325265872,
            0.028494263462021576,
        ]),
    ]
};

fn to_linear(db: f32) -> f32 {
    10f32.powf(0.05 * db)
}

fn to_db(linear: f32) -> f32 {
    20.0 * linear.log10()
}

fn finite_or(x: f32, default: f32) -> f32 {
    if x.is_finite() { x } else { default }
}

/// The static curve: linear, a knee, then `slope`.
struct Curve {
    /// Threshold, knee and ratio it was computed for.
    key: [f32; 3],
    threshold: f32,
    knee_end: f32,
    knee_end_db: f32,
    knee_end_output_db: f32,
    slope: f32,
    k: f32,
}

impl Curve {
    fn new(key: [f32; 3]) -> Curve {
        let [threshold_db, knee_db, ratio] = key;
        let mut curve = Curve {
            key,
            threshold: to_linear(threshold_db),
            knee_end: to_linear(threshold_db + knee_db),
            knee_end_db: threshold_db + knee_db,
            knee_end_output_db: 0.0,
            slope: 1.0 / ratio,
            k: 5.0,
        };
        // Find the knee whose slope at its end is `1 / ratio`.
        let x = curve.knee_end;
        if x >= curve.threshold {
            let x2 = x * 1.001;
            let (mut low, mut high) = (0.1f32, 10_000.0f32);
            for _ in 0..15 {
                let rise = to_db(curve.knee(x2)) - to_db(curve.knee(x));
                if rise / (to_db(x2) - to_db(x)) < curve.slope {
                    high = curve.k;
                } else {
                    low = curve.k;
                }
                curve.k = (low * high).sqrt();
            }
        }
        curve.knee_end_output_db = to_db(curve.knee(curve.knee_end));
        curve
    }

    fn knee(&self, x: f32) -> f32 {
        if x < self.threshold {
            x
        } else {
            self.threshold + (1.0 - (-self.k * (x - self.threshold)).exp()) / self.k
        }
    }

    fn output(&self, x: f32) -> f32 {
        if x < self.knee_end {
            self.knee(x)
        } else {
            to_linear(self.knee_end_output_db + self.slope * (to_db(x) - self.knee_end_db))
        }
    }
}

pub struct Compressor {
    curve: Curve,
    delayed: [Box<[f32; BUFFER]>; 2],
    write: usize,
    detector: f32,
    gain: f32,
    /// Largest difference since the attack began.
    attack_difference: Option<f32>,
    /// `reduction` in dB.
    pub reduction: f32,
}

impl Compressor {
    pub fn new() -> Compressor {
        Compressor {
            curve: Curve::new([-24.0, 30.0, 12.0]),
            delayed: [Box::new([0.0; BUFFER]), Box::new([0.0; BUFFER])],
            write: 0,
            detector: 0.0,
            gain: 1.0,
            attack_difference: None,
            reduction: 0.0,
        }
    }

    /// Seconds of look-ahead plus metering release.
    pub fn tail() -> f64 {
        PRE_DELAY + 5.0 * METER_RELEASE
    }

    /// `params`: threshold, knee, ratio, attack and release. A mono input
    /// fills both output channels.
    pub fn process(&mut self, rate: f64, params: [f32; 5], input: &[Block], output: &mut [Block]) {
        let [threshold, knee, ratio, attack, release] = params;
        let key = [threshold, knee, ratio];
        if self.curve.key != key {
            self.curve = Curve::new(key);
        }
        let rate_f32 = rate as f32;
        let makeup = (1.0 / self.curve.output(1.0)).powf(0.6);
        let attack_frames = attack.max(0.001) * rate_f32;
        let release_frames = rate_f32 * release;
        let saturation_release = 0.0025 * rate_f32;
        let meter = (1.0 - (-1.0 / (rate * METER_RELEASE)).exp()) as f32;
        let lookahead = ((PRE_DELAY as f32 * rate_f32) as usize).min(BUFFER - 1);
        let sources = [&input[0], &input[input.len().min(2) - 1]];

        for start in (0..QUANTUM).step_by(DIVISION) {
            self.detector = finite_or(self.detector, 1.0);
            let wanted = self.detector.asin() / FRAC_PI_2;
            let releasing = wanted > self.gain;
            let mut difference = if wanted == 0.0 {
                if releasing { -1.0 } else { 1.0 }
            } else {
                to_db(self.gain / wanted)
            };
            let envelope = if releasing {
                self.attack_difference = None;
                difference = finite_or(difference, -1.0);
                let x = 0.25 * (difference.clamp(-12.0, 0.0) + 12.0);
                let frames = RELEASE.iter().rev().fold(0.0, |sum, c| sum * x + c) * release_frames;
                to_linear(5.0 / frames)
            } else {
                difference = finite_or(difference, 1.0);
                let largest = self.attack_difference.unwrap_or(difference).max(difference);
                self.attack_difference = Some(largest);
                1.0 - (0.25 / largest.max(0.5)).powf(1.0 / attack_frames)
            };
            for i in start..start + DIVISION {
                let level = sources[0][i].abs().max(sources[1][i].abs());
                for (delayed, source) in self.delayed.iter_mut().zip(sources) {
                    delayed[self.write] = source[i];
                }
                let attenuation = if level <= 0.0001 {
                    1.0
                } else {
                    self.curve.output(level) / level
                };
                let rate = if attenuation > self.detector {
                    let db = (-to_db(attenuation)).max(2.0);
                    to_linear(db / saturation_release) - 1.0
                } else {
                    1.0
                };
                self.detector += (attenuation - self.detector) * rate;
                self.detector = finite_or(self.detector.min(1.0), 1.0);
                if envelope < 1.0 {
                    self.gain += (wanted - self.gain) * envelope;
                } else {
                    self.gain = (self.gain * envelope).min(1.0);
                }
                let warped = (FRAC_PI_2 * self.gain).sin();
                let reduction = to_db(warped);
                if reduction < self.reduction {
                    self.reduction = reduction;
                } else {
                    self.reduction += (reduction - self.reduction) * meter;
                }
                let read = (self.write + BUFFER - lookahead) % BUFFER;
                for (delayed, out) in self.delayed.iter().zip(&mut *output) {
                    out[i] = delayed[read] * makeup * warped;
                }
                self.write = (self.write + 1) % BUFFER;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(level: f32) -> (f32, f32) {
        let mut c = Compressor::new();
        let mut out = [[0.0; QUANTUM]; 2];
        for _ in 0..400 {
            c.process(
                48_000.0,
                [-24.0, 0.0, 12.0, 0.003, 0.25],
                &[[level; QUANTUM]],
                &mut out,
            );
        }
        assert_eq!(out[0], out[1]);
        (out[0][QUANTUM - 1], c.reduction)
    }

    /// Above the threshold 12 dB more input gives about 1 dB more output.
    #[test]
    fn loud_input_is_compressed_by_the_ratio() {
        let ((quiet, low), (loud, high)) = (run(0.25), run(1.0));
        let gained = to_db(loud) - to_db(quiet);
        assert!((gained - 1.0).abs() < 0.1, "{gained} dB");
        assert!(high < low && low < 0.0, "{low} {high}");
        // Below it nothing is reduced once the start has been released.
        assert!(run(0.01).1 > low / 10.0);
    }
}
