//! Glyph rasterization: outlines (hinted by skrifa) into coverage masks,
//! COLR color glyphs and embedded color bitmaps into premultiplied RGBA.
//!
//! The coverage rasterizer is an exact-area accumulation rasterizer (the
//! font-rs algorithm): every line adds its signed area to the cells it
//! crosses and a running sum per pixel gives the coverage, so it needs no
//! sorting or supersampling and antialiases like swash/zeno did.

use lumen_common::text::{GlyphFormat, GlyphImage};
use skrifa::font::glyph::bitmap::{BitmapSource, Origin, Pixels};
use skrifa::font::glyph::color::{Brush, ColorGlyph, ColorStop, CompositeMode, Extend, PaintSink};
use skrifa::font::glyph::outline::{DrawOptions, OutlineGlyphs};
use skrifa::raw::types::{BoundingBox, Matrix};
use skrifa::{DrawMemory, Font, GlyphId, PathSink, ScalerFont};

/// Flattening tolerance for curves, in device pixels.
const TOLERANCE: f32 = 0.05;

/// Pixels of the largest glyph picture (one at 2048 px that is four times as
/// wide as high fits). Fonts can state any size.
const MAX_PIXELS: usize = 1 << 25;
/// The same for color glyphs, which take 16 bytes per pixel and layer.
const MAX_COLOR_PIXELS: usize = 1 << 23;
/// Pixels of all layers of a color glyph at one time.
const MAX_LAYER_PIXELS: usize = 2 * MAX_COLOR_PIXELS;
/// Pixels a color glyph may touch in all: its paint graph can have thousands
/// of nodes that each fill the whole picture.
const MAX_PAINTED: usize = 1 << 29;

/// Affine map `(x, y) → (a·x + c·y + e, b·x + d·y + f)`.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Affine([f32; 6]);

impl Affine {
    fn apply(&self, x: f32, y: f32) -> (f32, f32) {
        let [a, b, c, d, e, f] = self.0;
        (a * x + c * y + e, b * x + d * y + f)
    }

    /// `self ∘ other`: `other` first.
    fn then(&self, other: &Affine) -> Affine {
        let [a, b, c, d, e, f] = self.0;
        let [a2, b2, c2, d2, e2, f2] = other.0;
        Affine([
            a * a2 + c * b2,
            b * a2 + d * b2,
            a * c2 + c * d2,
            b * c2 + d * d2,
            a * e2 + c * f2 + e,
            b * e2 + d * f2 + f,
        ])
    }

    fn invert(&self) -> Option<Affine> {
        let [a, b, c, d, e, f] = self.0;
        let det = a * d - b * c;
        if det == 0.0 || !det.is_finite() {
            return None;
        }
        let (ia, ib, ic, id) = (d / det, -b / det, -c / det, a / det);
        Some(Affine([
            ia,
            ib,
            ic,
            id,
            -(ia * e + ic * f),
            -(ib * e + id * f),
        ]))
    }

    fn from_matrix(m: Matrix<f32>) -> Affine {
        Affine([m.xx, m.yx, m.xy, m.yy, m.dx, m.dy])
    }
}

/// Collects a glyph outline as transformed, flattened line segments.
struct Lines {
    transform: Affine,
    lines: Vec<[f32; 4]>,
    start: (f32, f32),
    current: (f32, f32),
}

impl Lines {
    fn new(transform: Affine) -> Lines {
        Lines {
            transform,
            lines: Vec::new(),
            start: (0.0, 0.0),
            current: (0.0, 0.0),
        }
    }

    fn line(&mut self, to: (f32, f32)) {
        let from = self.current;
        if from != to {
            self.lines.push([from.0, from.1, to.0, to.1]);
        }
        self.current = to;
    }

    /// Bounds of the collected segments: `(min x, min y, max x, max y)`.
    fn bounds(&self) -> Option<[f32; 4]> {
        let mut it = self.lines.iter();
        let first = it.next()?;
        let mut b = [
            first[0].min(first[2]),
            first[1].min(first[3]),
            first[0].max(first[2]),
            first[1].max(first[3]),
        ];
        for l in it {
            b[0] = b[0].min(l[0]).min(l[2]);
            b[1] = b[1].min(l[1]).min(l[3]);
            b[2] = b[2].max(l[0]).max(l[2]);
            b[3] = b[3].max(l[1]).max(l[3]);
        }
        b.iter().all(|v| v.is_finite()).then_some(b)
    }
}

impl PathSink for Lines {
    fn move_to(&mut self, x: f32, y: f32) {
        self.close();
        let p = self.transform.apply(x, y);
        self.start = p;
        self.current = p;
    }

    fn line_to(&mut self, x: f32, y: f32) {
        let p = self.transform.apply(x, y);
        self.line(p);
    }

    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        let p0 = self.current;
        let p1 = self.transform.apply(cx0, cy0);
        let p2 = self.transform.apply(x, y);
        let dd = (p0.0 - 2.0 * p1.0 + p2.0).hypot(p0.1 - 2.0 * p1.1 + p2.1);
        let n = segments(dd / (8.0 * TOLERANCE));
        for i in 1..=n {
            let t = i as f32 / n as f32;
            let mt = 1.0 - t;
            let (a, b, c) = (mt * mt, 2.0 * mt * t, t * t);
            self.line((
                a * p0.0 + b * p1.0 + c * p2.0,
                a * p0.1 + b * p1.1 + c * p2.1,
            ));
        }
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        let p0 = self.current;
        let p1 = self.transform.apply(cx0, cy0);
        let p2 = self.transform.apply(cx1, cy1);
        let p3 = self.transform.apply(x, y);
        let dd = (p0.0 - 2.0 * p1.0 + p2.0)
            .hypot(p0.1 - 2.0 * p1.1 + p2.1)
            .max((p1.0 - 2.0 * p2.0 + p3.0).hypot(p1.1 - 2.0 * p2.1 + p3.1));
        let n = segments(0.75 * dd / TOLERANCE);
        for i in 1..=n {
            let t = i as f32 / n as f32;
            let mt = 1.0 - t;
            let (a, b, c, d) = (mt * mt * mt, 3.0 * mt * mt * t, 3.0 * mt * t * t, t * t * t);
            self.line((
                a * p0.0 + b * p1.0 + c * p2.0 + d * p3.0,
                a * p0.1 + b * p1.1 + c * p2.1 + d * p3.1,
            ));
        }
    }

    fn close(&mut self) {
        let start = self.start;
        self.line(start);
    }
}

/// Number of line segments for a curve whose squared-segment-count estimate
/// is `n2` (≥ 1, capped so degenerate input stays cheap).
fn segments(n2: f32) -> usize {
    if n2.is_finite() {
        (n2.sqrt().ceil() as usize).clamp(1, 64)
    } else {
        1
    }
}

/// Coverage (0..=255 per pixel, row-major, y down) of `lines`, which are in
/// pixel coordinates of a `w × h` canvas (y down), filled non-zero.
fn coverage(lines: &[[f32; 4]], w: usize, h: usize) -> Vec<u8> {
    // One spare cell: a line touching the right edge writes one past it.
    let mut acc = vec![0.0f32; w * h + 2];
    for l in lines {
        accumulate(&mut acc, w, h, (l[0], l[1]), (l[2], l[3]));
    }
    let mut sum = 0.0f32;
    acc[..w * h]
        .iter()
        .map(|&a| {
            sum += a;
            (sum.abs().min(1.0) * 255.0 + 0.5) as u8
        })
        .collect()
}

/// Adds the signed area of the line `p0 → p1` to the cells it crosses.
fn accumulate(acc: &mut [f32], w: usize, h: usize, p0: (f32, f32), p1: (f32, f32)) {
    if (p0.1 - p1.1).abs() <= f32::EPSILON {
        return;
    }
    let (dir, p0, p1) = if p0.1 < p1.1 {
        (1.0, p0, p1)
    } else {
        (-1.0, p1, p0)
    };
    let dxdy = (p1.0 - p0.0) / (p1.1 - p0.1);
    let mut x = p0.0;
    if p0.1 < 0.0 {
        x -= p0.1 * dxdy;
    }
    let y_start = p0.1.max(0.0) as usize;
    let y_end = h.min(p1.1.ceil().max(0.0) as usize);
    let cell = |acc: &mut [f32], i: isize, v: f32| {
        if let Some(c) = usize::try_from(i).ok().and_then(|i| acc.get_mut(i)) {
            *c += v;
        }
    };
    for y in y_start..y_end {
        let row = (y * w) as isize;
        let dy = ((y + 1) as f32).min(p1.1) - (y as f32).max(p0.1);
        let x_next = x + dxdy * dy;
        let d = dy * dir;
        let (x0, x1) = if x < x_next { (x, x_next) } else { (x_next, x) };
        let x0_floor = x0.floor();
        let x0i = x0_floor as isize;
        let x1_ceil = x1.ceil();
        let x1i = x1_ceil as isize;
        if x1i <= x0i + 1 {
            let xmf = 0.5 * (x + x_next) - x0_floor;
            cell(acc, row + x0i, d - d * xmf);
            cell(acc, row + x0i + 1, d * xmf);
        } else {
            let s = (x1 - x0).recip();
            let x0f = x0 - x0_floor;
            let a0 = 0.5 * s * (1.0 - x0f) * (1.0 - x0f);
            let x1f = x1 - x1_ceil + 1.0;
            let am = 0.5 * s * x1f * x1f;
            cell(acc, row + x0i, d * a0);
            if x1i == x0i + 2 {
                cell(acc, row + x0i + 1, d * (1.0 - a0 - am));
            } else {
                let a1 = s * (1.5 - x0f);
                cell(acc, row + x0i + 1, d * (a1 - a0));
                for xi in x0i + 2..x1i - 1 {
                    cell(acc, row + xi, d * s);
                }
                let a2 = a1 + (x1i - x0i - 3) as f32 * s;
                cell(acc, row + x1i - 1, d * (1.0 - a2 - am));
            }
            cell(acc, row + x1i, d * am);
        }
        x = x_next;
    }
}

/// `lines` with what is left or right of a canvas `width` wide moved onto its
/// edge: the pixels in between are covered as before. [`accumulate`] walks
/// along every line, however far it goes.
fn within_columns(lines: &[[f32; 4]], width: f32) -> Vec<[f32; 4]> {
    let mut out = Vec::with_capacity(lines.len());
    for &[x0, y0, x1, y1] in lines {
        if ![x0, y0, x1, y1].iter().all(|v| v.is_finite()) {
            continue;
        }
        // Where it crosses the edges, in its direction.
        let at = |edge: f32| {
            let t = (edge - x0) / (x1 - x0);
            (t > 0.0 && t < 1.0).then_some(t)
        };
        let (mut first, mut second) = (at(0.0), at(width));
        if x1 < x0 {
            (first, second) = (second, first);
        }
        let mut from = (x0, y0);
        for t in [first, second, Some(1.0)].into_iter().flatten() {
            let to = (x0 + (x1 - x0) * t, y0 + (y1 - y0) * t);
            let inside = |x: f32| x.clamp(0.0, width);
            out.push([inside(from.0), from.1, inside(to.0), to.1]);
            from = to;
        }
    }
    out
}

/// Pixel box of device-space (y up) bounds: `(left, top, width, height)`.
fn pixel_box(b: [f32; 4]) -> Option<(i32, i32, u32, u32)> {
    let (left, bottom) = (b[0].floor(), b[1].floor());
    let (right, top) = (b[2].ceil(), b[3].ceil());
    let (w, h) = (right - left, top - bottom);
    if !(w >= 1.0 && h >= 1.0 && w <= 16384.0 && h <= 16384.0 && w * h <= MAX_PIXELS as f32) {
        return None;
    }
    Some((left as i32, top as i32, w as u32, h as u32))
}

/// The device-space (y up) transform of glyph outlines: `scale` from the
/// outline's units, `skew` (tan of the fake-italic angle) and the horizontal
/// sub-pixel `offset`.
fn device(scale: f32, skew: f32, offset: f32) -> Affine {
    Affine([scale, 0.0, skew * scale, scale, offset, 0.0])
}

/// Maps device space (y up) onto a canvas whose top-left pixel corner is at
/// `(left, top)` (y down).
fn to_canvas(left: i32, top: i32) -> Affine {
    Affine([1.0, 0.0, 0.0, -1.0, -left as f32, top as f32])
}

/// A monochrome glyph outline from `scaler` (device pixels, y up), skewed by
/// `skew`, shifted right by `offset` and grown by `embolden` px on every
/// side (synthetic bold), as a coverage mask.
pub(crate) fn outline_image(
    scaler: &ScalerFont,
    glyph: GlyphId,
    skew: f32,
    offset: f32,
    embolden: f32,
) -> Option<GlyphImage> {
    let mut lines = Lines::new(device(1.0, skew, offset));
    scaler
        .outline(glyph)?
        .draw(DrawMemory::Scratch, &mut lines)
        .ok()?;
    lines.close();
    if embolden > 0.0 {
        embolden_lines(&mut lines.lines, embolden);
    }
    let (left, top, w, h) = pixel_box(lines.bounds()?)?;
    let canvas = to_canvas(left, top);
    for l in &mut lines.lines {
        let (x0, y0) = canvas.apply(l[0], l[1]);
        let (x1, y1) = canvas.apply(l[2], l[3]);
        *l = [x0, y0, x1, y1];
    }
    let data = coverage(&lines.lines, w as usize, h as usize);
    Some(GlyphImage {
        left,
        top,
        width: w,
        height: h,
        format: GlyphFormat::Alpha,
        data,
    })
}

/// Moves every vertex of the closed, flattened contours in `lines` (y up)
/// `amount` px outward along the bisector of its edges' normals (FreeType's
/// `FT_Outline_EmboldenXY` on the flattened outline). "Outward" follows the
/// outline's overall winding, so holes shrink while the ink grows; mitres
/// are capped at twice `amount`.
fn embolden_lines(lines: &mut Vec<[f32; 4]>, amount: f32) {
    // Contours as vertex lists (each segment starts where the last ended).
    let mut contours: Vec<Vec<(f32, f32)>> = Vec::new();
    let mut last_end: Option<(f32, f32)> = None;
    for l in lines.iter() {
        let (start, end) = ((l[0], l[1]), (l[2], l[3]));
        if last_end != Some(start) {
            contours.push(vec![start]);
        }
        if let Some(c) = contours.last_mut() {
            c.push(end);
        }
        last_end = Some(end);
    }
    let mut area = 0.0f32;
    for c in &mut contours {
        if c.len() > 1 && c.first() == c.last() {
            c.pop();
        }
        for (i, &(x0, y0)) in c.iter().enumerate() {
            let (x1, y1) = c[(i + 1) % c.len()];
            area += x0 * y1 - x1 * y0;
        }
    }
    // Outward normal of unit direction (dx, dy): to the right of travel for
    // counter-clockwise (y up) ink, to the left for clockwise.
    let ccw = area > 0.0;
    let outward = |dx: f32, dy: f32| if ccw { (dy, -dx) } else { (-dy, dx) };
    let unit = |a: (f32, f32), b: (f32, f32)| {
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let len = dx.hypot(dy);
        (len > 1e-6).then(|| (dx / len, dy / len))
    };
    lines.clear();
    for c in &contours {
        let n = c.len();
        if n < 3 {
            continue;
        }
        let moved: Vec<(f32, f32)> = (0..n)
            .map(|i| {
                let (prev, p, next) = (c[(i + n - 1) % n], c[i], c[(i + 1) % n]);
                let (Some(e1), Some(e2)) = (unit(prev, p), unit(p, next)) else {
                    return p;
                };
                let (n1, n2) = (outward(e1.0, e1.1), outward(e2.0, e2.1));
                let (mx, my) = (n1.0 + n2.0, n1.1 + n2.1);
                let len = mx.hypot(my);
                if len < 1e-6 {
                    return (p.0 + n1.0 * amount, p.1 + n1.1 * amount);
                }
                // Mitre length amount / cos(θ/2), with cos(θ/2) = |m| / 2.
                let mitre = (2.0 * amount / len).min(2.0 * amount);
                (p.0 + mx / len * mitre, p.1 + my / len * mitre)
            })
            .collect();
        for i in 0..n {
            let (a, b) = (moved[i], moved[(i + 1) % n]);
            lines.push([a.0, a.1, b.0, b.1]);
        }
    }
}

// ---- COLR -----------------------------------------------------------------

/// Paints COLR glyph `glyph` (v1 paint graph or v0 layers) at `size` px into
/// premultiplied RGBA, with the same skew/offset as outlines. Unhinted.
pub(crate) fn color_image(
    font: &Font,
    glyph: &ColorGlyph<'_>,
    size: f32,
    skew: f32,
    offset: f32,
) -> Option<GlyphImage> {
    let scale = size / f32::from(font.units_per_em().max(1));
    let root = device(scale, skew, offset);
    let ext = glyph.extents().ok()?;
    let (x0, x1) = (ext.x_bearing, ext.x_bearing + ext.width);
    let (y0, y1) = (ext.y_bearing - ext.height, ext.y_bearing);
    let corners = [(x0, y0), (x1, y0), (x0, y1), (x1, y1)].map(|(x, y)| root.apply(x, y));
    let b = corners
        .iter()
        .fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |b, &(x, y)| {
            [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)]
        });
    let (left, top, w, h) = pixel_box(b)?;
    let (w, h) = (w as usize, h as usize);
    if w * h > MAX_COLOR_PIXELS {
        return None;
    }
    let palette = font.palettes().get(0);
    let mut painter = Painter {
        outlines: font.outline_glyphs(),
        colors: palette.map_or(&[], |p| p.colors()),
        w,
        h,
        transforms: vec![to_canvas(left, top).then(&root)],
        clips: Vec::new(),
        layers: vec![(vec![[0.0; 4]; w * h], CompositeMode::SrcOver)],
        painted: 0,
    };
    glyph.paint(&mut painter).ok()?;
    if painter.painted > MAX_PAINTED {
        return None;
    }
    let (base, _) = painter.layers.into_iter().next()?;
    let mut data = Vec::with_capacity(w * h * 4);
    for px in base {
        let a = px[3].clamp(0.0, 1.0);
        for c in &px[..3] {
            data.push((c.clamp(0.0, a) * 255.0 + 0.5) as u8);
        }
        data.push((a * 255.0 + 0.5) as u8);
    }
    Some(GlyphImage {
        left,
        top,
        width: w as u32,
        height: h as u32,
        format: GlyphFormat::Rgba,
        data,
    })
}

/// Premultiplied RGBA, 0..1.
type Rgba = [f32; 4];

/// Gray used for layers drawn in the text color (`0xFFFF`), which a
/// cached, untinted color image cannot know.
const FOREGROUND: Rgba = [128.0 / 255.0, 128.0 / 255.0, 128.0 / 255.0, 1.0];

struct Painter<'a> {
    outlines: OutlineGlyphs<'a>,
    colors: &'a [skrifa::font::glyph::color::Color],
    w: usize,
    h: usize,
    /// Paint space → canvas pixels; the last entry is current.
    transforms: Vec<Affine>,
    /// Coverage of the intersected clips; empty = no clip.
    clips: Vec<Vec<u8>>,
    layers: Vec<(Vec<Rgba>, CompositeMode)>,
    /// Pixels touched so far, see [`MAX_PAINTED`].
    painted: usize,
}

impl Painter<'_> {
    fn transform(&self) -> Affine {
        *self.transforms.last().expect("root transform")
    }

    /// Counts a step over the whole picture; `false`: there were too many,
    /// and the glyph will not be shown.
    fn step(&mut self) -> bool {
        self.painted = self.painted.saturating_add(self.w * self.h);
        self.painted <= MAX_PAINTED
    }

    fn push_clip_lines(&mut self, lines: &Lines) {
        if !self.step() {
            self.clips.push(Vec::new());
            return;
        }
        let lines = within_columns(&lines.lines, self.w as f32);
        let mut mask = coverage(&lines, self.w, self.h);
        if let Some(outer) = self.clips.last() {
            for (m, &o) in mask.iter_mut().zip(outer) {
                *m = ((u16::from(*m) * u16::from(o) + 127) / 255) as u8;
            }
        }
        self.clips.push(mask);
    }

    fn color(&self, palette_index: u16, alpha: f32) -> Rgba {
        let [r, g, b, a] = match self.colors.get(usize::from(palette_index)) {
            Some(c) => [c.red, c.green, c.blue, c.alpha].map(|v| f32::from(v) / 255.0),
            None => FOREGROUND,
        };
        let a = a * alpha.clamp(0.0, 1.0);
        [r * a, g * a, b * a, a]
    }

    /// Color of a gradient's color line at `t` (premultiplied interpolation).
    fn stop_color(&self, stops: &[ColorStop], t: f32, extend: Extend) -> Rgba {
        let t = match extend {
            Extend::Repeat => t - t.floor(),
            Extend::Reflect => {
                let u = t.rem_euclid(2.0);
                if u > 1.0 { 2.0 - u } else { u }
            }
            _ => t.clamp(0.0, 1.0),
        };
        let Some(first) = stops.first() else {
            return [0.0; 4];
        };
        if t <= first.offset {
            return self.color(first.palette_index, first.alpha);
        }
        for pair in stops.windows(2) {
            let (a, b) = (&pair[0], &pair[1]);
            if t <= b.offset {
                let span = b.offset - a.offset;
                let f = if span > 0.0 {
                    (t - a.offset) / span
                } else {
                    1.0
                };
                let ca = self.color(a.palette_index, a.alpha);
                let cb = self.color(b.palette_index, b.alpha);
                return [0, 1, 2, 3].map(|i| ca[i] + (cb[i] - ca[i]) * f);
            }
        }
        let last = stops.last().unwrap_or(first);
        self.color(last.palette_index, last.alpha)
    }

    /// The brush color at paint-space point `(x, y)`; `None` = nothing
    /// painted there (outside a two-point conical gradient's cone).
    fn brush_at(&self, brush: &Brush<'_>, x: f32, y: f32) -> Option<Rgba> {
        Some(match *brush {
            Brush::Solid {
                palette_index,
                alpha,
            } => self.color(palette_index, alpha),
            Brush::LinearGradient {
                p0,
                p1,
                color_stops,
                extend,
            } => {
                let (dx, dy) = (p1.x - p0.x, p1.y - p0.y);
                let len2 = dx * dx + dy * dy;
                let t = if len2 > 0.0 {
                    ((x - p0.x) * dx + (y - p0.y) * dy) / len2
                } else {
                    0.0
                };
                self.stop_color(color_stops, t, extend)
            }
            Brush::RadialGradient {
                c0,
                r0,
                c1,
                r1,
                color_stops,
                extend,
            } => {
                let t = conical_t(c0.x, c0.y, r0, c1.x, c1.y, r1, x, y)?;
                self.stop_color(color_stops, t, extend)
            }
            Brush::SweepGradient {
                c0,
                start_angle,
                end_angle,
                color_stops,
                extend,
            } => {
                // Angles are clockwise in the y-up paint space.
                let ccw = (y - c0.y).atan2(x - c0.x).to_degrees();
                let cw = (360.0 - ccw).rem_euclid(360.0);
                let span = end_angle - start_angle;
                let t = if span != 0.0 {
                    (cw - start_angle) / span
                } else if cw < start_angle {
                    0.0
                } else {
                    1.0
                };
                self.stop_color(color_stops, t, extend)
            }
        })
    }
}

/// Largest `t` with `r(t) ≥ 0` where `(x, y)` lies on the circle
/// interpolated between `(c0, r0)` and `(c1, r1)`.
#[allow(clippy::too_many_arguments)]
fn conical_t(
    cx0: f32,
    cy0: f32,
    r0: f32,
    cx1: f32,
    cy1: f32,
    r1: f32,
    x: f32,
    y: f32,
) -> Option<f32> {
    let (cdx, cdy, dr) = (cx1 - cx0, cy1 - cy0, r1 - r0);
    let (pdx, pdy) = (x - cx0, y - cy0);
    let a = cdx * cdx + cdy * cdy - dr * dr;
    let b = pdx * cdx + pdy * cdy + r0 * dr;
    let c = pdx * pdx + pdy * pdy - r0 * r0;
    let valid = |t: f32| r0 + t * dr >= 0.0;
    if a.abs() < 1e-6 {
        if b == 0.0 {
            return None;
        }
        let t = c / (2.0 * b);
        return valid(t).then_some(t);
    }
    let disc = b * b - a * c;
    if disc < 0.0 {
        return None;
    }
    let root = disc.sqrt();
    let (t1, t2) = ((b + root) / a, (b - root) / a);
    let (hi, lo) = if t1 > t2 { (t1, t2) } else { (t2, t1) };
    if valid(hi) {
        Some(hi)
    } else if valid(lo) {
        Some(lo)
    } else {
        None
    }
}

impl PaintSink for Painter<'_> {
    fn push_transform(&mut self, transform: Matrix<f32>) {
        let t = self.transform().then(&Affine::from_matrix(transform));
        self.transforms.push(t);
    }

    fn pop_transform(&mut self) {
        if self.transforms.len() > 1 {
            self.transforms.pop();
        }
    }

    fn push_clip_glyph(&mut self, glyph: GlyphId) {
        let mut lines = Lines::new(self.transform());
        if let Some(outline) = self.outlines.get(glyph) {
            // A failed draw leaves an empty clip: nothing paints through it.
            let _ = outline.draw(&DrawOptions::new(), DrawMemory::Scratch, &mut lines);
            lines.close();
        }
        self.push_clip_lines(&lines);
    }

    fn push_clip_box(&mut self, clip_box: BoundingBox<f32>) {
        let mut lines = Lines::new(self.transform());
        lines.move_to(clip_box.x_min, clip_box.y_min);
        lines.line_to(clip_box.x_max, clip_box.y_min);
        lines.line_to(clip_box.x_max, clip_box.y_max);
        lines.line_to(clip_box.x_min, clip_box.y_max);
        lines.close();
        self.push_clip_lines(&lines);
    }

    fn pop_clip(&mut self) {
        self.clips.pop();
    }

    fn fill(&mut self, brush: Brush<'_>) {
        if !self.step() {
            return;
        }
        let Some(inverse) = self.transform().invert() else {
            return;
        };
        let solid = match brush {
            Brush::Solid {
                palette_index,
                alpha,
            } => Some(self.color(palette_index, alpha)),
            _ => None,
        };
        let w = self.w;
        let clip = self.clips.last();
        let mut layer = std::mem::take(&mut self.layers.last_mut().expect("base layer").0);
        for (i, dst) in layer.iter_mut().enumerate() {
            let cov = clip.map_or(1.0, |c| f32::from(c[i]) / 255.0);
            if cov == 0.0 {
                continue;
            }
            let src = match solid {
                Some(c) => c,
                None => {
                    let (px, py) = ((i % w) as f32 + 0.5, (i / w) as f32 + 0.5);
                    let (x, y) = inverse.apply(px, py);
                    match self.brush_at(&brush, x, y) {
                        Some(c) => c,
                        None => continue,
                    }
                }
            };
            let k = 1.0 - src[3] * cov;
            for c in 0..4 {
                dst[c] = src[c] * cov + dst[c] * k;
            }
        }
        self.layers.last_mut().expect("base layer").0 = layer;
    }

    fn push_layer(&mut self, composite_mode: CompositeMode) {
        let held: usize = self.layers.iter().map(|(pixels, _)| pixels.len()).sum();
        let mut size = self.w * self.h;
        if !self.step() || held + size > MAX_LAYER_PIXELS {
            // (Nothing is seen of what is painted here.)
            size = 0;
        }
        self.layers.push((vec![[0.0; 4]; size], composite_mode));
    }

    fn pop_layer(&mut self) {
        if self.layers.len() < 2 {
            return;
        }
        let (src, mode) = self.layers.pop().expect("layer");
        let dst = &mut self.layers.last_mut().expect("base layer").0;
        for (d, s) in dst.iter_mut().zip(&src) {
            *d = composite(*s, *d, mode);
        }
    }
}

/// `src` composited onto `dst` with `mode` (Porter-Duff operators and the
/// W3C compositing blend modes, premultiplied).
fn composite(s: Rgba, d: Rgba, mode: CompositeMode) -> Rgba {
    use CompositeMode as M;
    let (sa, da) = (s[3], d[3]);
    let pd = |fa: f32, fb: f32| [0, 1, 2, 3].map(|i| s[i] * fa + d[i] * fb);
    match mode {
        M::Clear => [0.0; 4],
        M::Src => s,
        M::Dest => d,
        M::SrcOver | M::Unknown => pd(1.0, 1.0 - sa),
        M::DestOver => pd(1.0 - da, 1.0),
        M::SrcIn => pd(da, 0.0),
        M::DestIn => pd(0.0, sa),
        M::SrcOut => pd(1.0 - da, 0.0),
        M::DestOut => pd(0.0, 1.0 - sa),
        M::SrcAtop => pd(da, 1.0 - sa),
        M::DestAtop => pd(1.0 - da, sa),
        M::Xor => pd(1.0 - da, 1.0 - sa),
        M::Plus => [0, 1, 2, 3].map(|i| (s[i] + d[i]).min(1.0)),
        _ => blend(s, d, mode),
    }
}

fn blend(s: Rgba, d: Rgba, mode: CompositeMode) -> Rgba {
    use CompositeMode as M;
    let (sa, da) = (s[3], d[3]);
    let unpremul = |p: Rgba| {
        if p[3] > 0.0 {
            [p[0] / p[3], p[1] / p[3], p[2] / p[3]]
        } else {
            [0.0; 3]
        }
    };
    let (cs, cb) = (unpremul(s), unpremul(d));
    let separable = |f: fn(f32, f32) -> f32| [0, 1, 2].map(|i| f(cb[i], cs[i]));
    let mixed: [f32; 3] = match mode {
        M::Multiply => separable(|b, s| b * s),
        M::Screen => separable(|b, s| b + s - b * s),
        M::Overlay => separable(|b, s| hard_light(s, b)),
        M::Darken => separable(f32::min),
        M::Lighten => separable(f32::max),
        M::ColorDodge => separable(|b, s| {
            if b == 0.0 {
                0.0
            } else if s >= 1.0 {
                1.0
            } else {
                (b / (1.0 - s)).min(1.0)
            }
        }),
        M::ColorBurn => separable(|b, s| {
            if b >= 1.0 {
                1.0
            } else if s <= 0.0 {
                0.0
            } else {
                1.0 - ((1.0 - b) / s).min(1.0)
            }
        }),
        M::HardLight => separable(hard_light),
        M::SoftLight => separable(|b, s| {
            if s <= 0.5 {
                b - (1.0 - 2.0 * s) * b * (1.0 - b)
            } else {
                let d = if b <= 0.25 {
                    ((16.0 * b - 12.0) * b + 4.0) * b
                } else {
                    b.sqrt()
                };
                b + (2.0 * s - 1.0) * (d - b)
            }
        }),
        M::Difference => separable(|b, s| (b - s).abs()),
        M::Exclusion => separable(|b, s| b + s - 2.0 * b * s),
        M::HslHue => set_lum(set_sat(cs, sat(cb)), lum(cb)),
        M::HslSaturation => set_lum(set_sat(cb, sat(cs)), lum(cb)),
        M::HslColor => set_lum(cs, lum(cb)),
        M::HslLuminosity => set_lum(cb, lum(cs)),
        _ => cs,
    };
    let a = sa + da - sa * da;
    let c = [0, 1, 2].map(|i| (1.0 - da) * s[i] + (1.0 - sa) * d[i] + sa * da * mixed[i]);
    [c[0], c[1], c[2], a]
}

fn hard_light(b: f32, s: f32) -> f32 {
    if s <= 0.5 {
        b * 2.0 * s
    } else {
        let s2 = 2.0 * s - 1.0;
        b + s2 - b * s2
    }
}

fn lum(c: [f32; 3]) -> f32 {
    0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2]
}

fn set_lum(c: [f32; 3], l: f32) -> [f32; 3] {
    let d = l - lum(c);
    let c = c.map(|v| v + d);
    let l = lum(c);
    let (n, x) = (c[0].min(c[1]).min(c[2]), c[0].max(c[1]).max(c[2]));
    c.map(|v| {
        let mut v = v;
        if n < 0.0 && l - n != 0.0 {
            v = l + (v - l) * l / (l - n);
        }
        if x > 1.0 && x - l != 0.0 {
            v = l + (v - l) * (1.0 - l) / (x - l);
        }
        v
    })
}

fn sat(c: [f32; 3]) -> f32 {
    c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2])
}

fn set_sat(c: [f32; 3], s: f32) -> [f32; 3] {
    let (min, max) = (c[0].min(c[1]).min(c[2]), c[0].max(c[1]).max(c[2]));
    if max > min {
        c.map(|v| (v - min) * s / (max - min))
    } else {
        [0.0; 3]
    }
}

// ---- embedded bitmaps -------------------------------------------------------

/// Color bitmap (`sbix`/`CBDT` PNG or BGRA) of `glyph` for `size` px, scaled
/// from the best strike; premultiplied RGBA. Monochrome `EBDT` strikes are
/// not used (outlines are).
pub(crate) fn bitmap_image(font: &Font, glyph: GlyphId, size: f32) -> Option<GlyphImage> {
    let strikes = font.bitmap_strikes();
    if !matches!(
        strikes.source(),
        Some(BitmapSource::Sbix | BitmapSource::Cbdt)
    ) {
        return None;
    }
    let bitmap = strikes.select_bitmap(glyph, Some(size))?;
    let ppem = f32::from(bitmap.ppem().max(1));
    let (sw, sh) = (bitmap.width() as usize, bitmap.height() as usize);
    let rgba = match bitmap.pixels() {
        Pixels::Png(png) => decode_png(png, sw, sh)?,
        Pixels::Bgra(bgra) => bgra
            .data()
            .chunks_exact(4)
            .flat_map(|p| [p[2], p[1], p[0], p[3]])
            .collect(),
        Pixels::Mask(_) => return None,
    };
    let k = size / ppem;
    let (dw, dh) = (
        ((sw as f32 * k).round() as usize).max(1),
        ((sh as f32 * k).round() as usize).max(1),
    );
    // (Uncompressed ones may have less data than their size says.)
    if rgba.len() != sw * sh * 4 || dw.saturating_mul(dh) > MAX_PIXELS {
        return None;
    }
    let data = resample(&rgba, sw, sh, dw, dh);
    let units = size / f32::from(font.units_per_em().max(1));
    let x = bitmap.x_bearing() as f32 * units + bitmap.inner_x_bearing() as f32 * k;
    let y = bitmap.y_bearing() as f32 * units + bitmap.inner_y_bearing() as f32 * k;
    let top = match bitmap.origin() {
        Origin::TopLeft => y,
        Origin::BottomLeft => y + dh as f32,
    };
    Some(GlyphImage {
        left: x.round() as i32,
        top: top.round() as i32,
        width: dw as u32,
        height: dh as u32,
        format: GlyphFormat::Rgba,
        data,
    })
}

/// Decodes an embedded PNG to premultiplied RGBA of the declared size.
fn decode_png(bytes: &[u8], w: usize, h: usize) -> Option<Vec<u8>> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let info = reader.info();
    if (info.width as usize, info.height as usize) != (w, h) || w * h > MAX_PIXELS {
        return None;
    }
    let mut buf = vec![0; reader.output_buffer_size()?];
    let frame = reader.next_frame(&mut buf).ok()?;
    if frame.bit_depth != png::BitDepth::Eight
        || frame.width as usize != w
        || frame.height as usize != h
    {
        return None;
    }
    let mut out = Vec::with_capacity(w * h * 4);
    let px = &buf[..frame.buffer_size()];
    match frame.color_type {
        png::ColorType::Rgba => out.extend_from_slice(px),
        png::ColorType::Rgb => px
            .chunks_exact(3)
            .for_each(|p| out.extend_from_slice(&[p[0], p[1], p[2], 255])),
        png::ColorType::GrayscaleAlpha => px
            .chunks_exact(2)
            .for_each(|p| out.extend_from_slice(&[p[0], p[0], p[0], p[1]])),
        png::ColorType::Grayscale => px
            .iter()
            .for_each(|&g| out.extend_from_slice(&[g, g, g, 255])),
        png::ColorType::Indexed => return None,
    }
    for p in out.chunks_exact_mut(4) {
        let a = u16::from(p[3]);
        for c in &mut p[..3] {
            *c = ((u16::from(*c) * a + 127) / 255) as u8;
        }
    }
    Some(out)
}

/// Area-averaging resample of premultiplied RGBA (`sw × sh` → `dw × dh`).
fn resample(src: &[u8], sw: usize, sh: usize, dw: usize, dh: usize) -> Vec<u8> {
    if (sw, sh) == (dw, dh) {
        return src.to_vec();
    }
    let (fx, fy) = (sw as f32 / dw as f32, sh as f32 / dh as f32);
    // Source spans `(index, weight)` covering each destination column/row.
    let spans = |n: usize, f: f32, len: usize| -> Vec<Vec<(usize, f32)>> {
        (0..n)
            .map(|i| {
                let (a, b) = (i as f32 * f, (i + 1) as f32 * f);
                let mut span = Vec::new();
                let mut s = a.floor() as usize;
                while (s as f32) < b && s < len {
                    let wgt = (b.min(s as f32 + 1.0) - a.max(s as f32)).max(0.0);
                    if wgt > 0.0 {
                        span.push((s, wgt));
                    }
                    s += 1;
                }
                span
            })
            .collect()
    };
    let (xs, ys) = (spans(dw, fx, sw), spans(dh, fy, sh));
    let mut out = Vec::with_capacity(dw * dh * 4);
    for ry in &ys {
        for rx in &xs {
            let mut acc = [0.0f32; 4];
            let mut total = 0.0;
            for &(y, wy) in ry {
                for &(x, wx) in rx {
                    let wgt = wx * wy;
                    let p = &src[(y * sw + x) * 4..][..4];
                    for c in 0..4 {
                        acc[c] += f32::from(p[c]) * wgt;
                    }
                    total += wgt;
                }
            }
            for v in acc {
                out.push(if total > 0.0 {
                    (v / total + 0.5) as u8
                } else {
                    0
                });
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn square_covers_whole_pixels_and_edges_partially() {
        // A 2×2 square at (0.5, 0.5) on a 3×3 canvas: center full, edges half,
        // corners a quarter.
        let sq = [
            [0.5, 0.5, 2.5, 0.5],
            [2.5, 0.5, 2.5, 2.5],
            [2.5, 2.5, 0.5, 2.5],
            [0.5, 2.5, 0.5, 0.5],
        ];
        let c = coverage(&sq, 3, 3);
        assert_eq!(c, vec![64, 128, 64, 128, 255, 128, 64, 128, 64]);
    }

    #[test]
    fn lines_beside_the_canvas_count_at_its_edges() {
        // A square from far left to the middle, two pixels high.
        let (l, r) = (-1e9, 2.0);
        let square = [
            [l, 1.0, l, 3.0],
            [l, 3.0, r, 3.0],
            [r, 3.0, r, 1.0],
            [r, 1.0, l, 1.0],
        ];
        let mask = coverage(&within_columns(&square, 4.0), 4, 4);
        let row = [255, 255, 0, 0];
        assert_eq!(mask, [[0; 4], row, row, [0; 4]].concat());
        // A triangle that crosses both edges covers what it did.
        let near = [
            [-2.0, 0.0, 6.0, 4.0],
            [6.0, 4.0, -2.0, 4.0],
            [-2.0, 4.0, -2.0, 0.0],
        ];
        let mask = coverage(&within_columns(&near, 4.0), 4, 4);
        assert_eq!(mask[4], 191, "half of its slope in the second row");
        assert_eq!(mask[15], 255, "all of the last one");
        assert_eq!(mask[3], 0);
    }

    #[test]
    fn overlapping_contours_fill_non_zero() {
        let tri = |dx: f32| {
            [
                [dx, 0.0, dx + 2.0, 0.0],
                [dx + 2.0, 0.0, dx + 2.0, 2.0],
                [dx + 2.0, 2.0, dx, 2.0],
                [dx, 2.0, dx, 0.0],
            ]
        };
        let mut lines = tri(0.0).to_vec();
        lines.extend(tri(1.0));
        assert_eq!(coverage(&lines, 3, 2), vec![255; 6]);
    }

    #[test]
    fn conical_gradient_solves_concentric_circles() {
        // Concentric: t is the distance from the center over the radius span.
        let t = conical_t(0.0, 0.0, 0.0, 0.0, 0.0, 10.0, 5.0, 0.0).unwrap();
        assert!((t - 0.5).abs() < 1e-5);
        assert!(conical_t(0.0, 0.0, 10.0, 0.0, 0.0, 10.0, 5.0, 0.0).is_none());
    }

    #[test]
    fn composite_modes_follow_porter_duff() {
        let red = [1.0, 0.0, 0.0, 1.0];
        let half_blue = [0.0, 0.0, 0.5, 0.5];
        assert_eq!(
            composite(half_blue, red, CompositeMode::SrcOver),
            [0.5, 0.0, 0.5, 1.0]
        );
        assert_eq!(
            composite(half_blue, red, CompositeMode::DestIn),
            [0.5, 0.0, 0.0, 0.5]
        );
        assert_eq!(composite(red, half_blue, CompositeMode::Multiply)[3], 1.0);
    }

    #[test]
    fn resample_averages_areas() {
        let src = [255, 0, 0, 255, 0, 0, 0, 0].repeat(2);
        assert_eq!(resample(&src, 2, 2, 1, 1), vec![128, 0, 0, 128]);
    }
}
