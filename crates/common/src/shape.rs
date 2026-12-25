//! `shape()` (CSS Shapes 2): the commands of a path in lengths and
//! percentages of its box.

use crate::geom::{Point, Rect};
use crate::style::LengthPercentage;

/// What a control point is relative to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlOrigin {
    Start,
    End,
    /// The top left corner of the box.
    Origin,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Control<L> {
    pub at: (L, L),
    /// `None`: not said (`by`: the start, `to`: the box).
    pub from: Option<ControlOrigin>,
}

/// One command; `by`: relative to where the last one ended.
#[derive(Clone, Debug, PartialEq)]
pub enum ShapeCommand<L> {
    Move {
        by: bool,
        to: (L, L),
    },
    Line {
        by: bool,
        to: (L, L),
    },
    Horizontal {
        by: bool,
        to: L,
    },
    Vertical {
        by: bool,
        to: L,
    },
    Curve {
        by: bool,
        to: (L, L),
        first: Control<L>,
        second: Option<Control<L>>,
    },
    Smooth {
        by: bool,
        to: (L, L),
        second: Option<Control<L>>,
    },
    Arc {
        by: bool,
        to: (L, L),
        radii: (L, L),
        clockwise: bool,
        large: bool,
        /// Degrees.
        rotate: f32,
    },
    Close,
}

impl<L> ShapeCommand<L> {
    pub fn map<M>(&self, f: &impl Fn(&L) -> M) -> ShapeCommand<M> {
        use ShapeCommand as C;
        let two = |p: &(L, L)| (f(&p.0), f(&p.1));
        let control = |c: &Control<L>| Control {
            at: two(&c.at),
            from: c.from,
        };
        match self {
            C::Move { by, to } => C::Move {
                by: *by,
                to: two(to),
            },
            C::Line { by, to } => C::Line {
                by: *by,
                to: two(to),
            },
            C::Horizontal { by, to } => C::Horizontal { by: *by, to: f(to) },
            C::Vertical { by, to } => C::Vertical { by: *by, to: f(to) },
            C::Curve {
                by,
                to,
                first,
                second,
            } => C::Curve {
                by: *by,
                to: two(to),
                first: control(first),
                second: second.as_ref().map(control),
            },
            C::Smooth { by, to, second } => C::Smooth {
                by: *by,
                to: two(to),
                second: second.as_ref().map(control),
            },
            C::Arc {
                by,
                to,
                radii,
                clockwise,
                large,
                rotate,
            } => C::Arc {
                by: *by,
                to: two(to),
                radii: two(radii),
                clockwise: *clockwise,
                large: *large,
                rotate: *rotate,
            },
            C::Close => C::Close,
        }
    }
}

/// The outline of `commands` over box `b` as one polygon: curves are
/// sampled, subpaths joined by bridges that are retraced.
pub fn outline(
    from: &(LengthPercentage, LengthPercentage),
    commands: &[ShapeCommand<LengthPercentage>],
    b: Rect,
) -> Vec<Point> {
    use ShapeCommand as C;
    type Pair = (LengthPercentage, LengthPercentage);
    let size = |p: &Pair| Point::new(p.0.resolve(b.width), p.1.resolve(b.height));
    let add = |a: Point, b: Point| Point::new(a.x + b.x, a.y + b.y);
    let end = |cur: Point, by: bool, to: &Pair| {
        let p = size(to);
        if by { add(cur, p) } else { p }
    };
    let control = |c: &Control<LengthPercentage>, by: bool, cur: Point, to: Point| {
        let p = size(&c.at);
        match (c.from, by) {
            (Some(ControlOrigin::Start), _) | (None, true) => add(cur, p),
            (Some(ControlOrigin::End), _) => add(to, p),
            _ => p,
        }
    };
    let mut paths: Vec<Vec<Point>> = Vec::new();
    let mut cur = size(from);
    paths.push(vec![cur]);
    // The last control point, which a smooth curve mirrors: of a cubic one,
    // of a quadratic one.
    let (mut cubic, mut quadratic): (Option<Point>, Option<Point>) = (None, None);
    for command in commands {
        let (was_cubic, was_quadratic) = (cubic.take(), quadratic.take());
        let path = paths.last_mut().expect("started above");
        let mirrored = |c: Option<Point>, cur: Point| {
            c.map_or(cur, |c| Point::new(2.0 * cur.x - c.x, 2.0 * cur.y - c.y))
        };
        match command {
            C::Move { by, to } => {
                cur = end(cur, *by, to);
                paths.push(vec![cur]);
            }
            C::Line { by, to } => {
                cur = end(cur, *by, to);
                path.push(cur);
            }
            C::Horizontal { by, to } => {
                let x = to.resolve(b.width);
                cur.x = if *by { cur.x + x } else { x };
                path.push(cur);
            }
            C::Vertical { by, to } => {
                let y = to.resolve(b.height);
                cur.y = if *by { cur.y + y } else { y };
                path.push(cur);
            }
            C::Curve {
                by,
                to,
                first,
                second,
            } => {
                let to = end(cur, *by, to);
                let c1 = control(first, *by, cur, to);
                match second {
                    Some(second) => {
                        let c2 = control(second, *by, cur, to);
                        bezier(path, [cur, c1, c2, to]);
                        cubic = Some(c2);
                    }
                    None => {
                        quad(path, cur, c1, to);
                        quadratic = Some(c1);
                    }
                }
                cur = to;
            }
            C::Smooth { by, to, second } => {
                let to = end(cur, *by, to);
                match second {
                    Some(second) => {
                        let c1 = mirrored(was_cubic, cur);
                        let c2 = control(second, *by, cur, to);
                        bezier(path, [cur, c1, c2, to]);
                        cubic = Some(c2);
                    }
                    None => {
                        let c = mirrored(was_quadratic, cur);
                        quad(path, cur, c, to);
                        quadratic = Some(c);
                    }
                }
                cur = to;
            }
            C::Arc {
                by,
                to,
                radii,
                clockwise,
                large,
                rotate,
            } => {
                let to = end(cur, *by, to);
                // (Percentages are of the diagonal, as in `circle()`.)
                let diagonal = b.width.hypot(b.height) / std::f32::consts::SQRT_2;
                let r = (radii.0.resolve(diagonal), radii.1.resolve(diagonal));
                arc(path, cur, to, r, *rotate, *large, *clockwise);
                cur = to;
            }
            C::Close => {
                cur = path[0];
                paths.push(vec![cur]);
            }
        }
    }
    paths.retain(|p| p.len() > 1);
    let mut out = Vec::new();
    for p in &paths {
        out.extend_from_slice(p);
        out.push(p[0]);
    }
    out.extend(paths.iter().rev().skip(1).map(|p| p[0]));
    out.into_iter()
        .map(|p| Point::new(b.x + p.x, b.y + p.y))
        .collect()
}

/// The part of an image of `size` that `object-view-box` shows, in the
/// image's pixels; `None`: all of it.
pub fn view_box(style: &crate::style::ComputedStyle, size: (f32, f32)) -> Option<Rect> {
    let text = style.property_text("object-view-box")?;
    let (name, rest) = text.split_once('(')?;
    let edges = rest.strip_suffix(')')?.split(" round ").next()?;
    let (w, h) = size;
    let mut v = [None; 4];
    let words: Vec<&str> = edges.split_whitespace().collect();
    let length = |t: &str, basis: f32| {
        let number = |t: &str| t.trim().parse::<f32>().ok();
        match (t.strip_suffix('%'), t.strip_suffix("px")) {
            (Some(p), _) => Some(number(p)? / 100.0 * basis),
            (_, Some(p)) => number(p),
            _ => number(t).filter(|n| *n == 0.0),
        }
    };
    // (Of width and height, in the order the function takes them.)
    let bases = if name == "xywh" {
        [w, h, w, h]
    } else {
        [h, w, h, w]
    };
    let pick: &[usize] = match words.len() {
        1 => &[0, 0, 0, 0],
        2 => &[0, 1, 0, 1],
        3 => &[0, 1, 2, 1],
        4 => &[0, 1, 2, 3],
        _ => return None,
    };
    for (k, &i) in pick.iter().enumerate() {
        v[k] = length(words[i], bases[k]);
    }
    let rect = match name {
        "inset" => {
            let [t, r, b, l] = [v[0]?, v[1]?, v[2]?, v[3]?];
            Rect::new(l, t, w - l - r, h - t - b)
        }
        "rect" => {
            let edge = |i: usize, auto: f32| {
                if words.get(i) == Some(&"auto") {
                    Some(auto)
                } else {
                    v[i]
                }
            };
            let [t, r, b, l] = [edge(0, 0.0)?, edge(1, w)?, edge(2, h)?, edge(3, 0.0)?];
            Rect::new(l, t, r - l, b - t)
        }
        "xywh" => Rect::new(v[0]?, v[1]?, v[2]?, v[3]?),
        _ => return None,
    };
    (rect.width > 0.0 && rect.height > 0.0).then_some(rect)
}

fn steps(points: &[Point]) -> usize {
    let len: f32 = points
        .windows(2)
        .map(|w| (w[1].x - w[0].x).hypot(w[1].y - w[0].y))
        .sum();
    ((len / 3.0).ceil() as usize).clamp(1, 64)
}

fn bezier(path: &mut Vec<Point>, p: [Point; 4]) {
    let n = steps(&p);
    for i in 1..=n {
        let t = i as f32 / n as f32;
        let u = 1.0 - t;
        let k = [u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t];
        let sum = |f: fn(&Point) -> f32| (0..4).map(|i| k[i] * f(&p[i])).sum();
        path.push(Point::new(sum(|p| p.x), sum(|p| p.y)));
    }
}

fn quad(path: &mut Vec<Point>, a: Point, c: Point, b: Point) {
    let between = |p: Point| {
        let mix = |p: f32, c: f32| p + (c - p) * 2.0 / 3.0;
        Point::new(mix(p.x, c.x), mix(p.y, c.y))
    };
    bezier(path, [a, between(a), between(b), b]);
}

/// An elliptical arc (SVG 2, B.2.4).
fn arc(
    path: &mut Vec<Point>,
    a: Point,
    b: Point,
    (rx, ry): (f32, f32),
    degrees: f32,
    large: bool,
    clockwise: bool,
) {
    let (mut rx, mut ry) = (rx.abs(), ry.abs());
    if rx < 1e-6 || ry < 1e-6 || (a.x == b.x && a.y == b.y) {
        path.push(b);
        return;
    }
    let (sin, cos) = degrees.to_radians().sin_cos();
    let (dx, dy) = ((a.x - b.x) / 2.0, (a.y - b.y) / 2.0);
    let (x, y) = (cos * dx + sin * dy, -sin * dx + cos * dy);
    let over = (x / rx).powi(2) + (y / ry).powi(2);
    if over > 1.0 {
        rx *= over.sqrt();
        ry *= over.sqrt();
    }
    let (rx2, ry2) = (rx * rx, ry * ry);
    let below = rx2 * y * y + ry2 * x * x;
    let k = ((rx2 * ry2 - below) / below).max(0.0).sqrt();
    let k = if large == clockwise { -k } else { k };
    let (cx1, cy1) = (k * rx * y / ry, -k * ry * x / rx);
    let cx = cos * cx1 - sin * cy1 + (a.x + b.x) / 2.0;
    let cy = sin * cx1 + cos * cy1 + (a.y + b.y) / 2.0;
    let from = ((y - cy1) / ry).atan2((x - cx1) / rx);
    let to = ((-y - cy1) / ry).atan2((-x - cx1) / rx);
    let full = std::f32::consts::TAU;
    let mut sweep = to - from;
    if clockwise && sweep < 0.0 {
        sweep += full;
    } else if !clockwise && sweep > 0.0 {
        sweep -= full;
    }
    let n = ((sweep.abs() * rx.max(ry) / 3.0).ceil() as usize).clamp(4, 128);
    for i in 1..n {
        let (s, c) = (from + sweep * i as f32 / n as f32).sin_cos();
        path.push(Point::new(
            cx + rx * c * cos - ry * s * sin,
            cy + rx * c * sin + ry * s * cos,
        ));
    }
    path.push(b);
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOX: Rect = Rect {
        x: 10.0,
        y: 20.0,
        width: 200.0,
        height: 100.0,
    };

    fn px(x: f32, y: f32) -> (LengthPercentage, LengthPercentage) {
        (LengthPercentage::Px(x), LengthPercentage::Px(y))
    }

    #[test]
    fn lines_follow_the_box() {
        let all = (
            LengthPercentage::Percent(1.0),
            LengthPercentage::Percent(1.0),
        );
        let points = outline(
            &px(0.0, 0.0),
            &[
                ShapeCommand::Horizontal {
                    by: false,
                    to: LengthPercentage::Percent(0.5),
                },
                ShapeCommand::Line { by: false, to: all },
                ShapeCommand::Close,
            ],
            BOX,
        );
        let at: Vec<(f32, f32)> = points.iter().map(|p| (p.x, p.y)).collect();
        assert_eq!(
            at,
            [(10.0, 20.0), (110.0, 20.0), (210.0, 120.0), (10.0, 20.0)]
        );
    }

    #[test]
    fn arcs_turn_the_way_they_say() {
        let half = |clockwise| {
            let arc = ShapeCommand::Arc {
                by: true,
                to: px(100.0, 0.0),
                radii: px(50.0, 50.0),
                clockwise,
                large: false,
                rotate: 0.0,
            };
            let points = outline(&px(0.0, 50.0), &[arc], BOX);
            points.iter().map(|p| p.y).fold(f32::MAX, f32::min)
        };
        assert!((half(true) - 20.0).abs() < 0.5);
        assert!((half(false) - 70.0).abs() < 0.5);
    }
}
