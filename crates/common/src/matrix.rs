//! 4×4 matrices of `transform` lists and the maps they leave on a flat page.

use crate::geom::{Affine, AxisTransform, Point, Rect};

/// A 4×4 matrix with its values in `matrix3d()` order (column by column).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mat4(pub [f64; 16]);

impl Mat4 {
    pub const IDENTITY: Mat4 = Mat4([
        1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
    ]);

    pub fn translate(x: f64, y: f64, z: f64) -> Mat4 {
        let mut m = Mat4::IDENTITY;
        (m.0[12], m.0[13], m.0[14]) = (x, y, z);
        m
    }

    pub fn scale(x: f64, y: f64, z: f64) -> Mat4 {
        let mut m = Mat4::IDENTITY;
        (m.0[0], m.0[5], m.0[10]) = (x, y, z);
        m
    }

    /// `matrix(a, b, c, d, e, f)`.
    pub fn of_affine(m: &Affine) -> Mat4 {
        let [a, b, c, d, e, f] = m.0.map(f64::from);
        let mut out = Mat4::IDENTITY;
        (out.0[0], out.0[1], out.0[4], out.0[5]) = (a, b, c, d);
        (out.0[12], out.0[13]) = (e, f);
        out
    }

    pub fn of_axis(t: &AxisTransform) -> Mat4 {
        Mat4::of_affine(&Affine::of_axis(t))
    }

    /// `perspective(d)`; distances below 1px count as 1px (CSS Transforms 2).
    pub fn perspective(d: f64) -> Mat4 {
        let mut m = Mat4::IDENTITY;
        m.0[11] = -1.0 / d.max(1.0);
        m
    }

    /// `rotate3d(x, y, z, deg)`; the identity without an axis. Quarter turns
    /// get exact sines and cosines.
    pub fn rotate([x, y, z]: [f64; 3], deg: f64) -> Mat4 {
        let len = (x * x + y * y + z * z).sqrt();
        if len == 0.0 || !len.is_finite() {
            return Mat4::IDENTITY;
        }
        let (x, y, z) = (x / len, y / len, z / len);
        let (s, c) = if deg % 90.0 == 0.0 {
            match ((deg / 90.0) as i64).rem_euclid(4) {
                0 => (0.0, 1.0),
                1 => (1.0, 0.0),
                2 => (0.0, -1.0),
                _ => (-1.0, 0.0),
            }
        } else {
            deg.to_radians().sin_cos()
        };
        let t = 1.0 - c;
        Mat4([
            t * x * x + c,
            t * x * y + s * z,
            t * x * z - s * y,
            0.0,
            t * x * y - s * z,
            t * y * y + c,
            t * y * z + s * x,
            0.0,
            t * x * z + s * y,
            t * y * z - s * x,
            t * z * z + c,
            0.0,
            0.0,
            0.0,
            0.0,
            1.0,
        ])
    }

    /// `self` after `inner`: `p ↦ self(inner(p))`.
    pub fn after(&self, inner: &Mat4) -> Mat4 {
        let mut out = [0.0; 16];
        for (i, v) in out.iter_mut().enumerate() {
            let (col, row) = (i / 4, i % 4);
            *v = (0..4)
                .map(|k| self.0[k * 4 + row] * inner.0[col * 4 + k])
                .sum();
        }
        Mat4(out)
    }

    /// `self` applied about `(x, y, z)`.
    pub fn about(&self, x: f64, y: f64, z: f64) -> Mat4 {
        Mat4::translate(x, y, z)
            .after(self)
            .after(&Mat4::translate(-x, -y, -z))
    }

    /// Nothing leaves the plane: it can be written as `matrix()`.
    pub fn is_2d(&self) -> bool {
        let m = &self.0;
        m[2] == 0.0
            && m[3] == 0.0
            && m[6] == 0.0
            && m[7] == 0.0
            && m[8] == 0.0
            && m[9] == 0.0
            && m[10] == 1.0
            && m[11] == 0.0
            && m[14] == 0.0
            && m[15] == 1.0
    }

    /// What the matrix does to the plane `z = 0`, seen from the front.
    pub fn plane(&self) -> Projective {
        let m = &self.0;
        Projective([
            m[0], m[4], m[12], //
            m[1], m[5], m[13], //
            m[3], m[7], m[15],
        ])
    }

    /// Its flat part: depth is dropped, perspective ignored.
    pub fn affine(&self) -> Affine {
        let m = self.0.map(|v| v as f32);
        Affine([m[0], m[1], m[4], m[5], m[12], m[13]])
    }

    /// Where a point of the plane `z = 0` goes: x, y and depth after the
    /// perspective division (points behind the viewer stay far in front).
    pub fn project(&self, p: Point) -> [f64; 3] {
        let m = &self.0;
        let (x, y) = (f64::from(p.x), f64::from(p.y));
        let at = |r: usize| m[r] * x + m[4 + r] * y + m[12 + r];
        let w = at(3).max(1e-4);
        [at(0) / w, at(1) / w, at(2) / w]
    }

    /// Whether the viewer sees the back of the plane `z = 0`.
    pub fn back_facing(&self) -> bool {
        // The sign of the plane's normal after the inverse map (Blink's
        // `Transform::IsBackFaceVisible`); a mirror image is no back.
        self.plane().determinant() * self.determinant() < 0.0
    }

    pub fn determinant(&self) -> f64 {
        let m = &self.0;
        // 2×2 minors of the upper and lower two rows.
        let pair = |r: usize, a: usize, b: usize| {
            m[a * 4 + r] * m[b * 4 + r + 1] - m[b * 4 + r] * m[a * 4 + r + 1]
        };
        pair(0, 0, 1) * pair(2, 2, 3) - pair(0, 0, 2) * pair(2, 1, 3)
            + pair(0, 0, 3) * pair(2, 1, 2)
            + pair(0, 1, 2) * pair(2, 0, 3)
            - pair(0, 1, 3) * pair(2, 0, 2)
            + pair(0, 2, 3) * pair(2, 0, 1)
    }
}

/// A map of the page onto itself that keeps lines straight, row by row:
/// `(x, y) ↦ ((a·x + b·y + c) / w, (d·x + e·y + f) / w)` with
/// `w = g·x + h·y + i`. Points with `w ≤ 0` lie behind the viewer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Projective(pub [f64; 9]);

/// The least `w` of a point that is drawn.
const NEAR: f64 = 1e-3;

impl Projective {
    pub const IDENTITY: Projective = Projective([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);

    pub fn of_affine(m: &Affine) -> Projective {
        let [a, b, c, d, e, f] = m.0.map(f64::from);
        Projective([a, c, e, b, d, f, 0.0, 0.0, 1.0])
    }

    pub fn of_axis(t: &AxisTransform) -> Projective {
        Projective::of_affine(&Affine::of_axis(t))
    }

    /// Whether every point near `area` moves by less than a hundredth of a
    /// pixel.
    pub fn is_identity_on(&self, area: &Rect) -> bool {
        corners(area).iter().all(|&p| {
            self.apply(p)
                .is_some_and(|q| (q.x - p.x).abs() < 0.01 && (q.y - p.y).abs() < 0.01)
        })
    }

    fn row(&self, r: usize, x: f64, y: f64) -> f64 {
        self.0[r * 3] * x + self.0[r * 3 + 1] * y + self.0[r * 3 + 2]
    }

    /// The image of `p`; `None` behind the viewer.
    pub fn apply(&self, p: Point) -> Option<Point> {
        let (x, y) = (f64::from(p.x), f64::from(p.y));
        let w = self.row(2, x, y);
        (w >= NEAR).then(|| {
            Point::new(
                (self.row(0, x, y) / w) as f32,
                (self.row(1, x, y) / w) as f32,
            )
        })
    }

    /// `self` after `inner`.
    pub fn after(&self, inner: &Projective) -> Projective {
        let mut out = [0.0; 9];
        for (i, v) in out.iter_mut().enumerate() {
            *v = (0..3)
                .map(|k| self.0[i / 3 * 3 + k] * inner.0[k * 3 + i % 3])
                .sum();
        }
        Projective(out)
    }

    pub fn determinant(&self) -> f64 {
        let [a, b, c, d, e, f, g, h, i] = self.0;
        a * (e * i - f * h) - b * (d * i - f * g) + c * (d * h - e * g)
    }

    /// The inverse map (its `w` is the reciprocal of this one's); `None`
    /// for a plane seen edge-on.
    pub fn invert(&self) -> Option<Projective> {
        let [a, b, c, d, e, f, g, h, i] = self.0;
        let det = self.determinant();
        if !det.is_finite() || det.abs() < 1e-9 {
            return None;
        }
        Some(Projective(
            [
                e * i - f * h,
                c * h - b * i,
                b * f - c * e,
                f * g - d * i,
                a * i - c * g,
                c * d - a * f,
                d * h - e * g,
                b * g - a * h,
                a * e - b * d,
            ]
            .map(|v| v / det),
        ))
    }

    /// The point `p` is the image of (nothing behind the viewer is).
    pub fn source(&self, p: Point) -> Option<Point> {
        let inv = self.invert()?;
        let (x, y) = (f64::from(p.x), f64::from(p.y));
        let w = inv.row(2, x, y);
        (w > 0.0).then(|| Point::new((inv.row(0, x, y) / w) as f32, (inv.row(1, x, y) / w) as f32))
    }

    /// The outline of the image of `r`, cut where it passes the viewer.
    pub fn outline(&self, r: &Rect) -> Vec<Point> {
        let at = corners(r).map(|p| {
            let (x, y) = (f64::from(p.x), f64::from(p.y));
            [self.row(0, x, y), self.row(1, x, y), self.row(2, x, y)]
        });
        let mut out = Vec::with_capacity(5);
        for (k, a) in at.iter().enumerate() {
            let b = &at[(k + 1) % 4];
            let mut push = |q: [f64; 3]| {
                out.push(Point::new((q[0] / q[2]) as f32, (q[1] / q[2]) as f32));
            };
            if a[2] >= NEAR {
                push(*a);
            }
            if (a[2] >= NEAR) != (b[2] >= NEAR) {
                let t = (NEAR - a[2]) / (b[2] - a[2]);
                push(std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t));
            }
        }
        out
    }

    /// The bounding box of the image of `r` (empty when none of it shows).
    pub fn apply_bounds(&self, r: &Rect) -> Rect {
        let mut pts = self.outline(r).into_iter();
        let Some(first) = pts.next() else {
            return Rect::new(r.x, r.y, 0.0, 0.0);
        };
        let (mut a, mut b) = (first, first);
        for p in pts {
            a = Point::new(a.x.min(p.x), a.y.min(p.y));
            b = Point::new(b.x.max(p.x), b.y.max(p.y));
        }
        Rect::new(a.x, a.y, b.x - a.x, b.y - a.y)
    }

    /// How much larger the surroundings of `p` come out (square root of the
    /// area factor); 1 where the map is undefined.
    pub fn scale_at(&self, p: Point) -> f32 {
        let (x, y) = (f64::from(p.x), f64::from(p.y));
        let w = self.row(2, x, y);
        if w < NEAR {
            return 1.0;
        }
        let area = self.determinant().abs() / (w * w * w);
        if area.is_finite() {
            area.sqrt() as f32
        } else {
            1.0
        }
    }
}

fn corners(r: &Rect) -> [Point; 4] {
    [
        r.origin(),
        Point::new(r.max_x(), r.y),
        Point::new(r.max_x(), r.max_y()),
        Point::new(r.x, r.max_y()),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: Point, x: f32, y: f32) -> bool {
        (a.x - x).abs() < 1e-3 && (a.y - y).abs() < 1e-3
    }

    #[test]
    fn perspective_and_turns() {
        let m = Mat4::perspective(100.0).after(&Mat4::rotate([0.0, 1.0, 0.0], 60.0));
        // x = 50 turns 60° away: x' = 25, z = -43.3, w = 1.433.
        let p = m.plane().apply(Point::new(50.0, 10.0)).unwrap();
        assert!(near(p, 25.0 / 1.4330127, 10.0 / 1.4330127), "{p:?}");
        let back = m.plane().source(p).unwrap();
        assert!(near(back, 50.0, 10.0), "{back:?}");
        assert!(!m.back_facing());
        assert!(Mat4::rotate([0.0, 1.0, 0.0], 180.0).back_facing());
        assert!(!Mat4::scale(-1.0, 1.0, 1.0).back_facing());
        // Edge-on: nothing maps back.
        let edge = Mat4::rotate([0.0, 1.0, 0.0], 90.0).plane();
        assert!(edge.source(Point::ZERO).is_none());
    }

    #[test]
    fn what_passes_the_viewer_is_cut() {
        // The right half comes closer than the viewer (z > 100).
        let m = Mat4::perspective(100.0).after(&Mat4::rotate([0.0, 1.0, 0.0], -90.0 + 1e-3));
        let p = m.plane();
        assert!(p.apply(Point::new(200.0, 0.0)).is_none());
        assert!(p.outline(&Rect::new(-200.0, 0.0, 400.0, 10.0)).len() >= 4);
        assert_eq!(p.outline(&Rect::new(150.0, 0.0, 10.0, 10.0)).len(), 0);
    }
}
