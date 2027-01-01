//! Pictures of layers drawn through a map that turns, slants or tilts them:
//! bilinear sampling, a row at a time.

use lumen_wide::wide;

use crate::raster::sample;

wide! {
    /// The pixels `(x0.., y)` of what the map `back` (row by row) finds for
    /// them in the premultiplied `src` of `size` pixels; nothing where that
    /// is outside of it or behind the viewer.
    pub(crate) fn row = row_plain(
        src: &[[u8; 4]],
        size: (usize, usize),
        back: &[f64; 9],
        at: (i32, i32),
        out: &mut [[u8; 4]],
    ) {
        let (many, few) = out.as_chunks_mut::<8>();
        let (x0, y) = at;
        let after = x0 + 8 * many.len() as i32;
        for (i, out) in many.iter_mut().enumerate() {
            some(src, size, back, (x0 + 8 * i as i32, y), out);
        }
        for (i, out) in few.iter_mut().enumerate() {
            let out = std::array::from_mut(out);
            some(src, size, back, (after + i as i32, y), out);
        }
    }
}

#[inline(always)]
fn some<const N: usize>(
    src: &[[u8; 4]],
    (w, h): (usize, usize),
    &[a, b, c, d, e, f, g, k, one]: &[f64; 9],
    (x0, y): (i32, i32),
    out: &mut [[u8; 4]; N],
) {
    let py = f64::from(y) + 0.5;
    let (mut sx, mut sy) = ([0f64; N], [0f64; N]);
    for i in 0..N {
        let px = f64::from(x0 + i as i32) + 0.5;
        sx[i] = a * px + b * py + c;
        sy[i] = d * px + e * py + f;
    }
    let mut behind = [false; N];
    if g != 0.0 || k != 0.0 || one != 1.0 {
        for i in 0..N {
            let px = f64::from(x0 + i as i32) + 0.5;
            let q = g * px + k * py + one;
            behind[i] = q <= 0.0;
            sx[i] /= q;
            sy[i] /= q;
        }
    }
    let (mut x, mut y) = ([0f32; N], [0f32; N]);
    for i in 0..N {
        x[i] = (sx[i] - 0.5) as f32;
        y[i] = (sy[i] - 0.5) as f32;
    }
    // Most are between four pixels of the picture, or nowhere near one.
    let (right, bottom) = (w as f32, h as f32);
    let (mut all, mut any) = (true, false);
    for i in 0..N {
        let (x, y) = (x[i], y[i]);
        all &= (x >= 0.0) & (y >= 0.0) & (x < right - 1.0) & (y < bottom - 1.0) & !behind[i];
        any |= (x > -1.0) & (y > -1.0) & (x < right) & (y < bottom) & !behind[i];
    }
    if !any {
        out.fill([0; 4]);
        return;
    }
    if !all {
        for i in 0..N {
            let (x, y) = (x[i], y[i]);
            let near = x > -1.0 && y > -1.0 && x < right && y < bottom && !behind[i];
            out[i] = match near {
                true => sample(src.as_flattened(), (w, h), x, y),
                false => [0; 4],
            };
        }
        return;
    }
    let (ix, iy) = (whole(&x), whole(&y));
    let (mut tx, mut ty) = ([0f32; N], [0f32; N]);
    for i in 0..N {
        tx[i] = (x[i] - ix[i] as i32 as f32) * 256.0;
        ty[i] = (y[i] - iy[i] as i32 as f32) * 256.0;
    }
    let (tx, ty) = (whole(&tx), whole(&ty));
    // The pixels left and right of the place, in the row above and below it.
    let mut near = [[[0u8; 4]; N]; 4];
    for i in 0..N {
        let at = iy[i] as usize * w + ix[i] as usize;
        let (top, below) = (&src[at..at + 2], &src[at + w..at + w + 2]);
        near[0][i] = top[0];
        near[1][i] = top[1];
        near[2][i] = below[0];
        near[3][i] = below[1];
    }
    let (mut wx, mut wy) = ([[0u16; 4]; N], [[0u32; 4]; N]);
    for i in 0..N {
        wx[i] = [tx[i] as u16; 4];
        wy[i] = [ty[i]; 4];
    }
    let mix = |a: &[[u8; 4]; N], b: &[[u8; 4]; N]| {
        let mut mixed = [[0u16; 4]; N];
        let pairs = a.as_flattened().iter().zip(b.as_flattened());
        let to = mixed.as_flattened_mut().iter_mut();
        for ((v, (&a, &b)), &t) in to.zip(pairs).zip(wx.as_flattened()) {
            *v = u16::from(a) * (256 - t) + u16::from(b) * t;
        }
        mixed
    };
    let (top, below) = (mix(&near[0], &near[1]), mix(&near[2], &near[3]));
    let pairs = top.as_flattened().iter().zip(below.as_flattened());
    let to = out.as_flattened_mut().iter_mut();
    for ((v, (&a, &b)), &t) in to.zip(pairs).zip(wy.as_flattened()) {
        *v = ((u32::from(a) * (256 - t) + u32::from(b) * t + (1 << 15)) >> 16) as u8;
    }
}

/// The whole parts of numbers from 0 on that are not large. (A cast is made
/// one by one, with a look at what is out of range.)
#[inline(always)]
fn whole<const N: usize>(v: &[f32; N]) -> [u32; N] {
    // Rounded: 2²³ has room for whole numbers only. Less one if that was up.
    const ROOM: f32 = 8_388_608.0;
    let mut out = [0u32; N];
    for i in 0..N {
        let near = v[i] + ROOM;
        out[i] = (near.to_bits() & 0x7F_FFFF) - u32::from(near - ROOM > v[i]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(n: usize) -> Vec<[u8; 4]> {
        let mut seed = 7u32;
        (0..n)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let [a, r, g, b] = seed.to_be_bytes();
                [r.min(a), g.min(a), b.min(a), a]
            })
            .collect()
    }

    /// Eight pixels at a time are the same as each by itself.
    #[test]
    fn turned_rows_are_sampled_like_single_pixels() {
        let size = (40usize, 23usize);
        let src = noise(size.0 * size.1);
        let (sin, cos) = 0.4f64.sin_cos();
        let maps = [
            [cos, sin, -9.0, -sin, cos, 14.0, 0.0, 0.0, 1.0],
            [0.3, 0.0, 1.5, 0.0, 0.3, 0.25, 0.0, 0.0, 1.0],
            [cos, sin, 0.0, -sin, cos, 9.0, 0.004, -0.02, 1.0],
        ];
        for back in &maps {
            for y in -4..60 {
                let (mut row_, mut plain) = ([[1u8; 4]; 99], [[2u8; 4]; 99]);
                row(&src, size, back, (-7, y), &mut row_);
                row_plain(&src, size, back, (-7, y), &mut plain);
                assert_eq!(row_, plain);
                for (i, got) in row_.iter().enumerate() {
                    let mut one = [[0; 4]];
                    some(&src, size, back, (i as i32 - 7, y), &mut one);
                    let [a, b, c, d, e, f, g, k, n] = *back;
                    let (px, py) = (i as f64 - 6.5, f64::from(y) + 0.5);
                    let q = g * px + k * py + n;
                    let sx = ((a * px + b * py + c) / q - 0.5) as f32;
                    let sy = ((d * px + e * py + f) / q - 0.5) as f32;
                    let near = q > 0.0 && sx > -1.0 && sy > -1.0;
                    let near = near && sx < size.0 as f32 && sy < size.1 as f32;
                    let expected = match near {
                        true => sample(src.as_flattened(), size, sx, sy),
                        false => [0; 4],
                    };
                    assert_eq!((*got, one[0]), (expected, expected), "{i} {y} {back:?}");
                }
            }
        }
    }

    #[test]
    #[ignore = "a measurement"]
    fn speed_of_turned_rows() {
        let size = (900usize, 900usize);
        let src = noise(size.0 * size.1);
        let (sin, cos) = 0.4f64.sin_cos();
        let back = [cos, sin, -200.0, -sin, cos, 330.0, 0.0, 0.0, 1.0];
        let mut out = vec![[0u8; 4]; 900];
        for _ in 0..3 {
            let t = std::time::Instant::now();
            for y in 0..800 {
                row(&src, size, &back, (0, y), &mut out);
            }
            let ns = t.elapsed().as_nanos() as f64 / (900.0 * 800.0);
            eprintln!("turned {ns:.2} ns per pixel");
        }
    }
}
