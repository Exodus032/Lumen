//! Geometry primitives. Unless stated otherwise all values are **CSS pixels**
//! (`f32`), origin top-left, y grows downward.

/// Larger floats are whole numbers.
const WHOLE: f32 = 8_388_608.0;

/// `v.round()` without a call: the targets' baseline has no instruction for
/// it, and layout rounds every edge of every box.
#[inline]
pub fn round(v: f32) -> f32 {
    if v.abs() < WHOLE {
        // (Just under one half: the largest float below 0.5 stays 0.)
        (v + 0.499_999_97_f32.copysign(v)) as i32 as f32
    } else {
        v
    }
}

/// `v.floor()`, see [`round`].
#[inline]
pub fn floor(v: f32) -> f32 {
    if v.abs() < WHOLE {
        let t = v as i32 as f32;
        if t > v { t - 1.0 } else { t }
    } else {
        v
    }
}

/// A point in CSS px.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

impl Point {
    pub const ZERO: Point = Point { x: 0.0, y: 0.0 };

    pub const fn new(x: f32, y: f32) -> Point {
        Point { x, y }
    }

    pub fn offset(self, dx: f32, dy: f32) -> Point {
        Point::new(self.x + dx, self.y + dy)
    }
}

/// A size in CSS px.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Size {
    pub width: f32,
    pub height: f32,
}

impl Size {
    pub const ZERO: Size = Size {
        width: 0.0,
        height: 0.0,
    };

    pub const fn new(width: f32, height: f32) -> Size {
        Size { width, height }
    }

    pub fn is_empty(self) -> bool {
        self.width <= 0.0 || self.height <= 0.0
    }
}

/// An axis-aligned rectangle (`x`,`y` = top-left corner).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    pub const ZERO: Rect = Rect {
        x: 0.0,
        y: 0.0,
        width: 0.0,
        height: 0.0,
    };

    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    pub fn from_origin_size(origin: Point, size: Size) -> Rect {
        Rect::new(origin.x, origin.y, size.width, size.height)
    }

    pub fn origin(&self) -> Point {
        Point::new(self.x, self.y)
    }

    pub fn size(&self) -> Size {
        Size::new(self.width, self.height)
    }

    pub fn max_x(&self) -> f32 {
        self.x + self.width
    }

    pub fn max_y(&self) -> f32 {
        self.y + self.height
    }

    pub fn is_empty(&self) -> bool {
        self.width <= 0.0 || self.height <= 0.0
    }

    /// Half-open containment: left/top edges inside, right/bottom outside.
    pub fn contains(&self, p: Point) -> bool {
        p.x >= self.x && p.y >= self.y && p.x < self.max_x() && p.y < self.max_y()
    }

    pub fn intersects(&self, other: &Rect) -> bool {
        self.x < other.max_x()
            && other.x < self.max_x()
            && self.y < other.max_y()
            && other.y < self.max_y()
    }

    pub fn intersection(&self, other: &Rect) -> Option<Rect> {
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = self.max_x().min(other.max_x());
        let y1 = self.max_y().min(other.max_y());
        (x1 > x0 && y1 > y0).then(|| Rect::new(x0, y0, x1 - x0, y1 - y0))
    }

    /// Smallest rect containing both.
    pub fn union(&self, other: &Rect) -> Rect {
        let x0 = self.x.min(other.x);
        let y0 = self.y.min(other.y);
        let x1 = self.max_x().max(other.max_x());
        let y1 = self.max_y().max(other.max_y());
        Rect::new(x0, y0, x1 - x0, y1 - y0)
    }

    /// Every edge on the nearest whole px.
    pub fn snapped(&self) -> Rect {
        let (x, y) = (self.x.round(), self.y.round());
        Rect::new(x, y, self.max_x().round() - x, self.max_y().round() - y)
    }

    pub fn translate(&self, dx: f32, dy: f32) -> Rect {
        Rect::new(self.x + dx, self.y + dy, self.width, self.height)
    }

    /// Shrink by `edges` (e.g. border box → padding box). Never negative.
    pub fn deflate(&self, e: &EdgeSizes) -> Rect {
        Rect::new(
            self.x + e.left,
            self.y + e.top,
            (self.width - e.horizontal()).max(0.0),
            (self.height - e.vertical()).max(0.0),
        )
    }

    /// Grow by `edges` (e.g. content box → padding box).
    pub fn inflate(&self, e: &EdgeSizes) -> Rect {
        Rect::new(
            self.x - e.left,
            self.y - e.top,
            self.width + e.horizontal(),
            self.height + e.vertical(),
        )
    }
}

/// An axis-aligned affine map with non-negative scales:
/// `(x, y) ↦ (x · scale_x + offset_x, y · scale_y + offset_y)`. The resolved
/// form of a CSS `transform` (translations and scales only, see
/// [`crate::style::Transform`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AxisTransform {
    pub scale_x: f32,
    pub scale_y: f32,
    pub offset_x: f32,
    pub offset_y: f32,
}

impl AxisTransform {
    pub const IDENTITY: AxisTransform = AxisTransform {
        scale_x: 1.0,
        scale_y: 1.0,
        offset_x: 0.0,
        offset_y: 0.0,
    };

    pub fn is_identity(&self) -> bool {
        *self == AxisTransform::IDENTITY
    }

    pub fn apply(&self, p: Point) -> Point {
        Point::new(
            p.x * self.scale_x + self.offset_x,
            p.y * self.scale_y + self.offset_y,
        )
    }

    /// The image of `r` (scales are non-negative, so it stays a rect).
    pub fn apply_rect(&self, r: &Rect) -> Rect {
        let o = self.apply(r.origin());
        Rect::new(o.x, o.y, r.width * self.scale_x, r.height * self.scale_y)
    }

    /// The point mapping to `p`; `None` when a scale is zero (the
    /// transformed box is flat and covers nothing).
    pub fn invert(&self, p: Point) -> Option<Point> {
        (self.scale_x != 0.0 && self.scale_y != 0.0).then(|| {
            Point::new(
                (p.x - self.offset_x) / self.scale_x,
                (p.y - self.offset_y) / self.scale_y,
            )
        })
    }

    /// `outer` applied after `self`: `p ↦ outer(self(p))`.
    pub fn then_outer(&self, outer: &AxisTransform) -> AxisTransform {
        AxisTransform {
            scale_x: self.scale_x * outer.scale_x,
            scale_y: self.scale_y * outer.scale_y,
            offset_x: self.offset_x * outer.scale_x + outer.offset_x,
            offset_y: self.offset_y * outer.scale_y + outer.offset_y,
        }
    }
}

/// A 2D affine map `(x, y) ↦ (a·x + c·y + e, b·x + d·y + f)` with the
/// coefficients in CSS `matrix(a, b, c, d, e, f)` order.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Affine(pub [f32; 6]);

impl Affine {
    pub const IDENTITY: Affine = Affine([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);

    pub fn translate(x: f32, y: f32) -> Affine {
        Affine([1.0, 0.0, 0.0, 1.0, x, y])
    }

    pub fn of_axis(t: &AxisTransform) -> Affine {
        Affine([t.scale_x, 0.0, 0.0, t.scale_y, t.offset_x, t.offset_y])
    }

    pub fn apply(&self, p: Point) -> Point {
        let [a, b, c, d, e, f] = self.0;
        Point::new(a * p.x + c * p.y + e, b * p.x + d * p.y + f)
    }

    /// `self` after `inner`: `p ↦ self(inner(p))`.
    pub fn after(&self, inner: &Affine) -> Affine {
        let [a, b, c, d, e, f] = self.0;
        let [a2, b2, c2, d2, e2, f2] = inner.0;
        Affine([
            a * a2 + c * b2,
            b * a2 + d * b2,
            a * c2 + c * d2,
            b * c2 + d * d2,
            a * e2 + c * f2 + e,
            b * e2 + d * f2 + f,
        ])
    }

    /// The inverse map; `None` when singular.
    pub fn invert(&self) -> Option<Affine> {
        let [a, b, c, d, e, f] = self.0;
        let det = a * d - b * c;
        if det.abs() < 1e-12 || !det.is_finite() {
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

    /// The bounding box of the image of `r`.
    pub fn apply_bounds(&self, r: &Rect) -> Rect {
        let pts = [
            self.apply(r.origin()),
            self.apply(Point::new(r.max_x(), r.y)),
            self.apply(Point::new(r.x, r.max_y())),
            self.apply(Point::new(r.max_x(), r.max_y())),
        ];
        let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for p in pts {
            (x0, y0, x1, y1) = (x0.min(p.x), y0.min(p.y), x1.max(p.x), y1.max(p.y));
        }
        Rect::new(x0, y0, x1 - x0, y1 - y0)
    }
}

/// Per-side values in CSS order (top, right, bottom, left).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Edges<T> {
    pub top: T,
    pub right: T,
    pub bottom: T,
    pub left: T,
}

impl<T: Copy> Edges<T> {
    pub const fn all(v: T) -> Edges<T> {
        Edges {
            top: v,
            right: v,
            bottom: v,
            left: v,
        }
    }

    pub const fn new(top: T, right: T, bottom: T, left: T) -> Edges<T> {
        Edges {
            top,
            right,
            bottom,
            left,
        }
    }

    pub fn map<U>(&self, mut f: impl FnMut(T) -> U) -> Edges<U> {
        Edges {
            top: f(self.top),
            right: f(self.right),
            bottom: f(self.bottom),
            left: f(self.left),
        }
    }
}

/// Resolved per-side sizes in CSS px (margins, borders, paddings).
pub type EdgeSizes = Edges<f32>;

impl Edges<f32> {
    pub const ZERO: EdgeSizes = Edges {
        top: 0.0,
        right: 0.0,
        bottom: 0.0,
        left: 0.0,
    };

    pub fn horizontal(&self) -> f32 {
        self.left + self.right
    }

    pub fn vertical(&self) -> f32 {
        self.top + self.bottom
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn halves_round_away_from_zero() {
        let around = [
            0.0f32,
            0.5,
            1.5,
            2.5,
            1.0 / 64.0,
            7.984_375,
            1e6 + 0.5,
            8_388_607.5,
            9e9,
        ];
        for v in around {
            for v in [v, v.next_down(), v.next_up()] {
                for v in [v, -v] {
                    // (MinGW's `roundf` makes 1 of the float below 0.5.)
                    let exact = f64::from(v);
                    let whole = (exact.abs() + 0.5).floor().copysign(exact);
                    assert_eq!(round(v), whole as f32, "{v:?}");
                    assert_eq!(floor(v), v.floor(), "{v:?}");
                }
            }
        }
        assert!(round(f32::NAN).is_nan());
    }
}
