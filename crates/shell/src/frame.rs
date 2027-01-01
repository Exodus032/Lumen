//! The window frame (phase 4, PLAN.md §10.2): no native title bar — the tab
//! strip is the window's top row and its empty space the drag region;
//! Lumen-drawn minimize / maximize-restore / close buttons sit at the right
//! end of the strip; resize at the edges and corners; Aero Snap and Windows
//! 11 Snap Layouts on the maximize button; DWM rounded corners and shadow.
//!
//! Window-free parts live here (geometry, hit regions, drawing); the Win32
//! non-client handling (`WM_NCHITTEST`/`WM_NCCALCSIZE` subclass, DWM
//! attributes) is in `sys`, and the `App` glue in `app_frame`.
//!
//! Owner: P4-Frame.

use lumen_common::display::{CornerRadii, DisplayItem, DisplayList, Icon};
use lumen_common::style::Color;
use lumen_common::{Point, Rect};
use winit::window::{CursorIcon, ResizeDirection, Window, WindowAttributes};

use crate::chrome::ChromeLayout;
use crate::theme::Theme;

/// Width of one caption button, CSS px (Windows 11: 46 px).
pub const CAPTION_BUTTON_W: f32 = 46.0;

/// A Lumen-drawn caption button.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptionButton {
    Minimize,
    /// Maximize, or restore while maximized.
    Maximize,
    Close,
}

/// Where the caption buttons are (window CSS px, at the right end of the
/// tab strip, full strip height). All empty in the default value.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CaptionLayout {
    pub minimize: Rect,
    pub maximize: Rect,
    pub close: Rect,
}

impl CaptionLayout {
    /// Buttons for a window `width` CSS px wide whose strip is `height` tall.
    pub fn new(width: f32, height: f32) -> CaptionLayout {
        let w = CAPTION_BUTTON_W;
        let x = (width - 3.0 * w).max(0.0);
        CaptionLayout {
            minimize: Rect::new(x, 0.0, w, height),
            maximize: Rect::new(x + w, 0.0, w, height),
            close: Rect::new(x + 2.0 * w, 0.0, w, height),
        }
    }

    /// Width the tab strip must leave free at its right end.
    pub fn reserved_width(&self) -> f32 {
        if self.close.width > 0.0 {
            self.close.max_x() - self.minimize.x
        } else {
            0.0
        }
    }

    pub fn hit(&self, p: Point) -> Option<CaptionButton> {
        [
            (self.minimize, CaptionButton::Minimize),
            (self.maximize, CaptionButton::Maximize),
            (self.close, CaptionButton::Close),
        ]
        .into_iter()
        .find(|(r, _)| r.width > 0.0 && r.contains(p))
        .map(|(_, b)| b)
    }
}

/// How the caption buttons are drawn this frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CaptionState {
    pub hover: Option<CaptionButton>,
    pub pressed: Option<CaptionButton>,
    /// Draw "restore" instead of "maximize".
    pub maximized: bool,
    /// The window has focus (inactive windows use dimmer glyphs).
    pub active: bool,
}

/// What the non-client handling (`sys`, on the UI thread inside the window
/// procedure) reports to the app; posted as `UserEvent::Frame`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameEvent {
    /// The pointer is over a non-client caption button (the maximize button
    /// is `HTMAXBUTTON` for Snap Layouts), or left them (`None`).
    Hover(Option<CaptionButton>),
    /// A non-client press on a caption button.
    Press(CaptionButton),
    /// A non-client click (press and release) on a caption button.
    Click(CaptionButton),
    /// The user signs out or shuts the computer down.
    SessionEnding,
}

/// Pointer state of the non-client maximize button (`HTMAXBUTTON`), kept by
/// the window subclass; each transition returns the event to report.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MaxButtonState {
    /// The pointer is over the button (leave tracking registered).
    pub hover: bool,
    /// A press on the button is in progress.
    pub pressed: bool,
}

impl MaxButtonState {
    /// `WM_NCMOUSEMOVE`, over the button or elsewhere in the non-client
    /// area. A `Hover(Some(_))` result means hover starts: the caller
    /// registers leave tracking.
    pub fn moved(&mut self, on_button: bool) -> Option<FrameEvent> {
        if on_button {
            (!self.hover).then(|| {
                self.hover = true;
                FrameEvent::Hover(Some(CaptionButton::Maximize))
            })
        } else {
            self.leave()
        }
    }

    /// `WM_NCMOUSELEAVE` (or a move off the button): ends hover and any
    /// press, so the app never keeps drawing a pressed button.
    pub fn leave(&mut self) -> Option<FrameEvent> {
        let was = self.hover || self.pressed;
        self.hover = false;
        self.pressed = false;
        was.then_some(FrameEvent::Hover(None))
    }

    /// `WM_NCLBUTTONDOWN` on the button: the pointer is over it even when
    /// no move was seen first (the caller registers leave tracking when
    /// `hover` was false).
    pub fn press(&mut self) -> FrameEvent {
        self.hover = true;
        self.pressed = true;
        FrameEvent::Press(CaptionButton::Maximize)
    }

    /// `WM_NCLBUTTONUP` on the button: a click if the press started there.
    pub fn release(&mut self) -> Option<FrameEvent> {
        std::mem::take(&mut self.pressed).then_some(FrameEvent::Click(CaptionButton::Maximize))
    }
}

/// The window's hit regions in device px, for `WM_NCHITTEST`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HitRegions {
    pub caption: CaptionLayout,
    /// The tab strip (top row of the window).
    pub strip: Rect,
    /// Controls inside the strip (tabs, new-tab button): client area, not
    /// draggable.
    pub controls: Vec<Rect>,
    /// Device px per CSS px; every rect above is in CSS px.
    pub scale: f64,
    /// F11 fullscreen: no resize bands and no caption drag (everything is
    /// client area).
    pub fullscreen: bool,
}

/// What a window point is in non-client terms (`WM_NCHITTEST`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NcHit {
    /// Lumen handles it (tabs, toolbar, page, minimize/close buttons).
    Client,
    /// Empty tab-strip space: native move, snap, double-click maximize.
    Caption,
    /// The maximize button (`HTMAXBUTTON`, Snap Layouts flyout).
    MaxButton,
    Resize(ResizeDirection),
}

/// Corner grab length along each edge, CSS px.
const CORNER: f64 = 16.0;
/// Minimum height of the top resize band, CSS px.
const TOP_BAND: f64 = 5.0;

impl HitRegions {
    pub fn from_layout(layout: &ChromeLayout, scale: f64) -> HitRegions {
        // (Tabs scrolled out of the strip are under other parts.)
        let (start, end) = (layout.strip.x, layout.strip.max_x());
        let shown = layout.tabs.iter().filter_map(|t| {
            let (x, right) = (t.x.max(start), t.max_x().min(end));
            (right > x).then(|| Rect::new(x, t.y, right - x, t.height))
        });
        let labels = layout.groups.iter().filter_map(|g| {
            let (x, right) = (g.slot.x.max(start), g.slot.max_x().min(end));
            (right > x).then(|| Rect::new(x, g.slot.y, right - x, g.slot.height))
        });
        let mut controls: Vec<Rect> = shown.chain(labels).collect();
        controls.push(layout.new_tab);
        controls.extend(layout.search);
        HitRegions {
            caption: layout.caption,
            strip: Rect::new(0.0, 0.0, layout.width, crate::chrome::TAB_STRIP_H),
            controls,
            scale,
            fullscreen: false,
        }
    }

    /// Classify device point (`x`, `y`) of a `w × h` device-px client
    /// area; `border` is the side/bottom resize band inside the client in
    /// device px (0 when the window has its real sizing frame: then only
    /// the top band resizes). No band while `maximized`.
    pub fn nc_hit(&self, x: f64, y: f64, w: f64, h: f64, border: f64, maximized: bool) -> NcHit {
        if self.fullscreen {
            return NcHit::Client;
        }
        let s = if self.scale > 0.0 { self.scale } else { 1.0 };
        if !maximized
            && let Some(dir) =
                resize_dir(x, y, w, h, border, (TOP_BAND * s).max(border), CORNER * s)
        {
            return NcHit::Resize(dir);
        }
        let p = Point::new((x / s) as f32, (y / s) as f32);
        match self.caption.hit(p) {
            Some(CaptionButton::Maximize) => return NcHit::MaxButton,
            Some(_) => return NcHit::Client,
            None => {}
        }
        if self.strip.width > 0.0
            && self.strip.contains(p)
            && !self.controls.iter().any(|r| r.contains(p))
        {
            NcHit::Caption
        } else {
            NcHit::Client
        }
    }
}

/// The resize edge/corner under (`x`, `y`) of a `w × h` area: `border`
/// wide at the sides and bottom, `top` at the top; corners extend `corner`
/// along each edge.
pub fn resize_dir(
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    border: f64,
    top: f64,
    corner: f64,
) -> Option<ResizeDirection> {
    use ResizeDirection as D;
    if x < 0.0 || y < 0.0 || x >= w || y >= h {
        return None;
    }
    let (left, right) = (x < border, x >= w - border);
    let (up, down) = (y < top, y >= h - border);
    let (near_l, near_r) = (x < corner, x >= w - corner);
    let (near_t, near_b) = (y < corner, y >= h - corner);
    Some(if (up && near_l) || (left && near_t) {
        D::NorthWest
    } else if (up && near_r) || (right && near_t) {
        D::NorthEast
    } else if (down && near_l) || (left && near_b) {
        D::SouthWest
    } else if (down && near_r) || (right && near_b) {
        D::SouthEast
    } else if up {
        D::North
    } else if down {
        D::South
    } else if left {
        D::West
    } else if right {
        D::East
    } else {
        return None;
    })
}

/// The resize cursor for a direction.
pub fn resize_cursor(dir: ResizeDirection) -> CursorIcon {
    use ResizeDirection as D;
    match dir {
        D::North | D::South => CursorIcon::NsResize,
        D::East | D::West => CursorIcon::EwResize,
        D::NorthWest | D::SouthEast => CursorIcon::NwseResize,
        D::NorthEast | D::SouthWest => CursorIcon::NeswResize,
    }
}

/// Hand the current regions to the non-client handling (called after every
/// layout change).
pub fn set_regions(window: &Window, regions: &HitRegions) {
    crate::sys::set_regions(window, regions.clone());
}

/// Window attributes for a frameless window: no decorations, DWM shadow
/// (winit extends the frame by 1 px, which also gives Windows 11 rounded
/// corners), an explicit round-corner preference, and the exe's icon
/// (group 1, embedded by `build.rs`) for the taskbar and Alt+Tab.
pub fn window_attributes(attrs: WindowAttributes) -> WindowAttributes {
    #[cfg(windows)]
    let attrs = {
        use winit::dpi::PhysicalSize;
        use winit::platform::windows::{
            CornerPreference, IconExtWindows, WindowAttributesExtWindows,
        };
        use winit::window::Icon;
        // Absent only in builds without `windres` (Windows' default icon).
        let icon = |size| Icon::from_resource(1, Some(PhysicalSize::new(size, size))).ok();
        attrs
            .with_window_icon(icon(16))
            .with_taskbar_icon(icon(32))
            .with_undecorated_shadow(true)
            .with_corner_preference(CornerPreference::Round)
    };
    attrs.with_decorations(false)
}

/// Install the non-client handling on the created window (the `sys`
/// subclass for hit testing). `notify` is called on the UI thread with what
/// only the window procedure sees.
pub fn install(window: &Window, notify: Box<dyn Fn(FrameEvent)>) {
    crate::sys::install(window, notify);
}

/// Glyph box of the caption icons, CSS px.
const GLYPH: f32 = 10.0;

/// Draw the caption buttons into the chrome list (window CSS px).
pub fn draw_caption(
    list: &mut DisplayList,
    layout: &CaptionLayout,
    state: &CaptionState,
    theme: &Theme,
) {
    if layout.close.width <= 0.0 {
        return;
    }
    let icon = if state.active {
        theme.caption_icon
    } else {
        theme.caption_icon_inactive
    };
    for (rect, button) in [
        (layout.minimize, CaptionButton::Minimize),
        (layout.maximize, CaptionButton::Maximize),
        (layout.close, CaptionButton::Close),
    ] {
        let close = button == CaptionButton::Close;
        let hover = state.hover == Some(button);
        let pressed = state.pressed == Some(button) && hover;
        let bg = match (close, pressed, hover) {
            (true, _, true) => Some(theme.caption_close_hover),
            (false, true, _) => Some(theme.caption_pressed),
            (false, false, true) => Some(theme.caption_hover),
            _ => None,
        };
        if let Some(color) = bg {
            fill(list, rect, color);
        }
        let color = if close && hover {
            theme.caption_close_icon_hover
        } else {
            icon
        };
        // Whole CSS px keep the 1-px strokes crisp at 100 %.
        let x = (rect.x + (rect.width - GLYPH) / 2.0).round();
        let y = (rect.y + (rect.height - GLYPH) / 2.0).round();
        match button {
            CaptionButton::Minimize => {
                fill(list, Rect::new(x, y + GLYPH / 2.0, GLYPH, 1.0), color);
            }
            CaptionButton::Maximize if state.maximized => {
                // Restore: a front square and the visible corner of one behind.
                square(list, Rect::new(x, y + 2.0, GLYPH - 2.0, GLYPH - 2.0), color);
                fill(list, Rect::new(x + 2.0, y, GLYPH - 2.0, 1.0), color);
                fill(list, Rect::new(x + GLYPH - 1.0, y, 1.0, GLYPH - 2.0), color);
            }
            CaptionButton::Maximize => square(list, Rect::new(x, y, GLYPH, GLYPH), color),
            CaptionButton::Close => list.push(DisplayItem::Icon {
                rect: Rect::new(x, y, GLYPH, GLYPH),
                icon: Icon::Close,
                color,
            }),
        }
    }
}

fn fill(list: &mut DisplayList, rect: Rect, color: Color) {
    list.push(DisplayItem::Rect {
        rect,
        color,
        radii: CornerRadii::ZERO,
    });
}

/// A 1-px outline inside `r`.
fn square(list: &mut DisplayList, r: Rect, color: Color) {
    fill(list, Rect::new(r.x, r.y, r.width, 1.0), color);
    fill(
        list,
        Rect::new(r.x, r.y + r.height - 1.0, r.width, 1.0),
        color,
    );
    fill(list, Rect::new(r.x, r.y, 1.0, r.height), color);
    fill(list, Rect::new(r.max_x() - 1.0, r.y, 1.0, r.height), color);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{ThemeId, resolve};
    use lumen_common::style::ColorScheme;

    fn regions() -> HitRegions {
        HitRegions {
            caption: CaptionLayout::new(1000.0, 36.0),
            strip: Rect::new(0.0, 0.0, 1000.0, 36.0),
            controls: vec![Rect::new(8.0, 6.0, 200.0, 30.0)],
            scale: 1.5,
            fullscreen: false,
        }
    }

    #[test]
    fn fullscreen_has_no_drag_or_resize_regions() {
        let r = HitRegions {
            fullscreen: true,
            ..regions()
        };
        for (x, y) in [(0.0, 0.0), (600.0, 10.0), (1499.0, 1199.0)] {
            assert_eq!(r.nc_hit(x, y, 1500.0, 1200.0, 6.0, false), NcHit::Client);
        }
    }

    #[test]
    fn max_button_is_htmaxbutton_at_every_scale() {
        use crate::chrome::{ChromeLayout, LayoutOptions};
        for scale in [1.0, 1.25, 1.5, 1.75, 2.0] {
            let layout = ChromeLayout::new(1280.0, 3, &LayoutOptions::default());
            let r = HitRegions::from_layout(&layout, scale);
            let (w, h) = ((1280.0 * scale).round(), (800.0 * scale).round());
            let border = (4.0 * scale).round();
            let max = layout.caption.maximize;
            for maximized in [false, true] {
                // Every device row of the button below the top resize band.
                let top = if maximized {
                    0.0
                } else {
                    (TOP_BAND * scale).max(border)
                };
                for y in (top.ceil() as i32)..((max.max_y() as f64 * scale) as i32) {
                    let y = f64::from(y);
                    let hits: Vec<(f64, NcHit)> = (0..w as i32)
                        .map(f64::from)
                        .map(|x| (x, r.nc_hit(x, y, w, h, border, maximized)))
                        .filter(|(_, hit)| *hit == NcHit::MaxButton)
                        .collect();
                    assert!(!hits.is_empty(), "scale {scale} y {y}");
                    let (first, last) = (hits[0].0, hits[hits.len() - 1].0);
                    // One contiguous run covering the drawn button.
                    assert_eq!(hits.len() as f64, last - first + 1.0, "scale {scale}");
                    assert!(
                        (first - f64::from(max.x) * scale).abs() <= 1.0,
                        "scale {scale}"
                    );
                    assert!(
                        (last + 1.0 - f64::from(max.max_x()) * scale).abs() <= 1.0,
                        "scale {scale}"
                    );
                    // Its neighbours (minimize, close) stay client area.
                    assert_eq!(
                        r.nc_hit(first - 1.0, y, w, h, border, maximized),
                        NcHit::Client
                    );
                    assert_eq!(
                        r.nc_hit(last + 1.0, y, w, h, border, maximized),
                        NcHit::Client
                    );
                }
                if !maximized {
                    let centre = f64::from(max.x + max.width / 2.0) * scale;
                    assert_eq!(
                        r.nc_hit(centre, 0.0, w, h, border, false),
                        NcHit::Resize(ResizeDirection::North),
                        "the top edge resizes, as on native windows"
                    );
                }
            }
        }
    }

    #[test]
    fn max_button_state_machine_never_sticks() {
        use CaptionButton::Maximize as M;
        let mut s = MaxButtonState::default();
        assert_eq!(s.moved(true), Some(FrameEvent::Hover(Some(M))));
        assert_eq!(s.moved(true), None, "hover reported once");
        assert_eq!(s.press(), FrameEvent::Press(M));
        assert_eq!(s.release(), Some(FrameEvent::Click(M)));
        assert_eq!(s.release(), None);
        assert_eq!(s.moved(false), Some(FrameEvent::Hover(None)));
        assert_eq!(s, MaxButtonState::default());

        // A press without a move first (seen in the real exe), then the
        // leave: the app is told, so the button is not drawn pressed.
        let mut s = MaxButtonState::default();
        assert_eq!(s.press(), FrameEvent::Press(M));
        assert_eq!(s.leave(), Some(FrameEvent::Hover(None)));
        assert_eq!(s.release(), None, "no click after leaving");
        assert_eq!(s.leave(), None);
    }

    #[test]
    fn caption_states_rasterize_in_theme_colors() {
        use lumen_common::display::{FrameBufferMut, RasterParams, Rasterizer};
        use lumen_common::{Size, fakes::FixedWidthText};
        let theme = resolve(ThemeId::Light, ColorScheme::Light);
        let painter = lumen_paint::Painter::new();
        let rgb = |c: Color| (u32::from(c.r) << 16) | (u32::from(c.g) << 8) | u32::from(c.b);
        for scale in [1.0f32, 1.25, 1.5] {
            let layout = CaptionLayout::new(200.0, 36.0);
            let (w, h) = ((200.0 * scale).ceil() as u32, (36.0 * scale).ceil() as u32);
            let render = |state: CaptionState| {
                let mut list = DisplayList::new(Size::new(200.0, 36.0), theme.frame);
                draw_caption(&mut list, &layout, &state, &theme);
                let mut pixels = vec![0u32; (w * h) as usize];
                painter.rasterize(
                    &list,
                    &FixedWidthText,
                    &mut FrameBufferMut {
                        width: w,
                        height: h,
                        pixels: &mut pixels,
                    },
                    &RasterParams {
                        dest: Rect::new(0.0, 0.0, w as f32, h as f32),
                        scroll: Point::ZERO,
                        scale,
                        fixed_offset: Point::ZERO,
                    },
                );
                move |x: f32, y: f32| {
                    pixels[(y * scale) as usize * w as usize + (x * scale) as usize] & 0xFF_FFFF
                }
            };
            // Background 6 CSS px inside each button's top-left corner.
            let bg = |px: &dyn Fn(f32, f32) -> u32, r: Rect| px(r.x + 6.0, 6.0);
            let state = |hover, pressed| CaptionState {
                hover,
                pressed,
                maximized: false,
                active: true,
            };
            use CaptionButton::{Close, Maximize, Minimize};

            let px = render(state(Some(Minimize), None));
            assert_eq!(
                bg(&px, layout.minimize),
                rgb(theme.caption_hover),
                "{scale}"
            );
            assert_eq!(bg(&px, layout.maximize), rgb(theme.frame));
            let px = render(state(Some(Maximize), Some(Maximize)));
            assert_eq!(
                bg(&px, layout.maximize),
                rgb(theme.caption_pressed),
                "{scale}"
            );
            // Pressed, then dragged off: drawn normally.
            let px = render(state(None, Some(Maximize)));
            assert_eq!(bg(&px, layout.maximize), rgb(theme.frame), "{scale}");

            // Close: red, with a light × across its centre.
            for pressed in [None, Some(Close)] {
                let px = render(state(Some(Close), pressed));
                assert_eq!(
                    bg(&px, layout.close),
                    rgb(theme.caption_close_hover),
                    "{scale}"
                );
                let c = layout.close;
                let (cx, cy) = (c.x + c.width / 2.0, c.y + c.height / 2.0);
                let green = [(-0.5, -0.5), (0.0, 0.0), (-0.5, 0.0), (0.0, -0.5)]
                    .iter()
                    .map(|&(dx, dy)| (px(cx + dx, cy + dy) >> 8) & 0xFF)
                    .max()
                    .unwrap();
                assert!(green > 0xB0, "white × on red at {scale}: green {green:#x}");
            }
        }
    }

    #[test]
    fn caption_buttons_at_right_end() {
        let l = CaptionLayout::new(1000.0, 36.0);
        assert_eq!(l.reserved_width(), 3.0 * CAPTION_BUTTON_W);
        assert_eq!(l.hit(Point::new(990.0, 10.0)), Some(CaptionButton::Close));
        assert_eq!(
            l.hit(Point::new(930.0, 10.0)),
            Some(CaptionButton::Maximize)
        );
        assert_eq!(
            l.hit(Point::new(880.0, 35.0)),
            Some(CaptionButton::Minimize)
        );
        assert_eq!(l.hit(Point::new(500.0, 10.0)), None);
    }

    #[test]
    fn nc_hit_maps_device_points() {
        let r = regions();
        let hit = |x, y| r.nc_hit(x, y, 1500.0, 900.0, 6.0, false);
        assert_eq!(hit(2.0, 400.0), NcHit::Resize(ResizeDirection::West));
        assert_eq!(hit(1497.0, 400.0), NcHit::Resize(ResizeDirection::East));
        assert_eq!(hit(700.0, 898.0), NcHit::Resize(ResizeDirection::South));
        assert_eq!(hit(700.0, 7.0), NcHit::Resize(ResizeDirection::North)); // 5 CSS px band
        assert_eq!(hit(1.0, 1.0), NcHit::Resize(ResizeDirection::NorthWest));
        assert_eq!(hit(10.0, 2.0), NcHit::Resize(ResizeDirection::NorthWest));
        assert_eq!(
            hit(1499.0, 899.0),
            NcHit::Resize(ResizeDirection::SouthEast)
        );
        assert_eq!(hit(1.0, 890.0), NcHit::Resize(ResizeDirection::SouthWest));
        assert_eq!(hit(1495.0, 10.0), NcHit::Resize(ResizeDirection::NorthEast));
        // Caption buttons (1000 CSS px at 1.5x).
        assert_eq!(hit(1.5 * 930.0, 30.0), NcHit::MaxButton);
        assert_eq!(hit(1.5 * 980.0, 30.0), NcHit::Client);
        assert_eq!(hit(1.5 * 880.0, 30.0), NcHit::Client);
        // Strip: tabs are client, empty space drags.
        assert_eq!(hit(150.0, 30.0), NcHit::Client);
        assert_eq!(hit(750.0, 30.0), NcHit::Caption);
        assert_eq!(hit(150.0, 8.0), NcHit::Caption); // above the tabs
        assert_eq!(hit(750.0, 60.0), NcHit::Client); // below the strip
    }

    #[test]
    fn framed_window_resizes_only_from_the_top_band() {
        let r = regions();
        let hit = |x, y| r.nc_hit(x, y, 1500.0, 900.0, 0.0, false);
        // Page edges are client: the sizing frame lies outside.
        assert_eq!(hit(0.0, 400.0), NcHit::Client);
        assert_eq!(hit(1499.0, 400.0), NcHit::Client);
        assert_eq!(hit(700.0, 899.0), NcHit::Client);
        assert_eq!(hit(700.0, 7.0), NcHit::Resize(ResizeDirection::North));
        assert_eq!(hit(1.0, 1.0), NcHit::Resize(ResizeDirection::NorthWest));
        assert_eq!(hit(1495.0, 2.0), NcHit::Resize(ResizeDirection::NorthEast));
    }

    #[test]
    fn maximized_has_no_resize_band() {
        let r = regions();
        assert_eq!(r.nc_hit(1.0, 1.0, 1500.0, 900.0, 6.0, true), NcHit::Caption);
        assert_eq!(
            r.nc_hit(1.0, 400.0, 1500.0, 900.0, 6.0, true),
            NcHit::Client
        );
        assert_eq!(
            r.nc_hit(1499.0, 1.0, 1500.0, 900.0, 6.0, true),
            NcHit::Client
        );
    }

    #[test]
    fn close_turns_red_on_hover() {
        let theme = resolve(ThemeId::Light, ColorScheme::Light);
        let layout = CaptionLayout::new(1000.0, 36.0);
        let mut list = DisplayList::default();
        let state = CaptionState {
            hover: Some(CaptionButton::Close),
            active: true,
            ..CaptionState::default()
        };
        draw_caption(&mut list, &layout, &state, &theme);
        let has = |want: Color, r: Option<Rect>| {
            list.items.iter().any(|i| {
                matches!(i, DisplayItem::Rect { rect, color, .. }
                    if *color == want && r.is_none_or(|r| *rect == r))
            })
        };
        assert!(has(theme.caption_close_hover, Some(layout.close)));
        let glyph = list.items.iter().find_map(|i| match i {
            DisplayItem::Icon {
                rect,
                icon: Icon::Close,
                color,
            } => Some((*rect, *color)),
            _ => None,
        });
        let (rect, color) = glyph.expect("close glyph");
        assert_eq!(color, theme.caption_close_icon_hover);
        // A whole-px 10 × 10 square centred in the button.
        assert_eq!(rect.width, GLYPH);
        assert_eq!(rect.x, rect.x.round());
        assert!((rect.x + GLYPH / 2.0 - (layout.close.x + layout.close.width / 2.0)).abs() <= 0.5);
    }
}
