//! The focused text control's caret (PLAN.md §9.2 "Caret and blinking"),
//! window-free: the blink state machine and the pixel overlay. The engine
//! reports where the caret is ([`TextInputState`]); the shell draws it over
//! the rasterized page, saving the pixels under it so hiding it (blink off,
//! caret moved, focus lost) restores them, and presents only that rect. A
//! blink costs no engine work and no page raster.

use std::time::{Duration, Instant};

use lumen_common::msg::TextInputState;
use lumen_common::style::Color;
use lumen_common::{Point, Rect};

/// Half period of the blink: on for this long, then off (Windows default).
pub const BLINK: Duration = Duration::from_millis(530);

/// Blink state of the active tab's caret.
#[derive(Clone, Debug, Default)]
pub struct Caret {
    state: Option<TextInputState>,
    /// Start of the current "on" phase.
    since: Option<Instant>,
    /// Window, page area and tab focused, no popup/dialog/preedit shown.
    active: bool,
}

impl Caret {
    pub fn state(&self) -> Option<&TextInputState> {
        self.state.as_ref()
    }

    /// A `TextInput` arrived (or the active tab changed): take its state and
    /// restart the "on" phase.
    pub fn set(&mut self, state: Option<TextInputState>, now: Instant) {
        self.state = state;
        self.since = Some(now);
    }

    /// Whether the caret may blink (window, page area and tab focused, no
    /// popup/dialog/preedit). Becoming active restarts the "on" phase.
    pub fn set_active(&mut self, active: bool, now: Instant) {
        if active && !self.active {
            self.since = Some(now);
        }
        self.active = active;
    }

    /// Whether the caret is drawn at `now`.
    pub fn visible(&self, now: Instant) -> bool {
        let (Some(state), Some(since)) = (&self.state, self.since) else {
            return false;
        };
        if !self.active || !state.show_caret {
            return false;
        }
        let periods = now.saturating_duration_since(since).as_nanos() / BLINK.as_nanos();
        periods.is_multiple_of(2)
    }

    /// When [`Caret::visible`] next changes on its own (`None`: never, the
    /// caret is hidden until the next state change).
    pub fn next_toggle(&self, now: Instant) -> Option<Instant> {
        let (Some(state), Some(since)) = (&self.state, self.since) else {
            return None;
        };
        if !self.active || !state.show_caret {
            return None;
        }
        let elapsed = now.saturating_duration_since(since).as_nanos() / BLINK.as_nanos();
        Some(since + BLINK * (elapsed as u32 + 1))
    }
}

/// A rectangle of device pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PxRect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

impl PxRect {
    pub fn is_empty(&self) -> bool {
        self.w == 0 || self.h == 0
    }
}

/// The caret's device-pixel rectangle: `state.caret` (document CSS px) shown
/// with the page `scroll`, clipped to the control (`state.clip`) and to
/// `page` (the page area in device px), at device `scale`. At least one
/// device pixel wide. `None` when nothing of it is visible.
pub fn device_rect(
    state: &TextInputState,
    scroll: Point,
    page: PxRect,
    scale: f32,
) -> Option<PxRect> {
    let caret = state.caret;
    // Keep the caret's width even where the clip's edge cuts through it (a
    // caret at the very end of a full field sits on the padding edge).
    let clip = Rect::new(
        state.clip.x - caret.width.max(1.0),
        state.clip.y,
        state.clip.width + 2.0 * caret.width.max(1.0),
        state.clip.height,
    );
    let r = caret.intersection(&clip).or_else(|| {
        // A zero-width caret rect never "intersects": test its x alone.
        (caret.width <= 0.0 && caret.x >= clip.x && caret.x <= clip.max_x()).then(|| {
            let y0 = caret.y.max(clip.y);
            let y1 = caret.max_y().min(clip.max_y());
            Rect::new(caret.x, y0, 0.0, (y1 - y0).max(0.0))
        })
    })?;
    let to_dev_x = |x: f32| (x - scroll.x) * scale + page.x as f32;
    let to_dev_y = |y: f32| (y - scroll.y) * scale + page.y as f32;
    let x0 = to_dev_x(r.x).round();
    let x1 = to_dev_x(r.max_x()).round().max(x0 + 1.0);
    let y0 = to_dev_y(r.y).round();
    let y1 = to_dev_y(r.max_y()).round();
    let (px0, py0) = (page.x as f32, page.y as f32);
    let (px1, py1) = (px0 + page.w as f32, py0 + page.h as f32);
    let (x0, x1) = (x0.max(px0), x1.min(px1));
    let (y0, y1) = (y0.max(py0), y1.min(py1));
    (x1 > x0 && y1 > y0).then_some(PxRect {
        x: x0 as u32,
        y: y0 as u32,
        w: (x1 - x0) as u32,
        h: (y1 - y0) as u32,
    })
}

/// The caret drawn into a window buffer, with the pixels it covers saved
/// (≤ one caret rect, PLAN.md §9.4) so it can be erased without a redraw.
#[derive(Clone, Debug, Default)]
pub struct Overlay {
    rect: Option<PxRect>,
    saved: Vec<u32>,
}

impl Overlay {
    /// The drawn caret's rect, if one is drawn.
    pub fn drawn(&self) -> Option<PxRect> {
        self.rect
    }

    /// The buffer was redrawn from scratch: nothing of ours is in it.
    pub fn forget(&mut self) {
        self.rect = None;
    }

    /// Draw a caret of `color` at `rect` into `buf` (row stride `width`,
    /// pixels `0x00RRGGBB`), saving what it covers. A drawn caret is erased
    /// first.
    pub fn draw(&mut self, buf: &mut [u32], width: u32, rect: PxRect, color: Color) {
        self.erase(buf, width);
        if rect.is_empty()
            || rect.x + rect.w > width
            || buf.len() < ((rect.y + rect.h) * width) as usize
        {
            return;
        }
        self.saved.clear();
        let a = u32::from(color.a);
        for row in rect.y..rect.y + rect.h {
            let start = (row * width + rect.x) as usize;
            for px in &mut buf[start..start + rect.w as usize] {
                self.saved.push(*px);
                *px = blend(*px, color, a);
            }
        }
        self.rect = Some(rect);
    }

    /// Restore the pixels under a drawn caret; returns the rect it occupied.
    pub fn erase(&mut self, buf: &mut [u32], width: u32) -> Option<PxRect> {
        let rect = self.rect.take()?;
        if rect.x + rect.w > width || buf.len() < ((rect.y + rect.h) * width) as usize {
            return None;
        }
        let mut saved = self.saved.iter();
        for row in rect.y..rect.y + rect.h {
            let start = (row * width + rect.x) as usize;
            for px in &mut buf[start..start + rect.w as usize] {
                if let Some(s) = saved.next() {
                    *px = *s;
                }
            }
        }
        Some(rect)
    }
}

fn blend(dst: u32, c: Color, a: u32) -> u32 {
    let mix = |d: u32, s: u8| (u32::from(s) * a + d * (255 - a) + 127) / 255;
    let r = mix((dst >> 16) & 0xFF, c.r);
    let g = mix((dst >> 8) & 0xFF, c.g);
    let b = mix(dst & 0xFF, c.b);
    (r << 16) | (g << 8) | b
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(show_caret: bool) -> TextInputState {
        TextInputState {
            caret: Rect::new(20.0, 10.0, 1.0, 16.0),
            color: Color::rgb(0, 0, 0),
            clip: Rect::new(5.0, 8.0, 100.0, 20.0),
            show_caret,
            password: false,
        }
    }

    #[test]
    fn blinks_530ms_on_then_off_and_restarts_on_text_input() {
        let t0 = Instant::now();
        let mut c = Caret::default();
        c.set_active(true, t0);
        assert!(!c.visible(t0), "no caret without a focused text control");
        assert_eq!(c.next_toggle(t0), None);
        c.set(Some(state(true)), t0);
        assert!(c.visible(t0));
        assert!(c.visible(t0 + Duration::from_millis(529)));
        assert!(!c.visible(t0 + Duration::from_millis(530)));
        assert!(!c.visible(t0 + Duration::from_millis(1059)));
        assert!(c.visible(t0 + Duration::from_millis(1060)));
        assert_eq!(
            c.next_toggle(t0 + Duration::from_millis(100)),
            Some(t0 + BLINK)
        );
        assert_eq!(c.next_toggle(t0 + BLINK), Some(t0 + BLINK * 2));
        // Every TextInput restarts the "on" phase.
        let t1 = t0 + Duration::from_millis(700);
        assert!(!c.visible(t1));
        c.set(Some(state(true)), t1);
        assert!(c.visible(t1));
        assert_eq!(c.next_toggle(t1), Some(t1 + BLINK));
    }

    #[test]
    fn hidden_when_unfocused_or_selection() {
        let t0 = Instant::now();
        let mut c = Caret::default();
        c.set(Some(state(true)), t0);
        assert!(!c.visible(t0), "inactive (window/page/tab not focused)");
        assert_eq!(c.next_toggle(t0), None, "no timer while inactive");
        let t1 = t0 + Duration::from_millis(800);
        c.set_active(true, t1);
        assert!(c.visible(t1), "regaining focus restarts the on phase");
        c.set_active(false, t1);
        assert!(!c.visible(t1));
        c.set_active(true, t1);
        c.set(Some(state(false)), t1);
        assert!(
            !c.visible(t1),
            "show_caret: false (non-collapsed selection)"
        );
        assert_eq!(c.next_toggle(t1), None);
        c.set(None, t1);
        assert!(!c.visible(t1));
    }

    #[test]
    fn device_rect_scrolls_scales_and_clips() {
        let page = PxRect {
            x: 0,
            y: 76,
            w: 800,
            h: 600,
        };
        let r = device_rect(&state(true), Point::new(0.0, 5.0), page, 2.0).unwrap();
        assert_eq!(
            r,
            PxRect {
                x: 40,
                y: 86,
                w: 2,
                h: 32
            }
        );
        // Clipped by the control's padding box.
        let mut s = state(true);
        s.clip = Rect::new(5.0, 14.0, 100.0, 6.0);
        let r = device_rect(&s, Point::ZERO, page, 1.0).unwrap();
        assert_eq!((r.y, r.h), (90, 6));
        // Outside the control or scrolled out of the page area: nothing.
        s.caret.x = 200.0;
        assert_eq!(device_rect(&s, Point::ZERO, page, 1.0), None);
        assert_eq!(
            device_rect(&state(true), Point::new(0.0, 500.0), page, 1.0),
            None
        );
    }

    #[test]
    fn overlay_saves_and_restores_pixels() {
        let (w, h) = (8u32, 4u32);
        let mut buf: Vec<u32> = (0..w * h).collect();
        let before = buf.clone();
        let mut o = Overlay::default();
        let rect = PxRect {
            x: 2,
            y: 1,
            w: 1,
            h: 2,
        };
        o.draw(&mut buf, w, rect, Color::rgb(0xFF, 0, 0));
        assert_eq!(buf[(w + 2) as usize], 0xFF_0000);
        assert_eq!(buf[(2 * w + 2) as usize], 0xFF_0000);
        assert_eq!(o.drawn(), Some(rect));
        // Moving the caret erases the old one first.
        let moved = PxRect { x: 5, ..rect };
        o.draw(&mut buf, w, moved, Color::rgb(0, 0, 0xFF));
        assert_eq!(buf[(w + 2) as usize], before[(w + 2) as usize]);
        assert_eq!(buf[(w + 5) as usize], 0x00_00FF);
        assert_eq!(o.erase(&mut buf, w), Some(moved));
        assert_eq!(buf, before);
        assert_eq!(o.erase(&mut buf, w), None);
    }
}
