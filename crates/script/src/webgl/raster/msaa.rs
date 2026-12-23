//! Multisampled targets: coverage, depth, stencil and colour are kept per
//! sample, the fragment shader runs once per pixel (at its centre, as on a
//! GPU). The samples of a pixel lie next to each other in every plane.

use super::super::lanes::{Lanes, Mask, N, bits};
use super::super::state::GlState;
use super::super::tex::{Format, linear_to_srgb};
use super::{
    Band, FragShader, Segment, Source, TargetData, Test, TriGeom, apply_stencil, depth_compare,
    depth_stencil_test, quantize_lanes, repeated, write_colors,
};

/// Most samples a pixel can have (`MAX_SAMPLES`).
pub const MAX: usize = 8;

/// Direct3D's standard sample patterns, in 1/256 of a pixel from its centre.
const ONE: [[i64; 2]; 1] = [[0, 0]];
const TWO: [[i64; 2]; 2] = [[64, 64], [-64, -64]];
const FOUR: [[i64; 2]; 4] = [[-32, -96], [96, -32], [-96, 32], [32, 96]];
const EIGHT: [[i64; 2]; 8] = [
    [16, -48],
    [-16, 48],
    [80, 16],
    [-48, -80],
    [-80, 80],
    [-112, -16],
    [48, 112],
    [112, -112],
];

pub fn offsets(samples: u32) -> &'static [[i64; 2]] {
    match samples {
        0 | 1 => &ONE,
        2 => &TWO,
        4 => &FOUR,
        _ => &EIGHT,
    }
}

/// Samples the lanes of a batch cover, and their depths.
#[derive(Default)]
pub struct Samples {
    cover: [u8; N],
    depth: [[f32; MAX]; N],
}

/// All of `n` samples.
fn all(n: usize) -> u8 {
    ((1u32 << n) - 1) as u8
}

/// Alpha to coverage: `share` of `n` samples, taken in the order Chrome
/// shows on an NVIDIA GPU.
fn dissolve(share: f32, n: usize) -> u8 {
    let order: &[u8] = match n {
        4 => &[3, 0, 1, 2],
        8 => &[3, 7, 4, 6, 0, 5, 1, 2],
        _ => &[0, 1],
    };
    // (NaN covers nothing.)
    let count = (share.clamp(0.0, 1.0) * n as f32 + 0.5) as usize;
    order.iter().take(count).fold(0, |mask, s| mask | 1 << s)
}

/// `sampleCoverage`: `share` of `n` samples, spread as ANGLE does.
fn spread(share: f32, n: usize) -> u8 {
    let (mut mask, mut threshold) = (0, 0.5);
    for i in 1..=n {
        let covered = share > 0.0 && i as f32 * share >= threshold;
        threshold += f32::from(u8::from(covered));
        mask = mask << 1 | u8::from(covered);
    }
    mask
}

/// Half the width of a line: Direct3D draws multisampled ones wider (what
/// Chrome shows on an NVIDIA GPU).
const HALF_LINE: f32 = 0.6875;

/// A triangle's plane equations at the samples of a pixel.
struct Plane {
    /// Edge functions, from those at the centre.
    edges: [[f64; 3]; MAX],
    /// Depth, likewise.
    depth: [f32; MAX],
}

impl Plane {
    fn new(geom: &TriGeom, offsets: &[[i64; 2]]) -> Plane {
        let mut out = Plane {
            edges: [[0.0; 3]; MAX],
            depth: [0.0; MAX],
        };
        for (s, [ox, oy]) in offsets.iter().enumerate() {
            for (k, (a, b)) in [(1, 2), (2, 0), (0, 1)].into_iter().enumerate() {
                let (a, b): ([i64; 2], [i64; 2]) = (geom.p[a], geom.p[b]);
                let change = ((b[0] - a[0]) * oy - (b[1] - a[1]) * ox) as f64;
                out.edges[s][k] = change;
                out.depth[s] += (change * geom.inv_area) as f32 * geom.z[k];
            }
        }
        out
    }
}

/// Columns of a row whose pixels have any and all samples in a triangle.
struct RowCover {
    spans: [(i32, i32); MAX],
    any: (i32, i32),
    full: (i32, i32),
}

const NOTHING: (i32, i32) = (i32::MAX, i32::MIN);

impl RowCover {
    fn new(geom: &TriGeom, plane: &Plane, y: i32, n: usize) -> RowCover {
        let centre = geom.edges(geom.min_x, y);
        let mut out = RowCover {
            spans: [NOTHING; MAX],
            any: NOTHING,
            full: (i32::MIN, i32::MAX),
        };
        for s in 0..n {
            let span = geom.span_from(std::array::from_fn(|k| centre[k] + plane.edges[s][k]));
            if span.0 > span.1 {
                out.full = NOTHING;
                continue;
            }
            out.spans[s] = span;
            out.any = (out.any.0.min(span.0), out.any.1.max(span.1));
            out.full = (out.full.0.max(span.0), out.full.1.min(span.1));
        }
        out
    }

    fn none() -> RowCover {
        RowCover {
            spans: [NOTHING; MAX],
            any: NOTHING,
            full: NOTHING,
        }
    }

    #[inline]
    fn at(&self, x: i32, n: usize) -> u8 {
        if x >= self.full.0 && x <= self.full.1 {
            return all(n);
        }
        let mut out = 0;
        for (s, span) in self.spans[..n].iter().enumerate() {
            out |= u8::from(x >= span.0 && x <= span.1) << s;
        }
        out
    }
}

impl FragShader<'_> {
    /// The early tests of the samples `cover` of a pixel: those that still
    /// have to be shaded.
    #[inline]
    fn early_samples(
        &self,
        band: &mut Band<'_>,
        at: usize,
        depths: &[f32; MAX],
        cover: u8,
        front: bool,
    ) -> u8 {
        let state = self.ctx.state;
        if !self.ctx.early || !(state.depth_test || state.stencil_test) {
            return cover;
        }
        let mut out = 0;
        if !state.stencil_test {
            let Some(plane) = band.depth.as_deref() else {
                return cover;
            };
            let n = self.ctx.offsets.len();
            for (s, (new, old)) in depths.iter().zip(&plane[at..at + n]).enumerate() {
                out |= u8::from(depth_compare(state.depth_func, *new, *old)) << s;
            }
            return out & cover;
        }
        for (s, depth) in depths.iter().enumerate() {
            if cover & (1 << s) != 0 && self.early_test(band, at + s, *depth, front) {
                out |= 1 << s;
            }
        }
        out
    }

    /// Fill the next lane with a pixel whose samples `cover` survived.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn push_samples(
        &mut self,
        [x, y]: [i32; 2],
        at: usize,
        depth: f32,
        depths: &[f32; MAX],
        bary: [f32; 3],
        front: bool,
        cover: u8,
    ) {
        let l = self.n % N;
        if let Some(multi) = &mut self.multi {
            multi.cover[l] = cover;
            multi.depth[l] = *depths;
        }
        self.push(x, y, at, depth, bary, front, cover != 0);
    }

    /// [`Self::triangle`] on rows `first..=last`.
    pub(super) fn triangle_samples(
        &mut self,
        band: &mut Band<'_>,
        geom: &TriGeom,
        [first, last]: [i32; 2],
        source: Source,
    ) {
        let offsets = self.ctx.offsets;
        let n = offsets.len();
        let plane = Plane::new(geom, offsets);
        // Whole 2×2 quads when the shader needs neighbours.
        let size = if self.machine.quads { 2 } else { 1 };
        let mut y = if size == 2 { first & !1 } else { first };
        while y <= last {
            let row = |y: i32| {
                if (first..=last).contains(&y) {
                    RowCover::new(geom, &plane, y, n)
                } else {
                    RowCover::none()
                }
            };
            let rows = [
                row(y),
                if size == 2 {
                    row(y + 1)
                } else {
                    RowCover::none()
                },
            ];
            let from = rows[0].any.0.min(rows[1].any.0);
            let to = rows[0].any.1.max(rows[1].any.1);
            if from > to {
                y += size;
                continue;
            }
            let from = if size == 2 { from & !1 } else { from };
            let edges = [geom.edges(from, y), geom.edges(from, y + 1)];
            let mut x = from;
            while x <= to {
                let mut cover = [0u8; 4];
                let mut bary = [[0.0f32; 3]; 4];
                let mut centre = [0.0f32; 4];
                let mut depths = [[0.0f32; MAX]; 4];
                let lanes = (size * size) as usize;
                for l in 0..lanes {
                    let (px, r) = (x + (l as i32 & 1), l >> 1);
                    cover[l] = rows[r].at(px, n);
                    if cover[l] == 0 && size == 1 {
                        continue;
                    }
                    bary[l] = geom.bary(edges[r], f64::from(px - from));
                    let [b0, b1, b2] = bary[l];
                    let z = b0 * geom.z[0] + b1 * geom.z[1] + b2 * geom.z[2] + geom.offset;
                    centre[l] = z.clamp(0.0, 1.0);
                    if cover[l] != 0 {
                        for (d, change) in depths[l].iter_mut().zip(&plane.depth) {
                            *d = (z + change).clamp(0.0, 1.0);
                        }
                        let at = band.index(px, y + r as i32);
                        cover[l] = self.early_samples(band, at, &depths[l], cover[l], geom.front);
                    }
                }
                if cover != [0; 4] {
                    for l in 0..lanes {
                        let p = [x + (l as i32 & 1), y + (l as i32 >> 1)];
                        let at = if cover[l] != 0 {
                            band.index(p[0], p[1])
                        } else {
                            0
                        };
                        self.push_samples(
                            p, at, centre[l], &depths[l], bary[l], geom.front, cover[l],
                        );
                    }
                    if self.n == N {
                        self.flush(band);
                        self.begin(band, source);
                    }
                }
                x += size;
            }
            y += size;
        }
    }

    /// Add a front-facing pixel of a line or point.
    fn single_samples(
        &mut self,
        band: &mut Band<'_>,
        source: Source,
        p: [i32; 2],
        depth: f32,
        bary: [f32; 3],
        cover: u8,
    ) {
        let at = band.index(p[0], p[1]);
        let depths = [depth; MAX];
        let cover = self.early_samples(band, at, &depths, cover, true);
        if cover == 0 {
            return;
        }
        self.push_samples(p, at, depth, &depths, bary, true, cover);
        if self.n == N || !self.ctx.reorders {
            self.flush(band);
            self.begin(band, source);
        }
    }

    /// Add the pixels of a line: a narrow rectangle.
    pub(super) fn line_samples(&mut self, band: &mut Band<'_>, s: &Segment) {
        let (bx0, by0, bx1, by1) = self.ctx.bounds;
        let (by0, by1) = (
            by0.max(band.first_row),
            by1.min(band.first_row + band.rows - 1),
        );
        let (dx, dy) = (s.to[0] - s.from[0], s.to[1] - s.from[1]);
        let length = (dx * dx + dy * dy).sqrt();
        if length.is_nan() || length <= 0.0 {
            return;
        }
        let (ux, uy) = (dx / length, dy / length);
        let source = Source::Line(s.a, s.b, s.provoking);
        self.begin(band, source);
        // Walk along the longer axis; the line is less than two pixels thick
        // across it.
        let steep = dy.abs() > dx.abs();
        let (from, to, slope) = if steep {
            (s.from[1], s.to[1], dx / dy)
        } else {
            (s.from[0], s.to[0], dy / dx)
        };
        let (low, high) = if steep { (by0, by1) } else { (bx0, bx1) };
        let start = ((from.min(to) - 1.0).floor() as i32).max(low);
        let end = ((from.max(to) + 1.0).ceil() as i32).min(high);
        let origin = if steep { s.from[0] } else { s.from[1] };
        for major in start..=end {
            let middle = origin + (major as f32 + 0.5 - from) * slope;
            let minor = (middle - 2.0).floor() as i32;
            for minor in minor..=minor + 4 {
                let (x, y) = if steep {
                    (minor, major)
                } else {
                    (major, minor)
                };
                if x < bx0 || x > bx1 || y < by0 || y > by1 {
                    continue;
                }
                let (cx, cy) = (x as f32 + 0.5 - s.from[0], y as f32 + 0.5 - s.from[1]);
                let mut cover = 0;
                for (i, [ox, oy]) in self.ctx.offsets.iter().enumerate() {
                    let (px, py) = (cx + *ox as f32 / 256.0, cy + *oy as f32 / 256.0);
                    let along = px * ux + py * uy;
                    let across = px * uy - py * ux;
                    let inside =
                        along >= 0.0 && along < length && (-HALF_LINE..HALF_LINE).contains(&across);
                    cover |= u8::from(inside) << i;
                }
                if cover == 0 {
                    continue;
                }
                let t = ((cx * ux + cy * uy) / length).clamp(0.0, 1.0);
                let (wa, wb) = (s.iw[0] * (1.0 - t), s.iw[1] * t);
                if (wa + wb).abs() < 1e-30 {
                    continue;
                }
                let depth = (s.z[0] + (s.z[1] - s.z[0]) * t).clamp(0.0, 1.0);
                self.single_samples(band, source, [x, y], depth, [wa, wb, 0.0], cover);
            }
        }
    }

    /// Add the square of a point: `size` pixels up and right of `left` and
    /// `bottom`.
    pub(super) fn point_samples(
        &mut self,
        band: &mut Band<'_>,
        v: usize,
        [left, bottom]: [f32; 2],
        size: f32,
        depth: f32,
    ) {
        let (bx0, by0, bx1, by1) = self.ctx.bounds;
        let source = Source::Point(v);
        self.begin(band, source);
        let (x0, y0) = (
            (left.floor() as i32).max(bx0),
            (bottom.floor() as i32).max(by0),
        );
        let (x1, y1) = (
            ((left + size).ceil() as i32).min(bx1),
            ((bottom + size).ceil() as i32).min(by1),
        );
        for y in y0.max(band.first_row)..=y1.min(band.first_row + band.rows - 1) {
            for x in x0..=x1 {
                let (cx, cy) = (x as f32 + 0.5 - left, y as f32 + 0.5 - bottom);
                let mut cover = 0;
                for (i, [ox, oy]) in self.ctx.offsets.iter().enumerate() {
                    let (px, py) = (cx + *ox as f32 / 256.0, cy + *oy as f32 / 256.0);
                    let inside = px >= 0.0 && px < size && py >= 0.0 && py < size;
                    cover |= u8::from(inside) << i;
                }
                if cover != 0 {
                    // gl_PointCoord: origin at the top-left of the point.
                    let coord = [cx / size, 1.0 - cy / size, 0.0];
                    self.single_samples(band, source, [x, y], depth, coord, cover);
                }
            }
        }
    }

    /// [`Self::finish`] for multisampled targets.
    pub(super) fn finish_samples(&mut self, band: &mut Band<'_>, alive: Mask) {
        let ctx = self.ctx;
        let state = ctx.state;
        let n = ctx.offsets.len();
        let Some(multi) = &mut self.multi else {
            return;
        };
        if state.sample_coverage {
            let [value, invert] = state.sample_coverage_value;
            let mask = spread(value, n);
            let mask = if invert != 0.0 { !mask } else { mask };
            multi.cover.iter_mut().for_each(|c| *c &= mask);
        }
        let alpha = ctx.program.fs.colors.iter().find(|(loc, _)| *loc == 0);
        if state.sample_alpha_to_coverage
            && let Some((_, regs)) = alpha
        {
            for l in bits(alive) {
                multi.cover[l] &= dissolve(self.machine.reg(regs[3]).get(l), n);
            }
        }
        let distinct = self.runs.len() == 1 && !matches!(self.runs[0].source, Source::Line(..));
        let writes_depth = state.depth_test && state.depth_mask;
        if ctx.early && !ctx.stencil_writes && (distinct || !writes_depth) {
            if writes_depth && let Some(plane) = band.depth.as_deref_mut() {
                for l in bits(alive) {
                    let at = self.at[l] as usize;
                    let cover = multi.cover[l];
                    let samples = plane[at..at + n].iter_mut().zip(&multi.depth[l]);
                    for (s, (old, new)) in samples.enumerate() {
                        if cover & (1 << s) != 0 {
                            *old = *new;
                        }
                    }
                }
            }
        } else if state.depth_test || state.stencil_test {
            let shader_depth = ctx.program.fs.depth;
            let shader_depth = shader_depth.map(|d| d.map(|r| *self.machine.reg(r)));
            for l in bits(alive) {
                let front = self.front >> l & 1 != 0;
                for s in 0..n {
                    if multi.cover[l] & (1 << s) == 0 {
                        continue;
                    }
                    let i = self.at[l] as usize + s;
                    let depth = match &shader_depth {
                        Some([d, written]) if written.get(l) != 0.0 => d.get(l).clamp(0.0, 1.0),
                        _ => multi.depth[l][s],
                    };
                    let test = depth_stencil_test(state, band, i, depth, front);
                    apply_stencil(state, band, i, front, test);
                    if test != Test::Pass {
                        multi.cover[l] &= !(1 << s);
                    } else if writes_depth && let Some(plane) = band.depth.as_deref_mut() {
                        plane[i] = depth;
                    }
                }
            }
        }
        let mut write = 0;
        for l in bits(alive) {
            self.samples += u64::from(multi.cover[l].count_ones());
            write |= Mask::from(multi.cover[l] != 0) << l;
        }
        if write == 0 {
            return;
        }
        let pixels = Pixels {
            at: &self.at,
            cover: &multi.cover,
            n,
            distinct,
        };
        for (loc, regs) in &ctx.program.fs.colors {
            let Some(Some((data, format))) = band.colors.get_mut(*loc as usize) else {
                continue;
            };
            let src = regs.map(|r| *self.machine.reg(r));
            pixels.write(state, data, *format, write, src);
        }
    }
}

/// Where the lanes of a batch write.
struct Pixels<'a> {
    /// First texel of the pixels.
    at: &'a [u32; N],
    cover: &'a [u8; N],
    n: usize,
    /// No pixel occurs twice.
    distinct: bool,
}

impl Pixels<'_> {
    /// Write the colours `src` of the lanes in `mask` to the samples they
    /// cover, in lane order.
    fn write(
        &self,
        state: &GlState,
        data: &mut TargetData<'_>,
        format: Format,
        mask: Mask,
        src: [Lanes; 4],
    ) {
        let opaque = !state.blend && state.color_mask == [true; 4];
        if opaque
            && format.channels == 4
            && let TargetData::U8(bytes) = data
        {
            let mut texels = [[0u8; 4]; N];
            for (k, v) in src.iter().enumerate() {
                let mut v = *v;
                if format.srgb && k < 3 {
                    for v in v.as_flat_mut() {
                        *v = linear_to_srgb(*v);
                    }
                }
                for (out, v) in texels.iter_mut().zip(quantize_lanes(format, k, &v)) {
                    out[k] = v;
                }
            }
            for l in bits(mask) {
                let at = self.at[l] as usize * 4;
                let pixel = bytes[at..at + 4 * self.n].as_chunks_mut::<4>().0;
                let cover = self.cover[l];
                if cover == all(self.n) {
                    pixel.fill(texels[l]);
                    continue;
                }
                for (s, out) in pixel.iter_mut().enumerate() {
                    if cover & (1 << s) != 0 {
                        *out = texels[l];
                    }
                }
            }
            return;
        }
        // Lanes for a pixel an earlier lane writes wait for it.
        let mut rest = mask;
        while rest != 0 {
            let later = if self.distinct {
                0
            } else {
                repeated(self.at, rest)
            };
            self.write_distinct(state, data, format, rest & !later, src);
            rest = later;
        }
    }

    fn write_distinct(
        &self,
        state: &GlState,
        data: &mut TargetData<'_>,
        format: Format,
        mask: Mask,
        src: [Lanes; 4],
    ) {
        let c = format.channels as usize;
        // Covered pixels whose samples are all alike stay so.
        let mut whole = 0;
        for l in bits(mask) {
            let at = self.at[l] as usize * c;
            let end = at + c * self.n;
            let alike = match &*data {
                TargetData::U8(v) => v[at..end - c] == v[at + c..end],
                TargetData::F32(v) => {
                    let same = |(a, b): (&f32, &f32)| a.to_bits() == b.to_bits();
                    v[at..end - c].iter().zip(&v[at + c..end]).all(same)
                }
            };
            whole |= Mask::from(alike && self.cover[l] == all(self.n)) << l;
        }
        if whole != 0 {
            write_colors(state, data, format, self.at, whole, src, true);
            for l in bits(whole) {
                let at = self.at[l] as usize * c;
                for to in (at + c..at + c * self.n).step_by(c) {
                    match data {
                        TargetData::U8(v) => v.copy_within(at..at + c, to),
                        TargetData::F32(v) => v.copy_within(at..at + c, to),
                    }
                }
            }
        }
        let parts = mask & !whole;
        if parts == 0 {
            return;
        }
        for s in 0..self.n {
            let mut covered = 0;
            for l in bits(parts) {
                covered |= Mask::from(self.cover[l] & (1 << s) != 0) << l;
            }
            if covered != 0 {
                let at = self.at.map(|at| at + s as u32);
                write_colors(state, data, format, &at, covered, src, true);
            }
        }
    }
}
