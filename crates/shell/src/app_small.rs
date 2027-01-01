//! Small windows (`window.open()` with a size or `popup`): one page, its
//! title, and an address nobody can edit. They close with the page, which may
//! move them within the screen; tabs opened from them go to an ordinary
//! window. A child module of `app`, so it sees `App`'s fields.

use std::time::Instant;

use lumen_common::msg::{EngineEvent, PopupShape, TabId, WindowPlace};
use lumen_common::{Size, Url};
use winit::dpi::PhysicalPosition;

use super::App;
use super::app_windows::WindowRequest;
use crate::chrome::SMALL_CHROME_H;
use crate::keys::Action;
use crate::sys;

/// The narrowest window, CSS px: Chromium's, which has room for the buttons
/// of the title bar.
const MIN_WIDTH: f64 = 178.0;

/// `place` moved and cut to lie within `area` (`[x, y, width, height]`),
/// but no smaller than `min`.
pub(super) fn fit(place: WindowPlace, area: [i32; 4], min: (i32, i32)) -> WindowPlace {
    let [x, y, w, h] = area;
    let width = place.width.max(min.0).min(w);
    let height = place.height.max(min.1).min(h);
    WindowPlace {
        x: place.x.min(x + w - width).max(x),
        y: place.y.min(y + h - height).max(y),
        width,
        height,
        ..place
    }
}

/// Where the small window a page of a window at `opener` asks for goes.
/// `scale` and `zoom`: device px per CSS px of the browser's own parts and,
/// further, of the page. `page`: the size of the opener's page, CSS px.
pub(super) fn place(
    shape: PopupShape,
    opener: WindowPlace,
    page: Size,
    (scale, zoom): (f64, f32),
    cascade: i32,
) -> WindowPlace {
    let px = |v: f64| (v * scale).round() as i32;
    let page = shape.page(page);
    let top = px(f64::from(SMALL_CHROME_H));
    WindowPlace {
        x: shape.x.map_or(opener.x + cascade, |x| px(f64::from(x))),
        y: shape.y.map_or(opener.y + cascade, |y| px(f64::from(y))),
        width: px(f64::from(page.width * zoom)),
        height: px(f64::from(page.height * zoom)) + top,
        top,
        popup: true,
    }
}

/// The smallest small window, device px.
pub(super) fn smallest(scale: f64) -> (i32, i32) {
    let px = |v: f64| (v * scale).round() as i32;
    (px(MIN_WIDTH), px(f64::from(PopupShape::MIN)))
}

/// What the address bar says: who the page is from.
pub(super) fn address(url: &Url) -> String {
    match (url.scheme(), url.host_str(), url.port()) {
        ("http" | "https", Some(host), Some(port)) => format!("{host}:{port}"),
        ("http" | "https", Some(host), None) => host.to_owned(),
        _ => url.as_str().to_owned(),
    }
}

impl App {
    /// Where the window is, for its pages.
    pub(super) fn window_place(&self) -> WindowPlace {
        let Some(g) = &self.gfx else {
            return WindowPlace::default();
        };
        let at = g.window.inner_position().unwrap_or_default();
        WindowPlace {
            x: at.x,
            y: at.y,
            width: g.size.0 as i32,
            height: g.size.1 as i32,
            top: self.chrome_px() as i32,
            popup: self.small,
        }
    }

    /// Above all other windows.
    pub(super) fn keep_on_top(&self) {
        if let Some(g) = &self.gfx {
            g.window
                .set_window_level(winit::window::WindowLevel::AlwaysOnTop);
        }
    }

    /// The page moves or sizes its window; whether `event` is that.
    pub(super) fn page_places(&mut self, tab: TabId, epoch: u64, event: &EngineEvent) -> bool {
        let EngineEvent::PlaceWindow(asked) = event else {
            return false;
        };
        // (A window of tabs is the user's.)
        if self.small
            && !self.maximized
            && !self.fullscreen
            && self.tabs.is_live(tab, epoch)
            && let Some(g) = &self.gfx
        {
            let now = self.window_place();
            // (It stays on its screen.)
            let area = sys::work_area(now);
            let to = fit(
                *asked,
                area.unwrap_or([0, 0, i32::MAX / 2, i32::MAX / 2]),
                smallest(self.scale),
            );
            if (to.width, to.height) != (now.width, now.height) {
                sys::set_inner_size(&g.window, to.width as u32, to.height as u32);
            }
            if (to.x, to.y) != (now.x, now.y) {
                // (The frame Windows adds is around the client.)
                let outer = g.window.outer_position().unwrap_or_default();
                g.window.set_outer_position(PhysicalPosition::new(
                    to.x + outer.x - now.x,
                    to.y + outer.y - now.y,
                ));
            }
        }
        // (The page has taken its own word for it so far.)
        self.tabs.forget_place();
        self.viewport_dirty = true;
        true
    }

    /// Tabs that need another window: small ones pages opened, and those a
    /// small window has no room for.
    pub(super) fn hand_over(&mut self) {
        for (tab, shape) in self.tabs.take_outgoing() {
            let tab = Box::new(tab);
            self.requests.push(WindowRequest::Small { tab, shape });
        }
        while let Some(tab) = self.tabs.take_extra(Instant::now()) {
            self.omnibox.blur();
            self.requests.push(WindowRequest::Tab(Box::new(tab)));
        }
    }

    /// Whether a small window does nothing for `action`.
    pub(super) fn too_small_for(&self, action: &Action) -> bool {
        self.small
            && matches!(
                action,
                Action::FocusOmnibox
                    | Action::SearchOmnibox
                    | Action::ActivateTab(_)
                    | Action::ActivateLastTab
                    | Action::CycleTab { .. }
                    | Action::MoveTab { .. }
                    | Action::ReopenTab
                    | Action::Home
                    | Action::AppMenu
                    | Action::SearchTabs
                    | Action::FocusTabs
                    | Action::Group(_)
                    | Action::ToggleBookmarksBar
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: [i32; 4] = [0, 0, 2048, 1104];

    #[test]
    fn small_windows_stay_on_the_screen() {
        let at = |x, y, width, height| WindowPlace {
            x,
            y,
            width,
            height,
            ..WindowPlace::default()
        };
        let fit = |p| {
            let p = fit(p, AREA, smallest(1.0));
            (p.x, p.y, p.width, p.height)
        };
        // (Chromium's, for the same screen.)
        assert_eq!(fit(at(200, 150, 500, 400)), (200, 150, 500, 400));
        assert_eq!(fit(at(210, 130, 10, 10)), (210, 130, 178, 100));
        assert_eq!(fit(at(210, 130, 9999, 9999)), (0, 0, 2048, 1104));
        assert_eq!(fit(at(-500, -500, 300, 300)), (0, 0, 300, 300));
        assert_eq!(fit(at(9999, 9999, 300, 300)), (1748, 804, 300, 300));
        // On a screen to the left of the first, half as dense again.
        let left = |p| super::fit(p, [-2880, -200, 2880, 1560], smallest(1.5));
        let p = left(at(-2000, -100, 400, 300));
        assert_eq!((p.x, p.y, p.width, p.height), (-2000, -100, 400, 300));
        let p = left(at(100, 1500, 20, 20));
        assert_eq!((p.x, p.y, p.width, p.height), (-267, 1210, 267, 150));
    }

    #[test]
    fn small_windows_get_the_page_they_ask_for() {
        let opener = WindowPlace {
            x: 40,
            y: 50,
            ..WindowPlace::default()
        };
        let page = Size::new(800.0, 600.0);
        let shape = PopupShape {
            x: Some(10),
            width: Some(300),
            height: Some(20),
            ..PopupShape::default()
        };
        let p = place(shape, opener, page, (1.5, 1.0), 32);
        assert_eq!((p.x, p.y, p.width), (15, 82, 450));
        assert_eq!(p.height - p.top, 150, "pages have 100 px at least");
        let p = place(PopupShape::default(), opener, page, (1.0, 1.0), 32);
        assert_eq!((p.x, p.width, p.height - p.top), (72, 800, 600));
    }

    #[test]
    fn the_address_is_the_origin() {
        let of = |s: &str| address(&Url::parse(s).unwrap());
        assert_eq!(of("https://login.a.test/x?y#z"), "login.a.test");
        assert_eq!(of("http://user:pw@a.test:8080/x"), "a.test:8080");
        assert_eq!(of("about:blank"), "about:blank");
    }
}
