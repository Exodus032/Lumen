//! FFTs (wavetables, convolution, analysers) and the `AnalyserNode` byte and
//! float transforms.

use std::f64::consts::TAU;

/// A radix-2 complex FFT of one power-of-two size; the twiddle factors come
/// from `f64`, so large transforms keep `f32` accuracy.
struct Fft {
    /// `cos`/`-sin` of `k / size` turns, `k < size / 2`.
    cos: Vec<f32>,
    sin: Vec<f32>,
    /// Bit-reversed index of every element.
    reversed: Vec<u32>,
}

impl Fft {
    fn new(size: usize) -> Fft {
        assert!(size.is_power_of_two());
        let bits = size.ilog2();
        let twiddle = |k: usize| TAU * k as f64 / size as f64;
        Fft {
            cos: (0..size / 2).map(|k| twiddle(k).cos() as f32).collect(),
            sin: (0..size / 2).map(|k| -twiddle(k).sin() as f32).collect(),
            reversed: (0..size as u32)
                .map(|i| {
                    if bits == 0 {
                        0
                    } else {
                        i.reverse_bits() >> (32 - bits)
                    }
                })
                .collect(),
        }
    }

    /// Forward transform in place. Swapping `re` and `im` gives the
    /// (unscaled) inverse.
    fn run(&self, re: &mut [f32], im: &mut [f32]) {
        let size = self.reversed.len();
        let (re, im) = (&mut re[..size], &mut im[..size]);
        for (i, &j) in self.reversed.iter().enumerate() {
            let j = j as usize;
            if i < j {
                re.swap(i, j);
                im.swap(i, j);
            }
        }
        let mut half = 1;
        while half < size {
            let stride = size / (2 * half);
            for (re, im) in re
                .chunks_exact_mut(2 * half)
                .zip(im.chunks_exact_mut(2 * half))
            {
                let (re0, re1) = re.split_at_mut(half);
                let (im0, im1) = im.split_at_mut(half);
                for k in 0..half {
                    let (c, s) = (self.cos[k * stride], self.sin[k * stride]);
                    let r = re1[k] * c - im1[k] * s;
                    let i = re1[k] * s + im1[k] * c;
                    re1[k] = re0[k] - r;
                    im1[k] = im0[k] - i;
                    re0[k] += r;
                    im0[k] += i;
                }
            }
            half *= 2;
        }
    }
}

/// FFT of `size` real samples to `size / 2 + 1` bins and back, through a
/// complex transform of half the size.
pub struct RealFft {
    half: Fft,
    /// `cos`/`sin` of `k / size` turns, `k <= size / 2`.
    cos: Vec<f32>,
    sin: Vec<f32>,
}

impl RealFft {
    pub fn new(size: usize) -> RealFft {
        let h = size / 2;
        let turn = |k: usize| TAU * k as f64 / size as f64;
        RealFft {
            half: Fft::new(h),
            cos: (0..=h).map(|k| turn(k).cos() as f32).collect(),
            sin: (0..=h).map(|k| turn(k).sin() as f32).collect(),
        }
    }

    pub fn size(&self) -> usize {
        2 * (self.cos.len() - 1)
    }

    /// Bins of `input`; `scratch` needs `size` elements.
    pub fn forward(&self, input: &[f32], re: &mut [f32], im: &mut [f32], scratch: &mut [f32]) {
        let h = self.size() / 2;
        let (zr, zi) = scratch.split_at_mut(h);
        for (k, pair) in input[..2 * h].chunks_exact(2).enumerate() {
            zr[k] = pair[0];
            zi[k] = pair[1];
        }
        self.half.run(zr, zi);
        for k in 0..=h {
            let (a, b) = (k % h, (h - k) % h);
            let (er, ei) = (0.5 * (zr[a] + zr[b]), 0.5 * (zi[a] - zi[b]));
            let (or, oi) = (0.5 * (zi[a] + zi[b]), -0.5 * (zr[a] - zr[b]));
            let (c, s) = (self.cos[k], self.sin[k]);
            re[k] = er + or * c + oi * s;
            im[k] = ei + oi * c - or * s;
        }
    }

    /// The samples of a spectrum (scaled: `inverse(forward(x)) == x`).
    pub fn inverse(&self, re: &[f32], im: &[f32], output: &mut [f32], scratch: &mut [f32]) {
        let h = self.size() / 2;
        let (zr, zi) = scratch.split_at_mut(h);
        for k in 0..h {
            let (er, ei) = (re[k] + re[h - k], im[k] - im[h - k]);
            let (dr, di) = (re[k] - re[h - k], im[k] + im[h - k]);
            let (c, s) = (self.cos[k], self.sin[k]);
            let (or, oi) = (dr * c - di * s, dr * s + di * c);
            zr[k] = er - oi;
            zi[k] = ei + or;
        }
        self.half.run(zi, zr);
        let scale = 0.5 / h as f32;
        for (k, pair) in output[..2 * h].chunks_exact_mut(2).enumerate() {
            pair[0] = zr[k] * scale;
            pair[1] = zi[k] * scale;
        }
    }
}

/// Smoothed magnitudes of an analyser's window `samples` (a power of two of
/// them). `previous` holds the last result and is updated in place.
pub fn magnitude_spectrum(samples: &[f32], smoothing: f64, previous: &mut Vec<f32>) {
    let n = samples.len();
    let windowed: Vec<f32> = samples
        .iter()
        .enumerate()
        .map(|(i, &s)| {
            // Blackman window.
            let x = TAU * i as f64 / n as f64;
            s * (0.42 - 0.5 * x.cos() + 0.08 * (2.0 * x).cos()) as f32
        })
        .collect();
    let half = n / 2;
    let (mut re, mut im) = (vec![0.0f32; half + 1], vec![0.0f32; half + 1]);
    RealFft::new(n).forward(&windowed, &mut re, &mut im, &mut vec![0.0; n]);
    if previous.len() != half {
        previous.clear();
        previous.resize(half, 0.0);
    }
    for (k, slot) in previous.iter_mut().enumerate() {
        let magnitude = (re[k] as f64).hypot(im[k] as f64) / n as f64;
        let value = (smoothing * *slot as f64 + (1.0 - smoothing) * magnitude) as f32;
        *slot = if value.is_finite() { value } else { 0.0 };
    }
}

fn decibels(magnitude: f32) -> f32 {
    20.0 * magnitude.log10()
}

/// `getFloatFrequencyData` (silence is `-Infinity`).
pub fn magnitudes_to_db(magnitudes: &[f32]) -> Vec<f32> {
    magnitudes.iter().map(|&m| decibels(m)).collect()
}

/// `getByteFrequencyData`.
pub fn magnitudes_to_bytes(magnitudes: &[f32], min_db: f64, max_db: f64) -> Vec<f32> {
    let scale = if max_db == min_db {
        1.0
    } else {
        1.0 / (max_db - min_db)
    };
    magnitudes
        .iter()
        .map(|&m| {
            (255.0 * (decibels(m) as f64 - min_db) * scale)
                .clamp(0.0, 255.0)
                .floor() as f32
        })
        .collect()
}

/// `getByteTimeDomainData`: `128 * (1 + sample)`, clipped.
pub fn time_to_bytes(samples: &[f32]) -> Vec<f32> {
    samples
        .iter()
        .map(|&s| (128.0 * (s + 1.0)).clamp(0.0, 255.0).floor())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sine_lands_in_its_bin() {
        let n = 1024usize;
        for bin in [7usize, 100, 505] {
            let samples: Vec<f32> = (0..n)
                .map(|i| (TAU * (bin * i) as f64 / n as f64).sin() as f32)
                .collect();
            let mut mags = Vec::new();
            magnitude_spectrum(&samples, 0.0, &mut mags);
            let max_bin = (0..mags.len())
                .max_by(|&a, &b| mags[a].total_cmp(&mags[b]))
                .unwrap();
            assert_eq!(max_bin, bin);
            // Half the amplitude (the other half is the negative frequency)
            // times the window's mean.
            assert!((mags[bin] - 0.21).abs() < 1e-4, "{}", mags[bin]);
        }
    }

    #[test]
    fn real_fft_matches_the_transform_and_inverts() {
        for n in [2usize, 8, 256, 4096] {
            let x: Vec<f32> = (0..n)
                .map(|i| ((i * 7919) % 101) as f32 / 50.0 - 1.0)
                .collect();
            let fft = RealFft::new(n);
            let (mut re, mut im) = (vec![0.0; n / 2 + 1], vec![0.0; n / 2 + 1]);
            let mut scratch = vec![0.0; n];
            fft.forward(&x, &mut re, &mut im, &mut scratch);
            for k in [0, 1, n / 4, n / 2] {
                let (mut wr, mut wi) = (0.0f64, 0.0f64);
                for (i, &v) in x.iter().enumerate() {
                    let a = TAU * ((k * i) % n) as f64 / n as f64;
                    wr += v as f64 * a.cos();
                    wi -= v as f64 * a.sin();
                }
                let tolerance = 1e-6 * n as f64;
                assert!(
                    (re[k] as f64 - wr).abs() < tolerance,
                    "{n}/{k}: {} {wr}",
                    re[k]
                );
                assert!(
                    (im[k] as f64 - wi).abs() < tolerance,
                    "{n}/{k}: {} {wi}",
                    im[k]
                );
            }
            let mut back = vec![0.0; n];
            fft.inverse(&re, &im, &mut back, &mut scratch);
            for (a, b) in x.iter().zip(&back) {
                assert!((a - b).abs() < 1e-5, "{n}: {a} vs {b}");
            }
        }
    }

    #[test]
    fn byte_data_truncates_and_clips() {
        assert_eq!(
            time_to_bytes(&[-2.0, 0.0, 0.0099, 2.0]),
            [0.0, 128.0, 129.0, 255.0]
        );
        // −65 dB lies halfway between −100 and −30.
        let half = 10f32.powf(-65.0 / 20.0);
        assert_eq!(
            magnitudes_to_bytes(&[0.0, half, 1.0], -100.0, -30.0),
            [0.0, 127.0, 255.0]
        );
        assert_eq!(magnitudes_to_db(&[0.0])[0], f32::NEG_INFINITY);
    }
}
