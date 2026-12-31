//! What of a page has to be drawn again: where two display lists of it differ,
//! and which videos, frames and moving pictures of a list show something else
//! than when it was drawn. Changes far from each other stay apart: two
//! blinking dots do not redraw everything between them.

use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::display::{DisplayItem, DisplayList, Moving, object_fit_rect};
use crate::geom::{Point, Rect, Size};
use crate::image::ImageRef;
use crate::style::FilterOp;

/// Where pixels may differ.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Damage {
    /// Unknown: everywhere.
    pub all: bool,
    pub areas: Vec<Area>,
}

/// Which pixels at the sides of an [`Area`] change.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Edge {
    /// Some around it too: glyphs and antialiasing reach out of it.
    #[default]
    Soft,
    /// None that it does not touch: a clip cuts a picture.
    Cut,
    /// Whole ones, up to the nearest: the picture of a video.
    Sharp,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Area {
    /// In px of the document or, of `fixed` content (which the scroll offset
    /// does not move), of the viewport.
    pub rect: Rect,
    pub fixed: bool,
    pub edge: Edge,
    /// The number of the first item that draws something else there.
    pub item: u32,
}

impl Damage {
    pub const ALL: Damage = Damage {
        all: true,
        areas: Vec::new(),
    };

    /// Item `item` draws something else in `area`.
    fn add(&mut self, item: usize, area: Option<Area>) {
        if let Some(area) = area
            && !self.all
            && !area.rect.is_empty()
        {
            self.areas.push(Area {
                item: item as u32,
                ..area
            });
        }
    }

    pub fn and(mut self, other: Damage) -> Damage {
        if self.all || other.all {
            return Damage::ALL;
        }
        self.areas.extend(other.areas);
        self
    }

    /// The areas in px of the viewport, which shows the page from `scroll`
    /// on, and their edges; `None`: everywhere.
    pub fn placed(&self, scroll: Point) -> Option<Vec<(Rect, Edge)>> {
        let areas = self.areas.iter();
        (!self.all).then(|| {
            areas
                .map(|a| (placed(&a.rect, a.fixed, scroll), a.edge))
                .collect()
        })
    }

    /// [`Self::placed`], with all of each of the page's `backdrops`
    /// ([`backdrops`]) that is touched.
    pub fn settle(&self, backdrops: &[(Rect, bool)], scroll: Point) -> Option<Vec<(Rect, Edge)>> {
        let mut rects = self.placed(scroll)?;
        if rects.is_empty() {
            return Some(rects);
        }
        let backdrops = backdrops.iter().map(|(r, fixed)| placed(r, *fixed, scroll));
        let backdrops: Vec<Rect> = backdrops.collect();
        let mut grown = !backdrops.is_empty();
        while std::mem::take(&mut grown) {
            for (r, edge) in &mut rects {
                for b in &backdrops {
                    let all = r.union(b);
                    if r.intersects(b) && all != *r {
                        *r = all;
                        *edge = Edge::Soft;
                        grown = true;
                    }
                }
            }
        }
        Some(rects)
    }
}

/// `r` of the document or, if `fixed`, of the viewport, in px of the latter.
fn placed(r: &Rect, fixed: bool, scroll: Point) -> Rect {
    match fixed {
        true => *r,
        false => r.translate(-scroll.x, -scroll.y),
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
                self.push(item.scope_area(), spreads(item));
            }
            _ => return false,
        }
        true
    }

    /// What drawing something else in `rect` here can change.
    fn area(&self, rect: Rect) -> Option<Area> {
        let (limit, layer) = self.inner();
        let rect = match (layer, limit) {
            (Some(layer), _) => Some(layer),
            (None, Some(limit)) => rect.intersection(&limit),
            (None, None) => Some(rect),
        };
        Some(Area {
            rect: rect?,
            fixed: self.fixed > 0,
            edge: Edge::Soft,
            item: 0,
        })
    }

    /// [`Self::area`] of a picture that changes only the pixels of `rect`.
    fn picture(&self, rect: Rect) -> Option<Area> {
        self.area(rect).map(|area| Area {
            edge: match self.inner().1 {
                Some(_) => Edge::Soft,
                None if area.rect == rect => Edge::Sharp,
                None => Edge::Cut,
            },
            ..area
        })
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

/// Where `new` shows something else than `old` if both draw a version of one
/// vector image in the same place.
fn picture_changes(old: &DisplayItem, new: &DisplayItem) -> Option<Vec<Rect>> {
    // `old` with the image of `new`, and where one of them is drawn.
    let swapped = |image: &ImageRef| {
        let mut item = old.clone();
        if let DisplayItem::Image { image: i, .. } | DisplayItem::TiledImage { image: i, .. } =
            &mut item
        {
            *i = Arc::clone(image);
        }
        item
    };
    let (from, to, tile, area) = match (old, new) {
        (
            DisplayItem::Image { image: from, .. },
            DisplayItem::Image {
                image: to,
                rect,
                fit,
                position,
                ..
            },
        ) => {
            let size = (to.width as f32, to.height as f32);
            (
                from,
                to,
                object_fit_rect(*rect, size, *fit, *position),
                *rect,
            )
        }
        (
            DisplayItem::TiledImage { image: from, .. },
            DisplayItem::TiledImage {
                image: to, tiling, ..
            },
        ) if !tiling.repeat_x && !tiling.repeat_y => (from, to, tiling.tile, tiling.area),
        _ => return None,
    };
    let (older, newer) = (from.vector.as_ref()?, to.vector.as_ref()?);
    if (from.width, from.height) != (to.width, to.height) || !same(&swapped(to), new) {
        return None;
    }
    let changed = newer.changed_since(&**older, tile.width, tile.height)?;
    let placed = changed.iter().map(|r| r.translate(tile.x, tile.y));
    Some(placed.filter_map(|r| r.intersection(&area)).collect())
}

/// Which items of the new list are others than in the old one.
#[derive(Debug, Default)]
pub struct Changed {
    pub items: Vec<u32>,
    /// More than single items: numbers mean something else now.
    pub moved_on: bool,
}

/// Where `new` may draw differently from `old`. O(items).
pub fn list_damage(old: &DisplayList, new: &DisplayList) -> Damage {
    changes(old, new, &mut Changed::default())
}

/// [`list_damage`], and which items changed.
pub fn changes(old: &DisplayList, new: &DisplayList, changed: &mut Changed) -> Damage {
    match (&old.remote, &new.remote) {
        (None, None) => {}
        // (What has changed since it was drawn, [`Live`] knows.)
        (Some(old), Some(new)) if old.page() == new.page() => return Damage::default(),
        _ => {
            changed.moved_on = true;
            return Damage::ALL;
        }
    }
    if old.background != new.background {
        changed.moved_on = true;
        return Damage::ALL;
    }
    let counted = crate::tally::start();
    let small = item_damage(&old.items, &new.items, changed);
    changed.moved_on |= small.is_none();
    crate::tally::add(counted, 1, || {
        format!("compare lists (change by change: {})", small.is_some())
    });
    let damage = small.unwrap_or_else(|| range_damage(&old.items, &new.items));
    for a in damage
        .areas
        .iter()
        .filter(|a| a.rect.width * a.rect.height > LARGE)
    {
        crate::tally::add(crate::tally::start(), 1, || {
            let item = format!("{:?}", new.items.get(a.item as usize));
            format!(
                "large change: {}",
                item.chars().take(160).collect::<String>()
            )
        });
    }
    damage
}

/// An area worth a word in the tally.
const LARGE: f32 = 60_000.0;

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
    // So many items further on are others in the same order.
    let mut paired = 0usize;
    while !(a.is_empty() && b.is_empty()) {
        let first = new.len() - b.len();
        if let ([x, ..], [y, ..]) = (a, b) {
            let alike = same(x, y);
            if alike {
                scopes.step(y);
            } else if x.opens() && y.opens() {
                // What is inside may be clipped or filtered differently.
                let area = x.scope_area().union(&y.scope_area());
                if !same_group(x, y) {
                    damage.add(first, scopes.area(area));
                }
                scopes.push(area, spreads(x) || spreads(y));
                marks.items.push(first as u32);
            } else if paired > 0 {
                if closes(x) || closes(y) {
                    return None;
                }
                let areas = match picture_changes(x, y) {
                    Some(areas) => areas,
                    None => [x, y].iter().filter_map(|i| i.bounds()).collect(),
                };
                for r in areas {
                    damage.add(first, scopes.area(r));
                }
                marks.items.push(first as u32);
            }
            if alike || x.opens() && y.opens() || paired > 0 {
                (a, b) = (&a[1..], &b[1..]);
                paired = paired.saturating_sub(1);
                continue;
            }
        }
        let (i, j) = resync(a, b)?;
        let kind = |i: &DisplayItem| (i.opens(), closes(i));
        let mut pairs = a[..i].iter().zip(&b[..j]);
        if i == j && pairs.all(|(x, y)| kind(x) == kind(y)) {
            paired = i;
            continue;
        }
        marks.moved_on = true;
        let others = a[..i].iter().zip(&b[..j]).enumerate();
        let others = others.filter(|(_, (x, y))| !same(x, y));
        marks.items.extend(others.map(|(n, _)| (first + n) as u32));
        for changed in [&a[..i], &b[..j]] {
            let depth = scopes.open.len();
            for item in changed {
                if !scopes.step(item) {
                    damage.add(first, item.bounds().and_then(|r| scopes.area(r)));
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
                    layers.push((open.len(), item.scope_area()));
                }
                open.push(item.scope_area());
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
                    let r = item.scope_area();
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
                item => item.bounds(),
            };
            if let Some(r) = r {
                damage = Some(damage.map_or(r, |d| d.union(&r)));
            }
        }
    }
    Damage {
        all: false,
        areas: damage
            .map(|rect| Area {
                rect,
                fixed: fixed > 0,
                edge: Edge::Soft,
                item: prefix as u32,
            })
            .into_iter()
            .collect(),
    }
}

/// What keeps changing in the page shown, for
/// [`Rasterizer::rasterize_moving`](crate::display::Rasterizer::rasterize_moving).
#[derive(Default)]
pub struct Movers {
    page: u64,
    /// The items that changed lately, ascending, and when they last did.
    items: Vec<u32>,
    seen: Vec<Instant>,
    now: Vec<u32>,
}

impl Movers {
    /// What has not changed for so long stands still.
    pub const STILL: Duration = Duration::from_secs(3);

    /// The list drawn at `now` differs so from the last one, in `areas`
    /// ([`Moving::areas`]).
    pub fn step<'a>(
        &'a mut self,
        changed: Changed,
        areas: &'a [(u32, Rect)],
        now: Instant,
    ) -> Moving<'a> {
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
            areas,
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
    pub fn damage(&self, list: &DisplayList, now: Instant, changed: &mut Changed) -> Damage {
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
        for (n, item) in list.items.iter().enumerate() {
            match item {
                DisplayItem::Video { rect, surface, .. } => {
                    if let Some(old) = videos.next()
                        && *old != (surface_id(surface), surface.serial())
                    {
                        damage.add(n, scopes.picture(*rect));
                        changed.items.push(n as u32);
                    }
                }
                DisplayItem::Frame { rect, content } => {
                    let Some(old) = frames.next() else { continue };
                    let parts = old.damage(rect, content, now);
                    if !parts.is_empty() {
                        changed.items.push(n as u32);
                    }
                    for (r, edge) in parts {
                        let area = match edge {
                            Edge::Soft => scopes.area(r),
                            Edge::Sharp => scopes.picture(r),
                            Edge::Cut => scopes.picture(r).map(|area| Area {
                                edge: match area.edge {
                                    Edge::Soft => Edge::Soft,
                                    _ => Edge::Cut,
                                },
                                ..area
                            }),
                        };
                        damage.add(n, area);
                    }
                }
                item if scopes.step(item) => {}
                item => {
                    if let Some((rect, id, animation)) = animated(item)
                        && let Some(old) = images.next()
                        && *old != (id, animation.frame_index_at(now))
                    {
                        damage.add(n, scopes.area(rect));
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
    /// Where the frame in the box `rect` shows something else now, and
    /// its edges.
    fn damage(
        &self,
        rect: &Rect,
        content: &crate::display::FrameContentRef,
        now: Instant,
    ) -> Vec<(Rect, Edge)> {
        let serial = content.serial();
        let (list, scroll, _) = content.snapshot();
        let changed = serial != self.serial;
        let (Some(old), Some(new)) = (&self.list, &list) else {
            return changed.then_some((*rect, Edge::Soft)).into_iter().collect();
        };
        if scroll != self.scroll {
            return vec![(*rect, Edge::Soft)];
        }
        let mut inside = Changed::default();
        let mut damage = self.live.damage(new, now, &mut inside);
        if changed && !Arc::ptr_eq(old, new) {
            damage = damage.and(changes(old, new, &mut inside));
        }
        match damage.settle(&backdrops(new), scroll) {
            None => vec![(*rect, Edge::Soft)],
            Some(rects) => rects
                .iter()
                .filter_map(|(r, edge)| {
                    let moved = r.translate(rect.x, rect.y);
                    let part = moved.intersection(rect)?;
                    let edge = match edge {
                        Edge::Sharp if part != moved => Edge::Cut,
                        edge => *edge,
                    };
                    Some((part, edge))
                })
                .collect(),
        }
    }
}
