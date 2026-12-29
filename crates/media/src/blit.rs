//! Pictures scaled straight into the pixels they are shown in: bilinear, in
//! integers, from NV12 or RGBA, a row at a time. A playing video costs this
//! for every picture.
//!
//! A row of the source is sampled at the columns wanted ([`Step::Across`]),
//! two such rows are mixed and made colours of ([`Step::Nv12`],
//! [`Step::Rgba`]). Every step gives the same bits whatever the processor can
//! do ([`Level`]); [`plain`] says what they are.

use lumen_common::media::{PictureTarget, PixelOrder};

use crate::colour::{Rows, screen_of_bt601};
use crate::convert::{Factors, Nv12Frame};

/// Bits of a weight.
const BITS: u32 = 7;
const ONE: u8 = 1 << BITS;
/// Pixels are made in groups of so many.
const GROUP: usize = 16;

/// Values of eight samples, `ONE` times too large.
type Block = [i16; 8];

/// Where the samples of a row are read: for each two blocks the first byte
/// of each, which of the 16 bytes from there on are mixed, and how.
#[derive(Default)]
struct Columns {
    starts: Vec<[u32; 2]>,
    picks: Vec<[[u8; 16]; 2]>,
    weights: Vec<[[i8; 16]; 2]>,
}

/// The two samples and the weight of the second for output `at`, which is
/// `scale` samples wide; output 0 begins at sample position `origin`. No
/// sample outside of `within` is read.
fn sample(at: usize, origin: f32, scale: f32, within: (u32, u32)) -> (u32, u32, u8) {
    let clamp = |v: f32| (v.max(0.0) as u32).clamp(within.0, within.1);
    let p = (at as f32 + 0.5) * scale + origin - 0.5;
    let first = p.floor();
    let weight = ((p - first) * f32::from(ONE) + 0.5) as u8;
    match clamp(first) {
        a if weight == 0 => (a, a, 0),
        a => (a, clamp(first + 1.0), weight.min(ONE - 1)),
    }
}

impl Columns {
    /// `outputs` on: the samples of each; `channels`: the bytes of a sample
    /// in the order they are wanted; `len`: bytes of a source row. `false`:
    /// eight values come from more than 16 bytes.
    fn set(
        &mut self,
        channels: &[u8],
        pairs: usize,
        len: usize,
        of: impl Fn(usize) -> (u32, u32, u8),
    ) -> bool {
        self.starts.clear();
        self.picks.clear();
        self.weights.clear();
        let Some(last) = len.checked_sub(16) else {
            return false;
        };
        let texel = channels.len();
        let each = 8 / texel;
        for pair in 0..pairs {
            let mut starts = [0u32; 2];
            let mut picks = [[0u8; 16]; 2];
            let mut weights = [[0i8; 16]; 2];
            for (half, start) in starts.iter_mut().enumerate() {
                let first = (pair * 2 + half) * each;
                *start = (of(first).0 as usize * texel).min(last) as u32;
                for output in 0..each {
                    let (a, b, w) = of(first + output);
                    // (128 is no signed byte: the first one twice.)
                    let w = if w == 0 { ONE / 2 } else { w };
                    for (c, &channel) in channels.iter().enumerate() {
                        let to = 2 * (output * texel + c);
                        for (k, (at, w)) in [(a, ONE - w), (b, w)].into_iter().enumerate() {
                            let byte = at as usize * texel + usize::from(channel);
                            let Some(pick) =
                                byte.checked_sub(*start as usize).filter(|&pick| pick < 16)
                            else {
                                return false;
                            };
                            picks[half][to + k] = pick as u8;
                            weights[half][to + k] = w as i8;
                        }
                    }
                }
            }
            self.starts.push(starts);
            self.picks.push(picks);
            self.weights.push(weights);
        }
        true
    }
}

/// The two rows last sampled.
#[derive(Default)]
struct Lines {
    rows: [Vec<Block>; 2],
    held: [Option<u32>; 2],
}

impl Lines {
    fn reset(&mut self, blocks: usize) {
        self.held = [None; 2];
        for row in &mut self.rows {
            row.clear();
            row.resize(blocks, [0; 8]);
        }
    }

    /// Rows `a` and `b`; `row` gives the bytes of one.
    fn get<'s>(
        &mut self,
        level: Level,
        columns: &Columns,
        (a, b): (u32, u32),
        row: impl Fn(u32) -> &'s [u8],
    ) -> [&[Block]; 2] {
        if self.held[0] != Some(a) {
            self.rows.swap(0, 1);
            self.held.swap(0, 1);
        }
        for (k, wanted) in [a, b].into_iter().enumerate() {
            if self.held[k] != Some(wanted) {
                level.run(Step::Across {
                    row: row(wanted),
                    columns,
                    out: &mut self.rows[k],
                });
                self.held[k] = Some(wanted);
            }
        }
        [&self.rows[0], &self.rows[1]]
    }
}

/// Factors of the colours, for values as the steps have them.
#[derive(Clone, Copy)]
struct Fixed {
    black: i16,
    light: i16,
    /// Of blue and red difference, what they add to blue and red…
    outer: [i16; 2],
    /// …and take from green.
    green: [i16; 2],
    /// Of the light of other primaries than the screen's.
    primaries: Option<Rows>,
}

/// White, as the colours are before they are rounded.
const FULL: i16 = 255 << 5;

impl Fixed {
    fn new(f: &Factors, bt601: bool) -> Fixed {
        let part = |v: f32, bits: i32| (v * (1 << bits) as f32).round() as i16;
        Fixed {
            black: (f.black << BITS) as i16,
            light: part(f.light, 14),
            outer: [part(f.blue, 13), part(f.red, 13)],
            green: [part(f.green.0, 13), part(f.green.1, 13)],
            primaries: bt601.then(screen_of_bt601),
        }
    }
}

/// Work on one row.
enum Step<'a> {
    Across {
        row: &'a [u8],
        columns: &'a Columns,
        out: &'a mut [Block],
    },
    /// A block of luma and one of chroma (four pairs) make eight pixels.
    Nv12 {
        luma: [&'a [Block]; 2],
        luma_weight: u8,
        chroma: [&'a [Block]; 2],
        chroma_weight: u8,
        colours: Fixed,
        order: PixelOrder,
        out: &'a mut [[u8; 4 * GROUP]],
    },
    /// A block makes two pixels.
    Rgba {
        rows: [&'a [Block]; 2],
        weight: u8,
        order: PixelOrder,
        out: &'a mut [[u8; 4 * GROUP]],
    },
}

/// What the processor can do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Level {
    /// (Of the processors Lumen runs on none is this poor: for tests.)
    #[cfg(any(test, not(target_arch = "x86_64")))]
    Plain,
    #[cfg(target_arch = "x86_64")]
    Sse2,
    #[cfg(target_arch = "x86_64")]
    Avx2,
}

impl Level {
    fn best() -> Level {
        #[cfg(target_arch = "x86_64")]
        return if std::arch::is_x86_feature_detected!("avx2") {
            Level::Avx2
        } else {
            Level::Sse2
        };
        #[cfg(not(target_arch = "x86_64"))]
        Level::Plain
    }

    #[allow(unsafe_code)]
    fn run(self, step: Step<'_>) {
        match self {
            #[cfg(any(test, not(target_arch = "x86_64")))]
            Level::Plain => plain::run(step),
            #[cfg(target_arch = "x86_64")]
            // SAFETY: every x86-64 processor has SSE2; the function has no
            // other condition.
            Level::Sse2 => unsafe { sse2::run(step) },
            // SAFETY: only `best` gives this level, to a processor that has
            // AVX2 (tests ask it first); the function has no other condition.
            #[cfg(target_arch = "x86_64")]
            Level::Avx2 => unsafe { avx2::run(step) },
        }
    }
}

/// Draws pictures; keeps its tables and rows for the next one.
#[derive(Default)]
pub(crate) struct Scaler {
    columns: Columns,
    chroma_columns: Columns,
    lines: Lines,
    chroma_lines: Lines,
    row: Vec<[u8; 4 * GROUP]>,
}

/// How the pixels of a target lie over a picture of `size`.
struct Fit {
    /// Samples per pixel, and the sample position of pixel 0.
    scale: (f32, f32),
    origin: (f32, f32),
    /// The first pixel made: an even one, so that two that share their
    /// chroma do so whatever part is drawn.
    first: usize,
    groups: usize,
}

impl Fit {
    fn new(to: &PictureTarget<'_>, size: (u32, u32)) -> Option<Fit> {
        let place = to.place;
        let scale = (size.0 as f32 / place.width, size.1 as f32 / place.height);
        // (Smaller than half needs more than two samples a pixel.)
        let fits = |s: f32| s > 0.0 && s <= 2.0;
        if to.x.is_empty() || to.y.is_empty() || !fits(scale.0) || !fits(scale.1) {
            return None;
        }
        let first = to.x.start & !1;
        Some(Fit {
            scale,
            origin: (-place.x * scale.0, -place.y * scale.1),
            first,
            groups: (to.x.end - first).div_ceil(GROUP),
        })
    }
}

impl Scaler {
    /// The picture of `frame` (8 bits, upright); `bt601`: with the primaries
    /// of that. `false`: not in this way.
    pub fn nv12(
        &mut self,
        frame: &Nv12Frame,
        factors: &Factors,
        bt601: bool,
        to: &mut PictureTarget<'_>,
    ) -> bool {
        self.nv12_at(Level::best(), frame, Fixed::new(factors, bt601), to)
    }

    fn nv12_at(
        &mut self,
        level: Level,
        frame: &Nv12Frame,
        colours: Fixed,
        to: &mut PictureTarget<'_>,
    ) -> bool {
        let crop = frame.crop;
        let (Some(right), Some(bottom)) = (
            (crop.x + crop.width).min(frame.width).checked_sub(1),
            (crop.y + crop.height).min(frame.height).checked_sub(1),
        ) else {
            return false;
        };
        let Some(fit) = Fit::new(to, (crop.width, crop.height)) else {
            return false;
        };
        if right < crop.x || bottom < crop.y || frame.height < 2 {
            return false;
        }
        let row_len = frame.width.next_multiple_of(2) as usize;
        let rows = frame.height as usize + frame.height as usize / 2;
        if row_len > frame.stride || frame.data.len() < frame.stride * (rows - 1) + row_len {
            return false;
        }
        let (left, top) = (fit.origin.0 + crop.x as f32, fit.origin.1 + crop.y as f32);
        let across = |i: usize| sample(fit.first + i, left, fit.scale.0, (crop.x, right));
        // One for two pixels. A chroma sample lies on the left one of its two
        // columns, and between its two rows.
        let chroma = |i: usize| {
            let origin = (left + 0.5) / 2.0;
            let within = (crop.x / 2, right / 2);
            sample(fit.first / 2 + i, origin, fit.scale.0, within)
        };
        if !self.columns.set(&[0], fit.groups, row_len, across)
            || !self
                .chroma_columns
                .set(&[0, 1], fit.groups, row_len, chroma)
        {
            return false;
        }
        self.lines.reset(fit.groups * 2);
        self.chroma_lines.reset(fit.groups * 2);
        let row = |y: u32| &frame.data[y as usize * frame.stride..][..row_len];
        let chroma_bottom = (bottom / 2).min(frame.height / 2 - 1);
        let order = to.order;
        let (lines, chroma_lines) = (&mut self.lines, &mut self.chroma_lines);
        let (columns, chroma_columns) = (&self.columns, &self.chroma_columns);
        each_row(to, &fit, &mut self.row, |y, out| {
            let (a, b, luma_weight) = sample(y, top, fit.scale.1, (crop.y, bottom));
            let within = (crop.y / 2, chroma_bottom);
            let (c, d, chroma_weight) = sample(y, top / 2.0, fit.scale.1 / 2.0, within);
            let luma = lines.get(level, columns, (a, b), row);
            let below = |y: u32| row(frame.height + y);
            let chroma = chroma_lines.get(level, chroma_columns, (c, d), below);
            level.run(Step::Nv12 {
                luma,
                luma_weight,
                chroma,
                chroma_weight,
                colours,
                order,
                out,
            });
        });
        true
    }

    /// The opaque picture `pixels` (RGBA) of `size`.
    pub fn rgba(&mut self, pixels: &[u8], size: (u32, u32), to: &mut PictureTarget<'_>) -> bool {
        self.rgba_at(Level::best(), pixels, size, to)
    }

    fn rgba_at(
        &mut self,
        level: Level,
        pixels: &[u8],
        size: (u32, u32),
        to: &mut PictureTarget<'_>,
    ) -> bool {
        let row_len = size.0 as usize * 4;
        if size.0 == 0 || size.1 == 0 || pixels.len() < row_len * size.1 as usize {
            return false;
        }
        let Some(fit) = Fit::new(to, size) else {
            return false;
        };
        let across = |i: usize| sample(fit.first + i, fit.origin.0, fit.scale.0, (0, size.0 - 1));
        let channels = match to.order {
            PixelOrder::Rgba => [0, 1, 2, 3],
            PixelOrder::Window => [2, 1, 0, 3],
        };
        if !self.columns.set(&channels, fit.groups * 4, row_len, across) {
            return false;
        }
        self.lines.reset(fit.groups * 8);
        let row = |y: u32| &pixels[y as usize * row_len..][..row_len];
        let order = to.order;
        let (lines, columns) = (&mut self.lines, &self.columns);
        each_row(to, &fit, &mut self.row, |y, out| {
            let (a, b, weight) = sample(y, fit.origin.1, fit.scale.1, (0, size.1 - 1));
            level.run(Step::Rgba {
                rows: lines.get(level, columns, (a, b), row),
                weight,
                order,
                out,
            });
        });
        true
    }
}

/// Have `make` fill each row of `to`, in whole groups from `fit.first` on.
fn each_row(
    to: &mut PictureTarget<'_>,
    fit: &Fit,
    spare: &mut Vec<[u8; 4 * GROUP]>,
    mut make: impl FnMut(usize, &mut [[u8; 4 * GROUP]]),
) {
    spare.resize(fit.groups, [0; 4 * GROUP]);
    let skipped = to.x.start - fit.first;
    let len = to.x.len() * 4;
    for y in to.y.clone() {
        let start = ((y - to.origin.1) * to.stride + to.x.start - to.origin.0) * 4;
        let row = &mut to.bytes[start..start + len];
        // (Straight into the target where that has room for whole groups.)
        match row.as_chunks_mut() {
            (whole, []) if skipped == 0 => make(y, whole),
            _ => {
                make(y, spare);
                row.copy_from_slice(&spare.as_flattened()[skipped * 4..][..len]);
            }
        }
    }
}

/// The steps in words of this language: what the others must equal.
mod plain {
    use super::*;

    /// The upper half of the product.
    #[cfg(any(test, not(target_arch = "x86_64")))]
    fn high(a: i16, b: i16) -> i16 {
        (i32::from(a).wrapping_mul(i32::from(b)) >> 16) as i16
    }

    #[cfg(any(test, not(target_arch = "x86_64")))]
    fn mix(a: i16, b: i16, weight: u8) -> i16 {
        let part = high(b.wrapping_sub(a), i16::from(weight) << 8);
        a.wrapping_add(part.wrapping_mul(2))
    }

    /// The colour that looks on the screen as `rgb` with other primaries.
    /// (Light is taken for the square of the value: the matrix is close to
    /// none, and greys stay what they are.)
    #[cfg(any(test, not(target_arch = "x86_64")))]
    fn on_screen(m: &Rows, rgb: [i16; 3]) -> [i16; 3] {
        let [r, g, b] = rgb.map(|v| {
            let v = f32::from(v.wrapping_sub(16).clamp(0, FULL));
            v * v
        });
        m.map(|[x, y, z]| {
            let light = (x * r + y * g) + z * b;
            let value = light.max(0.0).sqrt().min(f32::from(FULL));
            value.round_ties_even() as i16 + 16
        })
    }

    pub fn across(row: &[u8], columns: &Columns, out: &mut [Block]) {
        let picks = columns.picks.iter().zip(&columns.weights);
        let to = out.as_chunks_mut::<2>().0.iter_mut();
        for ((starts, (picks, weights)), out) in columns.starts.iter().zip(picks).zip(to) {
            for half in 0..2 {
                let bytes = sixteen(row, starts[half]);
                let (pick, weight) = (&picks[half], &weights[half]);
                for (k, out) in out[half].iter_mut().enumerate() {
                    let part = |k: usize| {
                        i16::from(bytes[usize::from(pick[k] & 15)]).wrapping_mul(weight[k].into())
                    };
                    *out = part(2 * k).wrapping_add(part(2 * k + 1));
                }
            }
        }
    }

    #[cfg(any(test, not(target_arch = "x86_64")))]
    pub fn run(step: Step<'_>) {
        let byte = |v: i16, bits: u32| (v >> bits).clamp(0, 255) as u8;
        match step {
            Step::Across { row, columns, out } => across(row, columns, out),
            Step::Nv12 {
                luma: [la, lb],
                luma_weight,
                chroma: [ca, cb],
                chroma_weight,
                colours: f,
                order,
                out,
            } => {
                let blocks = out.as_flattened_mut().as_chunks_mut::<4>().0;
                for (i, block) in blocks.as_chunks_mut::<8>().0.iter_mut().enumerate() {
                    for (k, pixel) in block.iter_mut().enumerate() {
                        let y = mix(la[i][k], lb[i][k], luma_weight);
                        let y = high(y.wrapping_sub(f.black), f.light).wrapping_add(16);
                        let [u, v] = [k & !1, k | 1].map(|k| {
                            let c = mix(ca[i][k], cb[i][k], chroma_weight).wrapping_sub(1 << 14);
                            c.saturating_add(c)
                        });
                        let red = y.wrapping_add(high(v, f.outer[1]));
                        let green = high(u, f.green[0]).wrapping_add(high(v, f.green[1]));
                        let green = y.wrapping_sub(green);
                        let blue = y.wrapping_add(high(u, f.outer[0]));
                        let mut rgb = [red, green, blue];
                        if let Some(m) = &f.primaries {
                            rgb = on_screen(m, rgb);
                        }
                        let [r, g, b] = rgb.map(|v| byte(v, 5));
                        *pixel = match order {
                            PixelOrder::Rgba => [r, g, b, 255],
                            PixelOrder::Window => [b, g, r, 0],
                        };
                    }
                }
            }
            Step::Rgba {
                rows: [a, b],
                weight,
                order,
                out,
            } => {
                let out = out.as_flattened_mut().as_chunks_mut::<8>().0;
                for ((a, b), two) in a.iter().zip(b).zip(out) {
                    for (k, out) in two.iter_mut().enumerate() {
                        *out = byte(mix(a[k], b[k], weight).wrapping_add(64), BITS);
                    }
                    if order == PixelOrder::Window {
                        (two[3], two[7]) = (0, 0);
                    }
                }
            }
        }
    }
}

/// The 16 bytes of `row` from `start` on ([`Columns::set`] keeps them inside).
#[inline(always)]
fn sixteen(row: &[u8], start: u32) -> &[u8; 16] {
    let bytes = row.get(start as usize..).and_then(|r| r.first_chunk());
    bytes.expect("the columns are of this row")
}

/// Vectors of 16 bytes, which every x86-64 has. (It cannot pick bytes by a
/// table: [`plain::across`].)
#[cfg(target_arch = "x86_64")]
mod sse2 {
    use std::arch::x86_64::*;

    use bytemuck::cast;

    use super::*;

    #[inline]
    #[target_feature(enable = "sse2")]
    fn mix(a: &Block, b: &Block, weight: __m128i) -> __m128i {
        let (a, b): (__m128i, __m128i) = (cast(*a), cast(*b));
        let part = _mm_mulhi_epi16(_mm_sub_epi16(b, a), weight);
        _mm_add_epi16(a, _mm_add_epi16(part, part))
    }

    #[inline]
    #[target_feature(enable = "sse2")]
    fn weight(w: u8) -> __m128i {
        _mm_set1_epi16(i16::from(w) << 8)
    }

    /// Two values in turn.
    #[inline]
    #[target_feature(enable = "sse2")]
    fn turns([a, b]: [i16; 2]) -> __m128i {
        _mm_set_epi16(b, a, b, a, b, a, b, a)
    }

    /// See [`plain::on_screen`].
    #[inline]
    #[target_feature(enable = "sse2")]
    fn on_screen(m: &Rows, rgb: [__m128i; 3]) -> [__m128i; 3] {
        let (none, half, full) = (
            _mm_setzero_si128(),
            _mm_set1_epi16(16),
            _mm_set1_epi16(FULL),
        );
        let value = |v: __m128i| {
            let v = _mm_max_epi16(_mm_sub_epi16(v, half), none);
            _mm_min_epi16(v, full)
        };
        let light = |v: __m128i| {
            let v = _mm_cvtepi32_ps(v);
            _mm_mul_ps(v, v)
        };
        let rgb = rgb.map(value);
        let low = rgb.map(|v| light(_mm_unpacklo_epi16(v, none)));
        let high = rgb.map(|v| light(_mm_unpackhi_epi16(v, none)));
        m.map(|row| {
            let [x, y, z] = row.map(|part| _mm_set1_ps(part));
            let [low, high] = [low, high].map(|[r, g, b]| {
                let sum = _mm_add_ps(_mm_mul_ps(x, r), _mm_mul_ps(y, g));
                let sum = _mm_add_ps(sum, _mm_mul_ps(z, b));
                let value = _mm_sqrt_ps(_mm_max_ps(sum, _mm_setzero_ps()));
                _mm_cvtps_epi32(_mm_min_ps(value, _mm_set1_ps(f32::from(FULL))))
            });
            _mm_add_epi16(_mm_packs_epi32(low, high), half)
        })
    }

    #[target_feature(enable = "sse2")]
    pub fn run(step: Step<'_>) {
        match step {
            Step::Across { row, columns, out } => plain::across(row, columns, out),
            Step::Nv12 {
                luma: [la, lb],
                luma_weight,
                chroma: [ca, cb],
                chroma_weight,
                colours,
                order,
                out,
            } => {
                let (lw, cw) = (weight(luma_weight), weight(chroma_weight));
                let (black, light) = (_mm_set1_epi16(colours.black), _mm_set1_epi16(colours.light));
                let (outer, inner) = (turns(colours.outer), turns(colours.green));
                let (half, middle) = (_mm_set1_epi16(16), _mm_set1_epi16(1 << 14));
                let full = match order {
                    PixelOrder::Rgba => _mm_set1_epi16(255),
                    PixelOrder::Window => _mm_setzero_si128(),
                };
                let out = out.as_flattened_mut().as_chunks_mut::<16>().0;
                let out = out.as_chunks_mut::<2>().0;
                let luma = la.iter().zip(lb);
                let chroma = ca.iter().zip(cb);
                for ((out, (la, lb)), (ca, cb)) in out.iter_mut().zip(luma).zip(chroma) {
                    let y = _mm_sub_epi16(mix(la, lb, lw), black);
                    let y = _mm_add_epi16(_mm_mulhi_epi16(y, light), half);
                    let c = _mm_sub_epi16(mix(ca, cb, cw), middle);
                    let c = _mm_adds_epi16(c, c);
                    let add = _mm_mulhi_epi16(c, outer);
                    let blue = _mm_shufflehi_epi16::<0xa0>(_mm_shufflelo_epi16::<0xa0>(add));
                    let red = _mm_shufflehi_epi16::<0xf5>(_mm_shufflelo_epi16::<0xf5>(add));
                    let take = _mm_mulhi_epi16(c, inner);
                    let other = _mm_shufflehi_epi16::<0xb1>(_mm_shufflelo_epi16::<0xb1>(take));
                    let mut rgb = [
                        _mm_add_epi16(y, red),
                        _mm_sub_epi16(y, _mm_add_epi16(take, other)),
                        _mm_add_epi16(y, blue),
                    ];
                    if let Some(m) = &colours.primaries {
                        rgb = on_screen(m, rgb);
                    }
                    let [red, green, blue] = rgb;
                    let red = _mm_srai_epi16::<5>(red);
                    let green = _mm_srai_epi16::<5>(green);
                    let blue = _mm_srai_epi16::<5>(blue);
                    let (first, third) = match order {
                        PixelOrder::Rgba => (red, blue),
                        PixelOrder::Window => (blue, red),
                    };
                    let odd = _mm_packus_epi16(first, third);
                    let even = _mm_packus_epi16(green, full);
                    let (lo, hi) = (_mm_unpacklo_epi8(odd, even), _mm_unpackhi_epi8(odd, even));
                    out[0] = cast(_mm_unpacklo_epi16(lo, hi));
                    out[1] = cast(_mm_unpackhi_epi16(lo, hi));
                }
            }
            Step::Rgba {
                rows: [a, b],
                weight: w,
                order,
                out,
            } => {
                let w = weight(w);
                let half = _mm_set1_epi16(64);
                let keep = _mm_set1_epi32(match order {
                    PixelOrder::Rgba => -1,
                    PixelOrder::Window => 0x00ff_ffff,
                });
                let out = out.as_flattened_mut().as_chunks_mut::<16>().0;
                let rows = a.as_chunks::<2>().0.iter().zip(b.as_chunks::<2>().0);
                for (out, (a, b)) in out.iter_mut().zip(rows) {
                    let two = |k: usize| {
                        let v = mix(&a[k], &b[k], w);
                        _mm_srai_epi16::<7>(_mm_add_epi16(v, half))
                    };
                    *out = cast(_mm_and_si128(_mm_packus_epi16(two(0), two(1)), keep));
                }
            }
        }
    }
}

/// Vectors of 32 bytes.
#[cfg(target_arch = "x86_64")]
mod avx2 {
    use std::arch::x86_64::*;

    use bytemuck::cast;

    use super::*;

    #[inline]
    #[target_feature(enable = "avx2")]
    fn mix(a: &[Block; 2], b: &[Block; 2], weight: __m256i) -> __m256i {
        let (a, b): (__m256i, __m256i) = (cast(*a), cast(*b));
        let part = _mm256_mulhi_epi16(_mm256_sub_epi16(b, a), weight);
        _mm256_add_epi16(a, _mm256_add_epi16(part, part))
    }

    #[inline]
    #[target_feature(enable = "avx2")]
    fn weight(w: u8) -> __m256i {
        _mm256_set1_epi16(i16::from(w) << 8)
    }

    /// Two values in turn.
    #[inline]
    #[target_feature(enable = "avx2")]
    fn turns([a, b]: [i16; 2]) -> __m256i {
        _mm256_unpacklo_epi16(_mm256_set1_epi16(a), _mm256_set1_epi16(b))
    }

    /// See [`plain::on_screen`].
    #[inline]
    #[target_feature(enable = "avx2")]
    fn on_screen(m: &Rows, rgb: [__m256i; 3]) -> [__m256i; 3] {
        let (none, half, full) = (
            _mm256_setzero_si256(),
            _mm256_set1_epi16(16),
            _mm256_set1_epi16(FULL),
        );
        let value = |v: __m256i| {
            let v = _mm256_max_epi16(_mm256_sub_epi16(v, half), none);
            _mm256_min_epi16(v, full)
        };
        let light = |v: __m256i| {
            let v = _mm256_cvtepi32_ps(v);
            _mm256_mul_ps(v, v)
        };
        let rgb = rgb.map(value);
        let low = rgb.map(|v| light(_mm256_unpacklo_epi16(v, none)));
        let high = rgb.map(|v| light(_mm256_unpackhi_epi16(v, none)));
        m.map(|row| {
            let [x, y, z] = row.map(|part| _mm256_set1_ps(part));
            let [low, high] = [low, high].map(|[r, g, b]| {
                let sum = _mm256_add_ps(_mm256_mul_ps(x, r), _mm256_mul_ps(y, g));
                let sum = _mm256_add_ps(sum, _mm256_mul_ps(z, b));
                let value = _mm256_sqrt_ps(_mm256_max_ps(sum, _mm256_setzero_ps()));
                _mm256_cvtps_epi32(_mm256_min_ps(value, _mm256_set1_ps(f32::from(FULL))))
            });
            _mm256_add_epi16(_mm256_packs_epi32(low, high), half)
        })
    }

    #[target_feature(enable = "avx2")]
    pub fn run(step: Step<'_>) {
        match step {
            Step::Across { row, columns, out } => {
                let picks = columns.picks.iter().zip(&columns.weights);
                let to = out.as_chunks_mut::<2>().0.iter_mut();
                for ((starts, (pick, weight)), out) in columns.starts.iter().zip(picks).zip(to) {
                    let [a, b] = starts.map(|s| *sixteen(row, s));
                    let bytes = _mm256_set_m128i(cast(b), cast(a));
                    let pairs = _mm256_shuffle_epi8(bytes, cast(*pick));
                    *out = cast(_mm256_maddubs_epi16(pairs, cast(*weight)));
                }
            }
            Step::Nv12 {
                luma: [la, lb],
                luma_weight,
                chroma: [ca, cb],
                chroma_weight,
                colours,
                order,
                out,
            } => {
                let (lw, cw) = (weight(luma_weight), weight(chroma_weight));
                let black = _mm256_set1_epi16(colours.black);
                let light = _mm256_set1_epi16(colours.light);
                let (outer, inner) = (turns(colours.outer), turns(colours.green));
                let (half, middle) = (_mm256_set1_epi16(16), _mm256_set1_epi16(1 << 14));
                let full = match order {
                    PixelOrder::Rgba => _mm256_set1_epi16(255),
                    PixelOrder::Window => _mm256_setzero_si256(),
                };
                let two = |row: &'_ [Block]| row.as_chunks::<2>().0.len();
                debug_assert!(two(la) >= out.len() && two(ca) >= out.len());
                let luma = la.as_chunks::<2>().0.iter().zip(lb.as_chunks::<2>().0);
                let chroma = ca.as_chunks::<2>().0.iter().zip(cb.as_chunks::<2>().0);
                for ((out, (la, lb)), (ca, cb)) in out.iter_mut().zip(luma).zip(chroma) {
                    let y = _mm256_sub_epi16(mix(la, lb, lw), black);
                    let y = _mm256_add_epi16(_mm256_mulhi_epi16(y, light), half);
                    let c = _mm256_sub_epi16(mix(ca, cb, cw), middle);
                    let c = _mm256_adds_epi16(c, c);
                    // (Blue's part and red's in turn, each for two pixels.)
                    let add = _mm256_mulhi_epi16(c, outer);
                    let blue = _mm256_blend_epi16::<0xaa>(add, _mm256_slli_epi32::<16>(add));
                    let red = _mm256_blend_epi16::<0x55>(add, _mm256_srli_epi32::<16>(add));
                    let take = _mm256_mulhi_epi16(c, inner);
                    let other = _mm256_or_si256(
                        _mm256_slli_epi32::<16>(take),
                        _mm256_srli_epi32::<16>(take),
                    );
                    let mut rgb = [
                        _mm256_add_epi16(y, red),
                        _mm256_sub_epi16(y, _mm256_add_epi16(take, other)),
                        _mm256_add_epi16(y, blue),
                    ];
                    if let Some(m) = &colours.primaries {
                        rgb = on_screen(m, rgb);
                    }
                    let [red, green, blue] = rgb;
                    let red = _mm256_srai_epi16::<5>(red);
                    let green = _mm256_srai_epi16::<5>(green);
                    let blue = _mm256_srai_epi16::<5>(blue);
                    let (first, third) = match order {
                        PixelOrder::Rgba => (red, blue),
                        PixelOrder::Window => (blue, red),
                    };
                    let odd = _mm256_packus_epi16(first, third);
                    let even = _mm256_packus_epi16(green, full);
                    let lo = _mm256_unpacklo_epi8(odd, even);
                    let hi = _mm256_unpackhi_epi8(odd, even);
                    // Pixels 0–3 and 8–11, 4–7 and 12–15.
                    let (a, b) = (_mm256_unpacklo_epi16(lo, hi), _mm256_unpackhi_epi16(lo, hi));
                    let all = [
                        _mm256_permute2x128_si256::<0x20>(a, b),
                        _mm256_permute2x128_si256::<0x31>(a, b),
                    ];
                    *out = cast(all);
                }
            }
            Step::Rgba {
                rows: [a, b],
                weight: w,
                order,
                out,
            } => {
                let w = weight(w);
                let half = _mm256_set1_epi16(64);
                let keep = _mm256_set1_epi32(match order {
                    PixelOrder::Rgba => -1,
                    PixelOrder::Window => 0x00ff_ffff,
                });
                let out = out.as_flattened_mut().as_chunks_mut::<32>().0;
                let (a, b) = (a.as_chunks::<2>().0, b.as_chunks::<2>().0);
                let rows = a.as_chunks::<2>().0.iter().zip(b.as_chunks::<2>().0);
                for (out, (a, b)) in out.iter_mut().zip(rows) {
                    let first = _mm256_add_epi16(mix(&a[0], &b[0], w), half);
                    let second = _mm256_add_epi16(mix(&a[1], &b[1], w), half);
                    let bytes = _mm256_packus_epi16(
                        _mm256_srai_epi16::<7>(first),
                        _mm256_srai_epi16::<7>(second),
                    );
                    let bytes = _mm256_permute4x64_epi64::<0xd8>(bytes);
                    *out = cast(_mm256_and_si256(bytes, keep));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use lumen_common::geom::Rect;

    use super::*;
    use crate::colour::Look;
    use crate::convert::{Converter, Crop, Options};
    use crate::mp4::{Colour, Matrix, SampleRange};

    fn levels() -> Vec<Level> {
        let mut all = vec![Level::Sse2];
        if Level::best() == Level::Avx2 {
            all.push(Level::Avx2);
        }
        all
    }

    fn noise(len: usize) -> Vec<u8> {
        let mut seed = 7u32;
        let mut next = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 24) as u8
        };
        // (Black and white as well: what is cut off has to be cut alike.)
        (0..len)
            .map(|_| match next() {
                0..40 => 0,
                216.. => 255,
                v => v,
            })
            .collect()
    }

    fn frame(width: u32, height: u32, stride: usize, crop: Crop, data: Vec<u8>) -> Nv12Frame {
        assert_eq!(data.len(), stride * (height + height / 2) as usize);
        Nv12Frame {
            width,
            height,
            stride,
            crop,
            data: data.into(),
            ..Nv12Frame::default()
        }
    }

    fn whole(width: u32, height: u32) -> Crop {
        Crop {
            x: 0,
            y: 0,
            width,
            height,
        }
    }

    /// `draw` onto 150 × 90 pixels of 77, `part` of them.
    fn drawn(
        part: (std::ops::Range<usize>, std::ops::Range<usize>),
        place: Rect,
        order: PixelOrder,
        draw: impl FnOnce(&mut PictureTarget<'_>) -> bool,
    ) -> Vec<[u8; 4]> {
        let mut bytes = vec![77u8; 150 * 90 * 4];
        let mut to = PictureTarget {
            bytes: &mut bytes,
            stride: 150,
            origin: (0, 0),
            x: part.0,
            y: part.1,
            order,
            place,
        };
        assert!(draw(&mut to), "{place:?}");
        bytes.as_chunks::<4>().0.to_vec()
    }

    const PLACES: [Rect; 6] = [
        Rect::new(0.0, 0.0, 150.0, 90.0),
        Rect::new(-3.4, 2.7, 201.3, 77.7),
        Rect::new(11.0, 5.0, 97.0, 61.0),
        // Half of it, the least; and much larger.
        Rect::new(20.0, 10.0, 48.5, 30.5),
        Rect::new(-700.0, -300.0, 1500.0, 900.0),
        Rect::new(0.3, 0.6, 96.0, 60.0),
    ];
    const PARTS: [(std::ops::Range<usize>, std::ops::Range<usize>); 4] = [
        (0..150, 0..90),
        (21..66, 12..40),
        (32..64, 10..11),
        (149..150, 0..90),
    ];

    #[test]
    fn every_level_draws_the_same_pixels() {
        let data = noise(112 * 93);
        let crop = Crop {
            x: 3,
            y: 1,
            width: 97,
            height: 61,
        };
        let nv12 = frame(104, 62, 112, crop, data);
        let rgba = noise(97 * 61 * 4);
        for place in PLACES {
            for (x, y) in PARTS {
                for order in [PixelOrder::Rgba, PixelOrder::Window] {
                    let part = (x.clone(), y.clone());
                    for (matrix, range, bt601) in [
                        (Matrix::Bt601, SampleRange::Limited, false),
                        (Matrix::Bt601, SampleRange::Limited, true),
                        (Matrix::Bt2020, SampleRange::Full, false),
                    ] {
                        let f = Factors::new(&Options {
                            matrix,
                            range,
                            ..Options::default()
                        });
                        let f = Fixed::new(&f, bt601);
                        let of = |level| {
                            drawn(part.clone(), place, order, |to| {
                                Scaler::default().nv12_at(level, &nv12, f, to)
                            })
                        };
                        let plain = of(Level::Plain);
                        for level in levels() {
                            assert!(of(level) == plain, "NV12 {level:?} {place:?} {part:?}");
                        }
                    }
                    let of = |level| {
                        drawn(part.clone(), place, order, |to| {
                            Scaler::default().rgba_at(level, &rgba, (97, 61), to)
                        })
                    };
                    let plain = of(Level::Plain);
                    for level in levels() {
                        assert!(of(level) == plain, "RGBA {level:?} {place:?} {part:?}");
                    }
                }
            }
        }
    }

    /// What is outside the part asked for stays, and the part has the
    /// pixels of the whole.
    #[test]
    fn parts_equal_the_whole() {
        let nv12 = frame(96, 60, 96, whole(96, 60), noise(96 * 90));
        let f = Factors::new(&Options::default());
        let rgba = noise(96 * 60 * 4);
        for place in PLACES {
            for (x, y) in PARTS {
                for kind in 0..2 {
                    let draw = |part| {
                        drawn(part, place, PixelOrder::Window, |to| match kind {
                            0 => Scaler::default().nv12(&nv12, &f, false, to),
                            _ => Scaler::default().rgba(&rgba, (96, 60), to),
                        })
                    };
                    let all = draw((0..150, 0..90));
                    let part = draw((x.clone(), y.clone()));
                    for (i, pixel) in part.iter().enumerate() {
                        let inside = x.contains(&(i % 150)) && y.contains(&(i / 150));
                        let wanted = if inside { all[i] } else { [77; 4] };
                        assert_eq!(*pixel, wanted, "{place:?} at {}, {}", i % 150, i / 150);
                    }
                }
            }
        }
    }

    /// Smooth colours look as when the picture is converted first and then
    /// scaled exactly, in both orders.
    #[test]
    fn colours_are_those_of_the_converter() {
        let (w, h) = (96u32, 60u32);
        let mut data = Vec::new();
        for y in 0..h {
            data.extend((0..w).map(|x| (30 + x + 2 * y) as u8));
        }
        for y in 0..h / 2 {
            data.extend((0..w / 2).flat_map(|x| [(80 + x + y) as u8, (170 - x - y) as u8]));
        }
        let nv12 = frame(w, h, w as usize, whole(w, h), data);
        for (matrix, range) in [
            (Matrix::Bt601, SampleRange::Limited),
            (Matrix::Bt709, SampleRange::Full),
        ] {
            let opts = Options {
                matrix,
                range,
                ..Options::default()
            };
            let mut rgba = Vec::new();
            Converter::default().convert(&nv12, &opts, 1, &mut rgba);
            let picture = rgba.as_chunks::<4>().0;
            for place in [
                Rect::new(0.0, 0.0, 150.0, 90.0),
                Rect::new(7.5, 3.25, 96.0, 60.0),
                Rect::new(10.0, 10.0, 60.0, 40.0),
            ] {
                let part = (12..58, 12..48);
                let ours = drawn(part.clone(), place, PixelOrder::Rgba, |to| {
                    Scaler::default().nv12(&nv12, &Factors::new(&opts), false, to)
                });
                let scaled = drawn(part.clone(), place, PixelOrder::Window, |to| {
                    Scaler::default().rgba(&rgba, (w, h), to)
                });
                for (y, x) in part
                    .1
                    .clone()
                    .flat_map(|y| part.0.clone().map(move |x| (y, x)))
                {
                    let at = |p: usize, from: f32, over: f32, n: u32| {
                        let v = (p as f32 + 0.5 - from) * n as f32 / over - 0.5;
                        let v = v.clamp(0.0, (n - 1) as f32);
                        (v as usize, (v as usize + 1).min(n as usize - 1), v.fract())
                    };
                    let (x0, x1, fx) = at(x, place.x, place.width, w);
                    let (y0, y1, fy) = at(y, place.y, place.height, h);
                    let px =
                        |x: usize, y: usize, c: usize| f32::from(picture[y * w as usize + x][c]);
                    for c in 0..3 {
                        let row = |y| px(x0, y, c) * (1.0 - fx) + px(x1, y, c) * fx;
                        let exact = row(y0) * (1.0 - fy) + row(y1) * fy;
                        let far = (f32::from(ours[y * 150 + x][c]) - exact).abs();
                        assert!(far <= 3.0, "{place:?} {x},{y}: {far} in {c}");
                        let far = (f32::from(scaled[y * 150 + x][2 - c]) - exact).abs();
                        assert!(far <= 1.5, "RGBA {place:?} {x},{y}: {far} in {c}");
                    }
                    assert_eq!((ours[y * 150 + x][3], scaled[y * 150 + x][3]), (255, 0));
                }
            }
        }
    }

    /// Colours of BT.601 look nearly as when their light is worked out, and
    /// grey is grey.
    #[test]
    fn small_pictures_keep_their_colours() {
        let look = Look::of(&Colour::from_codes([6, 6, 6], Some(false)));
        assert!(look.is_bt601());
        let opts = Options {
            matrix: Matrix::Bt601,
            look,
            ..Options::default()
        };
        let mut sum = (0, 0);
        for (y, u, v) in (16..=235u8).step_by(9).flat_map(|y| {
            let of = (40..=220u8).step_by(12).chain([128]);
            of.clone()
                .flat_map(move |u| of.clone().map(move |v| (y, u, v)))
        }) {
            let mut data = vec![y; 32 * 32];
            data.extend([u, v].repeat(16 * 16));
            let nv12 = frame(32, 32, 32, whole(32, 32), data);
            let mut exact = Vec::new();
            Converter::default().convert(&nv12, &opts, 1, &mut exact);
            let place = Rect::new(0.0, 0.0, 32.0, 32.0);
            let ours = drawn((0..32, 0..32), place, PixelOrder::Rgba, |to| {
                Scaler::default().nv12(&nv12, &Factors::new(&opts), true, to)
            });
            let off = [0, 1, 2].map(|c| i32::from(ours[9][c].abs_diff(exact[c])));
            let most = if (u, v) == (128, 128) { 1 } else { 10 };
            assert!(off.iter().all(|&o| o <= most), "{y} {u} {v}: {off:?}");
            sum = (sum.0 + off.iter().sum::<i32>(), sum.1 + 3);
        }
        assert!(
            sum.0 < sum.1,
            "{} of 255 on average",
            sum.0 as f32 / sum.1 as f32
        );
    }

    #[test]
    fn what_it_cannot_do_is_left_to_others() {
        let f = Factors::new(&Options::default());
        let mut bytes = vec![0u8; 100 * 100 * 4];
        let mut fits = |place, frame: &Nv12Frame| {
            let mut to = PictureTarget {
                bytes: &mut bytes,
                stride: 100,
                origin: (0, 0),
                x: 0..40,
                y: 0..20,
                order: PixelOrder::Window,
                place,
            };
            Scaler::default().nv12(frame, &f, false, &mut to)
        };
        let good = frame(96, 60, 96, whole(96, 60), vec![0; 96 * 90]);
        assert!(fits(Rect::new(0.0, 0.0, 48.0, 30.0), &good));
        assert!(!fits(Rect::new(0.0, 0.0, 40.0, 30.0), &good));
        assert!(!fits(Rect::new(0.0, 0.0, 0.0, 30.0), &good));
        assert!(!fits(Rect::new(0.0, 0.0, f32::NAN, 30.0), &good));
        let narrow = frame(8, 60, 8, whole(8, 60), vec![0; 8 * 90]);
        assert!(!fits(Rect::new(0.0, 0.0, 40.0, 60.0), &narrow));
        // Damaged: fewer bytes than it says, a crop outside of it.
        let mut short = frame(96, 60, 96, whole(96, 60), vec![0; 96 * 90]);
        short.data = vec![0; 96 * 89].into();
        assert!(!fits(Rect::new(0.0, 0.0, 96.0, 60.0), &short));
        let outside = Crop {
            x: 200,
            ..whole(96, 60)
        };
        let outside = frame(96, 60, 96, outside, vec![0; 96 * 90]);
        assert!(!fits(Rect::new(0.0, 0.0, 96.0, 60.0), &outside));
    }

    /// `cargo test --release -p lumen-media blit::tests::speed -- --ignored --nocapture`
    #[test]
    #[ignore = "a measurement"]
    fn speed() {
        for ((w, h), (dw, dh)) in [
            ((854u32, 480u32), (884usize, 499usize)),
            ((1920, 1080), (2560, 1440)),
            ((1920, 1080), (1920, 1080)),
        ] {
            let nv12 = frame(
                w,
                h,
                w as usize,
                whole(w, h),
                noise((w * h * 3 / 2) as usize),
            );
            let rgba = noise((w * h * 4) as usize);
            let f = Factors::new(&Options::default());
            let mut bytes = vec![0u8; dw * dh * 4];
            for level in [Level::Plain, Level::Sse2, Level::best()] {
                for kind in ["NV12", "NV12, BT.601", "RGBA"] {
                    let mut scaler = Scaler::default();
                    let mut times: Vec<f64> = (0..60)
                        .map(|_| {
                            let start = std::time::Instant::now();
                            let mut to = PictureTarget {
                                bytes: &mut bytes,
                                stride: dw,
                                origin: (0, 0),
                                x: 0..dw,
                                y: 0..dh,
                                order: PixelOrder::Window,
                                place: Rect::new(0.0, 0.0, dw as f32, dh as f32),
                            };
                            assert!(match kind {
                                "NV12" | "NV12, BT.601" => scaler.nv12_at(
                                    level,
                                    &nv12,
                                    Fixed::new(&f, kind == "NV12, BT.601"),
                                    &mut to
                                ),
                                _ => scaler.rgba_at(level, &rgba, (w, h), &mut to),
                            });
                            start.elapsed().as_secs_f64() * 1000.0
                        })
                        .collect();
                    times.sort_by(f64::total_cmp);
                    eprintln!(
                        "{w}x{h} to {dw}x{dh} {kind} {level:?}: least {:.2} ms, median {:.2}",
                        times[0], times[30]
                    );
                }
            }
        }
    }
}
