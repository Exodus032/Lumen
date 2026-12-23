//! Where boxes with a `transform` that is not axis-aligned end up.
//!
//! Layout geometry is flat and unrotated. The axis-aligned part of every
//! transform (translations, positive scales) and the scroll offsets map each
//! fragment to its *plane* ([`LayoutTree::plane_transforms`]); the rest is a
//! map applied to a whole plane at once: a box that rotates, skews or leaves
//! the page starts a plane of its own, drawn as a layer through
//! [`Plane::layer`]. Children of a `transform-style: preserve-3d` box share
//! one space with it (a *scene*, CSS Transforms 2 §4): their planes lie
//! beside its own, not inside it, and paint in order of depth. Painting,
//! hit testing and geometry queries read the same table.

use std::cmp::Ordering;

use crate::geom::{AxisTransform, Point};
use crate::layout::{Fragment, FragmentKind, LayoutTree};
use crate::matrix::{Mat4, Projective};
use crate::style::{Display, transform_mat4};

/// No scene, no parent.
const NONE: u32 = u32::MAX;

/// A layer of the page drawn through a map.
#[derive(Clone, Debug)]
pub struct Plane {
    /// The fragment that starts it.
    pub frag: u32,
    /// From the plane to the layer around it.
    pub layer: Projective,
    /// From the plane to the page.
    pub map: Projective,
    /// The scene it belongs to (its root fragment); `u32::MAX` for a plane
    /// that is flat content of the layer around it.
    pub scene: u32,
    /// The box's corners in the scene, projected (x, y, depth).
    corners: [[f64; 3]; 4],
}

/// The planes of a layout tree; none exist without such transforms.
#[derive(Clone, Debug)]
pub struct Planes {
    /// Per fragment, its plane: an index into `list` plus one, 0 = the page.
    of: Vec<u32>,
    list: Vec<Plane>,
    /// `preserve-3d` fragments, ascending, with their scene's root.
    spaces: Vec<(u32, u32)>,
    /// Fragments showing their back with `backface-visibility: hidden`,
    /// ascending.
    hidden: Vec<u32>,
}

/// A `preserve-3d` box while the table is built.
struct Scene {
    root: u32,
    /// From layout coordinates to the scene root's parent.
    world: Mat4,
    /// Maps the scene root's parent coordinates to its painted plane.
    base: Mat4,
    /// The plane around the scene root.
    outer: u32,
}

/// Whether `transform` applies to `f`: boxes, controls and replaced
/// elements, not text and not non-replaced inline boxes.
pub(crate) fn transformable(f: &Fragment) -> bool {
    f.node.is_some()
        && !matches!(f.kind, FragmentKind::Text(_))
        && !(matches!(f.kind, FragmentKind::Box) && f.style.display == Display::Inline)
}

/// The quarter turns of vertical text ([`crate::layout::TextFragment::turn`]).
fn quarters(f: &Fragment) -> i8 {
    match &f.kind {
        FragmentKind::Text(t) => t.turn,
        _ => 0,
    }
}

impl Planes {
    /// The table for `tree`, whose fragments have the paint parents
    /// `parent`, reach their planes by `axis` and are moved by scrolling by
    /// `shifts`; `None` without planes.
    pub(crate) fn new(
        tree: &LayoutTree,
        parent: &[u32],
        axis: Option<&[AxisTransform]>,
        shifts: Option<&[Point]>,
    ) -> Option<Planes> {
        let frags = &tree.fragments;
        if tree.transforms.is_empty()
            || !frags
                .iter()
                .any(|f| f.style.transform_matrix.is_some() || quarters(f) != 0)
        {
            return None;
        }
        let axis_of = |i: usize| axis.map_or(AxisTransform::IDENTITY, |a| a[i]);
        let mut out = Planes {
            of: vec![0; frags.len()],
            list: Vec::new(),
            spaces: Vec::new(),
            hidden: Vec::new(),
        };
        let mut scenes: Vec<(u32, Scene)> = Vec::new();
        for (i, f) in frags.iter().enumerate() {
            let p = parent.get(i).copied().unwrap_or(NONE);
            let around = if p == NONE { 0 } else { out.of[p as usize] };
            out.of[i] = around;
            let turn = quarters(f);
            if turn != 0 {
                out.turn_text(tree, i, turn, &axis_of(i), around);
                continue;
            }
            if !transformable(f) {
                continue;
            }
            // The parent element's box (anonymous boxes in between do not
            // count).
            let mut q = p;
            while q != NONE && frags[q as usize].node.is_none() {
                q = parent[q as usize];
            }
            let space = (q != NONE)
                .then(|| &frags[q as usize])
                .and_then(|a| Some((a, a.style.space.as_deref()?)));
            let ops = f.style.transform_matrix.as_deref();
            let preserve = f.style.space.as_ref().is_some_and(|s| s.preserve);
            let scene = space
                .filter(|(_, s)| s.preserve)
                .and_then(|_| scenes.binary_search_by_key(&q, |(k, _)| *k).ok())
                .map(|k| &scenes[k].1);
            if ops.is_none() && !preserve && scene.is_none() {
                continue;
            }
            // How the box moves in its parent's space.
            let mut own = match (ops, f.style.transform) {
                (Some(ops), _) => transform_mat4(ops, f.style.transform_origin, &f.rect),
                (None, Some(t)) => Mat4::of_axis(&t.resolve(f.style.transform_origin, &f.rect)),
                (None, None) => Mat4::IDENTITY,
            };
            let parent_axis = if p == NONE {
                AxisTransform::IDENTITY
            } else {
                axis_of(p as usize)
            };
            if let Some(shifts) = shifts {
                let outer = if p == NONE {
                    Point::ZERO
                } else {
                    shifts[p as usize]
                };
                let (x, y) = (shifts[i].x - outer.x, shifts[i].y - outer.y);
                own = Mat4::translate(f64::from(x), f64::from(y), 0.0).after(&own);
            }
            if let Some(m) = space.and_then(|(a, s)| s.matrix(&a.rect)) {
                own = m.after(&own);
            }
            let (root, world, base, outer) = match scene {
                Some(s) => (s.root, s.world.after(&own), s.base, s.outer),
                None => (i as u32, own, Mat4::of_axis(&parent_axis), around),
            };
            if f.style.backface_hidden && world.back_facing() {
                out.hidden.push(i as u32);
            }
            if ops.is_some() || (scene.is_some() && f.style.transform.is_some()) {
                let to_plane = Projective::of_axis(&axis_of(i));
                let full = base.after(&world);
                if let Some(from_plane) = to_plane.invert() {
                    let layer = full.plane().after(&from_plane);
                    let area = axis_of(i).apply_rect(&f.rect);
                    if scene.is_some() || !layer.is_identity_on(&area) {
                        let map = match outer {
                            0 => layer,
                            o => out.list[o as usize - 1].map.after(&layer),
                        };
                        let r = &f.rect;
                        out.list.push(Plane {
                            frag: i as u32,
                            layer,
                            map,
                            scene: scene.map_or(NONE, |s| s.root),
                            corners: [
                                (r.x, r.y),
                                (r.max_x(), r.y),
                                (r.max_x(), r.max_y()),
                                (r.x, r.max_y()),
                            ]
                            .map(|(x, y)| full.project(Point::new(x, y))),
                        });
                        out.of[i] = out.list.len() as u32;
                    }
                }
            }
            if preserve {
                out.spaces.push((i as u32, root));
                scenes.push((
                    i as u32,
                    Scene {
                        root,
                        world,
                        base,
                        outer,
                    },
                ));
            }
        }
        (!out.list.is_empty() || !out.hidden.is_empty()).then_some(out)
    }

    /// The plane of the turned text `i`, whose box the axis transform `axis`
    /// maps into the plane `around`.
    fn turn_text(
        &mut self,
        tree: &LayoutTree,
        i: usize,
        turn: i8,
        axis: &AxisTransform,
        around: u32,
    ) {
        let r = axis.apply_rect(&tree.fragments[i].rect);
        let middle = (
            f64::from(r.x) + f64::from(r.width) / 2.0,
            f64::from(r.y) + f64::from(r.height) / 2.0,
        );
        let turned = Mat4::rotate([0.0, 0.0, 1.0], f64::from(turn) * 90.0);
        let layer = turned.about(middle.0, middle.1, 0.0).plane();
        let map = match around {
            0 => layer,
            o => self.list[o as usize - 1].map.after(&layer),
        };
        self.list.push(Plane {
            frag: i as u32,
            layer,
            map,
            scene: NONE,
            corners: [[0.0; 3]; 4],
        });
        self.of[i] = self.list.len() as u32;
    }

    /// The plane fragment `i` starts.
    pub fn started_by(&self, i: u32) -> Option<&Plane> {
        self.list
            .binary_search_by_key(&i, |p| p.frag)
            .ok()
            .map(|k| &self.list[k])
    }

    /// The plane fragment `i` lies in; `None` = the page itself.
    pub fn plane_of(&self, i: usize) -> Option<&Plane> {
        let k = *self.of.get(i)?;
        self.list.get((k as usize).checked_sub(1)?)
    }

    /// Whether fragment `i` turns its hidden back to the viewer.
    pub fn is_hidden(&self, i: u32) -> bool {
        self.hidden.binary_search(&i).is_ok()
    }

    /// The root of the scene the children of fragment `i` move in (`i` is
    /// `preserve-3d`).
    pub fn scene_of(&self, i: u32) -> Option<u32> {
        let k = self.spaces.binary_search_by_key(&i, |s| s.0).ok()?;
        Some(self.spaces[k].1)
    }

    /// Number of scenes.
    pub fn scene_count(&self) -> u32 {
        self.spaces.iter().filter(|(i, root)| i == root).count() as u32
    }

    /// Order the parts of a scene, given in document painting order with
    /// a fragment of the plane each lies in, from the back to the front.
    /// Parts of one plane, and parts that do not cover each other, keep
    /// their order. Planes that cut through each other are ordered by their
    /// middles.
    pub fn sort<T>(&self, parts: Vec<(u32, T)>) -> Vec<(u32, T)> {
        let plane = |i: u32| self.of[i as usize];
        let first = parts.first().map(|p| plane(p.0));
        if parts.iter().all(|p| Some(plane(p.0)) == first) {
            return parts;
        }
        let corners = |i: u32| self.plane_of(i as usize).map(|p| &p.corners);
        let before = |a: u32, b: u32| {
            if plane(a) == plane(b) {
                return Ordering::Equal;
            }
            match (corners(a), corners(b)) {
                (Some(a), Some(b)) => depth_order(a, b),
                // The page's own plane: the scene root without a transform.
                (None, Some(b)) => 0.0f64.partial_cmp(&middle(b)).unwrap_or(Ordering::Equal),
                (Some(a), None) => middle(a).partial_cmp(&0.0).unwrap_or(Ordering::Equal),
                (None, None) => Ordering::Equal,
            }
        };
        let mut rest: Vec<Option<(u32, T)>> = parts.into_iter().map(Some).collect();
        let n = rest.len();
        if n > 96 {
            let mut all: Vec<(u32, T)> = rest.into_iter().flatten().collect();
            all.sort_by(|a, b| {
                let depth = |i: u32| corners(i).map_or(0.0, middle);
                depth(a.0).total_cmp(&depth(b.0))
            });
            return all;
        }
        // Repeatedly take the first part nothing left has to be behind of.
        let mut out = Vec::with_capacity(n);
        while out.len() < n {
            let left = || {
                rest.iter()
                    .enumerate()
                    .filter_map(|(k, r)| Some((k, r.as_ref()?.0)))
            };
            let next = left()
                .find(|&(k, a)| left().all(|(j, b)| j == k || before(b, a) != Ordering::Less))
                .or_else(|| left().next())
                .map(|(k, _)| k);
            match next.and_then(|k| rest[k].take()) {
                Some(part) => out.push(part),
                None => break,
            }
        }
        out
    }
}

fn middle(c: &[[f64; 3]; 4]) -> f64 {
    c.iter().map(|p| p[2]).sum::<f64>() / 4.0
}

/// `Less` when the rectangle `a` lies behind `b` (is painted first).
fn depth_order(a: &[[f64; 3]; 4], b: &[[f64; 3]; 4]) -> Ordering {
    // Apart on the screen: neither covers the other.
    let span = |c: &[[f64; 3]; 4], k: usize| {
        c.iter().fold((f64::MAX, f64::MIN), |(lo, hi), p| {
            (lo.min(p[k]), hi.max(p[k]))
        })
    };
    for k in 0..2 {
        let ((a0, a1), (b0, b1)) = (span(a, k), span(b, k));
        if a1 <= b0 + 1e-3 || b1 <= a0 + 1e-3 {
            return Ordering::Equal;
        }
    }
    let side = |plane: &[[f64; 3]; 4], other: &[[f64; 3]; 4]| -> Option<Ordering> {
        let sub = |p: &[f64; 3], q: &[f64; 3]| [p[0] - q[0], p[1] - q[1], p[2] - q[2]];
        let (u, v) = (sub(&plane[1], &plane[0]), sub(&plane[3], &plane[0]));
        let n = [
            u[1] * v[2] - u[2] * v[1],
            u[2] * v[0] - u[0] * v[2],
            u[0] * v[1] - u[1] * v[0],
        ];
        let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
        // Edge-on: nothing is in front of or behind it.
        if len < 1e-9 || (n[2] / len).abs() < 1e-6 {
            return None;
        }
        let toward = len * n[2].signum();
        let (mut front, mut back) = (false, false);
        for p in other {
            let d = sub(p, &plane[0]);
            let at = (n[0] * d[0] + n[1] * d[1] + n[2] * d[2]) / toward;
            front |= at > 0.01;
            back |= at < -0.01;
        }
        match (front, back) {
            (true, false) => Some(Ordering::Greater),
            (false, true) => Some(Ordering::Less),
            (false, false) => Some(Ordering::Equal),
            (true, true) => None,
        }
    };
    // `other` in front of the plane is painted later.
    side(b, a)
        .or_else(|| side(a, b).map(Ordering::reverse))
        .unwrap_or_else(|| middle(a).partial_cmp(&middle(b)).unwrap_or(Ordering::Equal))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square(z: [f64; 4]) -> [[f64; 3]; 4] {
        [
            [0.0, 0.0, z[0]],
            [10.0, 0.0, z[1]],
            [10.0, 10.0, z[2]],
            [0.0, 10.0, z[3]],
        ]
    }

    #[test]
    fn planes_order_by_what_covers_what() {
        let far = square([-5.0; 4]);
        let near = square([5.0; 4]);
        assert_eq!(depth_order(&far, &near), Ordering::Less);
        assert_eq!(depth_order(&near, &far), Ordering::Greater);
        // Hinged at the left edge and leaning back: behind the flat one,
        // though it touches it.
        let flat = square([0.0; 4]);
        let door = square([0.0, -20.0, -20.0, 0.0]);
        assert_eq!(depth_order(&door, &flat), Ordering::Less);
        assert_eq!(depth_order(&flat, &door), Ordering::Greater);
        // Side by side on the screen: no order.
        let mut aside = near;
        aside.iter_mut().for_each(|p| p[0] += 50.0);
        assert_eq!(depth_order(&aside, &far), Ordering::Equal);
    }
}
