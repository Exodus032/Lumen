//! `PeriodicWave`: band-limited wavetables, one per third of an octave, and
//! the oscillator that reads them (the same table layout and interpolation as
//! Chrome's, so the samples agree).

use std::f32::consts::PI;
use std::sync::{Arc, Mutex, Weak};

use super::bus::{Block, QUANTUM};
use super::fft::RealFft;

/// `OscillatorNode.type` (the option values of the JS chunk).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    Sine,
    Square,
    Sawtooth,
    Triangle,
}

impl Shape {
    pub fn from_option(value: f64) -> Option<Shape> {
        match value as i32 {
            0 => Some(Shape::Sine),
            1 => Some(Shape::Square),
            2 => Some(Shape::Sawtooth),
            3 => Some(Shape::Triangle),
            _ => None,
        }
    }
}

/// Tables per octave.
const OCTAVE_BANDS: usize = 3;

pub struct PeriodicWave {
    /// Table length, a power of two.
    size: usize,
    /// Fundamental of a table read one entry per frame.
    lowest_frequency: f32,
    /// Table entries per frame and Hz.
    rate_scale: f32,
    /// Distinct tables; neighbouring bands often keep the same partials.
    tables: Vec<Box<[f32]>>,
    /// The table of each band.
    bands: Vec<u8>,
}

/// Basic waveforms alive in any context: `(size, rate bits, shape)`.
type Shared = Vec<(u64, Shape, Weak<PeriodicWave>)>;
static BASIC: Mutex<Shared> = Mutex::new(Vec::new());

impl PeriodicWave {
    /// A basic waveform, shared between all oscillators at `rate`.
    pub fn basic(rate: f64, shape: Shape) -> Arc<PeriodicWave> {
        let key = rate.to_bits();
        let find = |shared: &Shared| {
            shared
                .iter()
                .find(|(k, s, _)| *k == key && *s == shape)
                .and_then(|(_, _, wave)| wave.upgrade())
        };
        let lock = || BASIC.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(wave) = find(&lock()) {
            return wave;
        }
        let half = table_size(rate) / 2;
        let imag: Vec<f32> = (0..half)
            .map(|n| {
                let odd = n & 1 == 1;
                let factor = 2.0 / (n as f32 * PI);
                match shape {
                    _ if n == 0 => 0.0,
                    Shape::Sine => (n == 1) as u8 as f32,
                    Shape::Square => (odd as u8 as f32) * 2.0 * factor,
                    Shape::Sawtooth => factor * if odd { 1.0 } else { -1.0 },
                    Shape::Triangle if odd => {
                        2.0 * factor * factor * if (n - 1) >> 1 & 1 == 1 { -1.0 } else { 1.0 }
                    }
                    Shape::Triangle => 0.0,
                }
            })
            .collect();
        let wave = Arc::new(PeriodicWave::new(rate, &[], &imag, true));
        let mut shared = lock();
        if let Some(other) = find(&shared) {
            return other;
        }
        shared.retain(|(_, _, wave)| wave.strong_count() > 0);
        shared.push((key, shape, Arc::downgrade(&wave)));
        wave
    }

    /// `new PeriodicWave(…, { real, imag, disableNormalization })`.
    pub fn new(rate: f64, real: &[f32], imag: &[f32], normalize: bool) -> PeriodicWave {
        let size = table_size(rate);
        let half = size / 2;
        let components = real.len().max(imag.len()).min(half);
        let fft = RealFft::new(size);
        let mut re = vec![0.0f32; half + 1];
        let mut im = vec![0.0f32; half + 1];
        let mut scratch = vec![0.0f32; size];
        let mut wave = PeriodicWave {
            size,
            lowest_frequency: rate as f32 / size as f32,
            rate_scale: size as f32 / rate as f32,
            tables: Vec::new(),
            bands: Vec::new(),
        };
        let mut scale = 1.0f32;
        let mut previous = None;
        for band in 0..OCTAVE_BANDS * size.ilog2() as usize {
            // Each band drops the partials its highest fundamental would
            // alias.
            let culling = 2f32.powf(-(band as f32) / OCTAVE_BANDS as f32);
            let partials = ((culling * half as f32) as usize + 1).min(components);
            let kept = (1..partials)
                .rev()
                .find(|&k| {
                    let at = |v: &[f32]| v.get(k).is_some_and(|&v| v != 0.0);
                    at(real) || at(imag)
                })
                .unwrap_or(0);
            if previous != Some(kept) {
                previous = Some(kept);
                re.fill(0.0);
                im.fill(0.0);
                let amplitude = half as f32;
                for k in 1..=kept {
                    re[k] = real.get(k).copied().unwrap_or(0.0) * amplitude;
                    im[k] = -imag.get(k).copied().unwrap_or(0.0) * amplitude;
                }
                let mut table = vec![0.0f32; size].into_boxed_slice();
                fft.inverse(&re, &im, &mut table, &mut scratch);
                if normalize && band == 0 {
                    let peak = table.iter().fold(0.0f32, |m, v| m.max(v.abs()));
                    if peak > 0.0 {
                        scale = 1.0 / peak;
                    }
                }
                for v in &mut table {
                    *v *= scale;
                }
                wave.tables.push(table);
            }
            wave.bands.push(wave.tables.len() as u8 - 1);
        }
        wave
    }

    /// The tables around fundamental `frequency` (more, fewer partials) and
    /// the weight of the second.
    fn tables(&self, frequency: f32) -> (&[f32], &[f32], f32) {
        let frequency = frequency.abs();
        let ratio = if frequency > 0.0 {
            frequency / self.lowest_frequency
        } else {
            0.5
        };
        let last = self.bands.len() - 1;
        let pitch = (1.0 + ratio.log2() * OCTAVE_BANDS as f32).clamp(0.0, last as f32);
        let band = pitch as usize;
        let table = |band: usize| &self.tables[self.bands[band.min(last)] as usize][..];
        (table(band), table(band + 1), pitch - band as f32)
    }

    fn wrap(&self, position: f64) -> f64 {
        let size = self.size as f64;
        position - (position / size).floor() * size
    }

    /// One sample at `position`; slowly read tables interpolate over more
    /// points.
    fn sample(&self, position: f64, step: f32, full: &[f32], culled: &[f32], weight: f32) -> f32 {
        let mask = self.size - 1;
        let at = position as usize;
        let t = position - at as f64;
        let mix = |points: &[(usize, f64)]| {
            let (mut a, mut b) = (0.0f64, 0.0f64);
            for &(i, w) in points {
                a += w * full[i & mask] as f64;
                b += w * culled[i & mask] as f64;
            }
            ((1.0 - weight) as f64 * a + weight as f64 * b) as f32
        };
        if step >= TWO_POINT {
            let t = (position as f32 - at as f32) as f64;
            mix(&[(at, 1.0 - t), (at + 1, t)])
        } else if step >= THREE_POINT {
            mix(&[
                (at.wrapping_sub(1), 0.5 * t * (t - 1.0)),
                (at, 1.0 - t * t),
                (at + 1, 0.5 * t * (t + 1.0)),
            ])
        } else {
            let t2 = t * t;
            mix(&[
                (at.wrapping_sub(2), t * (t2 - 1.0) * (t - 2.0) / 24.0),
                (at.wrapping_sub(1), -t * (t - 1.0) * (t2 - 4.0) / 6.0),
                (at, (t2 - 1.0) * (t2 - 4.0) / 4.0),
                (at + 1, -t * (t + 1.0) * (t2 - 4.0) / 6.0),
                (at + 2, t * (t2 - 1.0) * (t + 2.0) / 24.0),
            ])
        }
    }
}

/// Table steps per frame from which linear (two-point) and three-point
/// interpolation are accurate enough.
const TWO_POINT: f32 = 0.3;
const THREE_POINT: f32 = 0.16;

fn table_size(rate: f64) -> usize {
    if rate <= 24_000.0 {
        2048
    } else if rate <= 88_200.0 {
        4096
    } else {
        16_384
    }
}

/// An `OscillatorNode`'s wave and read position.
pub struct Oscillator {
    pub wave: Arc<PeriodicWave>,
    /// Table position in entries.
    position: f64,
}

/// An oscillator's pitch over one quantum.
pub enum Pitch<'a> {
    /// Frequency times detune, in Hz.
    Constant(f32),
    /// Per-frame frequency (Hz) and detune (cents).
    Varying(&'a Block, &'a Block),
}

impl Oscillator {
    pub fn new(wave: Arc<PeriodicWave>) -> Oscillator {
        Oscillator {
            wave,
            position: 0.0,
        }
    }

    /// Fill `out[offset..offset + frames]`. `start` is the sub-frame start
    /// offset of a source that starts in this quantum (≤ 0: the start time
    /// lies before frame `offset`).
    pub fn render(
        &mut self,
        pitch: Pitch<'_>,
        nyquist: f32,
        start: f64,
        out: &mut Block,
        offset: usize,
        frames: usize,
    ) {
        let wave = &*self.wave;
        let clamp = |f: f32| {
            if f.is_nan() {
                nyquist
            } else {
                f.clamp(-nyquist, nyquist)
            }
        };
        let out = &mut out[offset..offset + frames];
        match pitch {
            Pitch::Constant(frequency) => {
                let frequency = clamp(frequency);
                let step = frequency * wave.rate_scale;
                if start < 0.0 {
                    self.position = -start * step as f64;
                }
                let (full, culled, weight) = wave.tables(frequency);
                let mut position = self.position;
                if step >= TWO_POINT {
                    // Four positions advance side by side in `f32`, like
                    // Chrome's SIMD loop; the exact position is kept per
                    // quantum.
                    let mask = wave.size - 1;
                    let size = wave.size as f32;
                    let wrap = |p: f32| p - (p / size).floor() * size;
                    let read = |p: f32| {
                        let i = p as usize & mask;
                        let j = (i + 1) & mask;
                        let t = p - i as f32;
                        let a = full[i] + t * (full[j] - full[i]);
                        let b = culled[i] + t * (culled[j] - culled[i]);
                        a + weight * (b - a)
                    };
                    let mut lanes: [f32; 4] =
                        std::array::from_fn(|m| wrap((position + (m as f32 * step) as f64) as f32));
                    position = wave.wrap(position + frames as f64 * step as f64);
                    let last = frames / 4 * 4;
                    let (vector, rest) = out.split_at_mut(last);
                    for four in vector.chunks_exact_mut(4) {
                        for (v, lane) in four.iter_mut().zip(&mut lanes) {
                            *v = read(*lane);
                            *lane = wrap(*lane + 4.0 * step);
                        }
                    }
                    for (v, lane) in rest.iter_mut().zip(lanes) {
                        *v = read(lane);
                    }
                } else {
                    for v in out {
                        *v = wave.sample(position, step.abs(), full, culled, weight);
                        position = wave.wrap(position + step as f64);
                    }
                }
                self.position = position;
            }
            Pitch::Varying(frequency, detune) => {
                let mut position = if start < 0.0 { 0.0 } else { self.position };
                for (i, v) in out.iter_mut().enumerate() {
                    let f = clamp(frequency[i] * (detune[i] / 1200.0).exp2());
                    let step = f * wave.rate_scale;
                    let (full, culled, weight) = wave.tables(f);
                    *v = wave.sample(position, step.abs(), full, culled, weight);
                    position = wave.wrap(position + step as f64);
                }
                self.position = position;
            }
        }
    }
}

const _: () = assert!(QUANTUM == 128);

#[cfg(test)]
mod tests {
    use super::*;

    fn play(wave: Arc<PeriodicWave>, frequency: f32, quanta: usize) -> Vec<f32> {
        let mut osc = Oscillator::new(wave);
        let mut out = Vec::new();
        for _ in 0..quanta {
            let mut block = [0.0; QUANTUM];
            osc.render(
                Pitch::Constant(frequency),
                24_000.0,
                0.0,
                &mut block,
                0,
                QUANTUM,
            );
            out.extend_from_slice(&block);
        }
        out
    }

    #[test]
    fn sine_follows_the_sine_function() {
        let out = play(PeriodicWave::basic(48_000.0, Shape::Sine), 440.0, 20);
        for (i, v) in out.iter().enumerate() {
            let want = (std::f64::consts::TAU * 440.0 * i as f64 / 48_000.0).sin() as f32;
            assert!((v - want).abs() < 1e-4, "{i}: {v} vs {want}");
        }
    }

    /// A 10 kHz square at 48 kHz keeps only its fundamental: the third
    /// harmonic (30 kHz) would alias to 18 kHz.
    #[test]
    fn high_square_does_not_alias() {
        let out = play(PeriodicWave::basic(48_000.0, Shape::Square), 10_000.0, 48);
        let level = |hz: f64| {
            let (mut re, mut im) = (0.0f64, 0.0f64);
            for (i, v) in out.iter().take(4800).enumerate() {
                let a = std::f64::consts::TAU * hz * i as f64 / 48_000.0;
                re += *v as f64 * a.cos();
                im += *v as f64 * a.sin();
            }
            (re * re + im * im).sqrt() / 2400.0
        };
        assert!(level(10_000.0) > 0.9);
        assert!(level(18_000.0) < 0.01, "{}", level(18_000.0));
    }

    #[test]
    fn basic_waves_are_shared_and_released() {
        let rate = 11_025.0;
        let a = PeriodicWave::basic(rate, Shape::Triangle);
        assert!(Arc::ptr_eq(&a, &PeriodicWave::basic(rate, Shape::Triangle)));
        let weak = Arc::downgrade(&a);
        drop(a);
        assert!(weak.upgrade().is_none());
        // A sine has one table with its partial and one silent table.
        assert_eq!(PeriodicWave::basic(rate, Shape::Sine).tables.len(), 2);
    }
}
