//! `AnalyserNode` support: a radix-2 FFT and the byte/float transforms the
//! spec defines. Called from the tab thread on the latest analyser window
//! (never from the audio thread).

/// Blackman window (the analyser's specified window).
fn blackman(n: usize) -> Vec<f32> {
    let a = 0.16f32;
    let a0 = 0.5 * (1.0 - a);
    let a1 = 0.5;
    let a2 = 0.5 * a;
    (0..n)
        .map(|i| {
            let x = std::f32::consts::TAU * i as f32 / n as f32;
            a0 - a1 * x.cos() + a2 * (2.0 * x).cos()
        })
        .collect()
}

/// In-place iterative radix-2 FFT. `re`/`im` must have a power-of-two length.
fn fft(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    debug_assert_eq!(n, im.len());
    debug_assert!(n.is_power_of_two());
    // Bit-reversal permutation.
    let mut j = 0usize;
    for i in 0..n {
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
    }
    let mut len = 2usize;
    while len <= n {
        let angle = -std::f32::consts::TAU / len as f32;
        let wlen_re = angle.cos();
        let wlen_im = angle.sin();
        let half = len / 2;
        let mut start = 0usize;
        while start < n {
            let mut w_re = 1.0f32;
            let mut w_im = 0.0f32;
            for k in 0..half {
                let u_re = re[start + k];
                let u_im = im[start + k];
                let v_re = re[start + k + half] * w_re - im[start + k + half] * w_im;
                let v_im = re[start + k + half] * w_im + im[start + k + half] * w_re;
                re[start + k] = u_re + v_re;
                im[start + k] = u_im + v_im;
                re[start + k + half] = u_re - v_re;
                im[start + k + half] = u_im - v_im;
                let next_re = w_re * wlen_re - w_im * wlen_im;
                let next_im = w_re * wlen_im + w_im * wlen_re;
                w_re = next_re;
                w_im = next_im;
            }
            start += len;
        }
        len <<= 1;
    }
}

/// Frequency bins for `samples` (the last `fft_size` values), as linear
/// magnitudes after the analyser's smoothing. `prev` holds the previous
/// smoothed magnitudes and is updated in place.
pub fn magnitude_spectrum(
    samples: &[f32],
    fft_size: usize,
    smoothing: f32,
    prev: &mut Vec<f32>,
) -> Vec<f32> {
    let n = fft_size.max(32).next_power_of_two();
    let half = n / 2;
    let mut re = vec![0.0f32; n];
    let mut im = vec![0.0f32; n];
    let window = blackman(n);
    let src_start = samples.len().saturating_sub(n);
    for i in 0..n {
        let s = samples.get(src_start + i).copied().unwrap_or(0.0);
        re[i] = s * window[i];
    }
    fft(&mut re, &mut im);
    if prev.len() != half {
        prev.clear();
        prev.resize(half, 0.0);
    }
    let s = smoothing.clamp(0.0, 1.0);
    let mut out = vec![0.0f32; half];
    for k in 0..half {
        let mag = (re[k] * re[k] + im[k] * im[k]).sqrt() / n as f32;
        prev[k] = s * prev[k] + (1.0 - s) * mag;
        out[k] = prev[k];
    }
    out
}

/// `getFloatFrequencyData` from linear magnitudes.
pub fn magnitudes_to_db(mags: &[f32], min_db: f32, max_db: f32) -> Vec<f32> {
    mags.iter()
        .map(|&m| {
            let db = if m > 0.0 {
                20.0 * m.log10()
            } else {
                f32::NEG_INFINITY
            };
            db.clamp(min_db, max_db)
        })
        .collect()
}

/// `getByteFrequencyData`.
pub fn magnitudes_to_bytes(mags: &[f32], min_db: f32, max_db: f32) -> Vec<f32> {
    let span = (max_db - min_db).max(1e-6);
    mags.iter()
        .map(|&m| {
            let db = if m > 0.0 { 20.0 * m.log10() } else { min_db };
            (((db - min_db) / span).clamp(0.0, 1.0) * 255.0).round()
        })
        .collect()
}

/// `getByteTimeDomainData`: `128 + 128 * sample`, clipped.
pub fn time_to_bytes(samples: &[f32]) -> Vec<f32> {
    samples
        .iter()
        .map(|&s| ((s * 128.0 + 128.0).clamp(0.0, 255.0)).round())
        .collect()
}

/// The latest `fft_size` time-domain samples (zero-padded at the start).
pub fn time_window(samples: &[f32], fft_size: usize) -> Vec<f32> {
    let n = fft_size.max(32).next_power_of_two();
    let start = samples.len().saturating_sub(n);
    let mut out = vec![0.0f32; n];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = samples.get(start + i).copied().unwrap_or(0.0);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fft_finds_a_sine_bin() {
        let n = 1024usize;
        let freqs = [1usize, 7, 100];
        for &bin in &freqs {
            let samples: Vec<f32> = (0..n)
                .map(|i| (std::f32::consts::TAU * bin as f32 * i as f32 / n as f32).sin())
                .collect();
            let mut prev = Vec::new();
            let mags = magnitude_spectrum(&samples, n, 0.0, &mut prev);
            let max_bin = mags
                .iter()
                .enumerate()
                .max_by(|a, b| a.1.partial_cmp(b.1).unwrap())
                .unwrap()
                .0;
            assert_eq!(max_bin, bin);
        }
    }

    #[test]
    fn byte_conversion_is_clamped() {
        let bytes = time_to_bytes(&[-2.0, 0.0, 2.0]);
        assert_eq!(bytes, vec![0.0, 128.0, 255.0]);
    }
}
