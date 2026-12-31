//! What each `backdrop-filter` makes of the page below it, kept from frame to
//! frame ([`Kept`]). What moves above one then costs what it covers, and what
//! moves below it only that and the filter: a wide blur keeps the averages it
//! is made of, and shows something else only where these say so.
//!
//! A filter inside a layer sees no more than the layer. It is not kept: what
//! touches it is drawn as a whole.

use lumen_common::display::Moving;

use super::kept::{self, Kept};
use super::*;

/// A `backdrop-filter` of the list.
pub(super) struct Backdrop {
    item: usize,
    /// The scopes open around it, outermost first.
    scopes: Vec<u32>,
    /// None of them is a layer or a mask.
    alone: bool,
}

/// The pixels of the window in `region`, filtered.
pub(super) struct Glass {
    item: usize,
    region: IRect,
    /// Rounded corners: outside the page shows as it is.
    shape: Option<RoundedShape>,
    pixels: Vec<u8>,
    wide: Option<Wide>,
}

/// A wide blur ([`Reduced`]) of the region.
struct Wide {
    averages: Vec<[u16; 4]>,
    /// Those blurred that `pixels` was made of.
    shown: Vec<[u16; 4]>,
}

/// A blurred average this close to the one shown (in 1/256) is no news: less
/// than half a step of a color.
const ALIKE: u16 = 128;

/// All glass together.
const MAX_GLASS: usize = 64 * 1024 * 1024;

/// Whether what `item` holds shows in other places of it too.
fn spreads(item: &DisplayItem) -> bool {
    matches!(item, DisplayItem::PushFilter { ops, .. }
        if !ops.iter().all(|op| matches!(op, FilterOp::Opacity(_) | FilterOp::Blend(_))))
}

/// The backdrop filters of the list and its layers that [`spreads`] says
/// something of, with whether these are fixed.
pub(super) fn find(items: &[DisplayItem]) -> (Vec<Backdrop>, Vec<(usize, bool)>) {
    let (mut backdrops, mut layers) = (Vec::new(), Vec::new());
    let mut open: Vec<u32> = Vec::new();
    for (i, item) in items.iter().enumerate() {
        match item {
            DisplayItem::BackdropFilter { .. } => backdrops.push(Backdrop {
                item: i,
                scopes: open.clone(),
                alone: open.iter().all(|&s| {
                    matches!(
                        items[s as usize],
                        DisplayItem::PushClip { .. }
                            | DisplayItem::PushClipPolygon { .. }
                            | DisplayItem::PushFixed
                    )
                }),
            }),
            DisplayItem::PopClip | DisplayItem::PopFixed => {
                open.pop();
            }
            item if item.opens() || matches!(item, DisplayItem::PushFixed) => {
                if spreads(item) {
                    let fixed = |&s: &u32| matches!(items[s as usize], DisplayItem::PushFixed);
                    layers.push((i, open.iter().any(fixed)));
                }
                open.push(i as u32);
            }
            _ => {}
        }
    }
    (backdrops, layers)
}

/// The page that is drawn.
#[derive(Clone, Copy)]
pub(super) struct Page<'a> {
    pub list: &'a DisplayList,
    pub text: &'a dyn TextSystem,
    pub params: &'a RasterParams,
    /// Its pixels in the window, and all of the window.
    pub within: IRect,
    pub window: IRect,
}

impl Backdrop {
    pub(super) fn is(&self, item: u32) -> bool {
        self.item == item as usize
    }
}

impl Page<'_> {
    /// A drawing of `area` on `sheet`, as large as the window.
    fn on<'s>(&'s self, sheet: &'s mut Vec<u8>, scratch: &'s mut Scratch, area: IRect) -> Ctx<'s> {
        sheet.resize(self.window.pixels() * 4, 0);
        let (w, h) = (self.window.x1 as u32, self.window.y1 as u32);
        let pixmap = PixmapMut::from_bytes(sheet, w, h).expect("a sheet of that size");
        let (base, fixed) = origins(self.params);
        let scale = self.params.scale;
        scratch.context(pixmap, area, self.window, scale, base, fixed, self.text)
    }
}

/// Bring the glass that `regions` show up to date, of which `moving` says what
/// changed. Returns what has to be drawn besides `regions`: where the page
/// shows something else through it.
pub(super) fn look_through(
    kept: &mut Kept,
    scratch: &mut Scratch,
    page: Page<'_>,
    regions: &[IRect],
    moving: &Moving<'_>,
) -> Vec<IRect> {
    let mut more: Vec<IRect> = Vec::new();
    if kept.backdrops.is_empty() {
        return more;
    }
    let backdrops = std::mem::take(&mut kept.backdrops);
    let mut sheet = std::mem::take(&mut kept.sheet);
    let mut changed: Vec<(usize, IRect)> = (moving.areas.iter())
        .map(|(item, r)| (*item as usize, whole_pixels(r).intersect(page.within)))
        .collect();
    let mut waiting: Vec<(&Backdrop, IRect, Option<RoundedShape>)> = backdrops
        .iter()
        .map(|b| {
            let (region, shape) = region_of(b, &mut sheet, scratch, page);
            (b, region, shape)
        })
        .filter(|(_, region, _)| !region.is_empty())
        .collect();
    kept.glass.retain(|g| {
        let same = |(b, r, _): &(&Backdrop, IRect, _)| b.item == g.item && *r == g.region;
        waiting.iter().any(same)
    });
    let touch = |a: &IRect, b: IRect| !a.intersect(b).is_empty();
    // (What is drawn on account of one may touch another.)
    loop {
        let before = waiting.len();
        let mut grown = false;
        waiting.retain(|&(b, region, shape)| {
            let known = kept.glass.iter().position(|g| g.item == b.item);
            let bytes: usize = kept.glass.iter().map(Glass::bytes).sum();
            if known.is_none() && !regions.iter().chain(&more).any(|r| touch(r, region)) {
                return true;
            }
            if !b.alone || known.is_none() && bytes + region.pixels() * 4 > MAX_GLASS {
                let all = regions.iter().chain(&more).any(|r| r.contains(region));
                if !all {
                    changed.push((b.item, region));
                    more.push(region);
                    grown = true;
                }
                return true;
            }
            let own = |n: &u32| *n as usize == b.item || b.scopes.contains(n);
            let restyled = moving.now.iter().any(own);
            let old = known.map(|i| kept.glass.swap_remove(i));
            let old = old.filter(|_| !restyled);
            let under = changed.iter().filter(|(n, _)| *n < b.item);
            let under: Vec<IRect> = under
                .map(|(_, r)| r.intersect(region))
                .filter(|r| !r.is_empty())
                .collect();
            let glass = match old {
                Some(glass) if under.is_empty() => glass,
                old => {
                    let new = old.is_none();
                    let place = (b, region, shape);
                    let (glass, other) = look(old, kept, &mut sheet, scratch, page, place, &under);
                    // (Without a change below, the window shows it already.)
                    let other = other.filter(|_| !(new && under.is_empty() && !restyled));
                    if let Some(area) = other {
                        changed.push((b.item, area));
                        more.push(area);
                    }
                    glass
                }
            };
            kept.glass.push(glass);
            false
        });
        if waiting.len() == before && !grown {
            break;
        }
    }
    kept.backdrops = backdrops;
    kept.sheet = sheet;
    more
}

fn whole_pixels(r: &Rect) -> IRect {
    IRect {
        x0: r.x.round() as i32,
        y0: r.y.round() as i32,
        x1: r.max_x().round() as i32,
        y1: r.max_y().round() as i32,
    }
}

/// The pixels of the window that `b` filters,
/// and its shape if that has corners.
fn region_of(
    b: &Backdrop,
    sheet: &mut Vec<u8>,
    scratch: &mut Scratch,
    page: Page<'_>,
) -> (IRect, Option<RoundedShape>) {
    let items = &page.list.items;
    let DisplayItem::BackdropFilter { rect, radii, .. } = &items[b.item] else {
        return (kept::NOWHERE, None);
    };
    let mut ctx = page.on(sheet, scratch, page.within);
    for &s in b.scopes.iter() {
        match &items[s as usize] {
            DisplayItem::PushFixed => ctx.push_fixed(),
            DisplayItem::PushClip { rect, radii } => ctx.push_clip(rect, radii),
            DisplayItem::PushClipPolygon { points } => ctx.push_clip_polygon(points),
            _ => {}
        }
    }
    let r = ctx.map(rect);
    let region = ctx.clip().rect.intersect(r.bounds());
    let scale = page.params.scale;
    let shape = (!radii.is_zero()).then(|| RoundedShape::new(r, scaled_radii(radii, scale, &r)));
    let mask = ctx.finish();
    scratch.keep_mask(mask);
    (region, shape)
}

/// The glass of `b`, of which `under` changed below since `old`, and where it
/// shows something else.
fn look(
    old: Option<Glass>,
    kept: &Kept,
    sheet: &mut Vec<u8>,
    scratch: &mut Scratch,
    page: Page<'_>,
    (b, region, shape): (&Backdrop, IRect, Option<RoundedShape>),
    under: &[IRect],
) -> (Glass, Option<IRect>) {
    let items = &page.list.items[..b.item];
    let DisplayItem::BackdropFilter { ops, .. } = &page.list.items[b.item] else {
        unreachable!("a backdrop filter");
    };
    let scale = page.params.scale;
    let (w, h) = (
        (region.x1 - region.x0) as usize,
        (region.y1 - region.y0) as usize,
    );
    // (The other functions change every pixel by itself.)
    let blur = match &ops[..] {
        [FilterOp::Blur(sigma), rest @ ..]
            if rest.iter().all(|op| {
                !matches!(
                    op,
                    FilterOp::Blur(_)
                        | FilterOp::DropShadow { .. }
                        | FilterOp::Svg(_)
                        | FilterOp::Blend(_)
                        | FilterOp::Map(_)
                )
            }) =>
        {
            Reduced::new(w, h, sigma * scale)
        }
        _ => None,
    };
    // What to draw of the page below.
    let old = old.filter(|g| g.wide.is_some() == blur.is_some());
    let area = match (&old, &blur) {
        (Some(_), Some(blur)) => {
            let all = under.iter().copied().reduce(IRect::union);
            let step = blur.step as i32;
            let layers = kept.layers.iter().filter(|(i, _)| *i < b.item);
            let layers: Vec<IRect> = layers
                .filter_map(|&(i, fixed)| {
                    let DisplayItem::PushFilter { bounds, .. } = &items[i] else {
                        return None;
                    };
                    let (scrolled, viewport) = origins(page.params);
                    let space = Space {
                        scale,
                        scrolled,
                        fixed: viewport,
                        depth: u32::from(fixed),
                    };
                    Some(space.at(bounds).bounds().intersect(region))
                })
                .collect();
            let mut area = all.unwrap_or(kept::NOWHERE);
            loop {
                let before = area;
                // Blocks as a whole.
                area = IRect {
                    x0: region.x0 + (area.x0 - region.x0).div_euclid(step) * step,
                    y0: region.y0 + (area.y0 - region.y0).div_euclid(step) * step,
                    x1: region.x0 + (area.x1 - region.x0 + step - 1).div_euclid(step) * step,
                    y1: region.y0 + (area.y1 - region.y0 + step - 1).div_euclid(step) * step,
                }
                .intersect(region);
                for l in &layers {
                    if !l.intersect(area).is_empty() {
                        area = area.union(*l);
                    }
                }
                if area == before {
                    break area;
                }
            }
        }
        _ => region,
    };
    let mut ctx = page.on(sheet, scratch, area);
    let cover = ctx.cover(items);
    ctx.bare = cover.is_some();
    if cover.is_none() {
        ctx.fill_irect(ctx.clip(), area, opaque_over_white(page.list.background));
    }
    ctx.draw_steps(&page.list.items, b.item, kept, cover.unwrap_or(0));
    let mask = ctx.finish();
    scratch.keep_mask(mask);

    let stride = page.window.x1 as usize * 4;
    let row = |y: i32, x0: i32, x1: i32| {
        let start = y as usize * stride;
        &sheet[start + x0 as usize * 4..start + x1 as usize * 4]
    };
    let at = |x: i32, y: i32| {
        let ((bx, by), _) = origins(page.params);
        ((x as f32 - bx) / scale, (y as f32 - by) / scale)
    };
    let Some(blur) = blur else {
        let mut pixels = Vec::with_capacity(w * h * 4);
        for y in region.y0..region.y1 {
            pixels.extend_from_slice(row(y, region.x0, region.x1));
        }
        apply_filters(&mut pixels, w, h, ops, scale, at(region.x0, region.y0));
        let differs = |y: &usize| {
            let part = *y * w * 4..(*y + 1) * w * 4;
            old.as_ref()
                .is_none_or(|g| g.pixels[part.clone()] != pixels[part])
        };
        let first = (0..h).find(differs);
        let other = first.map(|y0| IRect {
            y0: region.y0 + y0 as i32,
            y1: region.y0 + 1 + (0..h).rev().find(differs).unwrap_or(y0) as i32,
            ..region
        });
        let glass = Glass {
            item: b.item,
            region,
            shape,
            pixels,
            wide: None,
        };
        return (glass, other);
    };
    let new = old.is_none();
    let mut glass = old.unwrap_or_else(|| Glass {
        item: b.item,
        region,
        shape,
        pixels: vec![0; w * h * 4],
        wide: None,
    });
    let cells = blur.width * blur.height;
    let wide = glass.wide.get_or_insert_with(|| Wide {
        averages: vec![[0; 4]; cells],
        shown: vec![[0; 4]; cells],
    });
    blur.average(
        (area.x0 - region.x0) as usize..(area.x1 - region.x0) as usize,
        (area.y0 - region.y0) as usize..(area.y1 - region.y0) as usize,
        |y| row(region.y0 + y as i32, area.x0, area.x1),
        &mut wide.averages,
    );
    let mut blurred = wide.averages.clone();
    blur.blur(&mut blurred);
    // The cells that show something else.
    let mut cells: Option<[usize; 4]> = None;
    for (i, (a, b)) in wide.shown.iter().zip(&blurred).enumerate() {
        if new || a.iter().zip(b).any(|(a, b)| a.abs_diff(*b) >= ALIKE) {
            let (x, y) = (i % blur.width, i / blur.width);
            let [x0, y0, x1, y1] = cells.unwrap_or([x, y, x, y]);
            cells = Some([x0.min(x), y0.min(y), x1.max(x), y1.max(y)]);
        }
    }
    let Some([x0, y0, x1, y1]) = cells else {
        return (glass, None);
    };
    for y in y0..=y1 {
        let line = y * blur.width + x0..=y * blur.width + x1;
        wide.shown[line.clone()].copy_from_slice(&blurred[line]);
    }
    // Pixels lie between the centers of two cells.
    let (step, half) = (blur.step, blur.step / 2);
    let xs = (x0 * step).saturating_sub(half)..((x1 + 1) * step + half).min(w);
    let ys = (y0 * step).saturating_sub(half)..((y1 + 1) * step + half).min(h);
    let mut part = vec![0u8; xs.len() * ys.len() * 4];
    blur.expand(&wide.shown, xs.clone(), ys.clone(), &mut part);
    let other = IRect {
        x0: region.x0 + xs.start as i32,
        y0: region.y0 + ys.start as i32,
        x1: region.x0 + xs.end as i32,
        y1: region.y0 + ys.end as i32,
    };
    let from = at(other.x0, other.y0);
    apply_filters(&mut part, xs.len(), ys.len(), &ops[1..], scale, from);
    for (line, y) in part.chunks_exact(xs.len() * 4).zip(ys) {
        glass.pixels[(y * w + xs.start) * 4..][..line.len()].copy_from_slice(line);
    }
    (glass, Some(other))
}

impl Glass {
    /// Whether it is the one that `item` of `items` makes of `region`.
    pub(super) fn is(&self, item: &DisplayItem, items: &[DisplayItem], region: IRect) -> bool {
        items.get(self.item).is_some_and(|i| std::ptr::eq(i, item)) && self.region.contains(region)
    }

    /// The pixels of row `y` of the window from `x0` to `x1`.
    pub(super) fn row(&self, y: i32, x0: i32, x1: i32) -> &[u8] {
        let r = self.region;
        let start = (y - r.y0) as usize * (r.x1 - r.x0) as usize;
        let (from, to) = ((x0 - r.x0) as usize, (x1 - r.x0) as usize);
        &self.pixels[(start + from) * 4..(start + to) * 4]
    }

    /// Its number if nothing below it shows in `area`.
    pub(super) fn covers(&self, area: IRect) -> Option<usize> {
        let inside = self.shape.is_none_or(|s| s.covers(area));
        (inside && self.region.contains(area)).then_some(self.item)
    }

    pub(super) fn bytes(&self) -> usize {
        self.pixels.len()
    }
}

#[cfg(test)]
mod tests {
    use lumen_common::geom::Size;

    use super::*;

    fn rect(rect: Rect, color: Color) -> DisplayItem {
        DisplayItem::Rect {
            rect,
            color,
            radii: CornerRadii::ZERO,
        }
    }

    fn glass(rect: Rect, radius: f32, ops: &[FilterOp]) -> DisplayItem {
        DisplayItem::BackdropFilter {
            rect,
            radii: CornerRadii::uniform(radius),
            ops: ops.into(),
        }
    }

    /// Things move below, on and beside several panes that lie over each
    /// other: only where they do is drawn, and the page looks as drawn anew.
    #[test]
    fn panes_show_what_moves_below_them() {
        let (w, h) = (240u32, 160u32);
        let fast = |x, y| rect(Rect::new(x, y, 30.0, 24.0), Color::rgb(250, 60, 10));
        let mut items: Vec<DisplayItem> = (0..12)
            .map(|i| {
                let c = (i * 20) as u8;
                rect(
                    Rect::new(i as f32 * 20.0, 0.0, 20.0, 160.0),
                    Color::rgb(c, 200 - c / 2, 255 - c),
                )
            })
            .collect();
        // 12: below all; 14: blurred itself; 18: between the panes; 20: above
        // them; 23: below a pane in a layer.
        items.extend([
            fast(10.0, 20.0),
            DisplayItem::PushFilter {
                ops: [FilterOp::Blur(2.0)].into(),
                bounds: Rect::new(0.0, 90.0, 240.0, 60.0),
            },
            fast(100.0, 100.0),
            DisplayItem::PopClip,
            glass(
                Rect::new(20.0, 10.0, 150.0, 120.0),
                12.0,
                &[FilterOp::Blur(20.0), FilterOp::Saturate(1.5)],
            ),
            rect(
                Rect::new(20.0, 10.0, 150.0, 8.0),
                Color::rgba(255, 255, 255, 90),
            ),
            fast(90.0, 40.0),
            glass(
                Rect::new(110.0, 30.0, 90.0, 60.0),
                0.0,
                &[FilterOp::Blur(3.0)],
            ),
            fast(60.0, 60.0),
            DisplayItem::PushFilter {
                ops: [FilterOp::Opacity(0.7)].into(),
                bounds: Rect::new(170.0, 90.0, 70.0, 70.0),
            },
            rect(Rect::new(175.0, 95.0, 60.0, 60.0), Color::rgb(20, 160, 40)),
            fast(180.0, 110.0),
            glass(
                Rect::new(185.0, 100.0, 45.0, 45.0),
                5.0,
                &[FilterOp::Blur(4.0)],
            ),
            DisplayItem::PopClip,
        ]);
        let mut list = DisplayList {
            items,
            size: Size::new(240.0, 160.0),
            background: Color::WHITE,
            ..DisplayList::default()
        };
        let moving = [12u32, 14, 18, 20, 23];
        let page = RasterParams {
            dest: Rect::new(0.0, 0.0, w as f32, h as f32),
            scroll: Point::ZERO,
            scale: 1.0,
            fixed_offset: Point::ZERO,
        };
        let text = lumen_common::fakes::FixedWidthText;
        let mut scratch = Scratch::default();
        let mut window = vec![0u32; (w * h) as usize];
        let mut spared = 0;
        for frame in 0..40usize {
            let mut areas = Vec::new();
            let mut now = Vec::new();
            // (All of them now and then, mostly one.)
            for (k, &n) in moving.iter().enumerate() {
                if frame % 7 != 3 && frame % moving.len() != k {
                    continue;
                }
                let DisplayItem::Rect { rect, .. } = &mut list.items[n as usize] else {
                    unreachable!();
                };
                let before = *rect;
                let (dx, dy) = ((frame * 7 + k) % 9, (frame * 5 + k) % 7);
                *rect = rect.translate(dx as f32 - 4.0, dy as f32 - 3.0);
                now.push(n);
                let area = match n {
                    14 => Rect::new(0.0, 90.0, 240.0, 60.0),
                    23 => Rect::new(170.0, 90.0, 70.0, 70.0),
                    _ => before.union(rect),
                };
                areas.push((n, area.inflate(&EdgeSizes::all(2.0))));
            }
            let mut regions: Vec<Rect> = areas.iter().map(|a| a.1).collect();
            if frame == 0 {
                regions = vec![page.dest];
                areas = vec![(0, page.dest)];
            }
            let mut target = FrameBufferMut {
                width: w,
                height: h,
                pixels: &mut window,
            };
            let more = kept::rasterize_moving(
                &mut scratch,
                &list,
                &text,
                &mut target,
                &page,
                &regions,
                &Moving {
                    page: 1,
                    items: &moving,
                    now: &now,
                    areas: &areas,
                },
            );
            spared += usize::from(more.is_empty());
            let drawn = |r: &Rect| regions.iter().any(|all| all.union(r) == *all);
            assert!(!more.iter().any(drawn), "frame {frame}: drawn twice");
            let mut plain = vec![0u32; window.len()];
            let mut target = FrameBufferMut {
                width: w,
                height: h,
                pixels: &mut plain,
            };
            rasterize(&mut Scratch::default(), &list, &text, &mut target, &page);
            let far = window.iter().zip(&plain).map(|(a, b)| {
                let far = |shift: u32| (a >> shift & 255).abs_diff(b >> shift & 255);
                far(0).max(far(8)).max(far(16))
            });
            let worst = far.enumerate().max_by_key(|f| f.1).unwrap();
            assert!(
                worst.1 <= 3,
                "frame {frame}: {} at {},{}",
                worst.1,
                worst.0 as u32 % w,
                worst.0 as u32 / w
            );
        }
        // What moves above all panes changes none.
        assert!(spared > 4, "{spared}");
    }
}
