//! Boxes with a `corner-shape`: their backgrounds, borders and shadows are
//! plain rectangles clipped to polygons.

use std::sync::Arc;

use lumen_common::corner::{Shapes, outline};
use lumen_common::display::CornerRadii;
use lumen_common::geom::{EdgeSizes, Edges, Point, Rect};
use lumen_common::style::{BorderStyle, BoxShadow, Color, FilterOp};

use super::{
    Builder, ClipKind, ClipNode, SLOT_CORNER_A, SLOT_CORNER_B, SLOT_CORNER_C, SLOT_CORNER_D,
    clip_key,
};

const fn all(v: f32) -> EdgeSizes {
    EdgeSizes::new(v, v, v, v)
}

/// A border box with shaped corners.
pub(super) struct ShapedBox {
    pub rect: Rect,
    pub radii: CornerRadii,
    pub shapes: Shapes,
}

impl ShapedBox {
    fn outline(&self, inset: &EdgeSizes) -> Vec<Point> {
        outline(&self.rect, &self.radii, &self.shapes, inset)
    }
}

/// Everything between `outer` and `inner` (closed outlines; the way
/// between them is retraced and encloses nothing).
pub(super) fn between(outer: Vec<Point>, inner: Vec<Point>) -> Vec<Point> {
    let mut points = outer;
    points.extend(points.first().copied());
    points.extend(inner.first().copied());
    points.extend(inner.into_iter().rev());
    points
}

/// The dashes (or dots) of a line `w` wide along the closed `line`, as one
/// outline: the ways between them are retraced and enclose nothing.
fn dashes(line: &[Point], w: f32, dotted: bool) -> Vec<Point> {
    let ends = || line.iter().zip(line.iter().cycle().skip(1));
    let length: f32 = ends().map(|(a, b)| (b.x - a.x).hypot(b.y - a.y)).sum();
    let (dash, gap) = match (dotted, w >= 3.0) {
        (true, _) => (w, w),
        (false, true) => (2.0 * w, w),
        (false, false) => (3.0 * w, 2.0 * w),
    };
    let count = (length / (dash + gap)).round();
    if count < 1.0 || w <= 0.0 {
        return line.to_vec();
    }
    let period = length / count;
    let home = line[0];
    let mut out = vec![home];
    let mut add = |shape: &[Point]| {
        out.extend_from_slice(shape);
        out.extend([shape[0], home]);
    };
    if dotted {
        for k in 0..count as usize {
            let Some(c) = point_at(line, k as f32 * period + w / 2.0) else {
                continue;
            };
            let dot: [Point; 16] = std::array::from_fn(|k| {
                let (y, x) = (k as f32 / 16.0 * std::f32::consts::TAU).sin_cos();
                Point::new(c.x + x * w / 2.0, c.y + y * w / 2.0)
            });
            add(&dot);
        }
        return out;
    }
    let mut at = 0.0;
    for (a, b) in ends() {
        let len = (b.x - a.x).hypot(b.y - a.y);
        if len <= 0.0 {
            continue;
        }
        let (dx, dy) = ((b.x - a.x) / len, (b.y - a.y) / len);
        // (Wider than the ring, whose clip has the true edges.)
        let on = |t: f32, side: f32| {
            Point::new(a.x + dx * t - dy * side * w, a.y + dy * t + dx * side * w)
        };
        let mut k = (at / period).floor();
        while k * period < at + len {
            let from = (k * period - at).max(0.0);
            let to = (k * period + dash - at).min(len);
            if to > from {
                add(&[on(from, 1.0), on(to, 1.0), on(to, -1.0), on(from, -1.0)]);
            }
            k += 1.0;
        }
        at += len;
    }
    out
}

/// The point `at` along the closed `line`.
fn point_at(line: &[Point], mut at: f32) -> Option<Point> {
    for (a, b) in line.iter().zip(line.iter().cycle().skip(1)) {
        let len = (b.x - a.x).hypot(b.y - a.y);
        if at <= len && len > 0.0 {
            let t = at / len;
            return Some(Point::new(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t));
        }
        at -= len;
    }
    None
}

impl Builder<'_> {
    /// The clip to `outline` below `parent`.
    fn corner_clip(&mut self, i: u32, slot: u64, parent: u32, points: Vec<Point>) -> u32 {
        self.clips.push(ClipNode {
            kind: self.polygon(points),
            parent,
            key: clip_key(i, slot),
            scroll: self.frag_shift(i),
        });
        (self.clips.len() - 1) as u32
    }

    pub(super) fn polygon(&self, points: Vec<Point>) -> ClipKind {
        ClipKind::Polygon {
            points: points.into_iter().map(|p| self.xf.apply(p)).collect(),
        }
    }

    pub(super) fn shaped_fill(&mut self, i: u32, clip: u32, b: &ShapedBox, color: Color) {
        let clip = self.corner_clip(i, SLOT_CORNER_A, clip, b.outline(&EdgeSizes::ZERO));
        self.fill(clip, b.rect, color, CornerRadii::ZERO);
    }

    /// The ring `widths` wide inside `b` (after moving it out by `out`).
    pub(super) fn shaped_border(
        &mut self,
        i: u32,
        clip: u32,
        (b, out): (&ShapedBox, f32),
        widths: &EdgeSizes,
        colors: &Edges<Color>,
        styles: &Edges<BorderStyle>,
    ) {
        let outer = all(-out);
        let inner = EdgeSizes::new(
            widths.top - out,
            widths.right - out,
            widths.bottom - out,
            widths.left - out,
        );
        let r = b.rect.inflate(&all(out));
        let mut ring = b.outline(&outer);
        if r.width > widths.left + widths.right && r.height > widths.top + widths.bottom {
            ring = between(ring, b.outline(&inner));
        }
        let ring = self.corner_clip(i, SLOT_CORNER_A, clip, ring);
        let sides = [
            (widths.top, colors.top, styles.top),
            (widths.right, colors.right, styles.right),
            (widths.bottom, colors.bottom, styles.bottom),
            (widths.left, colors.left, styles.left),
        ];
        let shown = |&&(w, c, s): &&(f32, Color, BorderStyle)| {
            w > 0.0 && !c.is_transparent() && !matches!(s, BorderStyle::None | BorderStyle::Hidden)
        };
        let Some(&(_, first, _)) = sides.iter().find(|s| shown(s)) else {
            return;
        };
        // Dashes and dots go along the middle of the ring.
        let broken = |s: BorderStyle| matches!(s, BorderStyle::Dashed | BorderStyle::Dotted);
        let along = |w: f32, style: BorderStyle| {
            let line = EdgeSizes::new(
                widths.top / 2.0 - out,
                widths.right / 2.0 - out,
                widths.bottom / 2.0 - out,
                widths.left / 2.0 - out,
            );
            dashes(&b.outline(&line), w, style == BorderStyle::Dotted)
        };
        let alike = |s: &(f32, Color, BorderStyle), t: &(f32, Color, BorderStyle)| {
            s.0 <= 0.0 || s.1 == t.1 && (s.2 == t.2 && s.0 == t.0 || !broken(s.2) && !broken(t.2))
        };
        if let Some(one) = sides.iter().find(|s| s.0 > 0.0)
            && sides.iter().all(|s| alike(s, one))
        {
            let mut clip = ring;
            if broken(one.2) {
                clip = self.corner_clip(i, SLOT_CORNER_D, ring, along(one.0, one.2));
            }
            self.fill(clip, r, first, CornerRadii::ZERO);
            return;
        }
        // Sides of several colors meet on the lines from corner to corner.
        let (x0, y0, x1, y1) = (r.x, r.y, r.max_x(), r.max_y());
        let reach = (r.width.min(r.height) / 2.0).max(0.0);
        let at = |x: f32, y: f32, w: f32, h: f32| {
            let t = reach / w.abs().max(h.abs()).max(1e-3);
            Point::new(x + w * t, y + h * t)
        };
        let corners = [
            (Point::new(x0, y0), at(x0, y0, widths.left, widths.top)),
            (Point::new(x1, y0), at(x1, y0, -widths.right, widths.top)),
            (
                Point::new(x1, y1),
                at(x1, y1, -widths.right, -widths.bottom),
            ),
            (Point::new(x0, y1), at(x0, y1, widths.left, -widths.bottom)),
        ];
        for (k, side) in sides.iter().enumerate().filter(|(_, s)| shown(s)) {
            let ((a, ai), (b, bi)) = (corners[k], corners[(k + 1) % 4]);
            let slot = [SLOT_CORNER_B, SLOT_CORNER_C][k % 2];
            let mut wedge = self.corner_clip(i, slot, ring, vec![a, b, bi, ai]);
            if broken(side.2) {
                wedge = self.corner_clip(i, SLOT_CORNER_D, wedge, along(side.0, side.2));
            }
            self.fill(wedge, r, side.1, CornerRadii::ZERO);
        }
    }

    pub(super) fn shaped_shadow(
        &mut self,
        i: u32,
        clip: u32,
        b: &ShapedBox,
        shadow: &BoxShadow,
        op: f32,
        solid: bool,
    ) {
        let color = shadow.color.with_opacity(op);
        if color.is_transparent() {
            return;
        }
        let moved = |points: Vec<Point>| -> Vec<Point> {
            let by = (shadow.offset_x, shadow.offset_y);
            let mv = |p: Point| Point::new(p.x + by.0, p.y + by.1);
            points.into_iter().map(mv).collect()
        };
        // A shadow never paints under its box (nor an inset one beside it).
        // Under an opaque box it goes one pixel further: both edges are
        // smoothed, and what is behind would show between them.
        let under = if solid && !shadow.inset { 1.0 } else { 0.0 };
        let own = b.outline(&all(under));
        let far = shadow.blur * 2.0 + shadow.spread.abs() + 1.0;
        let reach = b.rect.inflate(&all(far)).union(
            &b.rect
                .translate(shadow.offset_x, shadow.offset_y)
                .inflate(&all(far)),
        );
        let corners = |r: &Rect| {
            vec![
                Point::new(r.x, r.y),
                Point::new(r.max_x(), r.y),
                Point::new(r.max_x(), r.max_y()),
                Point::new(r.x, r.max_y()),
            ]
        };
        let (within, shape) = if shadow.inset {
            let hole = moved(b.outline(&all(shadow.spread)));
            (own, between(corners(&reach), hole))
        } else {
            let around = between(corners(&reach), own);
            (around, moved(b.outline(&all(-shadow.spread))))
        };
        let mut clip = self.corner_clip(i, SLOT_CORNER_A, clip, within);
        if shadow.blur > 0.0 {
            let ops: Arc<[FilterOp]> = Arc::new([FilterOp::Blur(shadow.blur / 2.0)]);
            self.clips.push(ClipNode {
                kind: ClipKind::Filter {
                    ops,
                    bounds: self.xf.apply_rect(&reach),
                },
                parent: clip,
                key: clip_key(i, SLOT_CORNER_B),
                scroll: self.frag_shift(i),
            });
            clip = (self.clips.len() - 1) as u32;
        }
        let clip = self.corner_clip(i, SLOT_CORNER_C, clip, shape);
        self.fill(clip, reach, color, CornerRadii::ZERO);
    }
}
