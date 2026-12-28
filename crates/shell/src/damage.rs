//! What of the page area has to be drawn again: where two display lists of a
//! page differ, and which videos, frames and moving pictures of a list show
//! something else than when it was drawn. Changes far from each other stay
//! apart: two blinking dots do not redraw everything between them.

use std::sync::Arc;
use std::time::{Duration, Instant};

use lumen_common::display::{DisplayItem, DisplayList, Moving};
use lumen_common::geom::{Point, Rect, Size};
use lumen_common::style::FilterOp;

use crate::caret::PxRect;

/// How the page area was last rasterized; page-only damage needs the same.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PageShown {
    pub scroll: Point,
    /// Device px per document px.
    pub scale: f32,
    /// The page area in device px.
    pub dest: PxRect,
    /// Notices, bubbles, select list, IME composition or a dialog were
    /// drawn over the page.
    pub overlays: bool,
}

/// Where pixels may differ.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Damage {
    /// Unknown: everywhere.
    all: bool,
    /// In px of the document or, with `true` (fixed content, which the
    /// scroll offset does not move), of the viewport.
    rects: Vec<(Rect, bool)>,
}

impl Damage {
    const ALL: Damage = Damage {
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

    /// The areas in px of the viewport of `list`, which shows from `scroll`
    /// on; `None`: everywhere.
    fn settle(&self, list: &DisplayList, scroll: Point) -> Option<Vec<Rect>> {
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
        // A `backdrop-filter` reads what is painted under it: a change there
        // repaints the whole filtered box.
        let mut backdrops = Vec::new();
        let mut fixed = 0u32;
        for item in &list.items {
            match item {
                DisplayItem::PushFixed => fixed += 1,
                DisplayItem::PopFixed => fixed = fixed.saturating_sub(1),
                DisplayItem::BackdropFilter { rect, .. } => {
                    backdrops.push(place(&(*rect, fixed > 0)));
                }
                _ => {}
            }
        }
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

/// Which items of the new list are others than in the old one.
#[derive(Debug, Default)]
pub(crate) struct Changed {
    items: Vec<u32>,
    /// More than single items: numbers mean something else now.
    moved_on: bool,
}

/// Where `new` may draw differently from `old`. O(items).
pub(crate) fn list_damage(old: &DisplayList, new: &DisplayList) -> Damage {
    changes(old, new, &mut Changed::default())
}

/// [`list_damage`], and which items changed.
pub(crate) fn changes(old: &DisplayList, new: &DisplayList, changed: &mut Changed) -> Damage {
    if old.background != new.background {
        changed.moved_on = true;
        return Damage::ALL;
    }
    let counted = lumen_common::tally::start();
    let small = item_damage(&old.items, &new.items, changed);
    changed.moved_on |= small.is_none();
    lumen_common::tally::add(counted, 1, || {
        format!("compare lists (change by change: {})", small.is_some())
    });
    small.unwrap_or_else(|| range_damage(&old.items, &new.items))
}

/// So many items are looked through for where two lists go on alike.
const RESYNC: usize = 160;

/// Where a scope ends, or fixed content begins or ends (which end alike).
fn closes(item: &DisplayItem) -> bool {
    matches!(
        item,
        DisplayItem::PopClip | DisplayItem::PushFixed | DisplayItem::PopFixed
    )
}

/// How many items of `a` and `b` to leave out until both go on alike: for
/// two items (one common spacer is no match), or for one if that comes much
/// earlier (where a clip begins or ends only if as many are left out of both).
fn resync(a: &[DisplayItem], b: &[DisplayItem]) -> Option<(usize, usize)> {
    let shape = |i: &DisplayItem| !i.opens() && !closes(i);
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
fn item_damage(old: &[DisplayItem], new: &[DisplayItem], marks: &mut Changed) -> Option<Damage> {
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
                marks.items.push((new.len() - b.len()) as u32);
            }
            if alike || x.opens() && y.opens() {
                (a, b) = (&a[1..], &b[1..]);
                continue;
            }
        }
        let (i, j) = resync(a, b)?;
        let kind = |i: &DisplayItem| (i.opens(), closes(i));
        let first = new.len() - b.len();
        let pairs = a[..i].iter().zip(&b[..j]);
        marks.moved_on |= i != j || pairs.clone().any(|(x, y)| kind(x) != kind(y));
        let others = pairs.enumerate().filter(|(_, (x, y))| !same(x, y));
        marks.items.extend(others.map(|(n, _)| (first + n) as u32));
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

/// What keeps changing in the page shown, for
/// [`Rasterizer::rasterize_moving`](lumen_common::display::Rasterizer::rasterize_moving).
#[derive(Default)]
pub(crate) struct Movers {
    page: u64,
    /// The items that changed lately, ascending, and when they last did.
    items: Vec<u32>,
    seen: Vec<Instant>,
    now: Vec<u32>,
}

impl Movers {
    /// What has not changed for so long stands still.
    const STILL: Duration = Duration::from_secs(3);

    /// The list drawn at `now` differs so from the last one.
    pub fn step(&mut self, changed: Changed, now: Instant) -> Moving<'_> {
        if changed.moved_on {
            self.items.clear();
            self.seen.clear();
            self.page += 1;
        }
        let last = |t: &Instant| now.duration_since(*t) < Self::STILL;
        if !self.seen.iter().all(last) {
            let mut seen = self.seen.iter();
            self.items.retain(|_| seen.next().is_some_and(last));
            self.seen.retain(last);
        }
        self.now = changed.items;
        self.now.sort_unstable();
        self.now.dedup();
        for &item in &self.now {
            match self.items.binary_search(&item) {
                Ok(i) => self.seen[i] = now,
                Err(i) => {
                    self.items.insert(i, item);
                    self.seen.insert(i, now);
                }
            }
        }
        Moving {
            page: self.page,
            items: &self.items,
            now: &self.now,
        }
    }

    /// When nothing moves any more, if something did.
    pub fn until(&self) -> Option<Instant> {
        self.seen.iter().max().map(|t| *t + Self::STILL)
    }

    /// Another page is shown, or this one in another way.
    pub fn clear(&mut self) {
        self.items.clear();
        self.seen.clear();
        self.page += 1;
    }
}

/// What the items of a list showed that change without a new list, in item
/// order.
#[derive(Default)]
pub(crate) struct Live {
    /// Which surface, and its serial.
    videos: Vec<(usize, u64)>,
    /// Which animated image, and the frame of it.
    images: Vec<(usize, usize)>,
    frames: Vec<FrameLive>,
}

struct FrameLive {
    serial: u64,
    list: Option<Arc<DisplayList>>,
    scroll: Point,
    live: Live,
}

fn surface_id(surface: &lumen_common::media::VideoSurfaceRef) -> usize {
    Arc::as_ptr(&surface.0).cast::<()>() as usize
}

/// The area an `Image`/`TiledImage` item paints (its content or background
/// area) and its animation.
fn animated(item: &DisplayItem) -> Option<(Rect, usize, &lumen_common::image::AnimatedImage)> {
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
        let mut live = Live::default();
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
        self.videos.is_empty() && self.images.is_empty() && self.frames.is_empty()
    }

    /// Where `list` shows something else now. (Items it did not have when it
    /// was drawn differ in [`list_damage`].)
    pub fn damage(&self, list: &DisplayList, now: Instant, changed: &mut Changed) -> Damage {
        let mut damage = Damage::default();
        if self.is_empty() {
            return damage;
        }
        let mut scopes = Scopes::default();
        let (mut videos, mut images) = (self.videos.iter(), self.images.iter());
        let mut frames = self.frames.iter();
        for (n, item) in list.items.iter().enumerate() {
            match item {
                DisplayItem::Video { rect, surface, .. } => {
                    if let Some(old) = videos.next()
                        && *old != (surface_id(surface), surface.serial())
                    {
                        damage.add(scopes.area(*rect));
                        changed.items.push(n as u32);
                    }
                }
                DisplayItem::Frame { rect, content } => {
                    let Some(old) = frames.next() else { continue };
                    let parts = old.damage(rect, content, now);
                    if !parts.is_empty() {
                        changed.items.push(n as u32);
                    }
                    for r in parts {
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
                        changed.items.push(n as u32);
                    }
                }
            }
        }
        damage
    }

    /// Whether a video in view shows another picture now, or the content of
    /// a frame in view does.
    pub fn moved(&self, list: &DisplayList, view: Rect) -> bool {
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
        content: &lumen_common::display::FrameContentRef,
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
        let mut inside = Changed::default();
        let mut damage = self.live.damage(new, now, &mut inside);
        if changed && !Arc::ptr_eq(old, new) {
            damage = damage.and(changes(old, new, &mut inside));
        }
        match damage.settle(new, scroll) {
            None => vec![*rect],
            Some(rects) => rects
                .iter()
                .filter_map(|r| r.translate(rect.x, rect.y).intersection(rect))
                .collect(),
        }
    }
}

/// Ink bounds of a glyph run (an em around the pen positions).
fn glyph_bounds(font_size: f32, glyphs: &[lumen_common::layout::PositionedGlyph]) -> Option<Rect> {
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
            Some(lumen_common::style::FilterOp::Map(map)) => {
                bounds.union(&map.apply_bounds(bounds))
            }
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

/// At most so many areas are drawn on their own.
const MAX_REGIONS: usize = 8;
/// Areas are drawn in one when that adds no more pixels than this (what
/// walking the list once more costs).
const SPARE_PIXELS: u64 = 64 * 64;

/// The device rects of the page area to redraw for `damage` of `list` on a
/// page shown as `shown`: rounded outwards plus 2 px for antialiasing,
/// clipped to the page area, apart from each other.
pub(crate) fn page_regions(damage: &Damage, list: &DisplayList, shown: &PageShown) -> Vec<PxRect> {
    let Some(rects) = damage.settle(list, shown.scroll) else {
        return vec![shown.dest];
    };
    let mut out: Vec<PxRect> = Vec::new();
    for r in rects.iter().filter_map(|r| device_rect(r, shown)) {
        add_region(&mut out, r);
    }
    while out.len() > MAX_REGIONS {
        // The two whose common box adds the least.
        let mut best = (u64::MAX, 0, 1);
        for i in 0..out.len() {
            for j in i + 1..out.len() {
                best = best.min((spare(&out[i], &out[j]), i, j));
            }
        }
        let b = out.swap_remove(best.2);
        let a = out.swap_remove(best.1);
        add_region(&mut out, join(&a, &b));
    }
    out
}

fn device_rect(r: &Rect, shown: &PageShown) -> Option<PxRect> {
    let (s, d) = (shown.scale, shown.dest);
    let x0 = (r.x * s).floor() - 2.0 + d.x as f32;
    let y0 = (r.y * s).floor() - 2.0 + d.y as f32;
    let x1 = (r.max_x() * s).ceil() + 2.0 + d.x as f32;
    let y1 = (r.max_y() * s).ceil() + 2.0 + d.y as f32;
    let x0 = x0.max(d.x as f32);
    let y0 = y0.max(d.y as f32);
    let x1 = x1.min((d.x + d.w) as f32);
    let y1 = y1.min((d.y + d.h) as f32);
    (x1 > x0 && y1 > y0).then_some(PxRect {
        x: x0 as u32,
        y: y0 as u32,
        w: (x1 - x0) as u32,
        h: (y1 - y0) as u32,
    })
}

fn join(a: &PxRect, b: &PxRect) -> PxRect {
    let (x, y) = (a.x.min(b.x), a.y.min(b.y));
    PxRect {
        x,
        y,
        w: (a.x + a.w).max(b.x + b.w) - x,
        h: (a.y + a.h).max(b.y + b.h) - y,
    }
}

/// The pixels the box around both has beyond theirs.
fn spare(a: &PxRect, b: &PxRect) -> u64 {
    let area = |r: &PxRect| u64::from(r.w) * u64::from(r.h);
    area(&join(a, b)).saturating_sub(area(a) + area(b))
}

/// Add `r`, in one with those it overlaps or nearly touches.
fn add_region(out: &mut Vec<PxRect>, mut r: PxRect) {
    let meets = |a: &PxRect, b: &PxRect| {
        a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
    };
    while let Some(i) = out
        .iter()
        .position(|o| meets(o, &r) || spare(o, &r) <= SPARE_PIXELS)
    {
        r = join(&out.swap_remove(i), &r);
    }
    out.push(r);
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use lumen_common::display::{CornerRadii, FrameContentRef, ImageTiling};
    use lumen_common::style::Color;

    use super::*;

    fn rect_item(x: f32, y: f32, w: f32, h: f32) -> DisplayItem {
        DisplayItem::Rect {
            rect: Rect::new(x, y, w, h),
            color: Color::BLACK,
            radii: CornerRadii::ZERO,
        }
    }

    fn list(items: Vec<DisplayItem>) -> DisplayList {
        DisplayList {
            items,
            size: Size::new(800.0, 2000.0),
            background: Color::WHITE,
        }
    }

    fn at(rects: &[Rect]) -> Damage {
        Damage {
            all: false,
            rects: rects.iter().map(|&r| (r, false)).collect(),
        }
    }

    fn fixed(rect: Rect) -> Damage {
        Damage {
            all: false,
            rects: vec![(rect, true)],
        }
    }

    #[test]
    fn list_damage_bounds_the_changed_items() {
        let base = vec![
            rect_item(0.0, 0.0, 800.0, 50.0),
            rect_item(10.0, 100.0, 20.0, 20.0),
            rect_item(0.0, 1000.0, 800.0, 50.0),
        ];
        let old = list(base.clone());
        assert_eq!(list_damage(&old, &old.clone()), Damage::default());
        // One item changed in place: where it was and where it is.
        let mut changed = base.clone();
        changed[1] = rect_item(40.0, 100.0, 20.0, 30.0);
        assert_eq!(
            list_damage(&old, &list(changed)),
            at(&[
                Rect::new(10.0, 100.0, 20.0, 20.0),
                Rect::new(40.0, 100.0, 20.0, 30.0)
            ])
        );
        // An insertion does not damage the shifted unchanged items, nor do
        // several.
        let mut inserted = base.clone();
        inserted.insert(2, rect_item(300.0, 300.0, 10.0, 10.0));
        assert_eq!(
            list_damage(&old, &list(inserted.clone())),
            at(&[Rect::new(300.0, 300.0, 10.0, 10.0)])
        );
        let clip = DisplayItem::PushClip {
            rect: Rect::new(600.0, 600.0, 50.0, 50.0),
            radii: CornerRadii::ZERO,
        };
        inserted.extend([
            rect_item(700.0, 700.0, 10.0, 10.0),
            clip,
            rect_item(0.0, 610.0, 1000.0, 10.0),
            DisplayItem::PopClip,
            rect_item(0.0, 1100.0, 800.0, 50.0),
        ]);
        let mut longer = base.clone();
        longer.push(rect_item(0.0, 1100.0, 800.0, 50.0));
        assert_eq!(
            list_damage(&list(longer), &list(inserted)),
            at(&[
                Rect::new(300.0, 300.0, 10.0, 10.0),
                Rect::new(700.0, 700.0, 10.0, 10.0),
                Rect::new(600.0, 610.0, 50.0, 10.0)
            ])
        );
        // A new background repaints everything.
        let mut dark = old.clone();
        dark.background = Color::rgb(0, 0, 0);
        assert_eq!(list_damage(&old, &dark), Damage::ALL);
    }

    /// Two changes far from each other do not redraw what is in between, in
    /// whatever coordinates they are.
    #[test]
    fn distant_changes_stay_apart() {
        let items = |on: f32| {
            vec![
                rect_item(0.0, 0.0, 10.0 + on, 10.0),
                rect_item(0.0, 300.0, 800.0, 50.0),
                rect_item(700.0, 500.0, 10.0 + on, 10.0),
                DisplayItem::PushFixed,
                rect_item(20.0, 400.0, 10.0 + on, 10.0),
                DisplayItem::PopFixed,
            ]
        };
        let (old, new) = (list(items(0.0)), list(items(5.0)));
        let shown = PageShown {
            scroll: Point::new(0.0, 100.0),
            scale: 1.0,
            dest: PxRect {
                x: 0,
                y: 0,
                w: 800,
                h: 600,
            },
            overlays: false,
        };
        // (The first one is scrolled out of view.)
        let mut regions = page_regions(&list_damage(&old, &new), &new, &shown);
        regions.sort_by_key(|r| r.x);
        let px = |x, y| PxRect { x, y, w: 19, h: 14 };
        assert_eq!(regions, [px(18, 398), px(698, 398)]);
        // Many of them end up in few areas, which cover all.
        let dots = |on: f32| {
            let dot =
                |i: usize| rect_item((i % 8) as f32 * 95.0, (i / 8) as f32 * 95.0, 5.0 + on, 5.0);
            list((0..48).map(dot).collect())
        };
        let (old, new) = (dots(0.0), dots(1.0));
        let shown = PageShown {
            scroll: Point::ZERO,
            ..shown
        };
        let regions = page_regions(&list_damage(&old, &new), &new, &shown);
        assert!(regions.len() <= MAX_REGIONS);
        for i in 0..48u32 {
            let (x, y) = (i % 8 * 95, i / 8 * 95);
            let holds =
                |r: &PxRect| r.x <= x && r.y <= y && r.x + r.w >= x + 6 && r.y + r.h >= y + 5;
            assert!(regions.iter().any(holds), "{x},{y}");
        }
    }

    #[test]
    fn changes_repaint_a_whole_filter_layer() {
        let filter = DisplayItem::PushFilter {
            ops: vec![lumen_common::style::FilterOp::Blur(4.0)].into(),
            bounds: Rect::new(0.0, 0.0, 200.0, 100.0),
        };
        let old = list(vec![
            filter.clone(),
            rect_item(10.0, 10.0, 20.0, 20.0),
            DisplayItem::PopClip,
            rect_item(0.0, 500.0, 10.0, 10.0),
        ]);
        let layer = Rect::new(0.0, 0.0, 200.0, 100.0);
        let mut items = old.items.clone();
        items[1] = rect_item(10.0, 10.0, 20.0, 30.0);
        let shown = |d: Damage| d.settle(&old, Point::ZERO).unwrap();
        assert!(
            shown(list_damage(&old, &list(items)))
                .iter()
                .all(|r| *r == layer)
        );
        // Also with items more or less.
        let mut items = old.items.clone();
        items.insert(1, rect_item(10.0, 10.0, 20.0, 30.0));
        assert_eq!(shown(list_damage(&old, &list(items))), [layer]);
        // A change after the layer closed is not widened.
        let mut items = old.items.clone();
        items[3] = rect_item(0.0, 500.0, 10.0, 20.0);
        for r in shown(list_damage(&old, &list(items))) {
            assert!(r.y >= 500.0);
        }
    }

    #[test]
    fn a_backdrop_filter_repaints_with_what_is_under_it() {
        let backdrop = Rect::new(100.0, 0.0, 200.0, 50.0);
        let items = |w: f32| {
            vec![
                rect_item(90.0, 140.0, w, 20.0),
                rect_item(500.0, 140.0, w, 20.0),
                DisplayItem::PushFixed,
                DisplayItem::BackdropFilter {
                    rect: backdrop,
                    radii: CornerRadii::ZERO,
                    ops: vec![lumen_common::style::FilterOp::Blur(4.0)].into(),
                },
                DisplayItem::PopFixed,
            ]
        };
        let (old, new) = (list(items(20.0)), list(items(21.0)));
        // Scrolled so that the first is under the fixed header.
        let rects = list_damage(&old, &new)
            .settle(&new, Point::new(0.0, 120.0))
            .unwrap();
        assert!(
            rects.contains(&Rect::new(90.0, 0.0, 210.0, 50.0)),
            "{rects:?}"
        );
        assert!(
            rects.contains(&Rect::new(500.0, 20.0, 21.0, 20.0)),
            "{rects:?}"
        );
    }

    #[test]
    fn fixed_content_does_not_scroll() {
        let old = list(vec![
            rect_item(0.0, 0.0, 800.0, 50.0),
            DisplayItem::PushFixed,
            rect_item(10.0, 10.0, 100.0, 20.0),
            DisplayItem::PopFixed,
            rect_item(0.0, 1000.0, 800.0, 50.0),
        ]);
        let mut items = old.items.clone();
        items[2] = rect_item(10.0, 10.0, 100.0, 30.0);
        let both = fixed(Rect::new(10.0, 10.0, 100.0, 20.0))
            .and(fixed(Rect::new(10.0, 10.0, 100.0, 30.0)));
        assert_eq!(list_damage(&old, &list(items)), both);
    }

    #[test]
    fn list_damage_covers_changed_clip_scopes() {
        let clip = |x: f32| DisplayItem::PushClip {
            rect: Rect::new(x, 0.0, 100.0, 100.0),
            radii: CornerRadii::ZERO,
        };
        let inner = rect_item(500.0, 500.0, 10.0, 10.0);
        // The clip moved: the unchanged item inside may be clipped
        // differently, within the old and new clip areas.
        let old = list(vec![clip(0.0), inner.clone(), DisplayItem::PopClip]);
        let new = list(vec![clip(50.0), inner.clone(), DisplayItem::PopClip]);
        assert_eq!(
            list_damage(&old, &new),
            at(&[Rect::new(0.0, 0.0, 150.0, 100.0)])
        );
        // What changes inside a clip shows only there.
        let moved = list(vec![
            clip(0.0),
            rect_item(90.0, 90.0, 40.0, 40.0),
            DisplayItem::PopClip,
        ]);
        assert_eq!(
            list_damage(&old, &moved),
            at(&[Rect::new(90.0, 90.0, 10.0, 10.0)])
        );
        // A scope from the common prefix closed earlier: its area counts.
        let a = rect_item(20.0, 20.0, 5.0, 5.0);
        let old = list(vec![
            clip(0.0),
            a.clone(),
            inner.clone(),
            DisplayItem::PopClip,
        ]);
        let new = list(vec![
            clip(0.0),
            a.clone(),
            DisplayItem::PopClip,
            inner.clone(),
        ]);
        let damage = list_damage(&old, &new);
        let r = damage.rects[0].0;
        assert!(r.contains(Point::new(0.0, 0.0)) && r.contains(Point::new(505.0, 505.0)));
    }

    #[test]
    fn regions_map_document_damage_to_device_px() {
        let shown = PageShown {
            scroll: Point::new(0.0, 100.0),
            scale: 2.0,
            dest: PxRect {
                x: 0,
                y: 152,
                w: 1600,
                h: 900,
            },
            overlays: false,
        };
        let empty = list(Vec::new());
        let regions = |d: Damage| page_regions(&d, &empty, &shown);
        assert_eq!(regions(Damage::default()), []);
        assert_eq!(regions(Damage::ALL), [shown.dest]);
        // (10, 110) document → (20, 152 + 20) device, 2 px margin.
        assert_eq!(
            regions(at(&[Rect::new(10.0, 110.0, 5.0, 5.0)])),
            [PxRect {
                x: 18,
                y: 170,
                w: 14,
                h: 14
            }]
        );
        // Scrolled out of view: nothing to draw; clipped to the page area.
        assert_eq!(regions(at(&[Rect::new(0.0, 0.0, 10.0, 10.0)])), []);
        let clipped = regions(at(&[Rect::new(-50.0, 95.0, 100.0, 10.0)]));
        assert_eq!((clipped[0].x, clipped[0].y), (0, 152));
    }

    fn video_item(rect: Rect, surface: lumen_common::media::VideoSurfaceRef) -> DisplayItem {
        DisplayItem::Video {
            rect,
            surface,
            poster: None,
            fit: lumen_common::style::ObjectFit::Fill,
            position: Default::default(),
            opacity: 1.0,
            controls: lumen_common::media::ControlsBar::None,
        }
    }

    /// A 1×1 animated image with one solid frame per delay (`plays` 0 =
    /// endless).
    fn animated_test_image(delays_ms: &[u64], plays: u32) -> lumen_common::image::ImageRef {
        use lumen_common::image::{AnimatedImage, AnimationFrame, DecodedImage, FrameDisposal};
        let frames = delays_ms
            .iter()
            .enumerate()
            .map(|(i, ms)| {
                AnimationFrame::new(
                    0,
                    0,
                    1,
                    1,
                    vec![i as u8, 0, 0, 255],
                    Duration::from_millis(*ms),
                    FrameDisposal::Keep,
                )
            })
            .collect();
        let animation = AnimatedImage::new(1, 1, frames, plays).expect("animation");
        Arc::new(DecodedImage {
            width: 1,
            height: 1,
            pixels: vec![0, 0, 0, 255],
            vector: None,
            stored: None,
            natural_size: true,
            inner: None,
            animation: Some(Arc::new(animation)),
            origin_clean: true,
            partial: false,
            turned: None,
        })
    }

    fn image_item(rect: Rect, image: lumen_common::image::ImageRef) -> DisplayItem {
        DisplayItem::Image {
            rect,
            image,
            fit: lumen_common::style::ObjectFit::Fill,
            position: Default::default(),
            opacity: 1.0,
        }
    }

    const VIEW: Rect = Rect::new(0.0, 0.0, 800.0, 600.0);

    #[test]
    fn animated_images_repaint_only_visible_frame_changes() {
        let rect = Rect::new(10.0, 100.0, 20.0, 20.0);
        let list = list(vec![image_item(rect, animated_test_image(&[100, 100], 0))]);
        let t0 = Instant::now();
        let live = Live::of(&list, t0);
        assert_eq!(
            live.images_due(&list, VIEW, t0),
            (false, Some(t0 + Duration::from_millis(100))),
            "frame 0 is current; the next change is in 100 ms"
        );
        assert_eq!(
            live.images_due(&list, Rect::new(0.0, 1000.0, 800.0, 600.0), t0),
            (false, None),
            "an off-screen animation schedules nothing"
        );
        let later = t0 + Duration::from_millis(100);
        assert_eq!(
            live.images_due(&list, VIEW, later),
            (true, Some(later + Duration::from_millis(100))),
            "the second frame is due"
        );
        assert_eq!(live.damage(&list, later), at(&[rect]));
        assert_eq!(live.damage(&list, t0), Damage::default());
    }

    #[test]
    fn finished_animations_stop_requesting_repaints() {
        let list = list(vec![DisplayItem::TiledImage {
            image: animated_test_image(&[100, 100], 1),
            tiling: ImageTiling {
                area: Rect::new(0.0, 0.0, 10.0, 10.0),
                tile: Rect::new(0.0, 0.0, 10.0, 10.0),
                repeat_x: false,
                repeat_y: false,
            },
            opacity: 1.0,
        }]);
        let t0 = Instant::now();
        let live = Live::of(&list, t0);
        let end = t0 + Duration::from_millis(200);
        assert_eq!(
            live.images_due(&list, VIEW, end),
            (true, None),
            "the last frame is due once, and no further change follows"
        );
        let live = Live::of(&list, end);
        assert_eq!(
            live.images_due(&list, VIEW, end + Duration::from_secs(5)),
            (false, None)
        );
    }

    #[test]
    fn a_new_video_picture_damages_only_the_video() {
        let still = Arc::new(lumen_common::fakes::StillSurface::new(None, Some((2, 1))));
        let surface = lumen_common::media::VideoSurfaceRef(still.clone());
        let rect = Rect::new(10.0, 20.0, 320.0, 180.0);
        let video = video_item(rect, surface);
        let page = list(vec![rect_item(0.0, 0.0, 800.0, 50.0), video.clone()]);
        let now = Instant::now();
        let live = Live::of(&page, now);
        assert_eq!(live.damage(&page, now), Damage::default());
        assert!(!live.moved(&page, VIEW));

        still.serial.store(1, Ordering::Relaxed);
        assert_eq!(live.damage(&page, now), at(&[rect]));
        assert!(live.moved(&page, VIEW));
        // Nobody sees one that is scrolled away.
        assert!(!live.moved(&page, Rect::new(0.0, 900.0, 800.0, 600.0)));

        // Inside `position: fixed`: the damage is in viewport coordinates.
        let pinned = list(vec![
            DisplayItem::PushFixed,
            video.clone(),
            DisplayItem::PopFixed,
        ]);
        let live = Live::of(&pinned, now);
        still.serial.store(2, Ordering::Relaxed);
        assert_eq!(live.damage(&pinned, now), fixed(rect));
        assert!(live.moved(&pinned, Rect::new(0.0, 900.0, 800.0, 600.0)));
    }

    /// A small change in a frame redraws that part of it.
    #[test]
    fn changes_in_a_frame_stay_small() {
        let content = FrameContentRef::new();
        let size = Size::new(300.0, 250.0);
        let child = |w: f32| {
            Arc::new(list(vec![
                rect_item(0.0, 0.0, 300.0, 250.0),
                rect_item(20.0, 60.0, w, 10.0),
            ]))
        };
        content.set(Some(child(10.0)), Point::new(0.0, 50.0), size);
        let page = list(vec![DisplayItem::Frame {
            rect: Rect::new(100.0, 200.0, 300.0, 250.0),
            content: content.clone(),
        }]);
        let now = Instant::now();
        let live = Live::of(&page, now);
        content.set(Some(child(12.0)), Point::new(0.0, 50.0), size);
        let areas = |d: Damage| d.settle(&page, Point::ZERO).unwrap();
        let changed = areas(live.damage(&page, now));
        assert_eq!(changed.last(), Some(&Rect::new(120.0, 210.0, 12.0, 10.0)));
        assert!(changed.iter().all(|r| r.height == 10.0), "{changed:?}");
        // Scrolled: all of it.
        content.set_scroll(Point::new(0.0, 60.0));
        assert_eq!(
            areas(live.damage(&page, now)),
            [Rect::new(100.0, 200.0, 300.0, 250.0)]
        );
    }
}
