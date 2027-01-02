//! Scroll snapping (CSS Scroll Snap 1) and what `scroll-state()` container
//! queries see of scrolling.
//!
//! Script's scrolls end at a snap position at once
//! ([`DocState::snap_target`], asked by `scrollBox` in `lazy.js`); the
//! user's glide there when they pause ([`Engine::snap_later`]).

use std::time::{Duration, Instant};

use lumen_common::dom::NodeId;
use lumen_common::geom::{Point, Rect, Size};
use lumen_common::layout::FragmentKind;
use lumen_common::msg::EngineEvent;
use lumen_common::style::{ComputedStyle, Position, ScrollBits};

use crate::engine::Engine;
use crate::state::{DocState, scroll_sides};

/// The user stopped scrolling this long ago: the scroller snaps.
const SETTLE: Duration = Duration::from_millis(120);
/// How long it takes to get there.
const GLIDE: Duration = Duration::from_millis(250);
/// With `proximity` it snaps to what is within this part of the snapport.
const PROXIMITY: f32 = 1.0 / 3.0;

/// How an axis snaps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Strictness {
    Mandatory,
    Proximity,
}

/// `scroll-snap-type`: `(x, y)`.
fn snap_type(style: &ComputedStyle) -> Option<(Option<Strictness>, Option<Strictness>)> {
    let text = style.property_text("scroll-snap-type")?;
    let mut words = text.split(' ');
    let axis = words.next()?;
    let how = match words.next() {
        Some("mandatory") => Strictness::Mandatory,
        _ => Strictness::Proximity,
    };
    let vertical = style.writing_mode.is_vertical();
    let (x, y) = match axis {
        "x" => (true, false),
        "y" => (false, true),
        "both" => (true, true),
        "inline" => (!vertical, vertical),
        "block" => (vertical, !vertical),
        _ => return None,
    };
    Some((x.then_some(how), y.then_some(how)))
}

/// One axis of a snap area.
#[derive(Clone, Copy, Debug)]
struct Stop {
    /// The scroll offset that aligns it.
    at: f32,
    /// Its extent in the scroller's content, with its scroll margins.
    from: f32,
    to: f32,
    /// `scroll-snap-stop: always`.
    always: bool,
    node: NodeId,
}

/// The stop a scroll from `now` that would end at `to` ends at.
fn choose(stops: &[Stop], now: f32, to: f32, port: (f32, f32), how: Strictness) -> Option<Stop> {
    let near = |a: &&Stop, b: &&Stop| (a.at - to).abs().total_cmp(&(b.at - to).abs());
    // A stop on the way that must not be passed.
    let passed = stops.iter().filter(|s| {
        s.always
            && (s.at - now).abs() > 0.5
            && if to > now {
                s.at > now && s.at < to
            } else {
                s.at < now && s.at > to
            }
    });
    if let Some(stop) = passed.min_by(|a, b| (a.at - now).abs().total_cmp(&(b.at - now).abs())) {
        return Some(*stop);
    }
    let best = stops.iter().min_by(near)?;
    let length = port.1 - port.0;
    // Anywhere inside of an area larger than the snapport is fine.
    let covers = |s: &&Stop| {
        s.to - s.from > length && s.from <= to + port.0 + 0.5 && s.to >= to + port.1 - 0.5
    };
    if let Some(inside) = stops.iter().find(covers)
        && (best.at - to).abs() > 0.5
        && best.node == inside.node
    {
        return None;
    }
    match how {
        Strictness::Mandatory => Some(*best),
        Strictness::Proximity => ((best.at - to).abs() <= length * PROXIMITY).then_some(*best),
    }
}

/// The elements a scroller is snapped to: in the block direction and in the
/// inline one.
/// What decides where scrollers have to rest.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Settled {
    /// The layout, and where scrolling put it.
    epochs: (u64, u64),
    moving: usize,
    waiting: usize,
}

pub(crate) type Snapped = (Option<NodeId>, Option<NodeId>);

/// `scrollsnapchange` (`changing`: `scrollsnapchanging`) of `scroller`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SnapNews {
    pub scroller: NodeId,
    pub changing: bool,
    pub to: Snapped,
}

impl DocState {
    /// The snap areas aligned in `scroller` (`None`: the document) at `at`;
    /// `None` when it does not snap.
    fn snapped_at(&self, scroller: Option<NodeId>, at: Point) -> Option<Snapped> {
        let style = self.scroller_style(scroller)?;
        let (x, y) = snap_type(style)?;
        let (port, _, range) = self.scrollport(scroller)?;
        let stops = self.stops(scroller, &port, range);
        let aligned = |stops: &[Stop], at: f32| {
            let near = stops.iter().filter(|s| (s.at - at).abs() < 1.0);
            near.map(|s| s.node).next()
        };
        let x = x.and_then(|_| aligned(&stops[0], at.x));
        let y = y.and_then(|_| aligned(&stops[1], at.y));
        Some(if style.writing_mode.is_vertical() {
            (x, y)
        } else {
            (y, x)
        })
    }

    /// Scroller `node` (the root element: the document) moved, or its
    /// contents did (`rests`: that is over): note what it snaps to now.
    pub(crate) fn note_snap(&mut self, node: NodeId, rests: bool) {
        let scroller = (self.doc.document_element() != Some(node)).then_some(node);
        let Some(now) = self.scrollport(scroller).map(|s| s.1) else {
            return;
        };
        let goal = self.snap_goals.get(&node).copied();
        if goal.is_some_and(|g| (g.x - now.x).abs() < 1.0 && (g.y - now.y).abs() < 1.0) {
            self.snap_goals.remove(&node);
        }
        let to = match goal {
            Some(goal) => goal,
            // Where the user's scroll would go from here.
            None if !rests => self.snap_target(scroller, now).unwrap_or(now),
            None => now,
        };
        let Some(to) = self.snapped_at(scroller, to) else {
            self.snapped.remove(&node);
            self.snapping.remove(&node);
            return;
        };
        let known = self.snapped.contains_key(&node);
        let mut news = |changing| {
            self.snap_events.push(SnapNews {
                scroller: node,
                changing,
                to,
            });
        };
        // (At first it only says where it is.)
        if known && self.snapping.get(&node) != Some(&to) {
            news(true);
        }
        if rests && self.snapped.get(&node) != Some(&to) {
            news(false);
            self.snapped.insert(node, to);
        }
        self.snapping.insert(node, to);
    }

    fn scroller_style(&self, scroller: Option<NodeId>) -> Option<&ComputedStyle> {
        let node = scroller.or_else(|| self.doc.document_element())?;
        self.styles.get(node).map(|s| &**s)
    }

    /// The nearest scroll container around fragment `i` (`None`: the
    /// viewport).
    fn scroller_around(&self, parents: &[u32], mut i: u32) -> Option<NodeId> {
        loop {
            i = parents[i as usize];
            if i == u32::MAX {
                return None;
            }
            if let Some(n) = self.layout.scroll_container(i as usize) {
                return Some(n);
            }
        }
    }

    fn fragment_parents(&self) -> Vec<u32> {
        let mut parents = vec![u32::MAX; self.layout.fragments.len()];
        for (i, f) in self.layout.fragments.iter().enumerate() {
            for c in &f.children {
                parents[c.index()] = i as u32;
            }
        }
        parents
    }

    /// The scrollport of `scroller` in layout coordinates, its offset and
    /// its range.
    pub(crate) fn scrollport(&self, scroller: Option<NodeId>) -> Option<(Rect, Point, Point)> {
        Some(match scroller {
            Some(n) => {
                let i = (self.layout.fragments.iter())
                    .position(|f| f.node == Some(n) && matches!(f.kind, FragmentKind::Box))?;
                (
                    self.layout.scroll_client_rect(i)?,
                    self.layout.scroll.offset(n),
                    self.layout.scroll_range(n)?,
                )
            }
            None => {
                let (view, all) = (self.viewport.size, self.layout.document_size);
                (
                    Rect::from_origin_size(Point::ZERO, view),
                    self.viewport.scroll,
                    Point::new(
                        (all.width - view.width).max(0.0),
                        (all.height - view.height).max(0.0),
                    ),
                )
            }
        })
    }

    /// The first box of each snap area and the scroller around it. (A page
    /// with twenty carousels asks for the areas of each after every layout.)
    fn snap_areas(&self) -> &[(u32, Option<NodeId>)] {
        self.snap_areas.get_or_init(|| {
            let mut areas = Vec::new();
            let mut parents = None;
            let mut seen = std::collections::HashSet::new();
            for (i, f) in self.layout.fragments.iter().enumerate() {
                if f.style.property_text("scroll-snap-align").is_none()
                    || matches!(f.kind, FragmentKind::Text(_))
                {
                    continue;
                }
                let node = f.node.filter(|n| self.doc.element(*n).is_some());
                if node.is_some_and(|n| seen.insert(n)) {
                    let parents = parents.get_or_insert_with(|| self.fragment_parents());
                    areas.push((i as u32, self.scroller_around(parents, i as u32)));
                }
            }
            areas
        })
    }

    /// Where `scroller`'s snap areas align: horizontally, vertically.
    fn stops(&self, scroller: Option<NodeId>, port: &Rect, range: Point) -> [Vec<Stop>; 2] {
        let mut out = [Vec::new(), Vec::new()];
        let Some(own) = self.scroller_style(scroller) else {
            return out;
        };
        let pad = scroll_sides(own, "padding", port.size());
        for &(i, around) in self.snap_areas() {
            let f = &self.layout.fragments[i as usize];
            let (Some(node), Some(align)) = (f.node, f.style.property_text("scroll-snap-align"))
            else {
                continue;
            };
            if around != scroller {
                continue;
            }
            let (block, inline) = align.split_once(' ').unwrap_or((align, align));
            let (h, v) = if own.writing_mode.is_vertical() {
                (block, inline)
            } else {
                (inline, block)
            };
            let area = f
                .rect
                .inflate(&scroll_sides(&f.style, "margin", Size::ZERO));
            let always = f
                .style
                .property_text("scroll-snap-stop")
                .is_some_and(|t| &**t == "always");
            let stop = |align: &str, from: f32, to: f32, size: f32, pads: (f32, f32), max: f32| {
                let at = match align {
                    "start" => from - pads.0,
                    "end" => to - (size - pads.1),
                    "center" => (from + to) / 2.0 - (pads.0 + size - pads.1) / 2.0,
                    _ => return None,
                };
                Some(Stop {
                    at: at.clamp(0.0, max),
                    from,
                    to,
                    always,
                    node,
                })
            };
            let x = (area.x - port.x, area.max_x() - port.x);
            let y = (area.y - port.y, area.max_y() - port.y);
            out[0].extend(stop(
                h,
                x.0,
                x.1,
                port.width,
                (pad.left, pad.right),
                range.x,
            ));
            out[1].extend(stop(
                v,
                y.0,
                y.1,
                port.height,
                (pad.top, pad.bottom),
                range.y,
            ));
        }
        out
    }

    /// A script scrolls `scroller` (`None`: the document) to `to`.
    pub(crate) fn placed(&mut self, scroller: Option<NodeId>, to: Point) {
        let Some(node) = scroller.or_else(|| self.doc.document_element()) else {
            return;
        };
        if let Some((_, _, range)) = self.scrollport(scroller) {
            let to = Point::new(to.x.clamp(0.0, range.x), to.y.clamp(0.0, range.y));
            self.placed.insert(node, to);
        }
    }

    /// The snap position a scroll of `scroller` (`None`: the document) to
    /// `to` ends at; `None` when it does not snap.
    pub(crate) fn snap_target(&mut self, scroller: Option<NodeId>, to: Point) -> Option<Point> {
        self.update_style_query();
        self.flush_layout();
        let (x, y) = snap_type(self.scroller_style(scroller)?)?;
        let (port, now, range) = self.scrollport(scroller)?;
        let to = Point::new(to.x.clamp(0.0, range.x), to.y.clamp(0.0, range.y));
        let stops = self.stops(scroller, &port, range);
        let pad = scroll_sides(self.scroller_style(scroller)?, "padding", port.size());
        let mut end = to;
        if let Some(how) = x
            && let Some(s) = choose(
                &stops[0],
                now.x,
                to.x,
                (pad.left, port.width - pad.right),
                how,
            )
        {
            end.x = s.at;
        }
        if let Some(how) = y
            && let Some(s) = choose(
                &stops[1],
                now.y,
                to.y,
                (pad.top, port.height - pad.bottom),
                how,
            )
        {
            end.y = s.at;
        }
        Some(end)
    }

    /// Scrollers whose content moved keep to their snap positions: those
    /// that must sit on one do so after a layout.
    pub(crate) fn snap_after_layout(&mut self) {
        let settled = Settled {
            epochs: (self.layout_epoch, self.geometry_epoch),
            moving: self.gliding.len() + self.scroll_events.len(),
            waiting: self.scroll_ended.len() + self.snap_goals.len(),
        };
        if self.snap_settled.replace(settled) == Some(settled) {
            return;
        }
        let scrollers: Vec<NodeId> = self
            .layout
            .scroll_overflow
            .keys()
            .copied()
            .filter(|&n| {
                let kind = self.styles.get(n).and_then(|s| snap_type(s));
                kind.is_some_and(|(x, y)| {
                    [x, y].contains(&Some(Strictness::Mandatory)) && !self.gliding.contains(&n)
                })
            })
            .collect();
        for n in scrollers {
            let now = self.layout.scroll.offset(n);
            if let Some(to) = self.snap_target(Some(n), now)
                && to != now
            {
                self.set_scroll_offset(n, to);
            }
        }
        // (`scrollsnapchange` also comes for what a layout did.)
        let resting: Vec<NodeId> = (self.layout.scroll_overflow.keys().copied())
            .chain(self.doc.document_element())
            .filter(|&n| self.styles.get(n).and_then(|s| snap_type(s)).is_some())
            .filter(|n| !self.gliding.contains(n) && !self.scroll_events.contains(n))
            .filter(|n| !self.scroll_ended.contains(n) && !self.snap_goals.contains_key(n))
            .collect();
        for n in resting {
            self.note_snap(n, true);
        }
    }

    /// How the containers that `scroll-state()` queries may ask are
    /// scrolled, put with their sizes. Whether anything changed.
    pub(crate) fn update_scroll_states(&mut self) -> bool {
        // (Animations that only move and fade change nothing of it.)
        if !self.styles.has_scroll_queries() || !std::mem::take(&mut self.scroll_states_due) {
            return false;
        }
        let sticky = self.layout.sticky_shifts();
        let mut found: Vec<(NodeId, usize)> = Vec::new();
        for (i, f) in self.layout.fragments.iter().enumerate() {
            if matches!(f.kind, FragmentKind::Text(_)) || !f.style.queries_scroll_state() {
                continue;
            }
            if let Some(n) = f.node
                && found.last().is_none_or(|l| l.0 != n)
            {
                found.push((n, i));
            }
        }
        if found.is_empty() {
            return false;
        }
        let parents = self.fragment_parents();
        let mut changed = false;
        for (node, i) in found {
            let mut bits = ScrollBits::default();
            let f = &self.layout.fragments[i];
            if f.style.position == Position::Sticky
                && let Some(by) = sticky.as_ref().map(|s| s[i])
            {
                let sides = if by.y > 0.0 { ScrollBits::TOP } else { 0 }
                    | if by.y < 0.0 { ScrollBits::BOTTOM } else { 0 }
                    | if by.x > 0.0 { ScrollBits::LEFT } else { 0 }
                    | if by.x < 0.0 { ScrollBits::RIGHT } else { 0 };
                bits.set(0, sides);
            }
            if f.style.property_text("scroll-snap-align").is_some() {
                let around = self.scroller_around(&parents, i as u32);
                if let Some((port, now, range)) = self.scrollport(around)
                    && let Some((x, y)) = self.scroller_style(around).and_then(snap_type)
                {
                    let stops = self.stops(around, &port, range);
                    let on = |k: usize, at: f32| {
                        stops[k]
                            .iter()
                            .any(|s| s.node == node && (s.at - at).abs() < 1.0)
                    };
                    let mut sides = 0;
                    if x.is_some() && on(0, now.x) {
                        sides |= ScrollBits::LEFT | ScrollBits::RIGHT;
                    }
                    if y.is_some() && on(1, now.y) {
                        sides |= ScrollBits::TOP | ScrollBits::BOTTOM;
                    }
                    bits.set(1, sides);
                }
            }
            let root = self.doc.document_element() == Some(node);
            let scroller = (!root).then_some(node);
            if (root || self.layout.scroll_overflow.contains_key(&node))
                && let Some((_, now, range)) = self.scrollport(scroller)
            {
                let sides = if now.y > 0.0 { ScrollBits::TOP } else { 0 }
                    | if now.y < range.y {
                        ScrollBits::BOTTOM
                    } else {
                        0
                    }
                    | if now.x > 0.0 { ScrollBits::LEFT } else { 0 }
                    | if now.x < range.x {
                        ScrollBits::RIGHT
                    } else {
                        0
                    };
                bits.set(2, sides);
                let (mut last, mut way) = self.scrolled.get(&node).copied().unwrap_or((now, 0));
                if let Some(to) = self.placed.get(&node) {
                    last = now;
                    let near = |a: f32, b: f32| (a - b).abs() < 1.0;
                    if near(to.x, now.x) && near(to.y, now.y) {
                        self.placed.remove(&node);
                    }
                }
                if now.y != last.y {
                    way = way & !(ScrollBits::TOP | ScrollBits::BOTTOM)
                        | if now.y > last.y {
                            ScrollBits::BOTTOM
                        } else {
                            ScrollBits::TOP
                        };
                }
                if now.x != last.x {
                    way = way & !(ScrollBits::LEFT | ScrollBits::RIGHT)
                        | if now.x > last.x {
                            ScrollBits::RIGHT
                        } else {
                            ScrollBits::LEFT
                        };
                }
                self.scrolled.insert(node, (now, way));
                bits.set(3, way);
            }
            // (The layout keeps them, too: it is what the next style update
            // compares with.)
            self.layout.container_sizes.entry(node).or_default().scroll = bits;
            let used = self.used_container_sizes.entry(node).or_default();
            changed |= used.scroll != bits;
            used.scroll = bits;
        }
        self.containers_changed |= changed;
        changed
    }
}

/// A scroller on its way to a snap position.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Snapping {
    scroller: Option<NodeId>,
    /// When it sets off.
    at: Instant,
    /// From where to where, once it has.
    way: Option<(Point, Point)>,
}

impl Engine {
    /// The user scrolled `scroller` (`None`: the document): it snaps when
    /// nothing more comes.
    pub(crate) fn snap_later(&mut self, scroller: Option<NodeId>) {
        let snaps = self.state().is_some_and(|s| {
            let st = s.borrow();
            st.scroller_style(scroller).and_then(snap_type).is_some()
        });
        self.stop_snapping(scroller);
        if snaps {
            self.snapping.push(Snapping {
                scroller,
                at: Instant::now() + SETTLE,
                way: None,
            });
            if let (Some(n), Some(state)) = (scroller, self.state()) {
                state.borrow_mut().gliding.push(n);
            }
        }
    }

    fn stop_snapping(&mut self, scroller: Option<NodeId>) {
        self.snapping.retain(|s| s.scroller != scroller);
        if let (Some(n), Some(state)) = (scroller, self.state()) {
            state.borrow_mut().gliding.retain(|&g| g != n);
        }
    }

    /// The next instant a scroller moves to its snap position.
    pub(crate) fn snap_deadline(&self) -> Option<Instant> {
        self.snapping.iter().map(|s| s.at).min()
    }

    /// Move what snaps at `now`.
    pub(crate) fn snap_step(&mut self, now: Instant) {
        if self.snapping.is_empty() {
            return;
        }
        let Some(state) = self.state() else {
            self.snapping.clear();
            return;
        };
        for mut s in std::mem::take(&mut self.snapping) {
            if s.at > now {
                self.snapping.push(s);
                continue;
            }
            let connected = |n: NodeId| state.borrow().doc.is_connected(n);
            let current = match s.scroller {
                Some(n) if connected(n) => state.borrow().layout.scroll.offset(n),
                Some(n) => {
                    state.borrow_mut().gliding.retain(|&g| g != n);
                    continue;
                }
                None => self.scroll,
            };
            let begun = match s.way {
                Some(way) => Some(way),
                None => {
                    let to = state.borrow_mut().snap_target(s.scroller, current);
                    to.filter(|&to| to != current).map(|to| (current, to))
                }
            };
            let Some((from, to)) = begun else {
                self.stop_snapping(s.scroller);
                continue;
            };
            if s.way.is_none() {
                s.way = Some((from, to));
                s.at = now;
            }
            let t = (now.saturating_duration_since(s.at).as_secs_f32() / GLIDE.as_secs_f32())
                .clamp(0.0, 1.0);
            let eased = 1.0 - (1.0 - t).powi(3);
            let mut at = Point::new(
                from.x + (to.x - from.x) * eased,
                from.y + (to.y - from.y) * eased,
            );
            if t >= 1.0 {
                at = to;
            }
            match s.scroller {
                Some(n) => {
                    state.borrow_mut().set_scroll_offset(n, at);
                }
                None => {
                    if self.move_document_scroll(at) {
                        self.emit(EngineEvent::ScrollTo(at));
                    }
                }
            }
            if t >= 1.0 {
                if let Some(n) = s.scroller {
                    state.borrow_mut().gliding.retain(|&g| g != n);
                }
            } else {
                self.snapping.push(s);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stop(at: f32, length: f32) -> Stop {
        Stop {
            at,
            from: at,
            to: at + length,
            always: false,
            node: NodeId::from_index(at as usize),
        }
    }

    #[test]
    fn the_nearest_stop_wins_within_reach() {
        let stops = [stop(0.0, 100.0), stop(100.0, 100.0), stop(200.0, 100.0)];
        let port = (0.0, 100.0);
        let at = |to, how| choose(&stops, 0.0, to, port, how).map(|s| s.at);
        assert_eq!(at(140.0, Strictness::Mandatory), Some(100.0));
        assert_eq!(at(160.0, Strictness::Mandatory), Some(200.0));
        assert_eq!(at(130.0, Strictness::Proximity), Some(100.0));
        let far = [stop(0.0, 10.0), stop(300.0, 10.0)];
        assert_eq!(
            choose(&far, 0.0, 150.0, port, Strictness::Proximity).map(|s| s.at),
            None
        );
    }

    #[test]
    fn a_stop_that_says_so_is_not_passed() {
        let mut stops = [stop(0.0, 100.0), stop(100.0, 100.0), stop(200.0, 100.0)];
        stops[1].always = true;
        let to = choose(&stops, 0.0, 210.0, (0.0, 100.0), Strictness::Mandatory);
        assert_eq!(to.map(|s| s.at), Some(100.0));
    }

    #[test]
    fn long_areas_scroll_freely_inside() {
        let stops = [stop(0.0, 500.0), stop(500.0, 100.0)];
        let to = choose(&stops, 0.0, 200.0, (0.0, 100.0), Strictness::Mandatory);
        assert!(to.is_none());
    }
}
