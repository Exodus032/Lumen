//! Pictures drawn upright at another size: bilinear sampling as tiny-skia's
//! pattern shader does it, in integers and several times as fast. Pages that
//! move something over a picture draw parts of it again and again.

/// Where the pixels of a picture go: pixel `(x, y)` of the source covers
/// `x0 + x · sx ..` and `y0 + y · sy ..` of the destination.
#[derive(Clone, Copy)]
pub(crate) struct Placed {
    pub x0: f32,
    pub y0: f32,
    pub sx: f32,
    pub sy: f32,
    /// Take the pixel under the middle of each one drawn, unmixed.
    pub nearest: bool,
}

/// Rows and columns `x0..x1`, `y0..y1` of a destination of `width` pixels.
pub(crate) struct Area {
    pub x: std::ops::Range<usize>,
    pub y: std::ops::Range<usize>,
    pub width: usize,
}

/// How much of each pixel a clip shows: rows as wide as the destination, from
/// row `top` of it.
pub(crate) struct Cover<'a> {
    pub mask: &'a [u8],
    pub top: usize,
}

/// `row` times what `cover` leaves of it.
fn cut(row: &mut [[u8; 4]], cover: &[u8]) {
    for (pixel, &c) in row.iter_mut().zip(cover) {
        // (Mostly all or nothing.)
        if c < 255 {
            *pixel = pixel.map(|v| {
                let v = u16::from(v) * u16::from(c) + 128;
                ((v + (v >> 8)) >> 8) as u8
            });
        }
    }
}

/// Bits of a weight; colors take 8 more, which leaves the sign of 16.
const BITS: u32 = 7;
const ONE: u32 = 1 << BITS;

/// The two source pixels and the weight of the second for destination pixel
/// `at`.
fn sample(at: usize, origin: f32, scale: f32, len: usize, nearest: bool) -> (usize, usize, u32) {
    let clamp = |v: f32| (v.max(0.0) as usize).min(len - 1);
    let p = (at as f32 + 0.5 - origin) / scale;
    if nearest {
        return (clamp(p), clamp(p), 0);
    }
    let first = (p - 0.5).floor();
    let weight = ((p - 0.5 - first) * ONE as f32 + 0.5) as u32;
    (clamp(first), clamp(first + 1.0), weight)
}

/// The four bytes of a pixel in lanes of 16 bits.
#[inline(always)]
fn spread(p: [u8; 4]) -> u64 {
    let p = u64::from(u32::from_le_bytes(p));
    let p = (p | p << 16) & 0x0000_ffff_0000_ffff;
    (p | p << 8) & 0x00ff_00ff_00ff_00ff
}

/// Source row `y`, sampled at `columns`.
fn sample_row(src: &[[u8; 4]], columns: &[(u32, u32, u32)], out: &mut [[i16; 4]]) {
    for (out, &(a, b, w)) in out.iter_mut().zip(columns) {
        let (a, b) = (spread(src[a as usize]), spread(src[b as usize]));
        let v = (a * u64::from(ONE - w) + b * u64::from(w)).to_le_bytes();
        *out = std::array::from_fn(|c| i16::from_le_bytes([v[2 * c], v[2 * c + 1]]));
    }
}

/// Draw the premultiplied RGBA pixels `src` (`size` of them) over those of
/// `dst` in `area`, times `opacity`, as far as `cover` shows them.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw(
    dst: &mut [u8],
    area: &Area,
    src: &[u8],
    size: (usize, usize),
    placed: Placed,
    opacity: f32,
    cover: Option<Cover<'_>>,
) {
    let (src, _) = src.as_chunks::<4>();
    let (width, height) = size;
    let n = area.x.len();
    if n == 0 || width == 0 || height == 0 || src.len() < width * height {
        return;
    }
    let columns: Vec<(u32, u32, u32)> = area
        .x
        .clone()
        .map(|x| {
            let (a, b, w) = sample(x, placed.x0, placed.sx, width, placed.nearest);
            (a as u32, b as u32, w)
        })
        .collect();
    let fade = (opacity.clamp(0.0, 1.0) * 32767.0 + 0.5) as i32;
    let first = columns[0].0 as usize;
    // Only moved (canvases mostly are): the rows as they are.
    if fade == 32767
        && placed.nearest
        && cover.is_none()
        && columns.iter().map(|c| c.0 as usize).eq(first..first + n)
    {
        for y in area.y.clone() {
            let (row, ..) = sample(y, placed.y0, placed.sy, height, true);
            let from = (y * area.width + area.x.start) * 4;
            let row = &src[row * width + first..][..n];
            over(&mut dst[from..from + 4 * n], row.as_flattened());
        }
        return;
    }
    // The sampled source rows last used.
    let mut rows = [vec![[0i16; 4]; n], vec![[0i16; 4]; n]];
    let mut held = [usize::MAX; 2];
    let mut mixed = vec![[0u8; 4]; n];
    for y in area.y.clone() {
        let (a, b, w) = sample(y, placed.y0, placed.sy, height, placed.nearest);
        if held[0] != a {
            rows.swap(0, 1);
            held.swap(0, 1);
        }
        for (k, row) in [a, b].into_iter().enumerate() {
            if held[k] != row {
                sample_row(&src[row * width..(row + 1) * width], &columns, &mut rows[k]);
                held[k] = row;
            }
        }
        let weight = (w << (15 - BITS)).min(32767) as i32;
        let [first, second] = &rows;
        mix(first, second, weight, &mut mixed);
        if fade < 32767 {
            for v in mixed.as_flattened_mut() {
                *v = ((i32::from(*v) * fade + 16384) >> 15) as u8;
            }
        }
        if let Some(Cover { mask, top }) = &cover {
            cut(
                &mut mixed,
                &mask[(y - top) * area.width + area.x.start..][..n],
            );
        }
        let from = (y * area.width + area.x.start) * 4;
        over(&mut dst[from..from + 4 * n], mixed.as_flattened());
    }
}

/// `first` and `second` with `weight` (of 2¹⁵) of the latter.
fn mix(first: &[[i16; 4]], second: &[[i16; 4]], weight: i32, out: &mut [[u8; 4]]) {
    let pairs = first.as_flattened().iter().zip(second.as_flattened());
    for (out, (&a, &b)) in out.as_flattened_mut().iter_mut().zip(pairs) {
        let step = ((i32::from(b.wrapping_sub(a)) * weight) >> 15) as i16;
        *out = (a.wrapping_add(step).wrapping_add(1 << (BITS - 1)) >> BITS) as u8;
    }
}

/// `src` over `dst`, both premultiplied.
pub(crate) fn over(dst: &mut [u8], src: &[u8]) {
    let (src, _) = src.as_chunks::<4>();
    if src.iter().fold(255, |all, p| all & p[3]) == 255 {
        dst.copy_from_slice(src.as_flattened());
        return;
    }
    let (dst, _) = dst.as_chunks_mut::<4>();
    for (d, s) in dst.iter_mut().zip(src) {
        let rest = 255 - u16::from(s[3]);
        *d = std::array::from_fn(|c| {
            let v = u16::from(d[c]) * rest + 128;
            s[c].saturating_add(((v + (v >> 8)) >> 8) as u8)
        });
    }
}

#[cfg(test)]
mod tests {
    use tiny_skia::{
        FilterQuality, Mask, Paint, Pattern, PixmapMut, PixmapRef, Rect, SpreadMode, Transform,
    };

    use super::*;

    fn noise(len: usize, opaque: bool) -> Vec<u8> {
        let mut seed = 7u32;
        let mut next = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 24) as u8
        };
        let mut out = Vec::with_capacity(len * 4);
        for _ in 0..len {
            let a = if opaque { 255 } else { next() };
            let mut color = || (u16::from(next()) * u16::from(a) / 255) as u8;
            out.extend([color(), color(), color(), a]);
        }
        out
    }

    /// As tiny-skia draws the same, but for rounding.
    #[test]
    fn samples_like_the_pattern_shader() {
        let (w, h) = (97usize, 61usize);
        for (opaque, opacity, sx, sy, x0, y0) in [
            (true, 1.0, 0.71, 0.63, 3.25, -8.5),
            (true, 1.0, 2.4, 3.1, -20.0, 1.0),
            (false, 1.0, 0.9, 1.3, 10.4, 5.9),
            (false, 0.35, 1.7, 0.6, 0.5, 0.0),
            // (Which does not mix pixels that are only moved.)
            (false, 0.35, 1.0, 1.0, 0.3, 0.0),
            (true, 1.0, 1.0, 1.0, 7.0, 9.0),
            (false, 1.0, 1.0, 1.0, 11.0, -3.0),
            (true, 1.0, 1.0, 1.0, -15.0, 2.0),
            (true, 1.0, 1.0, 1.0, 30.0, 40.0),
        ] {
            let src = noise(w * h, opaque);
            let (dw, dh) = (120usize, 90usize);
            let back = noise(dw * dh, true);
            let area = Area {
                x: 11..117,
                y: 2..83,
                width: dw,
            };
            let mut ours = back.clone();
            let placed = Placed {
                x0,
                y0,
                sx,
                sy,
                nearest: sx == 1.0,
            };
            // (Half of them through a clip.)
            let cut = x0 > 5.0 || opacity < 1.0;
            let shown = |i: usize| [0, 255, 255, 90, 200][i / 7 % 5];
            let mut mask = Mask::new(dw as u32, dh as u32).unwrap();
            let covers = mask.data_mut().iter_mut().enumerate();
            covers.for_each(|(i, m)| *m = shown(i));
            let cover = cut.then(|| Cover {
                mask: &mask.data()[2 * dw..],
                top: 2,
            });
            draw(&mut ours, &area, &src, (w, h), placed, opacity, cover);
            let mut theirs = back.clone();
            let paint = Paint {
                shader: Pattern::new(
                    PixmapRef::from_bytes(&src, w as u32, h as u32).unwrap(),
                    SpreadMode::Pad,
                    FilterQuality::Bilinear,
                    opacity,
                    Transform::from_row(sx, 0.0, 0.0, sy, x0, y0),
                ),
                anti_alias: false,
                ..Paint::default()
            };
            PixmapMut::from_bytes(&mut theirs, dw as u32, dh as u32)
                .unwrap()
                .fill_rect(
                    Rect::from_ltrb(11.0, 2.0, 117.0, 83.0).unwrap(),
                    &paint,
                    Transform::identity(),
                    cut.then_some(&mask),
                );
            let far = ours.iter().zip(&theirs).map(|(a, b)| a.abs_diff(*b)).max();
            assert!(far.unwrap() <= 3, "{far:?} with {opaque} {opacity} {sx}");
            let sum: u64 = ours
                .iter()
                .zip(&theirs)
                .map(|(a, b)| u64::from(a.abs_diff(*b)))
                .sum();
            assert!((sum as f64) < 0.5 * ours.len() as f64, "{sum}");
        }
    }

    /// A part drawn alone has the pixels of the whole.
    #[test]
    fn parts_equal_the_whole() {
        let src = noise(50 * 40, false);
        let back = noise(100 * 100, true);
        let placed = Placed {
            x0: 5.37,
            y0: 2.81,
            sx: 1.7,
            sy: 0.8,
            nearest: false,
        };
        let part = |x: std::ops::Range<usize>, y: std::ops::Range<usize>| {
            let mut dst = back.clone();
            draw(
                &mut dst,
                &Area { x, y, width: 100 },
                &src,
                (50, 40),
                placed,
                1.0,
                None,
            );
            dst
        };
        let (whole, cut) = (part(0..100, 0..100), part(30..71, 13..37));
        for y in 13..37 {
            let row = (y * 100 + 30) * 4..(y * 100 + 71) * 4;
            assert_eq!(whole[row.clone()], cut[row], "row {y}");
        }
    }

    #[test]
    #[ignore = "a measurement"]
    fn speed() {
        let (w, h) = (1600usize, 1000usize);
        let src = noise(w * h, true);
        let mut dst = noise(1280 * 800, true);
        let area = Area {
            x: 0..1280,
            y: 0..800,
            width: 1280,
        };
        let placed = Placed {
            x0: 0.0,
            y0: 0.0,
            sx: 0.8,
            sy: 0.8,
            nearest: false,
        };
        for _ in 0..3 {
            let t = std::time::Instant::now();
            for _ in 0..20 {
                draw(&mut dst, &area, &src, (w, h), placed, 1.0, None);
            }
            eprintln!(
                "{:.2} ns per pixel",
                t.elapsed().as_nanos() as f64 / 20.0 / 1_024_000.0
            );
        }
    }
}
