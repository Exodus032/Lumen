//! Which running CSS animations and transitions need frames.
//!
//! The values of an animation that cannot show are not worth a style update
//! per frame: nobody sees it, and script asking for a computed value or a
//! box gets the current one because the question itself advances the
//! animations the answer depends on ([`DocState::update_style_query`]). Browsers do the same
//! (Chrome throttles animations of elements outside the viewport and of
//! hidden pages). `animation*`/`transition*` events do not depend on this:
//! script's timers fire them.
//!
//! An element's animation can show when it changes layout (which may move
//! anything), or when some visible fragment of the element's subtree lies in
//! or near the viewport — for an animated `transform`, anywhere the
//! animation can take the subtree.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use lumen_common::dom::{Document, NodeId};
use lumen_common::geom::{Point, Rect};
use lumen_common::layout::FragmentKind;
use lumen_common::style::{
    Display, MotionTarget, StyleChange, StyleDamage, TransformReach, Visibility,
};

use crate::engine::FRAME_INTERVAL;
use crate::state::DocState;

/// Animations advance at most this often: once per frame, whose deadline
/// may come a little early.
const TICK_INTERVAL: Duration = Duration::from_millis(12);
/// A task's style updates for single elements before one advances every
/// animation that is behind: this many, and one more per so many
/// animations (what an update costs apart from its elements).
const MAX_SINGLES: usize = 4;
const PER_SINGLE: usize = 16;
/// How far outside the viewport an animation still runs, so that one
/// scrolled into view shows no stale frame.
const NEARBY: f32 = 200.0;
/// How long a change that only shows outside of that may wait to be painted
/// with others.
pub(crate) const UNSEEN: Duration = Duration::from_millis(500);
/// Changes of more elements, or with more fragments in them, are painted at
/// once rather than looked for.
const MAX_UNSEEN: usize = 16;
const MAX_UNSEEN_FRAGMENTS: usize = 1000;
/// How often animations that others move are looked at again.
const REPLAN: Duration = Duration::from_millis(100);

/// What an answer to script depends on.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Asked {
    /// The style or box of a node: its own and its ancestors' styles.
    Node(NodeId),
    /// Where any box is.
    Boxes,
    /// How large boxes are, and how far something is scrolled: what hidden
    /// animations move has no part in it.
    Sizes,
}

struct Target {
    motion: MotionTarget,
    shows: bool,
    /// Script last saw it advance then, in that task: a task sees one
    /// instant, however long it runs (cloudflare.com's scroll effects ask
    /// hundreds of times per frame, each longer than a tick when every one
    /// advances).
    asked: Option<Instant>,
    task: u64,
}

/// The running animations, as of the last look at the layout.
#[derive(Default)]
pub(crate) struct MotionPlan {
    /// Ascending by element.
    targets: Vec<Target>,
    /// Something changed that may move an element into or out of view.
    pub stale: bool,
    /// The last look.
    planned: Option<Instant>,
    /// When a frame last advanced animations, and when a question from
    /// script did on a page that is not visible.
    ticked: Option<Instant>,
    asked: Option<Instant>,
    /// The number of the running task, and whether a question of its
    /// advanced the animations of a page that is not visible.
    task: u64,
    answered: bool,
    /// Style updates of the running task for single elements.
    singles: usize,
    /// Runs that ended before this have settled for script.
    settled: Option<Instant>,
}

impl MotionPlan {
    /// The elements whose animations are due at `now`: the ones that show,
    /// and any whose end settles its style.
    pub(crate) fn due(&self, now: Instant) -> Vec<NodeId> {
        if !elapsed(self.ticked, now) {
            return Vec::new();
        }
        self.targets
            .iter()
            .filter(|t| (t.shows && t.motion.from <= now) || t.motion.end.is_some_and(|e| e <= now))
            .map(|t| t.motion.node)
            .collect()
    }

    /// No animation runs, or for a frame (`framed`) none is due.
    pub(crate) fn at_rest(&self, framed: bool) -> bool {
        self.targets.is_empty() && !self.stale || framed && self.due(Instant::now()).is_empty()
    }

    /// On a page that is not visible nobody keeps the list: everything
    /// advances before script gets an answer.
    pub(crate) fn behind(&self, now: Instant) -> bool {
        !self.answered && elapsed(self.asked, now) && (self.stale || !self.targets.is_empty())
    }

    /// The elements whose animations do not show, are behind, and matter
    /// for what script asks. The caller advances them to `now`.
    pub(crate) fn take_behind(
        &mut self,
        asked: Asked,
        doc: &Document,
        now: Instant,
    ) -> Vec<NodeId> {
        let task = self.task;
        let mut stale = false;
        let mut advance = |t: &mut Target| {
            let answered = t.task == task && t.asked.is_some();
            if t.shows || answered || !elapsed(t.asked, now) {
                return None;
            }
            (t.asked, t.task) = (Some(now), task);
            stale |= t.motion.fresh || t.motion.end.is_some_and(|e| e <= now);
            Some(t.motion.node)
        };
        let nodes: Vec<NodeId> = if self.targets.is_empty() || asked == Asked::Sizes {
            // (What changes layout always shows.)
            return Vec::new();
        } else if self.singles >= MAX_SINGLES + self.targets.len() / PER_SINGLE {
            // A loop over many elements: all at once is cheaper.
            self.targets.iter_mut().filter_map(advance).collect()
        } else if let Asked::Node(node) = asked {
            let chain = std::iter::successors(Some(node), |&n| doc.flat_parent(n));
            chain
                .filter_map(|n| {
                    let i = self.targets.binary_search_by_key(&n, |t| t.motion.node);
                    advance(&mut self.targets[i.ok()?])
                })
                .collect()
        } else {
            let moving = |t: &&mut Target| t.motion.transform.is_some();
            let targets = self.targets.iter_mut().filter(moving);
            targets.filter_map(advance).collect()
        };
        self.stale |= stale;
        self.singles += usize::from(!nodes.is_empty());
        nodes
    }

    /// The elements with a run that ended since the last call: script's
    /// timers fire its `animationend`/`transitionend` without waiting for
    /// the frame, and what the listener reads must be the final style.
    pub(crate) fn settle(&mut self, now: Instant) -> Vec<NodeId> {
        let since = self.settled.replace(now);
        self.targets
            .iter()
            .filter(|t| {
                t.motion
                    .end
                    .is_some_and(|e| e <= now && since.is_none_or(|s| e > s))
            })
            .map(|t| t.motion.node)
            .collect()
    }

    /// Another task starts.
    pub(crate) fn new_task(&mut self) {
        self.task += 1;
        self.answered = false;
        self.singles = 0;
    }

    /// Some animations advanced to `now`: in a frame, or for script (then
    /// the ones that show still wait for their frame).
    pub(crate) fn ticked(&mut self, now: Instant, frame: bool) {
        let at = if frame {
            &mut self.ticked
        } else {
            &mut self.asked
        };
        *at = Some(now);
        self.answered |= !frame;
        // A finished run leaves the list; a new transition only shows
        // whatever it does during its first frames.
        self.stale |= self
            .targets
            .iter()
            .any(|t| t.motion.fresh || t.motion.end.is_some_and(|e| e <= now));
    }

    /// An animation moved another: whether that shows is looked at now and
    /// then ([`NEARBY`] leaves time).
    pub(crate) fn moved(&mut self) {
        self.stale |= self.planned.is_none_or(|t| t.elapsed() >= REPLAN);
    }

    /// The elements with something running.
    pub(crate) fn nodes(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.targets.iter().map(|t| t.motion.node)
    }

    /// The next instant an animation needs a rendering update.
    pub(crate) fn deadline(&self) -> Option<Instant> {
        let next = self
            .targets
            .iter()
            .filter_map(|t| {
                if t.shows {
                    Some(t.motion.from)
                } else {
                    t.motion.end
                }
            })
            .min()?;
        Some(match self.ticked {
            Some(t) => next.max(t + FRAME_INTERVAL),
            None => next,
        })
    }
}

fn elapsed(since: Option<Instant>, now: Instant) -> bool {
    since.is_none_or(|t| now.saturating_duration_since(t) >= TICK_INTERVAL)
}

impl DocState {
    /// Look again at what is running and whether it can show, if anything
    /// moved. Waits for a pending layout.
    pub(crate) fn plan_motion(&mut self) {
        if !self.motion_plan.stale || self.layout_dirty {
            return;
        }
        self.motion_plan.stale = false;
        self.motion_plan.planned = Some(Instant::now());
        let targets = self.services.style.motion_targets(&self.styles);
        self.motion_plan.targets = if targets.is_empty() {
            Vec::new()
        } else {
            let fragments = self.fragments_of(&targets);
            let mut parents = Vec::new();
            self.layout.paint_parents(&mut parents);
            targets
                .iter()
                .zip(fragments)
                .map(|(t, own)| Target {
                    motion: *t,
                    shows: t.fresh || self.motion_shows(t, &own, &targets, &parents),
                    asked: None,
                    task: 0,
                })
                .collect()
        };
    }

    /// The fragments of each target, in one pass: those of its
    /// pseudo-elements when only these animate and have boxes.
    fn fragments_of(&self, targets: &[MotionTarget]) -> Vec<Vec<usize>> {
        let slots: HashMap<NodeId, usize> = targets
            .iter()
            .enumerate()
            .map(|(i, t)| (t.node, i))
            .collect();
        let mut out = vec![Vec::new(); targets.len()];
        for (i, f) in self.layout.fragments.iter().enumerate() {
            if let Some(&slot) = f.node.as_ref().and_then(|n| slots.get(n)) {
                out[slot].push(i);
            }
        }
        for (t, own) in targets.iter().zip(&mut out) {
            let Some(style) = self.styles.get(t.node).filter(|_| t.pseudo) else {
                continue;
            };
            let of_pseudo =
                |&i: &usize| !std::sync::Arc::ptr_eq(&self.layout.fragments[i].style, style);
            if own.iter().any(of_pseudo) {
                own.retain(of_pseudo);
            }
        }
        out
    }

    /// Whether target `t` with fragments `own` may show or move something
    /// visible.
    fn motion_shows(
        &self,
        t: &MotionTarget,
        own: &[usize],
        targets: &[MotionTarget],
        parents: &[u32],
    ) -> bool {
        if self.styles.get(t.node).is_none() {
            // Script animates an element that is not in the document, or in
            // a hidden part of it.
            return false;
        }
        // Content of an inline `<svg>` shows as part of its image, and of the
        // images that `<use>` it.
        if own.is_empty()
            && let Some(images) = self.images_showing(t.node)
        {
            return images
                .iter()
                .filter_map(|&svg| {
                    let fragments = &self.layout.fragments;
                    fragments.iter().position(|f| f.node == Some(svg))
                })
                .any(|i| self.subtree_shows(i, None, parents));
        }
        // (Anything else without a box, as `display: contents`, may pass
        // values on.)
        if t.layout || own.is_empty() {
            return true;
        }
        // Under a transparent ancestor (unless that is animating).
        let hidden = self.doc.ancestors(t.node).any(|a| {
            self.styles.get(a).is_some_and(|s| s.opacity <= 0.0)
                && targets.binary_search_by_key(&a, |t| t.node).is_err()
        });
        !hidden
            && own
                .iter()
                .any(|&i| self.subtree_shows(i, t.transform.as_ref(), parents))
    }

    /// Whether nothing that `changes` paint differently, without moving any
    /// boxes, lies near the viewport. (Says no where that takes long to find
    /// out.)
    pub(crate) fn changes_unseen(&self, changes: &[StyleChange]) -> bool {
        let changed = |c: &&StyleChange| c.damage != StyleDamage::None;
        let mut nodes: Vec<NodeId> = Vec::new();
        for c in changes.iter().filter(changed) {
            if c.damage == StyleDamage::Relayout {
                return false;
            }
            if !nodes.contains(&c.node) {
                if nodes.len() == MAX_UNSEEN {
                    return false;
                }
                nodes.push(c.node);
            }
        }
        if nodes.is_empty() || self.transition.is_some() {
            return false;
        }
        let mut found = vec![false; nodes.len()];
        let mut work = MAX_UNSEEN_FRAGMENTS;
        for (i, f) in self.layout.fragments.iter().enumerate() {
            let Some(k) = f.node.and_then(|n| nodes.iter().position(|&of| of == n)) else {
                continue;
            };
            found[k] = true;
            let inside = self.layout.subtree_end(i) - i;
            if inside > work || self.subtree_shows(i, None, &[]) {
                return false;
            }
            work -= inside;
        }
        // (Without a box it may be drawn by something else.)
        found.iter().all(|&f| f)
    }

    /// Whether `node` has boxes, and none of them lies near the viewport.
    /// `parents`: room for [`LayoutTree::paint_parents`], filled when empty.
    pub(crate) fn out_of_view(&self, node: NodeId, parents: &mut Vec<u32>) -> bool {
        if parents.is_empty() {
            self.layout.paint_parents(parents);
        }
        let of_node = |(_, f): &(usize, &lumen_common::layout::Fragment)| f.node == Some(node);
        let mut own = self.layout.fragments.iter().enumerate().filter(of_node);
        let first = own.next();
        let shows = |(i, _): (usize, _)| self.subtree_shows(i, None, parents);
        first.is_some_and(|first| !shows(first) && !own.any(shows))
    }

    /// The inline `<svg>` images `node`'s style is drawn in; `None` when it
    /// is no SVG content.
    fn images_showing(&self, node: NodeId) -> Option<Vec<NodeId>> {
        let outermost = crate::svg::outermost_svg_of(&self.doc, node)?;
        // (A `<use>` names what it copies.)
        let named = std::iter::successors(Some(node), |&n| {
            self.doc.node(n).parent().filter(|_| n != outermost)
        })
        .any(|n| self.doc.element(n).is_some_and(|e| e.id().is_some()));
        let mut images = if named {
            self.svgs_using_others()
        } else {
            Vec::new()
        };
        images.push(outermost);
        Some(images)
    }

    /// Whether a visible fragment of the subtree at `root` is painted near
    /// the viewport and what clips it, wherever a transform within `reach`
    /// moves it.
    /// `parents`: [`LayoutTree::paint_parents`].
    fn subtree_shows(&self, root: usize, reach: Option<&TransformReach>, parents: &[u32]) -> bool {
        let (layout, geometry) = (&self.layout, &self.geometry);
        let end = layout.subtree_end(root);
        let visible = (root..end).filter(|&i| {
            let f = &layout.fragments[i];
            f.style.visibility == Visibility::Visible && !f.rect.is_empty()
        });
        let view = &self.viewport;
        let at = if layout.viewport_fixed_in(root, geometry) {
            Point::ZERO
        } else {
            view.scroll
        };
        let near = Rect::new(
            at.x - NEARBY,
            at.y - NEARBY,
            view.size.width + 2.0 * NEARBY,
            view.size.height + 2.0 * NEARBY,
        );
        // Nothing shows outside of the boxes that clip it.
        let Some(near) = layout.within_clips(root, parents, geometry, near, NEARBY) else {
            return false;
        };
        let Some(reach) = reach else {
            return (visible.map(|i| layout.painted_rect_in(i, geometry)))
                .reduce(|a, b| a.union(&b))
                .is_some_and(|bounds| near.intersects(&bounds));
        };
        let own = &layout.fragments[root];
        if own.style.display == Display::Inline && own.kind == FragmentKind::Box {
            return true;
        }
        // Where the subtree is before its own transform: what other
        // transforms inside move is known as painted now.
        let inside = layout.transforms.iter();
        let inside = inside.skip_while(|(id, _)| id.index() <= root);
        let turned = inside.take_while(|(id, _)| id.index() < end).count() > 0;
        let back = turned.then(|| layout.painted_map(root, geometry).invert());
        let from = layout.shifted_rect_in(root, geometry);
        let shift = Point::new(from.x - own.rect.x, from.y - own.rect.y);
        let bounds = visible.map(|i| match &back {
            None => {
                let r = layout.shifted_rect_in(i, geometry);
                Some(r.translate(-shift.x, -shift.y))
            }
            Some(Some(back)) => Some(back.apply_bounds(&layout.painted_rect_in(i, geometry))),
            // Flat now: no telling.
            Some(None) => None,
        });
        let Some(bounds) = bounds.reduce(|a, b| Some(a?.union(&b?))) else {
            return false;
        };
        let Some(bounds) = bounds else {
            return true;
        };
        let base = own.rect;
        let origin = own.style.transform_origin;
        let origin = Point::new(
            base.x + origin.x.resolve(base.width),
            base.y + origin.y.resolve(base.height),
        );
        let far = |a: f32, b: f32, o: f32| (a - o).abs().max((b - o).abs());
        let distance =
            far(bounds.x, bounds.max_x(), origin.x).hypot(far(bounds.y, bounds.max_y(), origin.y));
        let r = reach.scale * distance + reach.px + reach.percent * base.width.max(base.height);
        let bounds = Rect::new(origin.x - r, origin.y - r, 2.0 * r, 2.0 * r);
        // As the boxes around it paint it, which scroll it on the way.
        let parent = parents.get(root).map(|&p| p as usize);
        let bounds = match parent.filter(|&p| p < root) {
            Some(p) => {
                let around = layout.shifted_rect_in(p, geometry);
                let rect = &layout.fragments[p].rect;
                let by = Point::new(shift.x - (around.x - rect.x), shift.y - (around.y - rect.y));
                layout.painted_in(p, &bounds.translate(by.x, by.y), geometry)
            }
            None => bounds.translate(shift.x, shift.y),
        };
        near.intersects(&bounds)
    }
}

#[cfg(test)]
mod tests {
    use lumen_common::dom::Document;

    use super::*;

    /// A question of script advances the hidden animations its answer
    /// depends on: those of the node and around it, once per task.
    #[test]
    fn questions_advance_only_what_they_depend_on() {
        let mut doc = Document::new(lumen_common::Url::parse("about:blank").unwrap());
        let mut add = |parent| {
            let node = doc.create_element("div", Vec::new());
            doc.append_child(parent, node);
            node
        };
        let outer = add(NodeId::ROOT);
        let inner = add(outer);
        let other = add(NodeId::ROOT);
        let shown = add(NodeId::ROOT);
        let now = Instant::now();
        let target = |node, shows| Target {
            motion: MotionTarget {
                node,
                pseudo: false,
                layout: false,
                transform: None,
                from: now,
                end: None,
                fresh: false,
            },
            shows,
            asked: None,
            task: 0,
        };
        let mut plan = MotionPlan {
            targets: vec![
                target(outer, false),
                target(other, false),
                target(shown, true),
            ],
            ..MotionPlan::default()
        };
        // Nothing to do for a frame that comes too soon, or for none.
        plan.ticked(now, true);
        let soon = Instant::now().duration_since(now) < TICK_INTERVAL / 2;
        assert!(!soon || plan.at_rest(true));
        plan.ticked = None;
        assert!(!plan.at_rest(true) && !plan.at_rest(false));
        assert!(MotionPlan::default().at_rest(false));
        plan.new_task();
        let ask = |plan: &mut MotionPlan, node, at| plan.take_behind(Asked::Node(node), &doc, at);
        assert_eq!(ask(&mut plan, inner, now), [outer]);
        let later = now + TICK_INTERVAL;
        assert_eq!(ask(&mut plan, inner, later), []);
        assert_eq!(ask(&mut plan, shown, later), []);
        assert_eq!(ask(&mut plan, other, later), [other]);
        plan.new_task();
        assert_eq!(plan.take_behind(Asked::Sizes, &doc, later), []);
        assert_eq!(ask(&mut plan, inner, later), [outer]);
    }
}
