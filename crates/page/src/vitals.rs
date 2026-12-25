//! What `PerformanceObserver` reports about rendering: the largest contentful
//! paint, first paints of elements with `elementtiming`, layout shifts and
//! long tasks.
//!
//! The largest paint is looked for in every frame with a new layout until the
//! user's first input (one pass over the fragments; observers ask for it
//! later, with `buffered`). Shifts need the previous frame's boxes, kept only
//! once a page observes them.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use lumen_common::dom::{Document, NodeId};
use lumen_common::geom::{Point, Rect, Size};
use lumen_common::layout::{FragmentId, FragmentKind, LayoutTree};
use lumen_common::script::{ShiftSource, Vital};
use lumen_common::style::{Display, Position, Visibility};

/// A turn of the engine this long is a long task.
pub(crate) const LONG_TASK: Duration = Duration::from_millis(50);
/// Shifts this soon after an input are the user's doing.
const RECENT_INPUT: Duration = Duration::from_millis(500);
/// Moves below this many CSS px do not count.
const MIN_MOVE: f32 = 3.0;
/// Most sources one shift names.
const MAX_SOURCES: usize = 5;

/// Per-document state.
#[derive(Default)]
pub(crate) struct Vitals {
    /// A page observes layout shifts.
    pub shifts: bool,
    /// A page observes first paints of elements.
    pub elements: bool,
    /// The user acted: the largest paint is settled.
    pub settled: bool,
    /// The last discrete input.
    pub input: Option<Instant>,
    /// Area of the largest paint so far.
    largest: f32,
    /// Blocks of text and images whose first paint was counted.
    seen: HashSet<NodeId>,
    /// Elements with `elementtiming` that were reported.
    timed: HashSet<NodeId>,
    /// The layout last looked at.
    epoch: Option<u64>,
    boxes: HashMap<NodeId, Rect>,
}

impl Vitals {
    pub fn input(&mut self, now: Instant) {
        self.input = Some(now);
        self.settled = true;
        self.seen = HashSet::new();
    }

    /// The entries of a frame just painted from `tree` (layout `epoch`) with
    /// the document scrolled to `scroll`.
    pub fn frame(
        &mut self,
        doc: &Document,
        tree: &LayoutTree,
        epoch: u64,
        scroll: Point,
        viewport: Size,
    ) -> Vec<Vital> {
        let mut out = Vec::new();
        if (self.settled && !self.shifts && !self.elements)
            || self.epoch.replace(epoch) == Some(epoch)
        {
            return out;
        }
        let view = Rect::new(scroll.x, scroll.y, viewport.width, viewport.height);
        if !self.settled || self.elements {
            self.first_paints(doc, tree, &view, &mut out);
        }
        if self.shifts {
            out.extend(self.shift(doc, tree, &view));
        }
        out
    }

    fn first_paints(
        &mut self,
        doc: &Document,
        tree: &LayoutTree,
        view: &Rect,
        out: &mut Vec<Vital>,
    ) {
        // (Union of the text of a block, or an image's box; natural size.)
        type Found = (NodeId, Rect, f32, Option<(u32, u32)>);
        let mut found: Vec<Found> = Vec::new();
        let mut index: HashMap<NodeId, usize> = HashMap::new();
        let mut stack: Vec<(FragmentId, Option<NodeId>)> =
            tree.root.into_iter().map(|r| (r, None)).collect();
        while let Some((id, mut block)) = stack.pop() {
            let f = &tree.fragments[id.index()];
            if f.style.opacity == 0.0 {
                continue;
            }
            let shown = f.style.visibility == Visibility::Visible;
            match &f.kind {
                FragmentKind::Text(_) if shown => {
                    if let Some(block) = block.filter(|b| !self.seen.contains(b)) {
                        let i = *index.entry(block).or_insert_with(|| {
                            found.push((block, f.rect, 1.0, None));
                            found.len() - 1
                        });
                        found[i].1 = found[i].1.union(&f.rect);
                    }
                }
                FragmentKind::Image(image) if shown => {
                    if let Some(node) = f.node.filter(|n| !self.seen.contains(n)) {
                        let area = f.content_box();
                        // An enlarged image counts with its own pixels.
                        let natural = image.width as f32 * image.height as f32;
                        let used = area.width * area.height;
                        let part = if used > natural && used > 0.0 {
                            natural / used
                        } else {
                            1.0
                        };
                        let natural = Some((image.width, image.height));
                        found.push((node, area, part, natural));
                    }
                }
                _ => {
                    if f.node.is_some() && !matches!(f.style.display, Display::Inline) {
                        block = f.node;
                    }
                }
            }
            stack.extend(f.children.iter().map(|&c| (c, block)));
        }
        let mut best = None;
        for (node, rect, part, image) in found {
            let Some(shown) = rect.intersection(view) else {
                continue;
            };
            let size = (shown.width * shown.height * part).round();
            if size <= 0.0 {
                continue;
            }
            self.seen.insert(node);
            let name = doc.element(node).and_then(|e| e.attr("elementtiming"));
            if let Some(name) = name
                && self.timed.insert(node)
            {
                let id = doc.element(node).and_then(|e| e.attr("id"));
                out.push(Vital::ElementPaint {
                    element: node,
                    identifier: name.to_owned(),
                    id: id.unwrap_or_default().to_owned(),
                    rect: Rect::new(
                        shown.x - view.x,
                        shown.y - view.y,
                        shown.width,
                        shown.height,
                    ),
                    natural: image,
                });
            }
            if !self.settled && size > self.largest {
                self.largest = size;
                best = Some(Vital::LargestPaint {
                    element: node,
                    size: f64::from(size),
                    image: image.is_some(),
                });
            }
        }
        out.extend(best);
    }

    fn shift(&mut self, doc: &Document, tree: &LayoutTree, view: &Rect) -> Option<Vital> {
        let mut boxes = HashMap::with_capacity(self.boxes.len());
        let mut stack: Vec<FragmentId> = tree.root.into_iter().collect();
        while let Some(id) = stack.pop() {
            let f = &tree.fragments[id.index()];
            if f.style.position == Position::Fixed {
                continue;
            }
            if let Some(node) = f.node
                && f.rect.width > 0.0
                && f.rect.height > 0.0
            {
                boxes.entry(node).or_insert(f.rect);
            }
            stack.extend(f.children.iter().copied());
        }
        let old = std::mem::replace(&mut self.boxes, boxes);
        if old.is_empty() {
            return None;
        }
        let mut areas: Vec<Rect> = Vec::new();
        let mut farthest = 0.0f32;
        let mut sources: Vec<(f32, ShiftSource)> = Vec::new();
        for (&node, now) in &self.boxes {
            let Some(before) = old.get(&node) else {
                continue;
            };
            let moved = (now.x - before.x).abs().max((now.y - before.y).abs());
            if moved < MIN_MOVE {
                continue;
            }
            let (a, b) = (before.intersection(view), now.intersection(view));
            if a.is_none() && b.is_none() {
                continue;
            }
            farthest = farthest.max(moved);
            // Boxes that moved with their parent add nothing to the region.
            let with_parent = doc
                .node(node)
                .parent()
                .and_then(|p| Some((old.get(&p)?, self.boxes.get(&p)?)))
                .is_some_and(|(p0, p1)| {
                    (p1.x - p0.x - (now.x - before.x)).abs() < 0.5
                        && (p1.y - p0.y - (now.y - before.y)).abs() < 0.5
                        && p1.union(now) == *p1
                });
            if with_parent {
                continue;
            }
            let clip = |r: Option<Rect>| {
                r.map(|r| Rect::new(r.x - view.x, r.y - view.y, r.width, r.height))
                    .unwrap_or_default()
            };
            let size = |r: &Option<Rect>| r.as_ref().map_or(0.0, |r| r.width * r.height);
            sources.push((
                size(&a) + size(&b),
                ShiftSource {
                    node,
                    before: clip(a),
                    after: clip(b),
                },
            ));
            areas.extend(a);
            areas.extend(b);
        }
        let screen = view.width * view.height;
        if areas.is_empty() || screen <= 0.0 {
            return None;
        }
        let distance = (farthest / view.width.max(view.height)).min(1.0);
        let value = f64::from(union_area(&mut areas) / screen * distance);
        sources.sort_by(|a, b| b.0.total_cmp(&a.0));
        sources.truncate(MAX_SOURCES);
        Some(Vital::LayoutShift {
            value,
            recent_input: self.input.is_some_and(|t| t.elapsed() < RECENT_INPUT),
            sources: sources.into_iter().map(|(_, s)| s).collect(),
        })
    }
}

/// The area `rects` cover together (sweep over the x edges; the largest 256
/// are exact enough).
fn union_area(rects: &mut Vec<Rect>) -> f32 {
    rects.sort_by(|a, b| (b.width * b.height).total_cmp(&(a.width * a.height)));
    rects.truncate(256);
    let mut edges: Vec<f32> = rects.iter().flat_map(|r| [r.x, r.x + r.width]).collect();
    edges.sort_by(f32::total_cmp);
    edges.dedup();
    let mut area = 0.0;
    let mut spans: Vec<(f32, f32)> = Vec::new();
    for pair in edges.windows(2) {
        spans.clear();
        spans.extend(
            rects
                .iter()
                .filter(|r| r.x <= pair[0] && r.x + r.width >= pair[1])
                .map(|r| (r.y, r.y + r.height)),
        );
        spans.sort_by(|a, b| a.0.total_cmp(&b.0));
        let (mut covered, mut end) = (0.0, f32::NEG_INFINITY);
        for &(from, to) in &spans {
            if to > end {
                covered += to - from.max(end);
                end = to;
            }
        }
        area += covered * (pair[1] - pair[0]);
    }
    area
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn union_counts_overlaps_once() {
        let r = |x: f32, y: f32, w: f32, h: f32| Rect::new(x, y, w, h);
        assert_eq!(union_area(&mut vec![r(0.0, 0.0, 10.0, 10.0)]), 100.0);
        assert_eq!(
            union_area(&mut vec![r(0.0, 0.0, 10.0, 10.0), r(5.0, 5.0, 10.0, 10.0)]),
            175.0
        );
        assert_eq!(
            union_area(&mut vec![
                r(0.0, 0.0, 10.0, 10.0),
                r(2.0, 2.0, 2.0, 2.0),
                r(20.0, 0.0, 1.0, 5.0)
            ]),
            105.0
        );
    }
}
