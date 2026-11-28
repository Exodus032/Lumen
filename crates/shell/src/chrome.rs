//! Browser chrome geometry, hit testing and drawing. The chrome is a plain
//! [`DisplayList`] in window CSS px, rasterized by the same `Rasterizer` and
//! `TextSystem` as pages (no second UI toolkit).

use std::sync::Arc;

use lumen_common::display::{CornerRadii, DisplayItem, DisplayList};
use lumen_common::layout::PositionedGlyph;
use lumen_common::style::{BorderStyle, Color, FontFamily, FontStyle, FontWeight};
use lumen_common::text::{FontDescriptor, ShapedText, TextSystem};
use lumen_common::{Edges, Point, Rect, Size};

use crate::omnibox::{self, Omnibox};

pub const TAB_STRIP_H: f32 = 36.0;
pub const TOOLBAR_H: f32 = 40.0;
/// Total chrome height above the page area (CSS px).
pub const CHROME_H: f32 = TAB_STRIP_H + TOOLBAR_H;

const MAX_TAB_W: f32 = 240.0;
const MIN_TAB_W: f32 = 28.0;
const STRIP_LEFT: f32 = 8.0;
const OMNIBOX_PAD: f32 = 14.0;

const STRIP_BG: Color = Color::rgb(0xDE, 0xE1, 0xE6);
const TAB_HOVER_BG: Color = Color::rgb(0xEC, 0xEE, 0xF1);
const TOOLBAR_BG: Color = Color::WHITE;
const SEPARATOR: Color = Color::rgb(0xA0, 0xA4, 0xA8);
const TOOLBAR_LINE: Color = Color::rgb(0xDA, 0xDC, 0xE0);
const TEXT: Color = Color::rgb(0x20, 0x21, 0x24);
const TAB_TEXT: Color = Color::rgb(0x3C, 0x40, 0x43);
const ICON: Color = Color::rgb(0x5F, 0x63, 0x68);
const ICON_DISABLED: Color = Color::rgb(0xBD, 0xC1, 0xC6);
const BUTTON_HOVER: Color = Color::rgb(0xE8, 0xEA, 0xED);
const OMNIBOX_BG: Color = Color::rgb(0xF1, 0xF3, 0xF4);
const PLACEHOLDER: Color = Color::rgb(0x80, 0x86, 0x8B);
const ACCENT: Color = Color::rgb(0x1A, 0x73, 0xE8);
const SELECTION: Color = Color::rgb(0xA8, 0xC7, 0xFA);
const SPINNER_TRACK: Color = Color::rgb(0xC4, 0xC7, 0xC5);
const BUBBLE_BG: Color = Color::rgb(0xF1, 0xF3, 0xF4);
const BUBBLE_TEXT: Color = Color::rgb(0x3C, 0x40, 0x43);
const NOTICE_BG: Color = Color::rgb(0xF1, 0xF3, 0xF4);
const NOTICE_LINE: Color = Color::rgb(0xDA, 0xDC, 0xE0);

/// What is under a chrome point.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Hit {
    #[default]
    None,
    Tab(usize),
    CloseTab(usize),
    NewTab,
    Back,
    Forward,
    Reload,
    Omnibox,
    Settings,
}

/// Geometry of every chrome element for a window width and tab count.
#[derive(Clone, Debug, PartialEq)]
pub struct ChromeLayout {
    pub width: f32,
    pub tabs: Vec<Rect>,
    pub new_tab: Rect,
    pub back: Rect,
    pub forward: Rect,
    pub reload: Rect,
    pub omnibox: Rect,
    /// Gear button at the right edge of the toolbar.
    pub settings: Rect,
}

impl ChromeLayout {
    pub fn new(width: f32, tab_count: usize) -> ChromeLayout {
        let avail = (width - STRIP_LEFT - 44.0).max(0.0);
        let n = tab_count.max(1) as f32;
        let tab_w = (avail / n).clamp(MIN_TAB_W, MAX_TAB_W);
        let tabs = (0..tab_count)
            .map(|i| Rect::new(STRIP_LEFT + i as f32 * tab_w, 6.0, tab_w, 30.0))
            .collect();
        let new_tab_x = (STRIP_LEFT + tab_count as f32 * tab_w + 6.0).min(width - 30.0);
        let y = TAB_STRIP_H + 6.0;
        let omnibox_x = 112.0;
        let settings = Rect::new((width - 40.0).max(omnibox_x + 40.0), y, 28.0, 28.0);
        ChromeLayout {
            width,
            tabs,
            new_tab: Rect::new(new_tab_x, 9.0, 24.0, 24.0),
            back: Rect::new(8.0, y, 28.0, 28.0),
            forward: Rect::new(42.0, y, 28.0, 28.0),
            reload: Rect::new(76.0, y, 28.0, 28.0),
            omnibox: Rect::new(
                omnibox_x,
                TAB_STRIP_H + 5.0,
                (settings.x - omnibox_x - 8.0).max(40.0),
                30.0,
            ),
            settings,
        }
    }

    /// The close button of a tab (hidden on narrow inactive tabs).
    pub fn close_button(tab: Rect) -> Rect {
        Rect::new(tab.max_x() - 26.0, tab.y + 7.0, 16.0, 16.0)
    }

    fn shows_close(&self, idx: usize, active: usize) -> bool {
        idx == active || self.tabs[idx].width >= 72.0
    }

    /// Hit-test a window point (CSS px).
    pub fn hit(&self, p: Point, active: usize) -> Hit {
        for (i, tab) in self.tabs.iter().enumerate() {
            if tab.contains(p) {
                let close = ChromeLayout::close_button(*tab);
                return if self.shows_close(i, active) && close.contains(p) {
                    Hit::CloseTab(i)
                } else {
                    Hit::Tab(i)
                };
            }
        }
        let buttons = [
            (self.new_tab, Hit::NewTab),
            (self.back, Hit::Back),
            (self.forward, Hit::Forward),
            (self.reload, Hit::Reload),
            (self.omnibox, Hit::Omnibox),
            (self.settings, Hit::Settings),
        ];
        buttons
            .into_iter()
            .find(|(r, _)| r.contains(p))
            .map_or(Hit::None, |(_, h)| h)
    }

    /// Text area inside the omnibox.
    pub fn omnibox_text_rect(&self) -> Rect {
        let o = self.omnibox;
        Rect::new(
            o.x + OMNIBOX_PAD,
            o.y,
            (o.width - 2.0 * OMNIBOX_PAD).max(1.0),
            o.height,
        )
    }
}

/// Chrome fonts, created once.
#[derive(Clone, Debug)]
pub struct Fonts {
    pub tab: FontDescriptor,
    pub omnibox: FontDescriptor,
    pub icon: FontDescriptor,
    pub small: FontDescriptor,
}

impl Default for Fonts {
    fn default() -> Fonts {
        let families: Arc<[FontFamily]> = Arc::from([FontFamily::SystemUi, FontFamily::SansSerif]);
        let font = |size: f32| FontDescriptor {
            families: families.clone(),
            size,
            weight: FontWeight::NORMAL,
            style: FontStyle::Normal,
        };
        Fonts {
            tab: font(12.0),
            omnibox: font(14.0),
            icon: font(18.0),
            small: font(12.0),
        }
    }
}

/// One tab as the strip shows it.
#[derive(Clone, Copy, Debug)]
pub struct TabView<'a> {
    pub title: &'a str,
    pub loading: bool,
}

/// Everything the chrome shows.
#[derive(Debug)]
pub struct ChromeView<'a> {
    pub tabs: Vec<TabView<'a>>,
    pub active: usize,
    pub can_back: bool,
    pub can_forward: bool,
    pub loading: bool,
    pub omnibox: &'a Omnibox,
    /// Shown in the omnibox while it is not being edited.
    pub url_text: &'a str,
    pub hover: Hit,
}

/// Horizontal scroll of the omnibox text so the caret stays visible.
pub fn omnibox_shift(shaped: &ShapedText, caret: usize, inner_width: f32) -> f32 {
    (omnibox::x_of_offset(shaped, caret) - inner_width + 2.0).max(0.0)
}

/// Caret offset for a click at window x inside the focused omnibox.
pub fn omnibox_offset_at(
    layout: &ChromeLayout,
    omnibox: &Omnibox,
    text: &dyn TextSystem,
    fonts: &Fonts,
    x: f32,
) -> usize {
    let area = layout.omnibox_text_rect();
    let shaped = text.shape(omnibox.text(), &fonts.omnibox);
    let shift = omnibox_shift(&shaped, omnibox.caret(), area.width);
    omnibox::offset_at_x(&shaped, omnibox.text(), x - area.x + shift)
}

/// Build the chrome display list (window CSS px, size `layout.width × CHROME_H`).
pub fn build_chrome(
    layout: &ChromeLayout,
    view: &ChromeView<'_>,
    text: &dyn TextSystem,
    fonts: &Fonts,
) -> DisplayList {
    let mut list = DisplayList::new(Size::new(layout.width, CHROME_H), STRIP_BG);
    draw_tabs(&mut list, layout, view, text, fonts);
    draw_toolbar(&mut list, layout, view, text, fonts);
    list
}

fn draw_tabs(
    list: &mut DisplayList,
    layout: &ChromeLayout,
    view: &ChromeView<'_>,
    text: &dyn TextSystem,
    fonts: &Fonts,
) {
    for (i, (tab, rect)) in view.tabs.iter().zip(&layout.tabs).enumerate() {
        let active = i == view.active;
        if active {
            list.push(DisplayItem::Rect {
                rect: *rect,
                color: TOOLBAR_BG,
                radii: CornerRadii::circular([8.0, 8.0, 0.0, 0.0]),
            });
        } else if matches!(view.hover, Hit::Tab(h) | Hit::CloseTab(h) if h == i) {
            let r = Rect::new(
                rect.x + 2.0,
                rect.y + 2.0,
                rect.width - 4.0,
                rect.height - 6.0,
            );
            list.push(DisplayItem::Rect {
                rect: r,
                color: TAB_HOVER_BG,
                radii: CornerRadii::uniform(8.0),
            });
        }
        // Separator between two inactive tabs.
        let next_active = i + 1 == view.active;
        if !active && !next_active && i + 1 < view.tabs.len() {
            let sep = Rect::new(rect.max_x() - 0.5, rect.y + 8.0, 1.0, 16.0);
            list.push(DisplayItem::Rect {
                rect: sep,
                color: SEPARATOR,
                radii: CornerRadii::ZERO,
            });
        }
        let mut title_x = rect.x + 12.0;
        if tab.loading {
            let ring = Rect::new(rect.x + 12.0, rect.y + 8.0, 14.0, 14.0);
            list.push(DisplayItem::Border {
                rect: ring,
                widths: Edges::all(2.0),
                colors: Edges::new(ACCENT, ACCENT, SPINNER_TRACK, SPINNER_TRACK),
                styles: Edges::all(BorderStyle::Solid),
                radii: CornerRadii::uniform(7.0),
            });
            title_x += 22.0;
        }
        let close = ChromeLayout::close_button(*rect);
        let shows_close = layout.shows_close(i, view.active);
        let title_end = if shows_close {
            close.x - 4.0
        } else {
            rect.max_x() - 8.0
        };
        if title_end > title_x {
            let clip = Rect::new(title_x, rect.y, title_end - title_x, rect.height);
            list.push(DisplayItem::PushClip {
                rect: clip,
                radii: CornerRadii::ZERO,
            });
            push_text(list, text, tab.title, &fonts.tab, title_x, *rect, TAB_TEXT);
            list.push(DisplayItem::PopClip);
        }
        if shows_close {
            if view.hover == Hit::CloseTab(i) {
                list.push(DisplayItem::Rect {
                    rect: close,
                    color: BUTTON_HOVER,
                    radii: CornerRadii::uniform(8.0),
                });
            }
            push_centered(list, text, "\u{00D7}", &fonts.omnibox, close, ICON);
        }
    }
    if view.hover == Hit::NewTab {
        list.push(DisplayItem::Rect {
            rect: layout.new_tab,
            color: TAB_HOVER_BG,
            radii: CornerRadii::uniform(12.0),
        });
    }
    push_centered(list, text, "+", &fonts.icon, layout.new_tab, ICON);
}

fn draw_toolbar(
    list: &mut DisplayList,
    layout: &ChromeLayout,
    view: &ChromeView<'_>,
    text: &dyn TextSystem,
    fonts: &Fonts,
) {
    let w = layout.width;
    list.push(DisplayItem::Rect {
        rect: Rect::new(0.0, TAB_STRIP_H, w, TOOLBAR_H),
        color: TOOLBAR_BG,
        radii: CornerRadii::ZERO,
    });
    list.push(DisplayItem::Rect {
        rect: Rect::new(0.0, CHROME_H - 1.0, w, 1.0),
        color: TOOLBAR_LINE,
        radii: CornerRadii::ZERO,
    });
    let buttons = [
        (layout.back, Hit::Back, "\u{2190}", view.can_back),
        (layout.forward, Hit::Forward, "\u{2192}", view.can_forward),
        (
            layout.reload,
            Hit::Reload,
            if view.loading { "\u{00D7}" } else { "\u{21BB}" },
            true,
        ),
    ];
    for (rect, hit, glyph, enabled) in buttons {
        if enabled && view.hover == hit {
            list.push(DisplayItem::Rect {
                rect,
                color: BUTTON_HOVER,
                radii: CornerRadii::uniform(14.0),
            });
        }
        push_centered(
            list,
            text,
            glyph,
            &fonts.icon,
            rect,
            if enabled { ICON } else { ICON_DISABLED },
        );
    }
    if view.hover == Hit::Settings {
        list.push(DisplayItem::Rect {
            rect: layout.settings,
            color: BUTTON_HOVER,
            radii: CornerRadii::uniform(14.0),
        });
    }
    push_centered(list, text, "\u{2699}", &fonts.icon, layout.settings, ICON);

    // Omnibox.
    let o = layout.omnibox;
    let focused = view.omnibox.is_focused();
    let bg = if focused {
        Color::WHITE
    } else if view.hover == Hit::Omnibox {
        BUTTON_HOVER
    } else {
        OMNIBOX_BG
    };
    list.push(DisplayItem::Rect {
        rect: o,
        color: bg,
        radii: CornerRadii::uniform(15.0),
    });
    if focused {
        list.push(DisplayItem::Border {
            rect: o,
            widths: Edges::all(2.0),
            colors: Edges::all(ACCENT),
            styles: Edges::all(BorderStyle::Solid),
            radii: CornerRadii::uniform(15.0),
        });
    }
    let area = layout.omnibox_text_rect();
    list.push(DisplayItem::PushClip {
        rect: area,
        radii: CornerRadii::ZERO,
    });
    if focused {
        let s = view.omnibox.text();
        let shaped = text.shape(s, &fonts.omnibox);
        let shift = omnibox_shift(&shaped, view.omnibox.caret(), area.width);
        let x0 = area.x - shift;
        let sel = view.omnibox.selection();
        let (ascent, descent) = (shaped.metrics.ascent, shaped.metrics.descent);
        let line_h = (ascent + descent).max(fonts.omnibox.size);
        let line_y = (area.y + (area.height - line_h) / 2.0).round();
        if sel.is_empty() {
            let cx = (x0 + omnibox::x_of_offset(&shaped, view.omnibox.caret())).round();
            list.push(DisplayItem::Rect {
                rect: Rect::new(cx, line_y, 1.0, line_h),
                color: TEXT,
                radii: CornerRadii::ZERO,
            });
        } else {
            let sx = x0 + omnibox::x_of_offset(&shaped, sel.start);
            let ex = x0 + omnibox::x_of_offset(&shaped, sel.end);
            list.push(DisplayItem::Rect {
                rect: Rect::new(sx, line_y, ex - sx, line_h),
                color: SELECTION,
                radii: CornerRadii::ZERO,
            });
        }
        push_shaped(list, &shaped, &fonts.omnibox, x0, area, TEXT);
    } else if view.url_text.is_empty() {
        push_text(
            list,
            text,
            "Search DuckDuckGo or type a URL",
            &fonts.omnibox,
            area.x,
            area,
            PLACEHOLDER,
        );
    } else {
        push_text(
            list,
            text,
            view.url_text,
            &fonts.omnibox,
            area.x,
            area,
            TEXT,
        );
    }
    list.push(DisplayItem::PopClip);
}

/// The status bubble for a hovered link, anchored bottom-left of `page`
/// (window CSS px). Returns the list and its rect; rasterize with
/// `scroll = rect.origin()` so the list's own background fills it.
pub fn build_status_bubble(
    label: &str,
    page: Rect,
    text: &dyn TextSystem,
    fonts: &Fonts,
) -> (DisplayList, Rect) {
    let shaped = text.shape(label, &fonts.small);
    let h = 22.0;
    let w = (shaped.width + 16.0)
        .min((page.width * 0.6).max(40.0))
        .round();
    let rect = Rect::new(page.x, (page.max_y() - h).max(page.y), w, h);
    let mut list = DisplayList::new(rect.size(), BUBBLE_BG);
    list.push(DisplayItem::Border {
        rect,
        widths: Edges::new(1.0, 1.0, 0.0, 0.0),
        colors: Edges::all(TOOLBAR_LINE),
        styles: Edges::all(BorderStyle::Solid),
        radii: CornerRadii::ZERO,
    });
    let inner = Rect::new(rect.x + 8.0, rect.y, (w - 14.0).max(0.0), h);
    list.push(DisplayItem::PushClip {
        rect: inner,
        radii: CornerRadii::ZERO,
    });
    push_shaped(
        &mut list,
        &shaped,
        &fonts.small,
        inner.x,
        inner,
        BUBBLE_TEXT,
    );
    list.push(DisplayItem::PopClip);
    (list, rect)
}

/// Shown instead of a blank page: some sites render nothing without JavaScript,
/// and a white rectangle is indistinguishable from a broken browser.
///
/// Returns the list and the card's rect (in page CSS px).
pub fn build_page_notice(
    title: &str,
    url: &str,
    page: Rect,
    text: &dyn TextSystem,
    fonts: &Fonts,
) -> (DisplayList, Rect) {
    let padding = 24.0;
    let width = (page.width - 48.0).clamp(240.0, 520.0);
    let lines = [
        "This page needs JavaScript".to_owned(),
        truncate(title, 56),
        "Lumen does not run scripts, so it rendered nothing.".to_owned(),
        "Pages with HTML content work normally.".to_owned(),
        truncate(url, 56),
    ];
    let shaped: Vec<ShapedText> = lines
        .iter()
        .map(|line| text.shape(line, &fonts.small))
        .collect();
    let line_h = 20.0;
    let height = padding * 2.0 + line_h * shaped.len() as f32;
    let rect = Rect::new(
        page.x + ((page.width - width) / 2.0).max(0.0),
        (page.y + (page.height - height) / 3.0).max(page.y),
        width,
        height,
    );
    let mut list = DisplayList::new(rect.size(), NOTICE_BG);
    list.push(DisplayItem::Border {
        rect,
        widths: Edges::new(1.0, 1.0, 1.0, 1.0),
        colors: Edges::all(NOTICE_LINE),
        styles: Edges::all(BorderStyle::Solid),
        radii: CornerRadii::uniform(8.0),
    });
    let inner = Rect::new(
        rect.x + padding,
        rect.y + padding,
        (width - padding * 2.0).max(0.0),
        height - padding * 2.0,
    );
    list.push(DisplayItem::PushClip {
        rect,
        radii: CornerRadii::uniform(8.0),
    });
    let count = shaped.len();
    for (i, line) in shaped.iter().enumerate() {
        let color = if i == 0 {
            TEXT
        } else if i == count - 1 {
            ACCENT
        } else {
            BUBBLE_TEXT
        };
        let bounds = Rect::new(inner.x, inner.y + i as f32 * line_h, inner.width, line_h);
        push_shaped(&mut list, line, &fonts.small, inner.x, bounds, color);
    }
    list.push(DisplayItem::PopClip);
    (list, rect)
}

/// `s` cut to `max` characters, with an ellipsis when it was longer.
fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_owned();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('\u{2026}');
    out
}

/// Shape and draw `s` starting at `x`, vertically centred in `bounds`.
fn push_text(
    list: &mut DisplayList,
    text: &dyn TextSystem,
    s: &str,
    font: &FontDescriptor,
    x: f32,
    bounds: Rect,
    color: Color,
) -> f32 {
    let shaped = text.shape(s, font);
    push_shaped(list, &shaped, font, x, bounds, color);
    shaped.width
}

fn push_centered(
    list: &mut DisplayList,
    text: &dyn TextSystem,
    s: &str,
    font: &FontDescriptor,
    bounds: Rect,
    color: Color,
) {
    let shaped = text.shape(s, font);
    let x = (bounds.x + (bounds.width - shaped.width) / 2.0).round();
    push_shaped(list, &shaped, font, x, bounds, color);
}

fn push_shaped(
    list: &mut DisplayList,
    shaped: &ShapedText,
    font: &FontDescriptor,
    x: f32,
    bounds: Rect,
    color: Color,
) {
    if shaped.glyphs.is_empty() {
        return;
    }
    let m = shaped.metrics;
    let baseline = (bounds.y + (bounds.height - (m.ascent + m.descent)) / 2.0 + m.ascent).round();
    let mut pen = x;
    let glyphs = shaped
        .glyphs
        .iter()
        .map(|g| {
            let pg = PositionedGlyph {
                font: g.font,
                glyph_id: g.glyph_id,
                x: pen + g.x_offset,
                y: baseline + g.y_offset,
            };
            pen += g.x_advance;
            pg
        })
        .collect();
    list.push(DisplayItem::Glyphs {
        color,
        font_size: font.size,
        glyphs,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_common::fakes::FixedWidthText;

    #[test]
    fn layout_and_hit_testing() {
        let l = ChromeLayout::new(1000.0, 3);
        assert_eq!(l.tabs.len(), 3);
        assert_eq!(l.tabs[0].width, MAX_TAB_W);
        assert_eq!(l.hit(Point::new(20.0, 20.0), 0), Hit::Tab(0));
        let close = ChromeLayout::close_button(l.tabs[1]);
        assert_eq!(
            l.hit(Point::new(close.x + 4.0, close.y + 4.0), 0),
            Hit::CloseTab(1)
        );
        assert_eq!(l.hit(Point::new(l.new_tab.x + 5.0, 20.0), 0), Hit::NewTab);
        assert_eq!(l.hit(Point::new(20.0, 55.0), 0), Hit::Back);
        assert_eq!(l.hit(Point::new(50.0, 55.0), 0), Hit::Forward);
        assert_eq!(l.hit(Point::new(90.0, 55.0), 0), Hit::Reload);
        assert_eq!(l.hit(Point::new(500.0, 55.0), 0), Hit::Omnibox);
        assert_eq!(l.hit(Point::new(l.settings.x + 4.0, 55.0), 0), Hit::Settings);
        assert_eq!(
            l.hit(Point::new(l.settings.x + 4.0, 20.0), 0),
            Hit::None,
            "the gear is in the toolbar, not the tab strip"
        );
        assert!(l.omnibox.max_x() < l.settings.x, "omnibox leaves room for the gear");
        assert_eq!(l.hit(Point::new(990.0, 20.0), 0), Hit::None);

        // Many tabs shrink; narrow inactive tabs hide their close button.
        let l = ChromeLayout::new(500.0, 10);
        assert!((l.tabs[0].width - 44.8).abs() < 1e-3);
        assert!(
            l.new_tab.x >= l.tabs[9].max_x(),
            "new-tab button follows the last tab"
        );
        let close = ChromeLayout::close_button(l.tabs[1]);
        assert_eq!(
            l.hit(Point::new(close.x + 4.0, close.y + 4.0), 0),
            Hit::Tab(1)
        );
    }

    #[test]
    fn chrome_list_is_balanced_and_draws_text() {
        let l = ChromeLayout::new(800.0, 2);
        let mut o = Omnibox::new();
        let fonts = Fonts::default();
        fn view(o: &Omnibox) -> ChromeView<'_> {
            ChromeView {
                tabs: vec![
                    TabView {
                        title: "Example",
                        loading: true,
                    },
                    TabView {
                        title: "Other",
                        loading: false,
                    },
                ],
                active: 0,
                can_back: true,
                can_forward: false,
                loading: true,
                omnibox: o,
                url_text: "https://example.com/",
                hover: Hit::Tab(1),
            }
        }
        let list = build_chrome(&l, &view(&o), &FixedWidthText, &fonts);
        let push = list
            .items
            .iter()
            .filter(|i| matches!(i, DisplayItem::PushClip { .. }))
            .count();
        let pop = list
            .items
            .iter()
            .filter(|i| matches!(i, DisplayItem::PopClip))
            .count();
        assert_eq!(push, pop);
        let glyph_count: usize = list
            .items
            .iter()
            .map(|i| {
                if let DisplayItem::Glyphs { glyphs, .. } = i {
                    glyphs.len()
                } else {
                    0
                }
            })
            .sum();
        assert!(glyph_count >= "Example".len() + "Other".len() + "https://example.com/".len());

        o.focus("abc");
        let list = build_chrome(&l, &view(&o), &FixedWidthText, &fonts);
        assert!(
            list.items
                .iter()
                .any(|i| matches!(i, DisplayItem::Rect { color, .. } if *color == SELECTION))
        );
        // Click at the start of the text area → caret 0; past the end → end.
        let area = l.omnibox_text_rect();
        assert_eq!(
            omnibox_offset_at(&l, &o, &FixedWidthText, &fonts, area.x),
            0
        );
        assert_eq!(
            omnibox_offset_at(&l, &o, &FixedWidthText, &fonts, area.x + 500.0),
            3
        );
    }

    #[test]
    fn status_bubble_sits_bottom_left() {
        let page = Rect::new(0.0, CHROME_H, 800.0, 500.0);
        let (list, rect) = build_status_bubble(
            "https://example.com/x",
            page,
            &FixedWidthText,
            &Fonts::default(),
        );
        assert_eq!(rect.max_y(), page.max_y());
        assert_eq!(rect.x, 0.0);
        assert!(rect.width <= 480.0);
        assert_eq!(list.background, BUBBLE_BG);
    }
}
