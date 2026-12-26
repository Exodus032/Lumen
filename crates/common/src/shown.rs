//! What of a page has to be drawn again: where two display lists of it differ,
//! and which videos, frames and moving pictures of a list show something else
//! than when it was drawn. Changes far from each other stay apart: two
//! blinking dots do not redraw everything between them.

use std::sync::Arc;
use std::time::Instant;

use crate::display::{DisplayItem, DisplayList};
use crate::geom::{Point, Rect, Size};
use crate::style::FilterOp;

/// Where pixels may differ.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Damage {
    /// Unknown: everywhere.
    pub all: bool,
    /// In px of the document or, with `true` (fixed content, which the
    /// scroll offset does not move), of the viewport.
    pub rects: Vec<(Rect, bool)>,
}

impl Damage {
    pub const ALL: Damage = Damage {
        all: true,
        rects: Vec::new(),
    };

    fn add(&mut self, area: Option<(Rect, bool)>) {
        if let Some((rect, _)) = area
            && !self.all
            && !rect.is_empty()
        {
            self.rects.extend(area);
        }
    }

    pub fn and(mut self, other: Damage) -> Damage {
        if self.all || other.all {
            return Damage::ALL;
        }
        self.rects.extend(other.rects);
        self
    }

    /// The areas in px of the viewport, which shows from `scroll` on, of a
    /// page with these `backdrops` ([`backdrops`]); `None`: everywhere.
    pub fn settle(&self, backdrops: &[(Rect, bool)], scroll: Point) -> Option<Vec<Rect>> {
        if self.all {
            return None;
        }
        let place = |&(r, fixed): &(Rect, bool)| match fixed {
            true => r,
            false => r.translate(-scroll.x, -scroll.y),
        };
        let mut rects: Vec<Rect> = self.rects.iter().map(place).collect();
        if rects.is_empty() {
            return Some(rects);
        }
        let backdrops: Vec<Rect> = backdrops.iter().map(place).collect();
        let mut grown = !backdrops.is_empty();
        while std::mem::take(&mut grown) {
            for r in &mut rects {
                for b in &backdrops {
                    let all = r.union(b);
                    if r.intersects(b) && all != *r {
                        *r = all;
                        grown = true;
                    }
                }
            }
        }
        Some(rects)
    }
}

/// The boxes of `list` with a `backdrop-filter`, which reads what is painted
/// under it: a change there repaints the whole box. (As in [`Damage`].)
pub fn backdrops(list: &DisplayList) -> Vec<(Rect, bool)> {
    if let Some(page) = &list.remote {
        return page.backdrops();
    }
    let mut out = Vec::new();
    let mut fixed = 0u32;
    for item in &list.items {
        match item {
            DisplayItem::PushFixed => fixed += 1,
            DisplayItem::PopFixed => fixed = fixed.saturating_sub(1),
            DisplayItem::BackdropFilter { rect, .. } => out.push((*rect, fixed > 0)),
            _ => {}
        }
    }
    out
}

/// The scopes around the items of a list, walked in order.
#[derive(Default)]
struct Scopes {
    /// Around everything inside; the outermost layer drawn as one piece
    /// ([`spreads`]).
    open: Vec<(Option<Rect>, Option<Rect>)>,
    fixed: u32,
}

impl Scopes {
    fn inner(&self) -> (Option<Rect>, Option<Rect>) {
        self.open.last().copied().unwrap_or((None, None))
    }

    fn push(&mut self, area: Rect, layer: bool) {
        let (limit, outer) = self.inner();
        let limit = limit.map_or(area, |l| l.intersection(&area).unwrap_or(Rect::ZERO));
        self.open
            .push((Some(limit), outer.or(layer.then_some(area))));
    }

    /// Step over `item`; `false`: it draws, and opens or closes nothing.
    fn step(&mut self, item: &DisplayItem) -> bool {
        match item {
            DisplayItem::PushFixed => {
                self.fixed += 1;
                // (Other coordinates inside.)
                let (_, layer) = self.inner();
                self.open.push((None, layer));
            }
            DisplayItem::PopFixed => {
                self.fixed = self.fixed.saturating_sub(1);
                self.open.pop();
            }
            DisplayItem::PopClip => {
                self.open.pop();
            }
            item if item.opens() => {
                self.push(scope_area(item), spreads(item));
            }
            _ => return false,
        }
        true
    }

    /// What drawing something else in `rect` here can change.
    fn area(&self, rect: Rect) -> Option<(Rect, bool)> {
        let (limit, layer) = self.inner();
        let rect = match (layer, limit) {
            (Some(layer), _) => Some(layer),
            (None, Some(limit)) => rect.intersection(&limit),
            (None, None) => Some(rect),
        };
        Some((rect?, self.fixed > 0))
    }
}

/// `a == b`, at once for the text two lists share.
fn same(a: &DisplayItem, b: &DisplayItem) -> bool {
    match (a, b) {
        (
            DisplayItem::Glyphs {
                color,
                font_size,
                glyphs,
            },
            DisplayItem::Glyphs {
                color: c,
                font_size: s,
                glyphs: g,
            },
        ) => color == c && font_size == s && (Arc::ptr_eq(glyphs, g) || glyphs == g),
        _ => a == b,
    }
}

/// Where `new` may draw differently from `old`. O(items).
pub fn list_damage(old: &DisplayList, new: &DisplayList) -> Damage {
    match (&old.remote, &new.remote) {
        (None, None) => {}
        // (What has changed since it was drawn, [`Live`] knows.)
        (Some(old), Some(new)) if old.page() == new.page() => return Damage::default(),
        _ => return Damage::ALL,
    }
    if old.background != new.background {
        return Damage::ALL;
    }
    let counted = crate::tally::start();
    let small = item_damage(&old.items, &new.items);
    crate::tally::add(counted, 1, || {
        format!("compare lists (change by change: {})", small.is_some())
    });
    small.unwrap_or_else(|| range_damage(&old.items, &new.items))
}

/// So many items are looked through for where two lists go on alike.
const RESYNC: usize = 160;

/// How many items of `a` and `b` to leave out until both go on alike: for
/// two items (one common spacer is no match), or for one if that comes much
/// earlier (where a clip begins or ends only if as many are left out of both).
fn resync(a: &[DisplayItem], b: &[DisplayItem]) -> Option<(usize, usize)> {
    let shape = |i: &DisplayItem| {
        !i.opens()
            && !matches!(
                i,
                DisplayItem::PopClip | DisplayItem::PushFixed | DisplayItem::PopFixed
            )
    };
    let mut single: Option<(usize, usize)> = None;
    for d in 1..=RESYNC {
        if let Some((i, j)) = single.filter(|(i, j)| d >= 2 * (i + j)) {
            return Some((i, j));
        }
        for i in d.saturating_sub(b.len())..=d.min(a.len()) {
            let j = d - i;
            match (a.get(i), b.get(j)) {
                (None, None) => return Some((i, j)),
                (Some(x), Some(y)) if same(x, y) => {
                    match (a.get(i + 1), b.get(j + 1)) {
                        (None, None) => return Some((i, j)),
                        (Some(x), Some(y)) if same(x, y) => return Some((i, j)),
                        _ => {}
                    }
                    if single.is_none() && (i == j || shape(x)) {
                        single = Some((i, j));
                    }
                }
                _ => {}
            }
        }
    }
    single
}

/// Whether layers `a` and `b` only differ in what they reach: they put the
/// pixels painted in them onto the page alike, each by itself.
fn same_group(a: &DisplayItem, b: &DisplayItem) -> bool {
    match (a, b) {
        (DisplayItem::PushFilter { ops, .. }, DisplayItem::PushFilter { ops: others, .. }) => {
            ops == others && !spreads(a)
        }
        _ => false,
    }
}

/// Whether what is painted in `item` can show in other places of it (blurs,
/// shadows, 3D planes), not just mix differently with what is below.
fn spreads(item: &DisplayItem) -> bool {
    match item {
        DisplayItem::PushFilter { ops, .. } => {
            let alone = |op: &FilterOp| matches!(op, FilterOp::Opacity(_) | FilterOp::Blend(_));
            !ops.iter().all(alone)
        }
        _ => false,
    }
}

/// [`list_damage`] change by change, when each is small and opens and closes
/// the same scopes.
fn item_damage(old: &[DisplayItem], new: &[DisplayItem]) -> Option<Damage> {
    let mut damage = Damage::default();
    let mut scopes = Scopes::default();
    let (mut a, mut b) = (old, new);
    while !(a.is_empty() && b.is_empty()) {
        if let ([x, ..], [y, ..]) = (a, b) {
            let alike = same(x, y);
            if alike {
                scopes.step(y);
            } else if x.opens() && y.opens() {
                // What is inside may be clipped or filtered differently.
                let area = scope_area(x).union(&scope_area(y));
                if !same_group(x, y) {
                    damage.add(scopes.area(area));
                }
                scopes.push(area, spreads(x) || spreads(y));
            }
            if alike || x.opens() && y.opens() {
                (a, b) = (&a[1..], &b[1..]);
                continue;
            }
        }
        let (i, j) = resync(a, b)?;
        for changed in [&a[..i], &b[..j]] {
            let depth = scopes.open.len();
            for item in changed {
                if !scopes.step(item) {
                    damage.add(item_bounds(item).and_then(|r| scopes.area(r)));
                } else if scopes.open.len() < depth {
                    return None;
                }
            }
            if scopes.open.len() != depth {
                return None;
            }
        }
        (a, b) = (&a[i..], &b[j..]);
    }
    Some(damage)
}

/// [`list_damage`] as one area: the items between the common prefix and the
/// common suffix, in both lists, bounded. Scopes opened or closed in that
/// range add their area (the unchanged items inside them may be clipped
/// differently).
fn range_damage(a: &[DisplayItem], b: &[DisplayItem]) -> Damage {
    let n = a.len().min(b.len());
    // The areas of the scopes open after the common prefix, and of the
    // layers among them, which repaint as a whole.
    let mut open: Vec<Rect> = Vec::new();
    let mut layers: Vec<(usize, Rect)> = Vec::new();
    let mut fixed = 0u32;
    let mut prefix = 0;
    while prefix < n && same(&a[prefix], &b[prefix]) {
        match &a[prefix] {
            item if item.opens() => {
                if spreads(item) {
                    layers.push((open.len(), scope_area(item)));
                }
                open.push(scope_area(item));
            }
            DisplayItem::PopClip => {
                open.pop();
                layers.retain(|&(depth, _)| depth < open.len());
            }
            DisplayItem::PushFixed => fixed += 1,
            DisplayItem::PopFixed => fixed = fixed.saturating_sub(1),
            _ => {}
        }
        prefix += 1;
    }
    if prefix == a.len() && prefix == b.len() {
        return Damage::default();
    }
    let mut suffix = 0;
    while suffix < n - prefix && same(&a[a.len() - 1 - suffix], &b[b.len() - 1 - suffix]) {
        suffix += 1;
    }
    let mut damage: Option<Rect> = layers.iter().map(|&(_, r)| r).reduce(|a, b| a.union(&b));
    for middle in [&a[prefix..a.len() - suffix], &b[prefix..b.len() - suffix]] {
        let mut stack = open.clone();
        for item in middle {
            let r = match item {
                item if item.opens() => {
                    let r = scope_area(item);
                    stack.push(r);
                    Some(r)
                }
                DisplayItem::PopClip => match stack.pop() {
                    Some(r) => Some(r),
                    None => return Damage::ALL,
                },
                // Fixed items paint at the viewport; their document bounds
                // do not map through the scroll offset.
                DisplayItem::PushFixed | DisplayItem::PopFixed => return Damage::ALL,
                item => item_bounds(item),
            };
            if let Some(r) = r {
                damage = Some(damage.map_or(r, |d| d.union(&r)));
            }
        }
    }
    Damage {
        all: false,
        rects: damage.map(|r| (r, fixed > 0)).into_iter().collect(),
    }
}

/// What the items of a list showed that change without a new list, in item
/// order.
#[derive(Default)]
pub struct Live {
    /// Which surface, and its serial.
    videos: Vec<(usize, u64)>,
    /// Which animated image, and the frame of it.
    images: Vec<(usize, usize)>,
    frames: Vec<FrameLive>,
    /// The page of another process, and its serial.
    page: Option<(u64, u64)>,
}

struct FrameLive {
    serial: u64,
    list: Option<Arc<DisplayList>>,
    scroll: Point,
    live: Live,
}

fn surface_id(surface: &crate::media::VideoSurfaceRef) -> usize {
    Arc::as_ptr(&surface.0).cast::<()>() as usize
}

/// The area an `Image`/`TiledImage` item paints (its content or background
/// area) and its animation.
fn animated(item: &DisplayItem) -> Option<(Rect, usize, &crate::image::AnimatedImage)> {
    let (rect, image) = match item {
        DisplayItem::Image { rect, image, .. } => (*rect, image),
        DisplayItem::TiledImage { image, tiling, .. } => (tiling.area, image),
        _ => return None,
    };
    let animation = image.animation.as_deref()?;
    Some((rect, Arc::as_ptr(image) as usize, animation))
}

impl Live {
    /// `list` as drawn at `now` (starts each animation's clock: a decoded
    /// image nobody has shown does not run).
    pub fn of(list: &DisplayList, now: Instant) -> Live {
        let page = list.remote.as_ref().map(|p| (p.page(), p.serial()));
        let mut live = Live {
            page,
            ..Live::default()
        };
        for item in &list.items {
            match item {
                DisplayItem::Video { surface, .. } => {
                    live.videos.push((surface_id(surface), surface.serial()));
                }
                DisplayItem::Frame { content, .. } => {
                    let serial = content.serial();
                    let (list, scroll, _) = content.snapshot();
                    live.frames.push(FrameLive {
                        serial,
                        live: list
                            .as_deref()
                            .map(|l| Live::of(l, now))
                            .unwrap_or_default(),
                        list,
                        scroll,
                    });
                }
                item => {
                    if let Some((_, id, animation)) = animated(item) {
                        live.images.push((id, animation.frame_index_at(now)));
                    }
                }
            }
        }
        live
    }

    pub fn is_empty(&self) -> bool {
        self.videos.is_empty()
            && self.images.is_empty()
            && self.frames.is_empty()
            && self.page.is_none()
    }

    /// Where `list` shows something else now. (Items it did not have when it
    /// was drawn differ in [`list_damage`].)
    pub fn damage(&self, list: &DisplayList, now: Instant) -> Damage {
        let mut damage = Damage::default();
        if self.is_empty() {
            return damage;
        }
        if let (Some((page, serial)), Some(now)) = (self.page, &list.remote) {
            return match page == now.page() {
                true => now.damage_since(serial),
                false => Damage::ALL,
            };
        }
        let mut scopes = Scopes::default();
        let (mut videos, mut images) = (self.videos.iter(), self.images.iter());
        let mut frames = self.frames.iter();
        for item in &list.items {
            match item {
                DisplayItem::Video { rect, surface, .. } => {
                    if let Some(old) = videos.next()
                        && *old != (surface_id(surface), surface.serial())
                    {
                        damage.add(scopes.area(*rect));
                    }
                }
                DisplayItem::Frame { rect, content } => {
                    let Some(old) = frames.next() else { continue };
                    for r in old.damage(rect, content, now) {
                        damage.add(scopes.area(r));
                    }
                }
                item if scopes.step(item) => {}
                item => {
                    if let Some((rect, id, animation)) = animated(item)
                        && let Some(old) = images.next()
                        && *old != (id, animation.frame_index_at(now))
                    {
                        damage.add(scopes.area(rect));
                    }
                }
            }
        }
        damage
    }

    /// Whether a video in view shows another picture now, or the content of
    /// a frame in view does.
    pub fn moved(&self, list: &DisplayList, view: Rect) -> bool {
        if let (Some(page), Some(now)) = (self.page, &list.remote) {
            return page != (now.page(), now.serial());
        }
        let mut fixed = 0u32;
        let (mut videos, mut frames) = (self.videos.iter(), self.frames.iter());
        for item in &list.items {
            match item {
                DisplayItem::PushFixed => fixed += 1,
                DisplayItem::PopFixed => fixed = fixed.saturating_sub(1),
                DisplayItem::Video { rect, surface, .. } => {
                    // (Not drawn yet: a redraw is coming.)
                    let Some(old) = videos.next() else {
                        return false;
                    };
                    if *old != (surface_id(surface), surface.serial())
                        && (fixed > 0 || rect.intersects(&view))
                    {
                        return true;
                    }
                }
                DisplayItem::Frame { rect, content } => {
                    let Some(old) = frames.next() else {
                        return false;
                    };
                    if (fixed > 0 || rect.intersects(&view))
                        && let (Some(list), scroll, _) = content.snapshot()
                        && old.live.moved(&list, seen_in(rect, scroll))
                    {
                        return true;
                    }
                }
                _ => {}
            }
        }
        false
    }

    /// When an animated image in `view` (document px) changes next, and
    /// whether one already did: the shell repaints only then, so finished
    /// animations and those out of view cost nothing.
    pub fn images_due(
        &self,
        list: &DisplayList,
        view: Rect,
        now: Instant,
    ) -> (bool, Option<Instant>) {
        let (mut due, mut next) = (false, None::<Instant>);
        if self.images.is_empty() && self.frames.is_empty() {
            return (due, next);
        }
        let mut sooner = |t: Option<Instant>| {
            if let Some(t) = t {
                next = Some(next.map_or(t, |n| n.min(t)));
            }
        };
        let mut fixed = 0u32;
        let (mut images, mut frames) = (self.images.iter(), self.frames.iter());
        for item in &list.items {
            match item {
                DisplayItem::PushFixed => fixed += 1,
                DisplayItem::PopFixed => fixed = fixed.saturating_sub(1),
                DisplayItem::Frame { rect, content } => {
                    let Some(old) = frames.next() else { continue };
                    if (fixed > 0 || rect.intersects(&view))
                        && let (Some(list), scroll, _) = content.snapshot()
                    {
                        let (d, n) = old.live.images_due(&list, seen_in(rect, scroll), now);
                        due |= d;
                        sooner(n);
                    }
                }
                item => {
                    let Some((rect, id, animation)) = animated(item) else {
                        continue;
                    };
                    let old = images.next();
                    if fixed > 0 || rect.intersects(&view) {
                        let shows = (id, animation.frame_index_at(now));
                        due |= old.is_some_and(|old| *old != shows);
                        sooner(animation.next_change(now));
                    }
                }
            }
        }
        (due, next)
    }
}

/// The part of a frame's document in its box `rect`.
fn seen_in(rect: &Rect, scroll: Point) -> Rect {
    Rect::from_origin_size(scroll, Size::new(rect.width, rect.height))
}

impl FrameLive {
    /// Where the frame in the box `rect` shows something else now.
    fn damage(
        &self,
        rect: &Rect,
        content: &crate::display::FrameContentRef,
        now: Instant,
    ) -> Vec<Rect> {
        let serial = content.serial();
        let (list, scroll, _) = content.snapshot();
        let changed = serial != self.serial;
        let (Some(old), Some(new)) = (&self.list, &list) else {
            return changed.then_some(*rect).into_iter().collect();
        };
        if scroll != self.scroll {
            return vec![*rect];
        }
        let mut damage = self.live.damage(new, now);
        if changed && !Arc::ptr_eq(old, new) {
            damage = damage.and(list_damage(old, new));
        }
        match damage.settle(&backdrops(new), scroll) {
            None => vec![*rect],
            Some(rects) => rects
                .iter()
                .filter_map(|r| r.translate(rect.x, rect.y).intersection(rect))
                .collect(),
        }
    }
}

/// Ink bounds of a glyph run (an em around the pen positions).
fn glyph_bounds(font_size: f32, glyphs: &[crate::layout::PositionedGlyph]) -> Option<Rect> {
    let first = glyphs.first()?;
    let (mut x0, mut y0, mut x1, mut y1) = (first.x, first.y, first.x, first.y);
    for g in glyphs {
        x0 = x0.min(g.x);
        x1 = x1.max(g.x);
        y0 = y0.min(g.y);
        y1 = y1.max(g.y);
    }
    let em = font_size.abs().max(1.0);
    Some(Rect::new(
        x0 - em,
        y0 - 1.5 * em,
        x1 - x0 + 3.0 * em,
        y1 - y0 + 2.5 * em,
    ))
}

/// The area a clip, mask or filter scope can paint in.
fn scope_area(item: &DisplayItem) -> Rect {
    match item {
        DisplayItem::PushClip { rect, .. } => *rect,
        DisplayItem::PushMask { tiling, .. } | DisplayItem::PushGradientMask { tiling, .. } => {
            tiling.area
        }
        DisplayItem::PushMaskLayers { layers } => layers
            .iter()
            .map(|l| l.tiling.area)
            .reduce(|a, b| a.union(&b))
            .unwrap_or(Rect::ZERO),
        DisplayItem::PushFilter { ops, bounds } => match ops.last() {
            // Drawn elsewhere than its items say.
            Some(crate::style::FilterOp::Map(map)) => bounds.union(&map.apply_bounds(bounds)),
            _ => *bounds,
        },
        DisplayItem::PushClipPolygon { points } => points
            .iter()
            .map(|p| Rect::new(p.x, p.y, 0.0, 0.0))
            .reduce(|a, b| a.union(&b))
            .unwrap_or(Rect::ZERO),
        DisplayItem::PushTextMask { runs } => runs
            .iter()
            .filter_map(|r| glyph_bounds(r.font_size, &r.glyphs))
            .reduce(|a, b| a.union(&b))
            .unwrap_or(Rect::ZERO),
        _ => Rect::ZERO,
    }
}

/// Document-space bounds of a drawing item (generous for glyphs, whose
/// outlines are not known here: one em left, two right, 1.5 em above and
/// one below the baselines).
fn item_bounds(item: &DisplayItem) -> Option<Rect> {
    match item {
        DisplayItem::Rect { rect, .. }
        | DisplayItem::BackdropFilter { rect, .. }
        | DisplayItem::Border { rect, .. }
        | DisplayItem::Image { rect, .. }
        | DisplayItem::Video { rect, .. }
        | DisplayItem::Frame { rect, .. }
        | DisplayItem::Icon { rect, .. } => Some(*rect),
        DisplayItem::Decoration(run) => Some(run.bounds()),
        DisplayItem::TiledImage { tiling, .. } => Some(tiling.area),
        DisplayItem::Gradient { tiling, .. } => Some(tiling.area),
        DisplayItem::TextShadow {
            run, offset, blur, ..
        } => {
            let r = glyph_bounds(run.font_size, &run.glyphs)?;
            let pad = blur.abs() * 1.5;
            Some(Rect::new(
                r.x + offset.x - pad,
                r.y + offset.y - pad,
                r.width + 2.0 * pad,
                r.height + 2.0 * pad,
            ))
        }
        DisplayItem::Glyphs {
            font_size, glyphs, ..
        } => glyph_bounds(*font_size, glyphs),
        DisplayItem::PushClip { .. }
        | DisplayItem::PushMask { .. }
        | DisplayItem::PushMaskLayers { .. }
        | DisplayItem::PushGradientMask { .. }
        | DisplayItem::PushTextMask { .. }
        | DisplayItem::PushFilter { .. }
        | DisplayItem::PushClipPolygon { .. }
        | DisplayItem::PopClip
        | DisplayItem::PushFixed
        | DisplayItem::PopFixed => None,
        DisplayItem::BoxShadow {
            rect,
            offset,
            blur,
            spread,
            ..
        } => {
            let pad = spread.max(0.0) + 3.0 * blur.abs().max(0.0);
            Some(Rect::new(
                rect.x + offset.x - pad,
                rect.y + offset.y - pad,
                rect.width + 2.0 * pad,
                rect.height + 2.0 * pad,
            ))
        }
    }
}
