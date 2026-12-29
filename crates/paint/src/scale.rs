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
    /// The picture repeats; else its outermost pixels go on.
    pub repeat: bool,
}

/// Rows and columns `x0..x1`, `y0..y1` of a destination of `width` pixels.
#[derive(Clone)]
pub(crate) struct Area {
    pub x: std::ops::Range<usize>,
    pub y: std::ops::Range<usize>,
    pub width: usize,
    /// The first row there is of the destination.
    pub top: usize,
}

/// Bits of a weight; colors take 8 more, which leaves the sign of 16.
const BITS: u32 = 7;
const ONE: u32 = 1 << BITS;

/// [`draw`] where `mask` is set, as far as it is: a byte for each pixel of the
/// rows from the given one on, as wide as the destination.
pub(crate) fn draw_within(
    to: &mut [u8],
    area: &Area,
    (pixels, size): (&[u8], (usize, usize)),
    placed: Placed,
    opacity: f32,
    mask: Option<(&[u8], usize)>,
) {
    const ROWS: usize = 32;
    let Some((mask, top)) = mask else {
        return draw(to, area, pixels, size, placed, opacity);
    };
    let stride = area.width;
    let mut drawn = Vec::new();
    for y0 in area.y.clone().step_by(ROWS) {
        let part = Area {
            y: y0..(y0 + ROWS).min(area.y.end),
            ..area.clone()
        };
        let cover = |y: usize| &mask[(y - top) * stride..][area.x.clone()];
        if part.y.clone().all(|y| cover(y).iter().all(|&c| c == 255)) {
            draw(to, &part, pixels, size, placed, opacity);
            continue;
        }
        if part.y.clone().all(|y| cover(y).iter().all(|&c| c == 0)) {
            continue;
        }
        let row = |y: usize, top: usize| {
            let from = (y - top) * stride;
            (from + area.x.start) * 4..(from + area.x.end) * 4
        };
        drawn.resize(stride * ROWS * 4, 0);
        for y in part.y.clone() {
            drawn[row(y, y0)].copy_from_slice(&to[row(y, area.top)]);
        }
        let here = Area {
            top: y0,
            ..part.clone()
        };
        draw(&mut drawn, &here, pixels, size, placed, opacity);
        for y in part.y {
            fade_to(&mut to[row(y, area.top)], &drawn[row(y, y0)], cover(y));
        }
    }
}

/// Each pixel of `to` becomes that of `new` as far as `cover` says.
pub(crate) fn fade_to(to: &mut [u8], new: &[u8], cover: &[u8]) {
    // Most masks are set or empty but for a few corners.
    const RUN: usize = 32;
    let runs = to.chunks_mut(RUN * 4).zip(new.chunks(RUN * 4));
    for ((to, new), cover) in runs.zip(cover.chunks(RUN)) {
        if cover.iter().fold(255, |all, &c| all & c) == 255 {
            to.copy_from_slice(new);
            continue;
        }
        if cover.iter().fold(0, |any, &c| any | c) == 0 {
            continue;
        }
        let to = to.as_chunks_mut::<4>().0.iter_mut();
        for ((to, new), &c) in to.zip(new.as_chunks::<4>().0).zip(cover) {
            let (c, rest) = (u16::from(c), 255 - u16::from(c));
            *to = std::array::from_fn(|k| {
                let v = u16::from(new[k]) * c + u16::from(to[k]) * rest + 128;
                ((v + (v >> 8)) >> 8) as u8
            });
        }
    }
}

/// The two source pixels and the weight of the second for destination pixel
/// `at`.
fn sample(at: usize, (origin, scale): (f32, f32), len: usize, how: Placed) -> (usize, usize, u32) {
    let clamp = |v: f32| {
        if how.repeat {
            return (v.floor() as i64).rem_euclid(len as i64) as usize;
        }
        (v.max(0.0) as usize).min(len - 1)
    };
    let p = (at as f32 + 0.5 - origin) / scale;
    if how.nearest {
        return (clamp(p), clamp(p), 0);
    }
    let first = (p - 0.5).floor();
    let weight = ((p - 0.5 - first) * ONE as f32 + 0.5) as u32;
    (clamp(first), clamp(first + 1.0), weight)
}

/// Source row `y`, sampled at `columns`.
/// (Compiled into `draw` the loop is not vectorized.)
#[inline(never)]
fn sample_row(src: &[[u8; 4]], columns: &[(u32, u32, u32)], out: &mut [[i16; 4]]) {
    let (many, few) = columns.as_chunks::<8>();
    let (many_out, few_out) = out.as_chunks_mut::<8>();
    for (out, columns) in many_out.iter_mut().zip(many) {
        sample_some(src, columns, out);
    }
    for (out, column) in few_out.iter_mut().zip(few) {
        sample_some(src, &[*column], std::array::from_mut(out));
    }
}

/// (The pixels are fetched first; what follows is the same for each byte.)
#[inline(always)]
fn sample_some<const N: usize>(
    src: &[[u8; 4]],
    columns: &[(u32, u32, u32); N],
    out: &mut [[i16; 4]; N],
) {
    let first = columns.map(|(a, ..)| src[a as usize]);
    let second = columns.map(|(_, b, _)| src[b as usize]);
    let weight = columns.map(|(.., w)| [w as i16; 4]);
    let pairs = first.as_flattened().iter().zip(second.as_flattened());
    let out = out.as_flattened_mut().iter_mut();
    for ((out, (&a, &b)), &w) in out.zip(pairs).zip(weight.as_flattened()) {
        let (a, b) = (i16::from(a), i16::from(b));
        *out = (a << BITS).wrapping_add((b - a).wrapping_mul(w));
    }
}

/// Draw the premultiplied RGBA pixels `src` (`size` of them) over those of
/// `dst` in `area`, times `opacity`.
pub(crate) fn draw(
    dst: &mut [u8],
    area: &Area,
    src: &[u8],
    size: (usize, usize),
    placed: Placed,
    opacity: f32,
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
            let (a, b, w) = sample(x, (placed.x0, placed.sx), width, placed);
            (a as u32, b as u32, w)
        })
        .collect();
    let fade = (opacity.clamp(0.0, 1.0) * 32767.0 + 0.5) as i16;
    let mut mixed = vec![[0u8; 4]; n];
    if placed.nearest {
        // Neighbours that are neighbours in the picture too go at once.
        let runs: Vec<&[(u32, u32, u32)]> = columns.chunk_by(|a, b| a.0 + 1 == b.0).collect();
        for y in area.y.clone() {
            let (row, ..) = sample(y, (placed.y0, placed.sy), height, placed);
            let row = &src[row * width..(row + 1) * width];
            let mut from = ((y - area.top) * area.width + area.x.start) * 4;
            let mut put = |run: &[[u8; 4]]| {
                over(&mut dst[from..from + 4 * run.len()], run.as_flattened());
                from += 4 * run.len();
            };
            if fade == i16::MAX && runs.len() * 8 <= n {
                for run in &runs {
                    let start = run[0].0 as usize;
                    put(&row[start..start + run.len()]);
                }
                continue;
            }
            for (out, &(x, ..)) in mixed.iter_mut().zip(&columns) {
                *out = row[x as usize];
            }
            faded(&mut mixed, fade);
            put(&mixed);
        }
        return;
    }
    // The sampled source rows last used.
    let mut rows = [vec![[0i16; 4]; n], vec![[0i16; 4]; n]];
    let mut held = [usize::MAX; 2];
    for y in area.y.clone() {
        let (a, b, w) = sample(y, (placed.y0, placed.sy), height, placed);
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
        let weight = (w << (15 - BITS)).min(32767) as i16;
        let [first, second] = &rows;
        mix(first, second, weight, &mut mixed);
        faded(&mut mixed, fade);
        let from = ((y - area.top) * area.width + area.x.start) * 4;
        over(&mut dst[from..from + 4 * n], mixed.as_flattened());
    }
}

/// `row` times `fade` (of 2¹⁵ - 1).
#[inline(never)]
fn faded(row: &mut [[u8; 4]], fade: i16) {
    if fade == i16::MAX {
        return;
    }
    let fades = each(fade);
    let some = |row: &mut [u8]| {
        for (v, &fade) in row.iter_mut().zip(&fades) {
            *v = ((high(i16::from(*v) << 7, fade) + 32) >> 6) as u8;
        }
    };
    let (many, few) = row.as_flattened_mut().as_chunks_mut::<16>();
    for row in many {
        some(row);
    }
    some(few);
}

/// `first` and `second` with `weight` (of 2¹⁵) of the latter.
#[inline(never)]
fn mix(first: &[[i16; 4]], second: &[[i16; 4]], weight: i16, out: &mut [[u8; 4]]) {
    let (first, first_few) = first.as_flattened().as_chunks::<16>();
    let (second, second_few) = second.as_flattened().as_chunks::<16>();
    let (out, out_few) = out.as_flattened_mut().as_chunks_mut::<16>();
    let weights = each(weight);
    for ((out, a), b) in out.iter_mut().zip(first).zip(second) {
        mix_some(a, b, &weights, out);
    }
    mix_some(first_few, second_few, &weights, out_few);
}

#[inline(always)]
fn mix_some(first: &[i16], second: &[i16], weights: &[i16; 16], out: &mut [u8]) {
    let pairs = first.iter().zip(second);
    for ((out, (&a, &b)), &weight) in out.iter_mut().zip(pairs).zip(weights) {
        // (Half of it all: the product of 2¹⁵ keeps its upper 16 bits.)
        let half = (a >> 1) + high(b - a, weight);
        *out = ((half + (1 << (BITS - 2))) >> (BITS - 1)) as u8;
    }
}

/// One factor for sixteen bytes. (A factor the compiler knows to be the same
/// for all it widens to 32 bits, which takes four times as many products.)
fn each(factor: i16) -> [i16; 16] {
    std::hint::black_box([factor; 16])
}

/// The upper half of a product.
#[inline(always)]
fn high(a: i16, b: i16) -> i16 {
    ((i32::from(a) * i32::from(b)) >> 16) as i16
}

/// `src` over `dst`, both premultiplied.
pub(crate) fn over(dst: &mut [u8], src: &[u8]) {
    let (src, _) = src.as_chunks::<4>();
    if src.iter().fold(255, |all, p| all & p[3]) == 255 {
        dst.copy_from_slice(src.as_flattened());
        return;
    }
    let (dst, _) = dst.as_chunks_mut::<4>();
    let (many, few) = src.as_chunks::<8>();
    let (many_dst, few_dst) = dst.as_chunks_mut::<8>();
    for (d, s) in many_dst.iter_mut().zip(many) {
        // (Snow, a canvas over a page: most of it is nothing.)
        if s.as_flattened() != [0; 32] {
            blend(d, s);
        }
    }
    for (d, s) in few_dst.iter_mut().zip(few) {
        blend(std::array::from_mut(d), &[*s]);
    }
}

#[inline(always)]
fn blend<const N: usize>(dst: &mut [[u8; 4]; N], src: &[[u8; 4]; N]) {
    let rest = src.map(|s| [255 - u16::from(s[3]); 4]);
    let (dst, src) = (dst.as_flattened_mut(), src.as_flattened());
    for ((d, &s), &rest) in dst.iter_mut().zip(src).zip(rest.as_flattened()) {
        let v = u16::from(*d) * rest + 128;
        *d = s.saturating_add(((v + (v >> 8)) >> 8) as u8);
    }
}

#[cfg(test)]
mod tests {
    use tiny_skia::{
        FilterQuality, Paint, Pattern, PixmapMut, PixmapRef, Rect, SpreadMode, Transform,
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
        for (opaque, opacity, sx, sy, x0, y0, repeat) in [
            (true, 1.0, 0.71, 0.63, 3.25, -8.5, false),
            (true, 1.0, 2.4, 3.1, -20.0, 1.0, false),
            (false, 1.0, 0.9, 1.3, 10.4, 5.9, false),
            (false, 0.35, 1.7, 0.6, 0.5, 0.0, false),
            // (Which does not mix pixels that are only moved.)
            (false, 0.35, 1.0, 1.0, 0.3, 0.0, false),
            (true, 1.0, 1.0, 1.0, 7.0, 9.0, false),
            (false, 1.0, 1.0, 1.0, 40.0, -9.0, true),
            (true, 0.5, 1.0, 1.0, 40.3, 60.0, true),
            (false, 1.0, 0.53, 0.77, 40.4, 30.1, true),
            (false, 1.0, 1.0, 1.0, 11.0, -3.0, false),
            (true, 1.0, 1.0, 1.0, -15.0, 2.0, false),
            (true, 1.0, 1.0, 1.0, 30.0, 40.0, false),
        ] {
            let src = noise(w * h, opaque);
            let (dw, dh) = (120usize, 90usize);
            let back = noise(dw * dh, true);
            let area = Area {
                x: 11..117,
                y: 2..83,
                width: dw,
                top: 0,
            };
            let mut ours = back.clone();
            let placed = Placed {
                x0,
                y0,
                sx,
                sy,
                nearest: sx == 1.0,
                repeat,
            };
            draw(&mut ours, &area, &src, (w, h), placed, opacity);
            let mut theirs = back.clone();
            let paint = Paint {
                shader: Pattern::new(
                    PixmapRef::from_bytes(&src, w as u32, h as u32).unwrap(),
                    if repeat {
                        SpreadMode::Repeat
                    } else {
                        SpreadMode::Pad
                    },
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
                    None,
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
            repeat: false,
        };
        let part = |x: std::ops::Range<usize>, y: std::ops::Range<usize>| {
            let mut dst = back.clone();
            draw(
                &mut dst,
                &Area {
                    x,
                    y,
                    width: 100,
                    top: 0,
                },
                &src,
                (50, 40),
                placed,
                1.0,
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
            top: 0,
        };
        let placed = Placed {
            x0: 0.0,
            y0: 0.0,
            sx: 0.8,
            sy: 0.8,
            nearest: false,
            repeat: false,
        };
        for _ in 0..3 {
            let t = std::time::Instant::now();
            for _ in 0..20 {
                draw(&mut dst, &area, &src, (w, h), placed, 1.0);
            }
            eprintln!(
                "{:.2} ns per pixel",
                t.elapsed().as_nanos() as f64 / 20.0 / 1_024_000.0
            );
        }
    }
}
