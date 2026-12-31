//! The blurred shadows drawn last. What a moving picture lies over is drawn
//! with it, and mostly has the same shadows in every frame.

use std::cell::RefCell;

/// Larger ones are blurred each time.
const LARGEST: usize = 256 << 10;
/// Of all that are kept.
const MOST: usize = 1 << 20;
/// How many others may be asked for until one is given up.
const UNUSED: u64 = 256;

struct Shadow {
    size: (usize, usize),
    sigma: f32,
    shape: Box<[u8]>,
    blurred: Box<[u8]>,
    used: u64,
}

#[derive(Default)]
struct Shadows {
    asked: u64,
    /// Asked for once: `(hash, asked)`. Only what comes again is kept.
    once: Vec<(u64, u64)>,
    kept: Vec<Shadow>,
}

thread_local! {
    static SHADOWS: RefCell<Shadows> = RefCell::default();
}

/// [`super::blur_coverage`].
pub(super) fn blur(data: &mut [u8], w: usize, h: usize, sigma: f32) {
    if data.len() > LARGEST {
        return super::blur_coverage(data, w, h, sigma);
    }
    SHADOWS.with_borrow_mut(|all| all.blur(data, w, h, sigma));
}

impl Shadows {
    fn blur(&mut self, data: &mut [u8], w: usize, h: usize, sigma: f32) {
        self.asked += 1;
        let now = self.asked;
        self.kept.retain(|s| now - s.used < UNUSED);
        let known = self
            .kept
            .iter_mut()
            .find(|s| s.size == (w, h) && s.sigma == sigma && *s.shape == *data);
        if let Some(s) = known {
            s.used = now;
            data.copy_from_slice(&s.blurred);
            return;
        }
        let mark = mark(data, (w, h), sigma);
        self.once.retain(|(_, at)| now - at < UNUSED);
        let again = self.once.iter().position(|(m, _)| *m == mark);
        let Some(again) = again else {
            self.once.push((mark, now));
            return super::blur_coverage(data, w, h, sigma);
        };
        self.once.swap_remove(again);
        let shape = Box::from(&*data);
        super::blur_coverage(data, w, h, sigma);
        self.kept.push(Shadow {
            size: (w, h),
            sigma,
            shape,
            blurred: Box::from(&*data),
            used: now,
        });
        let size = |s: &Shadow| 2 * s.shape.len();
        let mut all: usize = self.kept.iter().map(size).sum();
        while all > MOST {
            all -= size(&self.kept.remove(0));
        }
    }
}

fn mark(data: &[u8], size: (usize, usize), sigma: f32) -> u64 {
    let mix = |m: u64, v: u64| (m ^ v).wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(29);
    let first = mix(
        size.0 as u64,
        (size.1 as u64) << 32 | u64::from(sigma.to_bits()),
    );
    let (words, rest) = data.as_chunks::<8>();
    let m = words
        .iter()
        .fold(first, |m, w| mix(m, u64::from_le_bytes(*w)));
    rest.iter().fold(m, |m, &b| mix(m, u64::from(b)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kept_shadow_is_the_blurred_shape() {
        let (w, h) = (40, 30);
        let shape = |k: usize| -> Vec<u8> {
            (0..w * h)
                .map(|i| if (i % w) > k && i / w > 9 { 255 } else { 0 })
                .collect()
        };
        let mut all = Shadows::default();
        for round in 0..4 {
            for (k, sigma) in [(5, 3.0), (6, 3.0), (5, 2.0)] {
                let (mut kept, mut anew) = (shape(k), shape(k));
                all.blur(&mut kept, w, h, sigma);
                super::super::blur_coverage(&mut anew, w, h, sigma);
                assert_eq!(kept, anew, "round {round}");
            }
        }
        assert_eq!(all.kept.len(), 3);
        // Nobody asks for them any more.
        for k in 0..UNUSED as usize {
            let mut other = vec![0; w * h];
            other[k] = 255;
            all.blur(&mut other, w, h, 3.0);
        }
        assert!(all.kept.is_empty() && all.once.len() <= UNUSED as usize);
    }
}
