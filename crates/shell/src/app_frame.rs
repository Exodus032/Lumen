//! `App` glue for the frameless window (PLAN.md §10.2): moving, resizing,
//! caption buttons, maximize state. A child module of `app`, so it sees
//! `App`'s fields; `app.rs` only calls the hooks below.
//!
//! The `sys` subclass answers `WM_NCHITTEST`, so Windows itself moves,
//! resizes, snaps and double-click-maximizes; the client-side paths here
//! are the fallback when the subclass could not be installed.
//!
//! Owner: P4-Frame.

use std::cell::Cell;
use std::time::{Duration, Instant};

use lumen_common::Point;
use lumen_common::style::ColorScheme;
use winit::event::WindowEvent;
use winit::window::{CursorIcon, ResizeDirection};

use super::App;
use crate::chrome::Hit;
use crate::frame::{self, CaptionButton, FrameEvent};
use crate::sys;

/// Double-click interval for the fallback strip double-click.
const DOUBLE_CLICK: Duration = Duration::from_millis(500);

thread_local! {
    /// Last fallback press on empty strip space (double-click detection).
    static LAST_DRAG_PRESS: Cell<Option<Instant>> = const { Cell::new(None) };
}

impl App {
    /// The resize edge under window point `p` (CSS px), if resizable.
    fn resize_edge(&self, p: Point) -> Option<ResizeDirection> {
        if self.maximized || self.fullscreen {
            return None;
        }
        let g = self.gfx.as_ref()?;
        let s = self.scale;
        let border = sys::resize_border(&g.window);
        frame::resize_dir(
            f64::from(p.x) * s,
            f64::from(p.y) * s,
            f64::from(g.size.0),
            f64::from(g.size.1),
            border,
            (5.0 * s).max(border),
            16.0 * s,
        )
    }

    fn toggle_maximized(&mut self) {
        if let Some(g) = &self.gfx {
            g.window.set_maximized(!g.window.is_maximized());
        }
    }

    /// A left press at window point `p` (CSS px), before any other press
    /// handling: start a window move (empty tab-strip space, `Hit::Drag`;
    /// a double click maximizes/restores) or an edge/corner resize. Returns
    /// whether the press was consumed.
    pub(super) fn frame_press(&mut self, p: Point) -> bool {
        if let Some(dir) = self.resize_edge(p) {
            if let Some(g) = &self.gfx {
                let _ = g.window.drag_resize_window(dir);
            }
            return true;
        }
        if self.fullscreen
            || p.y >= self.page_top()
            || self.layout().hit(p, self.tabs.active_index()) != Hit::Drag
        {
            return false;
        }
        let now = Instant::now();
        let double = LAST_DRAG_PRESS
            .replace(Some(now))
            .is_some_and(|t| now.duration_since(t) < DOUBLE_CLICK);
        if double {
            LAST_DRAG_PRESS.set(None);
            self.toggle_maximized();
        } else if let Some(g) = &self.gfx {
            let _ = g.window.drag_window();
        }
        true
    }

    /// The cursor for window point `p` when it is over a resize edge.
    pub(super) fn frame_cursor(&self, p: Point) -> Option<CursorIcon> {
        self.resize_edge(p).map(frame::resize_cursor)
    }

    /// A completed click (press and release) on a caption button.
    pub(super) fn caption_click(&mut self, button: CaptionButton) {
        let Some(g) = &self.gfx else { return };
        match button {
            CaptionButton::Minimize => g.window.set_minimized(true),
            CaptionButton::Maximize => self.toggle_maximized(),
            // `WM_CLOSE` → `CloseRequested`: the same path as Alt+F4.
            CaptionButton::Close => sys::post_close(&g.window),
        }
    }

    /// Every window event, before `App` handles it (maximized state on
    /// `Resized`, inactive caption colors on `Focused`, …).
    pub(super) fn frame_window_event(&mut self, event: &WindowEvent) {
        match event {
            WindowEvent::Resized(_) => {
                if let Some(g) = &self.gfx {
                    self.maximized = g.window.is_maximized();
                }
            }
            WindowEvent::Focused(_) => self.request_redraw(),
            WindowEvent::ScaleFactorChanged { .. } => {
                // Force `render` to hand the regions over again at the new scale.
                self.hit_regions = frame::HitRegions::default();
                self.request_redraw();
            }
            _ => {}
        }
    }

    /// Non-client input reported by the window subclass.
    pub(super) fn frame_event(&mut self, event: FrameEvent) {
        match event {
            FrameEvent::Hover(b) => {
                let max = Hit::Caption(CaptionButton::Maximize);
                match b {
                    Some(b) => self.hover = Hit::Caption(b),
                    // The pointer left the maximize button; it may already
                    // be over a client-area button (the client move can
                    // arrive before `WM_NCMOUSELEAVE`), which keeps hover.
                    None => {
                        if self.hover == max {
                            self.hover = Hit::None;
                        }
                        if self.pressed == max {
                            self.pressed = Hit::None;
                        }
                    }
                }
            }
            FrameEvent::Press(b) => {
                self.hover = Hit::Caption(b);
                self.pressed = Hit::Caption(b);
            }
            // (The browser's.)
            FrameEvent::SessionEnding => {}
            FrameEvent::Click(b) => {
                self.pressed = Hit::None;
                self.caption_click(b);
            }
        }
        self.request_redraw();
    }

    /// The theme changed (DWM dark-mode border, caption colors).
    pub(super) fn frame_theme_changed(&mut self) {
        if let Some(g) = &self.gfx {
            sys::set_dark_mode(&g.window, self.theme.scheme == ColorScheme::Dark);
        }
    }
}
