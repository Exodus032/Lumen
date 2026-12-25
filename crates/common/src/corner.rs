//! `corner-shape` (CSS Borders 4): the outline of a box whose corners are
//! superellipses other than the ellipse of `border-radius`.

use crate::display::CornerRadii;
use crate::geom::{EdgeSizes, Point, Rect};
use crate::style::ComputedStyle;

/// The curvature of each corner (top left, top right, bottom right, bottom
/// left): `1` = `round`, `0` = `bevel`, `-1` = `scoop`, infinite = `square`
/// and `notch`.
pub type Shapes = [f32; 4];

const PROPERTIES: [&str; 4] = [
    "corner-top-left-shape",
    "corner-top-right-shape",
    "corner-bottom-right-shape",
    "corner-bottom-left-shape",
];

/// Points per curve.
const STEPS: usize = 32;

/// The corner shapes of `style`; `None` when all are `round`.
pub fn shapes(style: &ComputedStyle) -> Option<Shapes> {
    style.texts.as_ref()?;
    let mut found = false;
    let shapes = PROPERTIES.map(|name| {
        let text = style.property_text(name)?;
        let k = parse(text)?;
        found |= k != 1.0;
        Some(k)
    });
    found.then(|| shapes.map(|k| k.unwrap_or(1.0)))
}

/// `superellipse(2)`.
fn parse(text: &str) -> Option<f32> {
    let k = text.strip_prefix("superellipse(")?.strip_suffix(')')?;
    match k.trim() {
        "infinity" => Some(f32::INFINITY),
        "-infinity" => Some(f32::NEG_INFINITY),
        k => k.parse().ok(),
    }
}

/// The curve of a corner with radii `rx`, `ry` and its unit normals into
/// the box, from the vertical side to the horizontal one, with the corner at
/// the origin and the box towards positive coordinates.
fn curve(rx: f32, ry: f32, k: f32) -> Vec<(Point, Point)> {
    // |x|^n + |y|^n = 1; a negative curvature is the mirror image.
    let n = k.abs().exp2();
    let steps = if k == 0.0 { 1 } else { STEPS };
    let at = |i: usize| {
        let a = i as f32 / steps as f32 * std::f32::consts::FRAC_PI_2;
        let pow = |v: f32| v.max(0.0).powf(2.0 / n);
        let (c, s) = (pow(a.cos()), pow(a.sin()));
        // From the end of the vertical side (0, 1) to (1, 0), away from
        // the center (1, 1).
        if k >= 0.0 { (1.0 - c, 1.0 - s) } else { (s, c) }
    };
    let points: Vec<Point> = (0..=steps)
        .map(|i| {
            let (x, y) = at(i);
            Point::new(x * rx, y * ry)
        })
        .collect();
    let normal = |i: usize| {
        let (a, b) = (points[i.saturating_sub(1)], points[(i + 1).min(steps)]);
        let (dx, dy) = (b.x - a.x, b.y - a.y);
        let len = dx.hypot(dy).max(1e-6);
        Point::new(-dy / len, dx / len)
    };
    (0..=steps).map(|i| (points[i], normal(i))).collect()
}

/// The corner of the outline `inset` by `h` (vertical side) and `v`
/// (horizontal side), in the coordinates of [`curve`].
fn corner(rx: f32, ry: f32, k: f32, h: f32, v: f32) -> Vec<Point> {
    if rx <= 0.0 || ry <= 0.0 || k == f32::INFINITY || k >= 10.0 {
        return vec![Point::new(h, v)];
    }
    if k <= -10.0 {
        let inner = Point::new(rx + h, ry + v);
        return vec![Point::new(h, inner.y), inner, Point::new(inner.x, v)];
    }
    let mut points: Vec<Point> = curve(rx, ry, k)
        .into_iter()
        .map(|(p, n)| Point::new(p.x + n.x * h, p.y + n.y * v))
        .collect();
    // Each end meets the line of its side.
    trim(&mut points, |p| p.x - h);
    points.reverse();
    trim(&mut points, |p| p.y - v);
    points.reverse();
    if points.is_empty() {
        points.push(Point::new(h, v));
    }
    points
}

/// Cut `points` where `past` (their distance past a line) starts to be
/// positive, or lengthen them back to the line.
fn trim(points: &mut Vec<Point>, past: impl Fn(Point) -> f32) {
    let (Some(&a), Some(&b)) = (points.first(), points.get(1)) else {
        return;
    };
    let mix = |a: Point, b: Point, t: f32| Point::new(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t);
    let first = past(a);
    if first > 1e-3 {
        let step = past(b) - first;
        if step > 1e-6 {
            points.insert(0, mix(a, b, -first / step));
        }
        return;
    }
    if first >= -1e-3 {
        return;
    }
    let Some(i) = points.iter().position(|&p| past(p) >= 0.0) else {
        points.clear();
        return;
    };
    let (a, b) = (points[i - 1], points[i]);
    let cut = mix(a, b, past(a) / (past(a) - past(b)));
    points.splice(..i, [cut]);
}

/// The outline of border box `rect`, moved in by `inset` (out where that is
/// negative), clockwise from the top left corner.
pub fn outline(rect: &Rect, radii: &CornerRadii, shapes: &Shapes, inset: &EdgeSizes) -> Vec<Point> {
    let [tl, tr, br, bl] = radii.0;
    let mut out = Vec::new();
    let (x0, y0, x1, y1) = (rect.x, rect.y, rect.max_x(), rect.max_y());
    out.extend(
        corner(tl.width, tl.height, shapes[0], inset.left, inset.top)
            .iter()
            .map(|p| Point::new(x0 + p.x, y0 + p.y)),
    );
    out.extend(
        corner(tr.width, tr.height, shapes[1], inset.right, inset.top)
            .iter()
            .rev()
            .map(|p| Point::new(x1 - p.x, y0 + p.y)),
    );
    out.extend(
        corner(br.width, br.height, shapes[2], inset.right, inset.bottom)
            .iter()
            .map(|p| Point::new(x1 - p.x, y1 - p.y)),
    );
    out.extend(
        corner(bl.width, bl.height, shapes[3], inset.left, inset.bottom)
            .iter()
            .rev()
            .map(|p| Point::new(x0 + p.x, y1 - p.y)),
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOX: Rect = Rect {
        x: 0.0,
        y: 0.0,
        width: 200.0,
        height: 100.0,
    };

    fn near(points: &[Point], x: f32, y: f32) -> bool {
        points
            .iter()
            .any(|p| (p.x - x).abs() < 0.05 && (p.y - y).abs() < 0.05)
    }

    #[test]
    fn a_bevel_keeps_its_width_across_the_corner() {
        let radii = CornerRadii::uniform(40.0);
        let edges = EdgeSizes::new(6.0, 6.0, 6.0, 6.0);
        let outer = outline(&BOX, &radii, &[0.0; 4], &EdgeSizes::ZERO);
        assert_eq!(outer.len(), 8);
        assert!(near(&outer, 0.0, 40.0) && near(&outer, 40.0, 0.0));
        let inner = outline(&BOX, &radii, &[0.0; 4], &edges);
        // On the line x + y = 40 + 6 * sqrt(2).
        let at = 40.0 + 6.0 * std::f32::consts::SQRT_2 - 6.0;
        assert!(near(&inner, 6.0, at) && near(&inner, at, 6.0), "{inner:?}");
    }

    #[test]
    fn a_notch_and_a_scoop_cut_into_the_box() {
        let radii = CornerRadii::uniform(40.0);
        let edges = EdgeSizes::new(6.0, 6.0, 6.0, 6.0);
        let notch = outline(&BOX, &radii, &[f32::NEG_INFINITY; 4], &edges);
        assert!(near(&notch, 6.0, 46.0) && near(&notch, 46.0, 46.0) && near(&notch, 46.0, 6.0));
        let scoop = outline(&BOX, &radii, &[-1.0; 4], &EdgeSizes::ZERO);
        let middle = 40.0 * std::f32::consts::FRAC_1_SQRT_2;
        assert!(near(&scoop, middle, middle), "{scoop:?}");
    }

    #[test]
    fn grown_outlines_reach_their_sides() {
        let radii = CornerRadii::uniform(40.0);
        let out = EdgeSizes::new(-5.0, -5.0, -5.0, -5.0);
        for k in [0.0, 2.0, -1.0, f32::INFINITY, f32::NEG_INFINITY] {
            let points = outline(&BOX, &radii, &[k; 4], &out);
            let left = points.iter().map(|p| p.x).fold(f32::MAX, f32::min);
            assert!((left + 5.0).abs() < 0.01, "{k}: {left}");
        }
    }
}
