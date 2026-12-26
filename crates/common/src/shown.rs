//! What a list painted on the screen shows by now, and where another one
//! differs from it: whoever paints a page needs to paint only that.

use std::sync::Arc;
use std::time::Instant;

use crate::display::{DisplayItem, DisplayList, ListDamage};
use crate::geom::Rect;

/// A video item as last rasterized: its document rect, whether it sits in
/// fixed content, and its surface serial.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VideoShown {
    pub rect: Rect,
    pub fixed: bool,
    pub serial: u64,
}

/// The video items of `list`, in item order, with their current serials.
pub fn video_serials(list: &DisplayList) -> Vec<VideoShown> {
    if let Some(page) = &list.remote {
        return vec![VideoShown {
            rect: Rect::new(0.0, 0.0, list.size.width, list.size.height),
            fixed: false,
            serial: page.serial(),
        }];
    }
    let mut out = Vec::new();
    let mut fixed_depth = 0u32;
    for item in &list.items {
        match item {
            DisplayItem::PushFixed => fixed_depth += 1,
            DisplayItem::PopFixed => fixed_depth = fixed_depth.saturating_sub(1),
            DisplayItem::Video { rect, surface, .. } => out.push(VideoShown {
                rect: *rect,
                fixed: fixed_depth > 0,
                serial: surface.serial(),
            }),
            _ => {}
        }
    }
    out
}

/// The area of `list`'s video items whose surface serial differs from what
/// was last rasterized (`shown`, in item order). A frame change needs no
/// new display list, so [`list_damage`] sees nothing.
pub fn video_damage(shown: &[VideoShown], list: &DisplayList) -> ListDamage {
    if let Some(page) = &list.remote {
        return shown
            .first()
            .map_or(ListDamage::None, |s| page.damage_since(s.serial));
    }
    let mut damage = ListDamage::None;
    let mut i = 0;
    let mut fixed_depth = 0u32;
    for item in &list.items {
        match item {
            DisplayItem::PushFixed => fixed_depth += 1,
            DisplayItem::PopFixed => fixed_depth = fixed_depth.saturating_sub(1),
            DisplayItem::Video { rect, surface, .. } => {
                if let Some(old) = shown.get(i)
                    && old.serial != surface.serial()
                {
                    let d = if fixed_depth > 0 {
                        ListDamage::Fixed(*rect)
                    } else {
                        ListDamage::Rect(*rect)
                    };
                    damage = union_damage(damage, d);
                }
                i += 1;
            }
            _ => {}
        }
    }
    damage
}

/// Whether a video of `list` has another picture than was last rasterized;
/// `false` as long as nothing of it was.
pub fn video_changed(shown: &[VideoShown], list: &DisplayList) -> bool {
    if let Some(page) = &list.remote {
        return shown.first().is_some_and(|s| s.serial != page.serial());
    }
    let surfaces = list.items.iter().filter_map(|item| match item {
        DisplayItem::Video { surface, .. } => Some(surface),
        _ => None,
    });
    for (i, surface) in surfaces.enumerate() {
        match shown.get(i) {
            Some(shown) if shown.serial == surface.serial() => {}
            Some(_) => return true,
            // Not rasterized yet: the pending frame redraw covers it.
            None => return false,
        }
    }
    false
}

/// An animated image item as last rasterized: the rect to repaint when its
/// frame changes, whether it sits in fixed content, which image, and the frame
/// index drawn then.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ImageShown {
    pub rect: Rect,
    pub fixed: bool,
    pub id: usize,
    pub frame: usize,
}

/// The rect an `Image`/`TiledImage` item paints (its content or background
/// area) and its pixels.
pub fn animated_image_item(item: &DisplayItem) -> Option<(Rect, &crate::image::ImageRef)> {
    match item {
        DisplayItem::Image { rect, image, .. } => Some((*rect, image)),
        DisplayItem::TiledImage { image, tiling, .. } => Some((tiling.area, image)),
        _ => None,
    }
}

/// Visit every animated image in `list`, including images of embedded frames
/// (in display-list order, so callers can match entries by index).
///
/// `viewport` is the visible region of `list`'s document (document coords);
/// `visible_parent` whether the frame containing `list` is on screen;
/// `damage` the rect a change inside `list` must repaint (the outermost
/// frame's rect; `None` for a top-level item repainting itself); `fixed`
/// whether `list` is inside viewport-fixed content.
pub fn walk_animated_images(
    list: &DisplayList,
    viewport: Option<Rect>,
    visible_parent: bool,
    damage: Option<Rect>,
    fixed: bool,
    visit: &mut dyn FnMut(Rect, bool, bool, usize, &crate::image::AnimatedImage),
) {
    let mut depth = 0u32;
    for item in &list.items {
        match item {
            DisplayItem::PushFixed => {
                depth += 1;
                continue;
            }
            DisplayItem::PopFixed => {
                depth = depth.saturating_sub(1);
                continue;
            }
            _ => {}
        }
        let fixed_here = fixed || depth > 0;
        let frame = match item {
            DisplayItem::Frame { rect, content } => Some((*rect, content)),
            _ => None,
        };
        let item_rect = animated_image_item(item).map(|(rect, _)| rect);
        let item_rect = frame.map(|(rect, _)| rect).or(item_rect);
        let on_screen = visible_parent
            && (fixed_here
                || match (viewport, item_rect) {
                    (Some(viewport), Some(rect)) => rect.intersects(&viewport),
                    _ => true,
                });
        if let Some((rect, image)) = animated_image_item(item) {
            if let Some(animation) = &image.animation {
                visit(
                    damage.unwrap_or(rect),
                    fixed_here,
                    on_screen,
                    Arc::as_ptr(image) as usize,
                    animation,
                );
            }
            continue;
        }
        if let Some((rect, content)) = frame {
            let (child, scroll, size) = content.snapshot();
            let Some(child) = child else { continue };
            // An image inside the frame repaints the frame (the outermost
            // one: nested frame rects are in their own document's space).
            let area = Some(damage.unwrap_or(rect));
            let inner_viewport = Rect::new(scroll.x, scroll.y, size.width, size.height);
            walk_animated_images(
                &child,
                Some(inner_viewport),
                on_screen,
                area,
                fixed_here,
                visit,
            );
        }
    }
}

/// The animated-image items of `list`, in item order, with the frame they
/// show at `now` (starts each animation's clock: a decoded image nobody has
/// shown does not run).
pub fn image_serials(list: &DisplayList, now: Instant) -> Vec<ImageShown> {
    let mut out = Vec::new();
    walk_animated_images(
        list,
        None,
        true,
        None,
        false,
        &mut |rect, fixed, _, id, animation| {
            out.push(ImageShown {
                rect,
                fixed,
                id,
                frame: animation.frame_index_at(now),
            });
        },
    );
    out
}

/// The area of `list`'s animated images whose frame at `now` differs from
/// what was rasterized (`shown`, in item order). A frame change needs no new
/// display list, so [`list_damage`] sees nothing.
pub fn image_damage(shown: &[ImageShown], list: &DisplayList, now: Instant) -> ListDamage {
    let mut damage = ListDamage::None;
    let mut i = 0;
    walk_animated_images(
        list,
        None,
        true,
        None,
        false,
        &mut |rect, fixed, _, id, animation| {
            if let Some(old) = shown.get(i)
                && (old.id != id || old.frame != animation.frame_index_at(now))
            {
                let d = if fixed {
                    ListDamage::Fixed(rect)
                } else {
                    ListDamage::Rect(rect)
                };
                damage = union_damage(damage, d);
            }
            i += 1;
        },
    );
    damage
}

/// The next time an animated image visible in `viewport` (document space)
/// changes frame, and whether one is already due: the shell repaints only
/// then, so off-screen and finished animations cost nothing. `shown` holds
/// what was rasterized last frame.
pub fn image_animation_deadline(
    list: &DisplayList,
    shown: &[ImageShown],
    viewport: Rect,
    now: Instant,
) -> (bool, Option<Instant>) {
    let mut due = false;
    let mut next: Option<Instant> = None;
    let mut i = 0;
    walk_animated_images(
        list,
        Some(viewport),
        true,
        None,
        false,
        &mut |_, _, visible, id, animation| {
            let index = i;
            i += 1;
            if !visible {
                return;
            }
            let frame = animation.frame_index_at(now);
            if let Some(old) = shown.get(index)
                && (old.id != id || old.frame != frame)
            {
                due = true;
            }
            if let Some(change) = animation.next_change(now) {
                next = Some(next.map_or(change, |n| n.min(change)));
            }
        },
    );
    (due, next)
}

/// A frame item as last rasterized: its document rect, whether it sits in
/// fixed content, and its live content serial.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameShown {
    pub rect: Rect,
    pub fixed: bool,
    pub serial: u64,
}

/// The frame items of `list`, in item order, with their current serials.
pub fn frame_serials(list: &DisplayList) -> Vec<FrameShown> {
    let mut out = Vec::new();
    let mut fixed_depth = 0u32;
    for item in &list.items {
        match item {
            DisplayItem::PushFixed => fixed_depth += 1,
            DisplayItem::PopFixed => fixed_depth = fixed_depth.saturating_sub(1),
            DisplayItem::Frame { rect, content } => out.push(FrameShown {
                rect: *rect,
                fixed: fixed_depth > 0,
                serial: content.serial(),
            }),
            _ => {}
        }
    }
    out
}

/// The area of `list`'s frame items whose live content serial differs from
/// what was last rasterized (a child repaint; the parent list `Arc` is the
/// same, so [`list_damage`] sees nothing).
pub fn frame_damage(shown: &[FrameShown], list: &DisplayList) -> ListDamage {
    let mut damage = ListDamage::None;
    let mut i = 0;
    let mut fixed_depth = 0u32;
    for item in &list.items {
        match item {
            DisplayItem::PushFixed => fixed_depth += 1,
            DisplayItem::PopFixed => fixed_depth = fixed_depth.saturating_sub(1),
            DisplayItem::Frame { rect, content } => {
                if let Some(old) = shown.get(i)
                    && old.serial != content.serial()
                {
                    let d = if fixed_depth > 0 {
                        ListDamage::Fixed(*rect)
                    } else {
                        ListDamage::Rect(*rect)
                    };
                    damage = union_damage(damage, d);
                }
                i += 1;
            }
            _ => {}
        }
    }
    damage
}

/// The union of two damages; mixed fixed/document rects redraw everything
/// (their coordinate spaces differ).
pub fn union_damage(a: ListDamage, b: ListDamage) -> ListDamage {
    match (a, b) {
        (ListDamage::All, _) | (_, ListDamage::All) => ListDamage::All,
        (ListDamage::None, d) | (d, ListDamage::None) => d,
        (ListDamage::Rect(x), ListDamage::Rect(y)) => ListDamage::Rect(x.union(&y)),
        (ListDamage::Fixed(x), ListDamage::Fixed(y)) => ListDamage::Fixed(x.union(&y)),
        (ListDamage::Rect(_), ListDamage::Fixed(_))
        | (ListDamage::Fixed(_), ListDamage::Rect(_)) => ListDamage::All,
    }
}

/// Where `new` may draw differently from `old`: the items between their
/// common prefix and common suffix, in both lists, bounded. Clip/mask
/// scopes opened or closed in that range add their area (the unchanged
/// items inside them may be clipped differently). O(items), no allocation
/// beyond the clip stack.
pub fn list_damage(old: &DisplayList, new: &DisplayList) -> ListDamage {
    match (&old.remote, &new.remote) {
        (None, None) => {}
        // ([`video_damage`] knows what changed in it.)
        (Some(old), Some(new)) if old.page() == new.page() => return ListDamage::None,
        _ => return ListDamage::All,
    }
    if old.background != new.background {
        return ListDamage::All;
    }
    let (a, b) = (&old.items, &new.items);
    let n = a.len().min(b.len());
    // Areas of the clip/mask scopes open after the common prefix.
    let mut open: Vec<Rect> = Vec::new();
    // Areas of the filter layers among them: a change inside one repaints
    // the whole layer (blur and shadows reach past the changed items, and
    // the filter needs all of its content).
    let mut filters: Vec<(usize, Rect)> = Vec::new();
    let mut fixed_depth = 0u32;
    let mut prefix = 0;
    while prefix < n && a[prefix] == b[prefix] {
        match &a[prefix] {
            item @ (DisplayItem::PushClip { .. }
            | DisplayItem::PushMask { .. }
            | DisplayItem::PushMaskLayers { .. }
            | DisplayItem::PushGradientMask { .. }
            | DisplayItem::PushTextMask { .. }
            | DisplayItem::PushFilter { .. }
            | DisplayItem::PushClipPolygon { .. }) => {
                if matches!(item, DisplayItem::PushFilter { .. }) {
                    filters.push((open.len(), scope_area(item)));
                }
                open.push(scope_area(item));
            }
            DisplayItem::PopClip => {
                open.pop();
                filters.retain(|&(depth, _)| depth < open.len());
            }
            DisplayItem::PushFixed => fixed_depth += 1,
            DisplayItem::PopFixed => fixed_depth = fixed_depth.saturating_sub(1),
            _ => {}
        }
        prefix += 1;
    }
    if prefix == a.len() && prefix == b.len() {
        return ListDamage::None;
    }
    let mut suffix = 0;
    while suffix < n - prefix && a[a.len() - 1 - suffix] == b[b.len() - 1 - suffix] {
        suffix += 1;
    }
    let mut damage: Option<Rect> = filters.iter().map(|&(_, r)| r).reduce(|a, b| a.union(&b));
    for middle in [&a[prefix..a.len() - suffix], &b[prefix..b.len() - suffix]] {
        let mut stack = open.clone();
        for item in middle {
            let r = match item {
                item @ (DisplayItem::PushClip { .. }
                | DisplayItem::PushMask { .. }
                | DisplayItem::PushMaskLayers { .. }
                | DisplayItem::PushGradientMask { .. }
                | DisplayItem::PushTextMask { .. }
                | DisplayItem::PushFilter { .. }
                | DisplayItem::PushClipPolygon { .. }) => {
                    let r = scope_area(item);
                    stack.push(r);
                    Some(r)
                }
                DisplayItem::PopClip => match stack.pop() {
                    Some(r) => Some(r),
                    None => return ListDamage::All,
                },
                // Fixed items paint at the viewport; their document bounds
                // do not map through the scroll offset.
                DisplayItem::PushFixed | DisplayItem::PopFixed => return ListDamage::All,
                item => item_bounds(item),
            };
            if let Some(r) = r {
                damage = Some(damage.map_or(r, |d| d.union(&r)));
            }
        }
    }
    // A `backdrop-filter` reads what is painted under it: a change there
    // repaints the whole filtered box.
    if let Some(d) = damage {
        let mut grown = d;
        let mut depth = 0u32;
        for item in &new.items {
            match item {
                DisplayItem::PushFixed => depth += 1,
                DisplayItem::PopFixed => depth = depth.saturating_sub(1),
                DisplayItem::BackdropFilter { rect, .. } => {
                    if (depth > 0) != (fixed_depth > 0) {
                        // Different coordinate spaces: be safe.
                        return ListDamage::All;
                    }
                    if rect.intersects(&grown) {
                        grown = grown.union(rect);
                    }
                }
                _ => {}
            }
        }
        damage = Some(grown);
    }
    match damage {
        None => ListDamage::None,
        // The changed items lie in fixed content: viewport coordinates.
        Some(r) if fixed_depth > 0 => ListDamage::Fixed(r),
        Some(r) => ListDamage::Rect(r),
    }
}

/// Ink bounds of a glyph run (an em around the pen positions).
pub fn glyph_bounds(font_size: f32, glyphs: &[crate::layout::PositionedGlyph]) -> Option<Rect> {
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
pub fn scope_area(item: &DisplayItem) -> Rect {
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
pub fn item_bounds(item: &DisplayItem) -> Option<Rect> {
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
