//! Which device pixels of the page area have to be drawn again, from what has
//! changed on the page ([`lumen_common::shown`]).

use lumen_common::display::DisplayList;
use lumen_common::geom::{Point, Rect};
use lumen_common::shown::{Damage, backdrops};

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

/// At most so many areas are drawn on their own.
const MAX_REGIONS: usize = 8;
/// Areas are drawn in one when that adds no more pixels than this (what
/// walking the list once more costs).
const SPARE_PIXELS: u64 = 64 * 64;

/// The device rects of the page area to redraw for `damage` of `list` on a
/// page shown as `shown`: rounded outwards plus 2 px for antialiasing,
/// clipped to the page area, apart from each other.
pub(crate) fn page_regions(damage: &Damage, list: &DisplayList, shown: &PageShown) -> Vec<PxRect> {
    let Some(rects) = damage.settle(&backdrops(list), shown.scroll) else {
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
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    use lumen_common::display::{CornerRadii, FrameContentRef, ImageTiling};
    use lumen_common::style::Color;

    use lumen_common::display::DisplayItem;
    use lumen_common::geom::Size;
    use lumen_common::shown::{Live, list_damage};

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
            remote: None,
            gap: None,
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
        let shown = |d: Damage| d.settle(&backdrops(&old), Point::ZERO).unwrap();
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
            .settle(&backdrops(&new), Point::new(0.0, 120.0))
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
        let areas = |d: Damage| d.settle(&backdrops(&page), Point::ZERO).unwrap();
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
