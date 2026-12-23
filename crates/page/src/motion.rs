//! Which running CSS animations and transitions need frames.
//!
//! The values of an animation that cannot show are not worth a style update
//! per frame: nobody sees it, and script asking for a computed value or a
//! box gets the current one because the question itself advances the
//! animation ([`DocState::update_style_query`]). Browsers do the same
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

use lumen_common::dom::NodeId;
use lumen_common::geom::{Point, Rect};
use lumen_common::layout::FragmentKind;
use lumen_common::style::{Display, MotionTarget, TransformReach, Visibility};

use crate::engine::FRAME_INTERVAL;
use crate::state::DocState;

/// Animations advance at most this often: once per frame, whose deadline
/// may come a little early.
const TICK_INTERVAL: Duration = Duration::from_millis(12);
/// How far outside the viewport an animation still runs, so that one
/// scrolled into view shows no stale frame.
const NEARBY: f32 = 200.0;

/// The running animations, as of the last look at the layout.
#[derive(Default)]
pub(crate) struct MotionPlan {
    /// Ascending by element, each with whether it can show.
    targets: Vec<(MotionTarget, bool)>,
    /// Something changed that may move an element into or out of view.
    pub stale: bool,
    /// When a frame last advanced animations, and when a question from
    /// script did.
    ticked: Option<Instant>,
    asked: Option<Instant>,
    /// A question of the running task advanced them: it sees one instant,
    /// however long it runs (cloudflare.com's scroll effects ask hundreds of
    /// times per frame, each longer than a tick when every one advances).
    answered: bool,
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
            .filter(|(t, shows)| (*shows && t.from <= now) || t.end.is_some_and(|e| e <= now))
            .map(|(t, _)| t.node)
            .collect()
    }

    /// Computed values are behind (animations nobody sees are not
    /// advanced): advance everything before answering script.
    pub(crate) fn behind(&self, now: Instant, page_visible: bool) -> bool {
        !self.answered
            && elapsed(self.asked, now)
            && if page_visible {
                self.targets.iter().any(|(_, shows)| !shows)
            } else {
                // Without rendering updates nobody keeps the list.
                self.stale || !self.targets.is_empty()
            }
    }

    /// The elements with a run that ended since the last call: script's
    /// timers fire its `animationend`/`transitionend` without waiting for
    /// the frame, and what the listener reads must be the final style.
    pub(crate) fn settle(&mut self, now: Instant) -> Vec<NodeId> {
        let since = self.settled.replace(now);
        self.targets
            .iter()
            .filter(|(t, _)| {
                t.end
                    .is_some_and(|e| e <= now && since.is_none_or(|s| e > s))
            })
            .map(|(t, _)| t.node)
            .collect()
    }

    /// The elements whose animations do not show.
    pub(crate) fn hidden(&self) -> Vec<NodeId> {
        let hidden = self.targets.iter().filter(|(_, shows)| !shows);
        hidden.map(|(t, _)| t.node).collect()
    }

    /// Another task starts.
    pub(crate) fn new_task(&mut self) {
        self.answered = false;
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
            .any(|(t, _)| t.fresh || t.end.is_some_and(|e| e <= now));
    }

    /// The next instant an animation needs a rendering update.
    pub(crate) fn deadline(&self) -> Option<Instant> {
        let next = self
            .targets
            .iter()
            .filter_map(|(t, shows)| if *shows { Some(t.from) } else { t.end })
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
        let targets = self.services.style.motion_targets(&self.styles);
        self.motion_plan.targets = if targets.is_empty() {
            Vec::new()
        } else {
            let fragments = self.fragments_of(&targets);
            targets
                .iter()
                .zip(fragments)
                .map(|(t, own)| (*t, t.fresh || self.motion_shows(t, &own, &targets)))
                .collect()
        };
    }

    /// The fragments of each target, in one pass.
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
        out
    }

    /// Whether target `t` with fragments `own` may show or move something
    /// visible.
    fn motion_shows(&self, t: &MotionTarget, own: &[usize], targets: &[MotionTarget]) -> bool {
        if t.layout {
            return true;
        }
        if own.is_empty() {
            // Content of an inline `<svg>` shows as part of its image, and
            // of the images that `<use>` it; anything else without a box
            // (`display: contents`) may pass values on.
            return match self.images_showing(t.node) {
                Some(images) => images
                    .iter()
                    .filter_map(|&svg| {
                        let fragments = &self.layout.fragments;
                        fragments.iter().position(|f| f.node == Some(svg))
                    })
                    .any(|i| self.subtree_shows(i, None)),
                None => true,
            };
        }
        // Under a transparent ancestor (unless that is animating).
        let hidden = self.doc.ancestors(t.node).any(|a| {
            self.styles.get(a).is_some_and(|s| s.opacity <= 0.0)
                && targets.binary_search_by_key(&a, |t| t.node).is_err()
        });
        !hidden
            && own
                .iter()
                .any(|&i| self.subtree_shows(i, t.transform.as_ref()))
    }

    /// The inline `<svg>` images `node`'s style is drawn in; `None` when it
    /// is no SVG content.
    fn images_showing(&self, node: NodeId) -> Option<Vec<NodeId>> {
        let outermost = crate::svg::outermost_svg_of(&self.doc, node)?;
        let mut images = self.svgs_using_others();
        images.push(outermost);
        Some(images)
    }

    /// Whether a visible fragment of the subtree at `root` is painted near
    /// the viewport, wherever a transform within `reach` moves it.
    fn subtree_shows(&self, root: usize, reach: Option<&TransformReach>) -> bool {
        let layout = &self.layout;
        let end = layout.subtree_end(root);
        let own = &layout.fragments[root];
        // Rotated boxes around or inside: where they paint is not worked
        // out (nor for other transforms around or inside an animated one).
        let crosses = |i: usize| {
            i < end && (i > root || layout.subtree_end(i) > root) && (i != root || reach.is_none())
        };
        let rotated = layout.fragments[..end].iter().enumerate().any(|(i, f)| {
            (f.style.transform_matrix.is_some() || f.style.space.is_some()) && crosses(i)
        });
        // Bounds of what the subtree paints: as painted, or before its own
        // transform when that one animates.
        let mut bounds: Option<Rect> = None;
        for (i, f) in layout.fragments[root..end].iter().enumerate() {
            if f.style.visibility != Visibility::Visible || f.rect.is_empty() {
                continue;
            }
            let rect = match reach {
                None => layout.painted_rect_in(root + i, &self.geometry),
                Some(_) => layout.shifted_rect_in(root + i, &self.geometry),
            };
            bounds = Some(bounds.map_or(rect, |b| b.union(&rect)));
        }
        let Some(mut bounds) = bounds else {
            return false;
        };
        if rotated {
            return true;
        }
        if let Some(reach) = reach {
            let other = layout.transforms.iter().any(|&(id, _)| crosses(id.index()));
            if other || (own.style.display == Display::Inline && own.kind == FragmentKind::Box) {
                return true;
            }
            let base = layout.shifted_rect_in(root, &self.geometry);
            let origin = own.style.transform_origin;
            let origin = Point::new(
                base.x + origin.x.resolve(base.width),
                base.y + origin.y.resolve(base.height),
            );
            let far = |a: f32, b: f32, o: f32| (a - o).abs().max((b - o).abs());
            let distance = far(bounds.x, bounds.max_x(), origin.x).hypot(far(
                bounds.y,
                bounds.max_y(),
                origin.y,
            ));
            let r = reach.scale * distance + reach.px + reach.percent * base.width.max(base.height);
            bounds = Rect::new(origin.x - r, origin.y - r, 2.0 * r, 2.0 * r);
        }
        let view = &self.viewport;
        let at = if layout.viewport_fixed_in(root, &self.geometry) {
            Point::ZERO
        } else {
            view.scroll
        };
        Rect::new(
            at.x - NEARBY,
            at.y - NEARBY,
            view.size.width + 2.0 * NEARBY,
            view.size.height + 2.0 * NEARBY,
        )
        .intersects(&bounds)
    }
}
