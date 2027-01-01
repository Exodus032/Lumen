//! Browser chrome geometry, hit testing and drawing. The chrome is a plain
//! [`DisplayList`] in window CSS px, rasterized by the same `Rasterizer` and
//! `TextSystem` as pages (no second UI toolkit). Every color comes from the
//! current [`Theme`] (PLAN.md §10.3); this file has no color constants.

use std::sync::Arc;

use lumen_common::display::{CornerRadii, DisplayItem, DisplayList, Icon};
use lumen_common::image::ImageRef;
use lumen_common::layout::PositionedGlyph;
use lumen_common::style::{
    BorderStyle, Color, FontFamily, FontStyle, FontWeight, LengthPercentage, ObjectFit,
};
use lumen_common::text::{FontDescriptor, ShapedText, TextSystem};
use lumen_common::{Edges, Point, Rect, Size};

use lumen_common::Url;

use crate::context_menu::{self, ContextMenu, MenuEntry};
use crate::dialog::Dialog;
use crate::downloads::{BubbleHit, BubbleLayout, Download, DownloadAction};
use crate::find::{FindBar, FindHit, FindLayout};
use crate::frame::{self, CaptionButton, CaptionLayout, CaptionState};
use crate::group_card::{Card, CardLayout, CardPart};
use crate::menus::Connection;
use crate::omnibox::{self, Omnibox};
use crate::popup::{Popup, PopupGeometry, ROW_PAD, SCROLLBAR_W};
use crate::suggest;
use crate::tab_search::{self, Search};
use crate::theme::Theme;

pub const TAB_STRIP_H: f32 = 36.0;
pub const TOOLBAR_H: f32 = 40.0;
/// Total chrome height above the page area (CSS px).
pub const CHROME_H: f32 = TAB_STRIP_H + TOOLBAR_H;

/// The address row of a page's small window, below its title.
const SMALL_TOOLBAR_H: f32 = 32.0;
/// [`CHROME_H`] of a small window.
pub const SMALL_CHROME_H: f32 = TAB_STRIP_H + SMALL_TOOLBAR_H;

const MAX_TAB_W: f32 = 240.0;
/// Room for the first letters of the title; more tabs than fit at this width
/// scroll.
const MIN_TAB_W: f32 = 64.0;
/// Below this width titles are hard to tell apart: the button that searches
/// tabs shows.
const NARROW_TAB_W: f32 = 120.0;
/// Right of the tabs: the button for a new one, and that one.
const NEW_TAB_ROOM: f32 = 44.0;
const SEARCH_ROOM: f32 = 28.0;
/// The icon and what is around it.
const PINNED_TAB_W: f32 = 36.0;
const STRIP_LEFT: f32 = 8.0;
/// Where the address starts, right of its icon.
const OMNIBOX_PAD: f32 = 34.0;
/// How far a wheel notch over the tab strip moves it.
pub const STRIP_WHEEL: f32 = 96.0;

const DIALOG_W: f32 = 448.0;
const DIALOG_PAD: f32 = 20.0;
const DIALOG_LINE_H: f32 = 20.0;
/// Message lines shown; the rest is cut with "…".
const DIALOG_MAX_LINES: usize = 12;
const DIALOG_BUTTON: Size = Size::new(84.0, 32.0);
const DIALOG_FIELD_H: f32 = 30.0;

/// Bookmarks bar (below the toolbar, PLAN.md §10.3).
pub const BOOKMARKS_BAR_H: f32 = 28.0;
const BAR_ITEM_H: f32 = 24.0;
const BAR_ITEM_MAX_W: f32 = 160.0;
const BAR_ITEM_MIN_W: f32 = 96.0;
const BAR_ITEM_GAP: f32 = 4.0;
/// Text inset inside a bookmarks-bar item.
const BAR_ITEM_PAD: f32 = 8.0;
/// Side of a site's icon, and what it takes with the gap to the text.
const SITE_ICON: f32 = 16.0;
const SITE_ICON_STEP: f32 = 24.0;

/// What is under a chrome point.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Hit {
    #[default]
    None,
    Tab(usize),
    CloseTab(usize),
    /// The label of a group of tabs ([`ChromeLayout::groups`]).
    Group(usize),
    NewTab,
    /// The button that searches tabs.
    SearchTabs,
    Back,
    Forward,
    Reload,
    Omnibox,
    /// The icon in front of the address: site information.
    Site,
    /// The toolbar's menu.
    Menu,
    /// A window caption button (frameless window, PLAN.md §10.2).
    Caption(CaptionButton),
    /// Empty tab-strip space: moves the window (frameless window).
    Drag,
    /// A bookmarks-bar item.
    Bookmark(usize),
    /// The toolbar's downloads button.
    Downloads,
    /// The bookmark star at the omnibox's right end.
    Star,
    /// "Stop sharing" and "Share this tab instead" in a line of the sharing
    /// bar.
    ShareStop(usize),
    ShareSwitch(usize),
}

/// Geometry of every chrome element for a window width and tab count.
#[derive(Clone, Debug, PartialEq)]
pub struct ChromeLayout {
    pub width: f32,
    pub tabs: Vec<Rect>,
    /// See [`LayoutOptions::pinned`].
    pub pinned: usize,
    /// See [`LayoutOptions::groups`].
    pub groups: Vec<GroupRects>,
    /// The part of the strip tabs show in, and how far they can be scrolled
    /// out of it.
    pub strip: Rect,
    pub max_tab_scroll: f32,
    /// How far they are now.
    pub tab_scroll: f32,
    pub new_tab: Rect,
    /// The button that searches tabs, once they are narrow.
    pub search: Option<Rect>,
    pub back: Rect,
    pub forward: Rect,
    pub reload: Rect,
    pub omnibox: Rect,
    /// See [`LayoutOptions::offers`].
    pub offers: usize,
    /// Menu button at the right edge of the toolbar.
    pub menu: Rect,
    /// Downloads button left of the menu (once a download happened).
    pub downloads: Option<Rect>,
    /// The "Incognito" label left of the toolbar buttons (incognito
    /// windows only).
    pub incognito: Option<Rect>,
    /// Caption buttons at the right end of the tab strip (empty with the
    /// native frame).
    pub caption: CaptionLayout,
    /// Bookmarks-bar items (empty when the bar is hidden).
    pub bookmarks: Vec<Rect>,
    /// One line per share, below everything else.
    pub shares: Vec<ShareBar>,
    /// Total chrome height (CSS px): strip + toolbar (+ bookmarks bar, +
    /// sharing bar).
    pub height: f32,
    /// A small window: its title is where the tabs are, and the address
    /// (`omnibox`) is all there is below.
    pub small: bool,
}

/// Groups of tabs in the strip: where their tabs are, and how wide their
/// label's text is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GroupPlace {
    pub first: usize,
    pub count: usize,
    pub label_w: f32,
    /// Its tabs are not shown.
    pub folded: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GroupRects {
    /// What of the strip the label takes, in front of the first tab.
    pub slot: Rect,
    pub label: Rect,
    /// Where its last tab ends.
    pub end: f32,
}

const GROUP_LABEL_H: f32 = 20.0;
/// Left and right of the label, and of the text in it.
const GROUP_GAP: f32 = 4.0;
const GROUP_PAD: f32 = 8.0;
/// A group without a name has only its color.
const GROUP_BARE_W: f32 = 20.0;
/// The text of the label at most.
pub const GROUP_TEXT_MAX_W: f32 = 140.0;
/// The line under the tabs of a group.
const GROUP_LINE_H: f32 = 2.0;

impl GroupPlace {
    fn label_width(&self) -> f32 {
        match self.label_w {
            w if w > 0.0 => w.min(GROUP_TEXT_MAX_W).ceil() + 2.0 * GROUP_PAD,
            _ => GROUP_BARE_W,
        }
    }

    fn slot_width(&self) -> f32 {
        self.label_width() + 2.0 * GROUP_GAP
    }
}

/// What the label of a group says: how many tabs there are when none shows.
pub fn group_text(name: &str, folded: Option<usize>) -> String {
    match (name.trim(), folded) {
        (name, None) => name.to_owned(),
        ("", Some(n)) => n.to_string(),
        (name, Some(n)) => format!("{name} \u{00b7} {n}"),
    }
}

/// A line of the bar shown while a page sees the screen.
#[derive(Clone, Debug, PartialEq)]
pub struct ShareBar {
    pub rect: Rect,
    pub stop: Rect,
    pub switch: Rect,
}

/// Height of a line of the sharing bar.
const SHARE_BAR_H: f32 = 36.0;

/// The lines of `n` shares from `top` on.
fn share_bars(width: f32, top: f32, n: usize) -> Vec<ShareBar> {
    let line = |i: usize| {
        let y = top + i as f32 * SHARE_BAR_H;
        let stop = Rect::new(width - 12.0 - 112.0, y + 4.0, 112.0, 28.0);
        ShareBar {
            rect: Rect::new(0.0, y, width, SHARE_BAR_H),
            stop,
            switch: Rect::new(stop.x - 8.0 - 168.0, y + 4.0, 168.0, 28.0),
        }
    };
    (0..n).map(line).collect()
}

/// What besides the window width and tab count shapes the chrome.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LayoutOptions<'a> {
    /// `Some(n)`: the bookmarks bar is shown with `n` items (P4-Themes lays
    /// it out below the toolbar and grows `height`).
    pub bookmarks_bar: Option<usize>,
    /// Show the toolbar's downloads button.
    pub downloads: bool,
    /// An incognito window: the toolbar names it.
    pub incognito: bool,
    /// Lines of the sharing bar.
    pub shares: usize,
    /// How far the tabs are scrolled to the left (when they do not fit).
    pub tab_scroll: f32,
    /// Icons left of the bookmark star (offers to save something).
    pub offers: usize,
    /// A page's small window.
    pub small: bool,
    /// Tabs at the start that show their icon only.
    pub pinned: usize,
    /// Groups of tabs, in the order of the strip.
    pub groups: &'a [GroupPlace],
}

/// Width of the toolbar's "Incognito" label.
const INCOGNITO_W: f32 = 80.0;

/// One bookmarks-bar item.
#[derive(Clone, Debug, PartialEq)]
pub struct BarItem {
    pub title: String,
    pub url: Url,
}

impl ChromeLayout {
    pub fn new(width: f32, tab_count: usize, options: &LayoutOptions<'_>) -> ChromeLayout {
        if options.small {
            return ChromeLayout::small(width, options);
        }
        let (bookmarks, height) = match options.bookmarks_bar {
            Some(n) => (bar_slots(width, n), CHROME_H + BOOKMARKS_BAR_H),
            None => (Vec::new(), CHROME_H),
        };
        let caption = CaptionLayout::new(width, TAB_STRIP_H);
        let strip_end = width - caption.reserved_width();
        let pinned = options.pinned.min(tab_count);
        let hidden = options.groups.iter().filter(|g| g.folded);
        let hidden: usize = hidden.map(|g| g.count).sum();
        let labels: f32 = options.groups.iter().map(GroupPlace::slot_width).sum();
        // (All but the other tabs.)
        let pins = pinned as f32 * PINNED_TAB_W + labels;
        let others = (tab_count - pinned).saturating_sub(hidden) as f32;
        let mut avail = (strip_end - STRIP_LEFT - NEW_TAB_ROOM).max(0.0);
        let searches = (avail - pins) / others.max(1.0) < NARROW_TAB_W;
        if searches {
            avail = (avail - SEARCH_ROOM).max(0.0);
        }
        let tab_w = ((avail - pins) / others.max(1.0)).clamp(MIN_TAB_W, MAX_TAB_W);
        let all = pins + others * tab_w;
        let max_tab_scroll = (all - avail).max(0.0);
        let tab_scroll = options.tab_scroll.clamp(0.0, max_tab_scroll);
        let mut x = STRIP_LEFT - tab_scroll;
        let mut tabs = Vec::with_capacity(tab_count);
        let mut groups: Vec<GroupRects> = Vec::with_capacity(options.groups.len());
        let mut next = options.groups.iter().peekable();
        let mut folded = 0..0;
        for i in 0..tab_count {
            if let Some(g) = next.next_if(|g| g.first == i) {
                let slot = Rect::new(x, 6.0, g.slot_width(), 30.0);
                let y = slot.y + (slot.height - GROUP_LABEL_H) / 2.0;
                let label = Rect::new(x + GROUP_GAP, y, g.label_width(), GROUP_LABEL_H);
                x = slot.max_x();
                let shown = if g.folded { 0 } else { g.count };
                let end = x + shown as f32 * tab_w;
                groups.push(GroupRects { slot, label, end });
                if g.folded {
                    folded = i..i + g.count;
                }
            }
            let w = match i {
                i if i < pinned => PINNED_TAB_W,
                i if folded.contains(&i) => 0.0,
                _ => tab_w,
            };
            tabs.push(Rect::new(x, 6.0, w, 30.0));
            x += w;
        }
        let new_tab_x = STRIP_LEFT + all.min(avail) + 6.0;
        let y = TAB_STRIP_H + 6.0;
        let omnibox_x = 112.0;
        let menu = Rect::new((width - 40.0).max(omnibox_x + 40.0), y, 28.0, 28.0);
        let downloads = options
            .downloads
            .then(|| Rect::new(menu.x - 34.0, y, 28.0, 28.0));
        let incognito = options.incognito.then(|| {
            let right = downloads.unwrap_or(menu).x - 4.0;
            Rect::new(right - INCOGNITO_W, y, INCOGNITO_W, 28.0)
        });
        let omnibox_end = incognito.or(downloads).unwrap_or(menu).x;
        ChromeLayout {
            width,
            tabs,
            pinned,
            groups,
            tab_scroll,
            strip: Rect::new(STRIP_LEFT, 0.0, avail, TAB_STRIP_H),
            max_tab_scroll,
            new_tab: Rect::new(new_tab_x, 9.0, 24.0, 24.0),
            search: searches.then(|| Rect::new(new_tab_x + SEARCH_ROOM, 9.0, 24.0, 24.0)),
            back: Rect::new(8.0, y, 28.0, 28.0),
            forward: Rect::new(42.0, y, 28.0, 28.0),
            reload: Rect::new(76.0, y, 28.0, 28.0),
            omnibox: Rect::new(
                omnibox_x,
                TAB_STRIP_H + 5.0,
                (omnibox_end - omnibox_x - 8.0).max(40.0),
                30.0,
            ),
            offers: options.offers,
            menu,
            downloads,
            incognito,
            caption,
            bookmarks,
            shares: share_bars(width, height, options.shares),
            height: height + options.shares as f32 * SHARE_BAR_H,
            small: false,
        }
    }

    /// No tabs and no toolbar: a page has the whole screen.
    pub fn none(width: f32) -> ChromeLayout {
        ChromeLayout {
            strip: Rect::ZERO,
            omnibox: Rect::ZERO,
            caption: CaptionLayout::new(0.0, 0.0),
            shares: Vec::new(),
            height: 0.0,
            ..ChromeLayout::small(width, &LayoutOptions::default())
        }
    }

    fn small(width: f32, options: &LayoutOptions<'_>) -> ChromeLayout {
        let caption = CaptionLayout::new(width, TAB_STRIP_H);
        let title = (width - caption.reserved_width() - 12.0 - 8.0).max(0.0);
        // (The icon is in line with the title.)
        let omnibox = Rect::new(4.0, TAB_STRIP_H + 1.0, (width - 8.0).max(40.0), 30.0);
        ChromeLayout {
            width,
            tabs: Vec::new(),
            pinned: 0,
            groups: Vec::new(),
            tab_scroll: 0.0,
            strip: Rect::new(12.0, 0.0, title, TAB_STRIP_H),
            max_tab_scroll: 0.0,
            new_tab: Rect::ZERO,
            search: None,
            back: Rect::ZERO,
            forward: Rect::ZERO,
            reload: Rect::ZERO,
            omnibox,
            offers: options.offers,
            menu: Rect::ZERO,
            downloads: None,
            incognito: None,
            caption,
            bookmarks: Vec::new(),
            shares: share_bars(width, SMALL_CHROME_H, options.shares),
            height: SMALL_CHROME_H + options.shares as f32 * SHARE_BAR_H,
            small: true,
        }
    }

    /// Whether the bookmarks bar is shown (its row is part of `height`).
    pub fn has_bookmarks_bar(&self) -> bool {
        !self.small && self.height - self.shares.len() as f32 * SHARE_BAR_H > CHROME_H
    }

    /// The close button of a tab (hidden on narrow inactive tabs).
    pub fn close_button(tab: Rect) -> Rect {
        Rect::new(tab.max_x() - 26.0, tab.y + 7.0, 16.0, 16.0)
    }

    fn shows_close(&self, idx: usize, active: usize) -> bool {
        idx >= self.pinned && (idx == active || self.tabs[idx].width >= 72.0)
    }

    /// Hit-test a window point (CSS px).
    pub fn hit(&self, p: Point, active: usize) -> Hit {
        if let Some(button) = self.caption.hit(p) {
            return Hit::Caption(button);
        }
        for (i, bar) in self.shares.iter().enumerate() {
            if bar.stop.contains(p) {
                return Hit::ShareStop(i);
            }
            if bar.switch.contains(p) {
                return Hit::ShareSwitch(i);
            }
        }
        if self.small {
            return match p.y {
                _ if self.site_icon().contains(p) => Hit::Site,
                y if (0.0..TAB_STRIP_H).contains(&y) => Hit::Drag,
                _ => Hit::None,
            };
        }
        for (i, tab) in self.tabs.iter().enumerate() {
            if tab.contains(p) && self.strip.contains(p) {
                let close = ChromeLayout::close_button(*tab);
                return if self.shows_close(i, active) && close.contains(p) {
                    Hit::CloseTab(i)
                } else {
                    Hit::Tab(i)
                };
            }
        }
        if self.strip.contains(p)
            && let Some(i) = self.groups.iter().position(|g| g.slot.contains(p))
        {
            return Hit::Group(i);
        }
        let buttons = [
            (self.new_tab, Hit::NewTab),
            (self.back, Hit::Back),
            (self.forward, Hit::Forward),
            (self.reload, Hit::Reload),
            (self.star(), Hit::Star),
            (self.site_icon(), Hit::Site),
            (self.omnibox, Hit::Omnibox),
            (self.menu, Hit::Menu),
        ];
        if let Some((_, hit)) = buttons.into_iter().find(|(r, _)| r.contains(p)) {
            return hit;
        }
        if self.search.is_some_and(|r| r.contains(p)) {
            return Hit::SearchTabs;
        }
        if self.downloads.is_some_and(|r| r.contains(p)) {
            return Hit::Downloads;
        }
        if let Some(i) = self.bookmarks.iter().position(|r| r.contains(p)) {
            return Hit::Bookmark(i);
        }
        if p.y >= 0.0 && p.y < TAB_STRIP_H {
            return Hit::Drag;
        }
        Hit::None
    }

    /// How far to scroll the strip so that tab `idx` is all in it, with a part
    /// of the next tab on either side.
    pub fn scroll_to_tab(&self, idx: usize) -> f32 {
        let Some(tab) = self.tabs.get(idx) else {
            return 0.0;
        };
        self.scroll_to(*tab)
    }

    /// The same for anything in the strip that is at `tab` now.
    pub fn scroll_to(&self, tab: Rect) -> f32 {
        let now = self.tab_scroll;
        let peek = (tab.width / 2.0).min(((self.strip.width - tab.width) / 2.0).max(0.0));
        let from = STRIP_LEFT - now;
        let (start, end) = (tab.x - from, tab.max_x() - from);
        now.min(start - peek)
            .max(end + peek - self.strip.width)
            .clamp(0.0, self.max_tab_scroll)
    }

    /// The button in front of the address.
    pub fn site_icon(&self) -> Rect {
        let o = self.omnibox;
        Rect::new(o.x + 5.0, o.y + 3.0, 24.0, 24.0)
    }

    /// Text area inside the omnibox (left of the star).
    pub fn omnibox_text_rect(&self) -> Rect {
        let o = self.omnibox;
        Rect::new(
            o.x + OMNIBOX_PAD,
            o.y,
            (self.offer(self.offers).x - 4.0 - o.x - OMNIBOX_PAD).max(1.0),
            o.height,
        )
    }

    /// The `n`th icon left of the star (0: the star).
    pub fn offer(&self, n: usize) -> Rect {
        let star = self.star();
        let step = n as f32 * (star.width + 2.0);
        Rect::new(star.x - step, star.y, star.width, star.height)
    }

    /// The bookmark star button at the omnibox's right end.
    pub fn star(&self) -> Rect {
        let o = self.omnibox;
        Rect::new(o.max_x() - 28.0, o.y + 3.0, 24.0, 24.0)
    }
}

/// Bookmarks-bar items: `n` equal slots of at most [`BAR_ITEM_MAX_W`]
/// (shrinking to [`BAR_ITEM_MIN_W`] when many), left to right; slots that
/// do not fit the window are left out (overflow hidden).
fn bar_slots(width: f32, n: usize) -> Vec<Rect> {
    if n == 0 {
        return Vec::new();
    }
    let avail = (width - 2.0 * STRIP_LEFT).max(0.0);
    let w =
        ((avail + BAR_ITEM_GAP) / n as f32 - BAR_ITEM_GAP).clamp(BAR_ITEM_MIN_W, BAR_ITEM_MAX_W);
    let y = CHROME_H + (BOOKMARKS_BAR_H - BAR_ITEM_H) / 2.0;
    (0..n)
        .map(|i| Rect::new(STRIP_LEFT + i as f32 * (w + BAR_ITEM_GAP), y, w, BAR_ITEM_H))
        .take_while(|r| r.max_x() <= width - STRIP_LEFT)
        .collect()
}

/// Chrome fonts, created once.
#[derive(Clone, Debug)]
pub struct Fonts {
    pub tab: FontDescriptor,
    pub omnibox: FontDescriptor,
    pub icon: FontDescriptor,
    pub small: FontDescriptor,
    /// Dialog headings.
    pub bold: FontDescriptor,
}

impl Default for Fonts {
    fn default() -> Fonts {
        Fonts {
            tab: ui_font(12.0, FontWeight::NORMAL),
            omnibox: ui_font(14.0, FontWeight::NORMAL),
            icon: ui_font(18.0, FontWeight::NORMAL),
            small: ui_font(12.0, FontWeight::NORMAL),
            bold: ui_font(14.0, FontWeight::BOLD),
        }
    }
}

/// The chrome's UI font (system UI, sans-serif) at `size` px.
pub(crate) fn ui_font(size: f32, weight: FontWeight) -> FontDescriptor {
    FontDescriptor {
        families: Arc::from([FontFamily::SystemUi, FontFamily::SansSerif]),
        size,
        weight,
        style: FontStyle::Normal,
        scope: lumen_common::text::FontScope::NONE,
        script: Default::default(),
        settings: None,
        spaced: false,
    }
}

/// What stands for a page: its icon, or a sign for its kind.
#[derive(Clone, Copy)]
pub enum Mark<'a> {
    Icon(&'a ImageRef),
    /// A site without an icon.
    Site,
    /// One of the browser's own pages, or a file.
    Page,
}

impl<'a> Mark<'a> {
    pub fn of(url: &Url, icon: Option<&'a ImageRef>) -> Mark<'a> {
        match icon {
            Some(icon) => Mark::Icon(icon),
            None if matches!(url.scheme(), "http" | "https") => Mark::Site,
            None => Mark::Page,
        }
    }
}

impl std::fmt::Debug for Mark<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Mark::Icon(_) => "Icon",
            Mark::Site => "Site",
            Mark::Page => "Page",
        })
    }
}

/// `mark` with its middle at `c`; `color`: of the signs.
fn push_mark(list: &mut DisplayList, c: Point, mark: Mark<'_>, color: Color) {
    match mark {
        Mark::Icon(icon) => list.push(DisplayItem::Image {
            rect: Rect::new(
                c.x - SITE_ICON / 2.0,
                c.y - SITE_ICON / 2.0,
                SITE_ICON,
                SITE_ICON,
            ),
            image: icon.clone(),
            fit: ObjectFit::Contain,
            position: (
                LengthPercentage::Percent(0.5),
                LengthPercentage::Percent(0.5),
            ),
            opacity: 1.0,
        }),
        Mark::Page => push_connection(list, c, Connection::Browser, color),
        Mark::Site => {
            // A globe.
            let ring = Rect::new(c.x - 6.5, c.y - 6.5, 13.0, 13.0);
            push_outline(list, ring, 1.2, 6.5, color);
            let meridian = Rect::new(c.x - 3.0, c.y - 6.5, 6.0, 13.0);
            push_outline(list, meridian, 1.0, 3.0, color);
            list.push(DisplayItem::Rect {
                rect: Rect::new(c.x - 6.0, c.y - 0.5, 12.0, 1.0),
                color,
                radii: CornerRadii::ZERO,
            });
        }
    }
}

/// One tab as the strip shows it.
#[derive(Clone, Copy, Debug)]
pub struct TabView<'a> {
    pub title: &'a str,
    /// The icon in front of the title.
    pub icon: Mark<'a>,
    pub loading: bool,
    /// The tab is playing audio: a speaker shows before the title.
    pub audible: bool,
    /// ... crossed out: it is muted.
    pub muted: bool,
    /// The tab uses a camera or microphone: a red dot shows there instead.
    pub capturing: bool,
    /// A page sees the screen, or this tab: a small red screen shows there.
    pub sharing: bool,
}

/// One group as the strip shows it.
#[derive(Clone, Debug)]
pub struct GroupView {
    /// [`group_text`]
    pub text: String,
    /// Its place in `Theme::groups`.
    pub color: usize,
    pub folded: bool,
}

/// Everything the chrome shows.
#[derive(Debug)]
pub struct ChromeView<'a> {
    pub tabs: Vec<TabView<'a>>,
    pub groups: Vec<GroupView>,
    /// What of the strip has the keyboard: a tab or a group.
    pub strip_focus: Option<Hit>,
    pub active: usize,
    pub can_back: bool,
    pub can_forward: bool,
    pub loading: bool,
    pub omnibox: &'a Omnibox,
    /// Shown in the omnibox while it is not being edited.
    pub url_text: &'a str,
    /// How that page got here.
    pub connection: Connection,
    pub hover: Hit,
    pub theme: &'a Theme,
    /// Caption buttons' hover/pressed/maximized/active state.
    pub caption: CaptionState,
    /// Bookmarks-bar items, laid out in `ChromeLayout::bookmarks`.
    pub bookmarks: &'a [BarItem],
    /// Their icons.
    pub bookmark_icons: &'a [Option<ImageRef>],
    /// Active downloads' overall progress for the button's ring: `None`
    /// idle, `Some(None)` unknown size, `Some(Some(fraction))`.
    pub download_progress: Option<Option<f32>>,
    /// The downloads bubble is open (the button looks pressed).
    pub downloads_open: bool,
    /// So does the button of the open tab search.
    pub searching: bool,
    /// The omnibox star: `Some(bookmarked)` for pages that can be
    /// bookmarked, `None` hides it.
    pub bookmarked: Option<bool>,
    /// The lines of the sharing bar and whether each offers this tab
    /// instead.
    pub shares: Vec<(String, bool)>,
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

/// Build the chrome display list (window CSS px, size `layout.width × layout.height`).
pub fn build_chrome(
    layout: &ChromeLayout,
    view: &ChromeView<'_>,
    text: &dyn TextSystem,
    fonts: &Fonts,
) -> DisplayList {
    let theme = view.theme;
    let background = if view.caption.active {
        theme.frame
    } else {
        theme.frame_inactive
    };
    let mut list = DisplayList::new(Size::new(layout.width, layout.height), background);
    if layout.small {
        draw_small(&mut list, layout, view, text, fonts);
        draw_shares(&mut list, layout, view, text, fonts);
        frame::draw_caption(&mut list, &layout.caption, &view.caption, theme);
        return list;
    }
    draw_tabs(&mut list, layout, view, text, fonts);
    draw_bookmarks(&mut list, layout, view, text, fonts);
    draw_toolbar(&mut list, layout, view, text, fonts);
    draw_shares(&mut list, layout, view, text, fonts);
    frame::draw_caption(&mut list, &layout.caption, &view.caption, theme);
    list
}

/// A small window's title and address.
fn draw_small(
    list: &mut DisplayList,
    layout: &ChromeLayout,
    view: &ChromeView<'_>,
    text: &dyn TextSystem,
    fonts: &Fonts,
) {
    let theme = view.theme;
    let title = view.tabs.get(view.active).map_or("", |t| t.title);
    let shaped = ellipsize(text, title, &fonts.tab, layout.strip.width);
    if shaped.width <= layout.strip.width {
        let color = match view.caption.active {
            true => theme.tab_text,
            false => theme.tab_text_inactive,
        };
        push_shaped(
            list,
            &shaped,
            &fonts.tab,
            layout.strip.x,
            layout.strip,
            color,
        );
    }
    list.push(DisplayItem::Rect {
        rect: Rect::new(0.0, TAB_STRIP_H, layout.width, SMALL_TOOLBAR_H),
        color: theme.toolbar,
        radii: CornerRadii::ZERO,
    });
    list.push(DisplayItem::Rect {
        rect: Rect::new(0.0, SMALL_CHROME_H - 1.0, layout.width, 1.0),
        color: theme.toolbar_line,
        radii: CornerRadii::ZERO,
    });
    let site = layout.site_icon();
    if view.hover == Hit::Site {
        list.push(DisplayItem::Rect {
            rect: site,
            color: theme.button_hover,
            radii: CornerRadii::uniform(12.0),
        });
    }
    push_connection(list, center(site), view.connection, theme.icon);
    let start = site.max_x() + 4.0;
    let mut area = Rect::new(
        start,
        site.y,
        (layout.width - start - 12.0).max(1.0),
        site.height,
    );
    list.push(DisplayItem::PushClip {
        rect: area,
        radii: CornerRadii::ZERO,
    });
    if view.connection == Connection::NotSecure {
        let w = push_text(
            list,
            text,
            "Not secure",
            &fonts.small,
            area.x,
            area,
            theme.omnibox_text,
        );
        let taken = (w + 12.0).min(area.width - 1.0);
        area = Rect::new(area.x + taken, area.y, area.width - taken, area.height);
    }
    // The end of a long name says whose it is: that stays in sight.
    let shaped = text.shape(view.url_text, &fonts.tab);
    let hidden = (shaped.width - area.width).max(0.0);
    list.push(DisplayItem::PushClip {
        rect: area,
        radii: CornerRadii::ZERO,
    });
    push_shaped(
        list,
        &shaped,
        &fonts.tab,
        area.x - hidden,
        area,
        theme.omnibox_text,
    );
    list.push(DisplayItem::PopClip);
    list.push(DisplayItem::PopClip);
}

/// Who sees what, with the button that ends it.
fn draw_shares(
    list: &mut DisplayList,
    layout: &ChromeLayout,
    view: &ChromeView<'_>,
    text: &dyn TextSystem,
    fonts: &Fonts,
) {
    let theme = view.theme;
    for (i, (bar, (line, switch))) in layout.shares.iter().zip(&view.shares).enumerate() {
        list.push(DisplayItem::Rect {
            rect: bar.rect,
            color: theme.toolbar,
            radii: CornerRadii::ZERO,
        });
        list.push(DisplayItem::Rect {
            rect: Rect::new(0.0, bar.rect.max_y() - 1.0, bar.rect.width, 1.0),
            color: theme.toolbar_line,
            radii: CornerRadii::ZERO,
        });
        list.push(DisplayItem::Rect {
            rect: Rect::new(16.0, bar.rect.y + 13.0, 10.0, 10.0),
            color: theme.capture,
            radii: CornerRadii::uniform(5.0),
        });
        let end = if *switch { bar.switch.x } else { bar.stop.x };
        let room = Rect::new(36.0, bar.rect.y, (end - 16.0 - 36.0).max(0.0), SHARE_BAR_H);
        let shaped = ellipsize(text, line, &fonts.omnibox, room.width);
        if shaped.width <= room.width {
            push_shaped(
                list,
                &shaped,
                &fonts.omnibox,
                room.x,
                room,
                theme.bookmark_text,
            );
        }
        if *switch {
            if view.hover == Hit::ShareSwitch(i) {
                list.push(DisplayItem::Rect {
                    rect: bar.switch,
                    color: theme.button_hover,
                    radii: CornerRadii::uniform(4.0),
                });
            }
            list.push(DisplayItem::Border {
                rect: bar.switch,
                widths: Edges::all(1.0),
                colors: Edges::all(theme.toolbar_line),
                styles: Edges::all(BorderStyle::Solid),
                radii: CornerRadii::uniform(4.0),
            });
            let label = "Share this tab instead";
            push_centered(
                list,
                text,
                label,
                &fonts.omnibox,
                bar.switch,
                theme.bookmark_text,
            );
        }
        list.push(DisplayItem::Rect {
            rect: bar.stop,
            color: theme.accent,
            radii: CornerRadii::uniform(4.0),
        });
        push_centered(
            list,
            text,
            "Stop sharing",
            &fonts.omnibox,
            bar.stop,
            theme.highlight_text,
        );
    }
}

/// The bookmarks bar below the toolbar (toolbar background, items with
/// ellipsized titles, hover background). Nothing when it is hidden.
fn draw_bookmarks(
    list: &mut DisplayList,
    layout: &ChromeLayout,
    view: &ChromeView<'_>,
    text: &dyn TextSystem,
    fonts: &Fonts,
) {
    if !layout.has_bookmarks_bar() {
        return;
    }
    let theme = view.theme;
    list.push(DisplayItem::Rect {
        rect: Rect::new(0.0, CHROME_H, layout.width, BOOKMARKS_BAR_H),
        color: theme.toolbar,
        radii: CornerRadii::ZERO,
    });
    for (i, (rect, item)) in layout.bookmarks.iter().zip(view.bookmarks).enumerate() {
        if view.hover == Hit::Bookmark(i) {
            list.push(DisplayItem::Rect {
                rect: *rect,
                color: theme.button_hover,
                radii: CornerRadii::uniform(4.0),
            });
        }
        let label = if item.title.trim().is_empty() {
            item.url.as_str()
        } else {
            item.title.as_str()
        };
        let icon = view.bookmark_icons.get(i).and_then(Option::as_ref);
        let middle = Point::new(
            rect.x + BAR_ITEM_PAD + SITE_ICON / 2.0,
            rect.y + rect.height / 2.0,
        );
        push_mark(list, middle, Mark::of(&item.url, icon), theme.icon);
        let inner = Rect::new(
            rect.x + BAR_ITEM_PAD + SITE_ICON_STEP,
            rect.y,
            (rect.width - 2.0 * BAR_ITEM_PAD - SITE_ICON_STEP).max(0.0),
            rect.height,
        );
        let shaped = ellipsize(text, label, &fonts.tab, inner.width);
        list.push(DisplayItem::PushClip {
            rect: inner,
            radii: CornerRadii::ZERO,
        });
        push_shaped(
            list,
            &shaped,
            &fonts.tab,
            inner.x,
            inner,
            theme.bookmark_text,
        );
        list.push(DisplayItem::PopClip);
    }
}

fn draw_tabs(
    list: &mut DisplayList,
    layout: &ChromeLayout,
    view: &ChromeView<'_>,
    text: &dyn TextSystem,
    fonts: &Fonts,
) {
    let theme = view.theme;
    list.push(DisplayItem::PushClip {
        rect: layout.strip,
        radii: CornerRadii::ZERO,
    });
    for (i, (tab, rect)) in view.tabs.iter().zip(&layout.tabs).enumerate() {
        if rect.max_x() <= layout.strip.x || rect.x >= layout.strip.max_x() {
            continue;
        }
        let active = i == view.active;
        if active {
            list.push(DisplayItem::Rect {
                rect: *rect,
                color: theme.tab_active,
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
                color: theme.tab_hover,
                radii: CornerRadii::uniform(8.0),
            });
        }
        // Separator between two inactive tabs.
        let next_active = i + 1 == view.active;
        let label_next = || {
            let end = rect.max_x();
            layout.groups.iter().any(|g| (g.slot.x - end).abs() < 0.5)
        };
        if !active && !next_active && i + 1 < view.tabs.len() && !label_next() {
            let sep = Rect::new(rect.max_x() - 0.5, rect.y + 8.0, 1.0, 16.0);
            list.push(DisplayItem::Rect {
                rect: sep,
                color: theme.tab_separator,
                radii: CornerRadii::ZERO,
            });
        }
        let mut title_x = rect.x + 10.0 + SITE_ICON_STEP;
        if tab.loading {
            let ring = Rect::new(rect.x + 11.0, rect.y + 8.0, 14.0, 14.0);
            list.push(DisplayItem::Border {
                rect: ring,
                widths: Edges::all(2.0),
                colors: Edges::new(
                    theme.accent,
                    theme.accent,
                    theme.spinner_track,
                    theme.spinner_track,
                ),
                styles: Edges::all(BorderStyle::Solid),
                radii: CornerRadii::uniform(7.0),
            });
        }
        let fg = if active {
            theme.tab_text
        } else {
            theme.tab_text_inactive
        };
        // (A pinned tab has room for one sign.)
        let sound = (tab.muted || tab.audible) && !tab.loading;
        let instead = i < layout.pinned && (tab.capturing || tab.sharing || sound);
        if instead {
            title_x = rect.x + 12.0;
        } else if !tab.loading {
            let middle = Point::new(rect.x + 10.0 + SITE_ICON / 2.0, rect.y + rect.height / 2.0);
            push_mark(list, middle, tab.icon, fg);
        }
        if tab.capturing {
            list.push(DisplayItem::Rect {
                rect: Rect::new(title_x, rect.y + 10.0, 10.0, 10.0),
                color: theme.capture,
                radii: CornerRadii::uniform(5.0),
            });
            title_x += 18.0;
        } else if tab.sharing {
            list.push(DisplayItem::Border {
                rect: Rect::new(title_x, rect.y + 10.0, 14.0, 10.0),
                widths: Edges::all(2.0),
                colors: Edges::all(theme.capture),
                styles: Edges::all(BorderStyle::Solid),
                radii: CornerRadii::uniform(2.0),
            });
            title_x += 22.0;
        } else if sound {
            list.push(DisplayItem::Icon {
                rect: Rect::new(title_x, rect.y + 9.0, 12.0, 12.0),
                icon: if tab.muted {
                    Icon::SpeakerOff
                } else {
                    Icon::Speaker
                },
                color: fg,
            });
            title_x += 20.0;
        }
        if i < layout.pinned {
            continue;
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
            push_text(list, text, tab.title, &fonts.tab, title_x, *rect, fg);
            list.push(DisplayItem::PopClip);
        }
        if shows_close {
            if view.hover == Hit::CloseTab(i) {
                list.push(DisplayItem::Rect {
                    rect: close,
                    color: theme.button_hover,
                    radii: CornerRadii::uniform(8.0),
                });
            }
            list.push(DisplayItem::Icon {
                rect: Rect::new(close.x + 4.0, close.y + 4.0, 8.0, 8.0),
                icon: Icon::Close,
                color: fg,
            });
        }
    }
    draw_groups(list, layout, view, text, fonts);
    list.push(DisplayItem::PopClip);
    if view.hover == Hit::NewTab {
        list.push(DisplayItem::Rect {
            rect: layout.new_tab,
            color: theme.tab_hover,
            radii: CornerRadii::uniform(12.0),
        });
    }
    push_centered(list, text, "+", &fonts.icon, layout.new_tab, theme.icon);
    if let Some(button) = layout.search {
        if view.hover == Hit::SearchTabs || view.searching {
            list.push(DisplayItem::Rect {
                rect: button,
                color: theme.tab_hover,
                radii: CornerRadii::uniform(12.0),
            });
        }
        let c = center(button);
        list.push(DisplayItem::Icon {
            rect: Rect::new(c.x - 5.0, c.y - 5.0, 10.0, 10.0),
            icon: Icon::ChevronDown,
            color: theme.icon,
        });
    }
}

/// The labels of the groups and the lines under their tabs, and what of the
/// strip has the keyboard.
fn draw_groups(
    list: &mut DisplayList,
    layout: &ChromeLayout,
    view: &ChromeView<'_>,
    text: &dyn TextSystem,
    fonts: &Fonts,
) {
    let theme = view.theme;
    let radius = 6.0;
    for (i, (at, group)) in layout.groups.iter().zip(&view.groups).enumerate() {
        if at.end <= layout.strip.x || at.slot.x >= layout.strip.max_x() {
            continue;
        }
        let color = theme.groups[group.color % theme.groups.len()];
        if view.hover == Hit::Group(i) {
            list.push(DisplayItem::Rect {
                rect: Rect::new(
                    at.label.x - 2.0,
                    at.label.y - 2.0,
                    at.label.width + 4.0,
                    at.label.height + 4.0,
                ),
                color: theme.tab_hover,
                radii: CornerRadii::uniform(radius + 2.0),
            });
        }
        list.push(DisplayItem::Rect {
            rect: at.label,
            color,
            radii: CornerRadii::uniform(radius),
        });
        if !group.text.is_empty() {
            let room = at.label.width - 2.0 * GROUP_PAD;
            let shaped = ellipsize(text, &group.text, &fonts.tab, room + 1.0);
            let x = at.label.x + GROUP_PAD;
            push_shaped(list, &shaped, &fonts.tab, x, at.label, theme.group_text);
        }
        if !group.folded {
            let bottom = at.slot.max_y();
            list.push(DisplayItem::Rect {
                rect: Rect::new(
                    at.label.x,
                    bottom - GROUP_LINE_H,
                    at.end - at.label.x,
                    GROUP_LINE_H,
                ),
                color,
                radii: CornerRadii::ZERO,
            });
        }
    }
    let focus = match view.strip_focus {
        Some(Hit::Group(i)) => layout.groups.get(i).map(|g| {
            let l = g.label;
            Rect::new(l.x - 3.0, l.y - 3.0, l.width + 6.0, l.height + 6.0)
        }),
        Some(Hit::Tab(i)) => layout.tabs.get(i).copied(),
        _ => None,
    };
    if let Some(rect) = focus {
        push_outline(list, rect, 2.0, 8.0, theme.accent);
    }
}

fn draw_toolbar(
    list: &mut DisplayList,
    layout: &ChromeLayout,
    view: &ChromeView<'_>,
    text: &dyn TextSystem,
    fonts: &Fonts,
) {
    let theme = view.theme;
    let w = layout.width;
    list.push(DisplayItem::Rect {
        rect: Rect::new(0.0, TAB_STRIP_H, w, TOOLBAR_H),
        color: theme.toolbar,
        radii: CornerRadii::ZERO,
    });
    // Bottom line of the chrome (below the bookmarks bar when shown).
    list.push(DisplayItem::Rect {
        rect: Rect::new(0.0, layout.height - 1.0, w, 1.0),
        color: theme.toolbar_line,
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
                color: theme.button_hover,
                radii: CornerRadii::uniform(14.0),
            });
        }
        push_centered(
            list,
            text,
            glyph,
            &fonts.icon,
            rect,
            if enabled {
                theme.icon
            } else {
                theme.icon_disabled
            },
        );
    }
    if view.hover == Hit::Menu {
        list.push(DisplayItem::Rect {
            rect: layout.menu,
            color: theme.button_hover,
            radii: CornerRadii::uniform(14.0),
        });
    }
    let c = center(layout.menu);
    for y in [-5.5, -1.5, 2.5] {
        list.push(DisplayItem::Rect {
            rect: Rect::new(c.x - 1.5, c.y + y, 3.0, 3.0),
            color: theme.icon,
            radii: CornerRadii::uniform(1.5),
        });
    }
    if let Some(button) = layout.downloads {
        draw_downloads_button(list, button, view);
    }
    if let Some(label) = layout.incognito {
        // Quiet text, no badge: the dark frame already says it.
        push_centered(
            list,
            text,
            "Incognito",
            &fonts.small,
            label,
            theme.tab_text_inactive,
        );
    }

    // Omnibox.
    let o = layout.omnibox;
    let focused = view.omnibox.is_focused();
    let bg = if focused {
        theme.omnibox_focused
    } else if view.hover == Hit::Omnibox {
        theme.omnibox_hover
    } else {
        theme.omnibox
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
            colors: Edges::all(theme.accent),
            styles: Edges::all(BorderStyle::Solid),
            radii: CornerRadii::uniform(15.0),
        });
    }
    let mut area = layout.omnibox_text_rect();
    let site = layout.site_icon();
    let typing = focused || view.url_text.is_empty();
    if view.hover == Hit::Site && !typing {
        list.push(DisplayItem::Rect {
            rect: site,
            color: theme.button_hover,
            radii: CornerRadii::uniform(12.0),
        });
    }
    if typing {
        push_magnifier(list, center(site), theme.icon);
    } else {
        push_connection(list, center(site), view.connection, theme.icon);
        if view.connection == Connection::NotSecure {
            // In words, as nobody looks at an icon.
            let w = push_text(
                list,
                text,
                "Not secure",
                &fonts.small,
                area.x,
                area,
                theme.omnibox_text,
            );
            let taken = (w + 10.0).min(area.width - 1.0);
            area = Rect::new(area.x + taken, area.y, area.width - taken, area.height);
        }
    }
    list.push(DisplayItem::PushClip {
        rect: area,
        radii: CornerRadii::ZERO,
    });
    if focused {
        draw_field_text(
            list,
            text,
            view.omnibox,
            area,
            &fonts.omnibox,
            true,
            theme.omnibox_text,
            theme,
        );
    } else if view.url_text.is_empty() {
        push_text(
            list,
            text,
            "Search or type a URL",
            &fonts.omnibox,
            area.x,
            area,
            theme.omnibox_placeholder,
        );
    } else {
        push_text(
            list,
            text,
            view.url_text,
            &fonts.omnibox,
            area.x,
            area,
            theme.omnibox_text,
        );
    }
    list.push(DisplayItem::PopClip);
    if let Some(bookmarked) = view.bookmarked {
        let star = layout.star();
        if view.hover == Hit::Star {
            list.push(DisplayItem::Rect {
                rect: star,
                color: theme.button_hover,
                radii: CornerRadii::uniform(12.0),
            });
        }
        let c = Point::new(star.x + star.width / 2.0, star.y + star.height / 2.0);
        if bookmarked {
            push_star(list, c, 8.0, theme.accent);
        } else {
            // An outline: the star in the icon color with a smaller one in
            // the omnibox background on top.
            push_star(list, c, 8.0, theme.icon);
            push_star(list, Point::new(c.x, c.y + 0.6), 5.6, bg);
        }
    }
}

fn center(r: Rect) -> Point {
    Point::new(r.x + r.width / 2.0, r.y + r.height / 2.0)
}

fn push_outline(list: &mut DisplayList, rect: Rect, width: f32, radius: f32, color: Color) {
    list.push(DisplayItem::Border {
        rect,
        widths: Edges::all(width),
        colors: Edges::all(color),
        styles: Edges::all(BorderStyle::Solid),
        radii: CornerRadii::uniform(radius),
    });
}

/// A magnifying glass centred on `c`: what is typed here is searched for.
fn push_magnifier(list: &mut DisplayList, c: Point, color: Color) {
    let ring = Rect::new(c.x - 6.0, c.y - 6.0, 10.0, 10.0);
    push_outline(list, ring, 1.5, 5.0, color);
    let points = [(1.9, 3.0), (3.0, 1.9), (6.6, 5.5), (5.5, 6.6)];
    list.push(DisplayItem::PushClipPolygon {
        points: points.map(|(x, y)| Point::new(c.x + x, c.y + y)).into(),
    });
    list.push(DisplayItem::Rect {
        rect: Rect::new(c.x, c.y, 7.0, 7.0),
        color,
        radii: CornerRadii::ZERO,
    });
    list.push(DisplayItem::PopClip);
}

/// How the page got here, centred on `c`: a padlock, an "i" in a circle, or
/// a sheet for what never left this computer.
fn push_connection(list: &mut DisplayList, c: Point, connection: Connection, color: Color) {
    let mut fill = |x: f32, y: f32, w: f32, h: f32, radius: f32| {
        list.push(DisplayItem::Rect {
            rect: Rect::new(c.x + x, c.y + y, w, h),
            color,
            radii: CornerRadii::uniform(radius),
        });
    };
    match connection {
        Connection::Secure => {
            fill(-5.0, -1.0, 10.0, 7.0, 1.5);
            push_outline(
                list,
                Rect::new(c.x - 3.5, c.y - 6.0, 7.0, 9.0),
                1.5,
                3.5,
                color,
            );
        }
        Connection::NotSecure => {
            fill(-0.75, -3.5, 1.5, 1.5, 0.75);
            fill(-0.75, -0.5, 1.5, 4.0, 0.0);
            push_outline(
                list,
                Rect::new(c.x - 7.0, c.y - 7.0, 14.0, 14.0),
                1.5,
                7.0,
                color,
            );
        }
        Connection::File | Connection::Browser | Connection::Failed => {
            fill(-2.5, -2.5, 5.0, 1.0, 0.0);
            fill(-2.5, 0.5, 5.0, 1.0, 0.0);
            push_outline(
                list,
                Rect::new(c.x - 5.0, c.y - 6.5, 10.0, 13.0),
                1.5,
                2.0,
                color,
            );
        }
    }
}

/// A filled five-pointed star of outer radius `r` centred on `c`.
fn push_star(list: &mut DisplayList, c: Point, r: f32, color: Color) {
    let inner = r * 0.45;
    let points: Arc<[Point]> = (0..10)
        .map(|i| {
            let a = std::f32::consts::PI * (i as f32 / 5.0 - 0.5);
            let radius = if i % 2 == 0 { r } else { inner };
            Point::new(c.x + radius * a.cos(), c.y + radius * a.sin())
        })
        .collect();
    list.push(DisplayItem::PushClipPolygon { points });
    list.push(DisplayItem::Rect {
        rect: Rect::new(c.x - r, c.y - r, 2.0 * r, 2.0 * r),
        color,
        radii: CornerRadii::ZERO,
    });
    list.push(DisplayItem::PopClip);
}

/// Caret/selection and text (`fg`) of an edited single-line field, clipped
/// by the caller to `area`; scrolled horizontally so the caret stays
/// visible.
#[expect(clippy::too_many_arguments, reason = "plain drawing helper")]
pub(crate) fn draw_field_text(
    list: &mut DisplayList,
    text: &dyn TextSystem,
    field: &Omnibox,
    area: Rect,
    font: &FontDescriptor,
    show_caret: bool,
    fg: Color,
    theme: &Theme,
) {
    let shaped = text.shape(field.text(), font);
    let shift = omnibox_shift(&shaped, field.caret(), area.width);
    let x0 = area.x - shift;
    let sel = field.selection();
    let (ascent, descent) = (shaped.metrics.ascent, shaped.metrics.descent);
    let line_h = (ascent + descent).max(font.size);
    let line_y = (area.y + (area.height - line_h) / 2.0).round();
    if sel.is_empty() {
        if show_caret {
            let cx = (x0 + omnibox::x_of_offset(&shaped, field.caret())).round();
            list.push(DisplayItem::Rect {
                rect: Rect::new(cx, line_y, 1.0, line_h),
                color: fg,
                radii: CornerRadii::ZERO,
            });
        }
    } else {
        let sx = x0 + omnibox::x_of_offset(&shaped, sel.start);
        let ex = x0 + omnibox::x_of_offset(&shaped, sel.end);
        list.push(DisplayItem::Rect {
            rect: Rect::new(sx, line_y, ex - sx, line_h),
            color: theme.selection,
            radii: CornerRadii::ZERO,
        });
    }
    push_shaped(list, &shaped, font, x0, area, fg);
}

/// Part of a dialog card under a point.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DialogHit {
    #[default]
    None,
    /// Inside the card but on nothing interactive.
    Card,
    Ok,
    Cancel,
    Field,
}

/// Geometry of a tab-modal dialog card, centred at the top of the page area
/// (window CSS px), like Chrome's.
#[derive(Clone, Debug, PartialEq)]
pub struct DialogLayout {
    pub rect: Rect,
    pub ok: Rect,
    pub cancel: Option<Rect>,
    /// The prompt's input box.
    pub field: Option<Rect>,
    /// The wrapped message.
    lines: Vec<String>,
    title_y: f32,
    lines_y: f32,
}

impl DialogLayout {
    pub fn new(page: Rect, dialog: &Dialog, text: &dyn TextSystem, fonts: &Fonts) -> DialogLayout {
        let width = DIALOG_W.min(page.width - 32.0).max(160.0);
        let inner_w = width - 2.0 * DIALOG_PAD;
        let lines = wrap_lines(
            dialog.message(),
            inner_w,
            text,
            &fonts.omnibox,
            DIALOG_MAX_LINES,
        );
        let x = (page.x + ((page.width - width) / 2.0).max(0.0)).round();
        let y = page.y + 12.0;
        let title_y = y + DIALOG_PAD;
        let lines_y = title_y + DIALOG_LINE_H + 8.0;
        let mut bottom = lines_y + lines.len() as f32 * DIALOG_LINE_H;
        let field = dialog.field().map(|_| {
            let r = Rect::new(x + DIALOG_PAD, bottom + 12.0, inner_w, DIALOG_FIELD_H);
            bottom = r.max_y();
            r
        });
        let buttons_y = bottom + 20.0;
        let ok = Rect::new(
            x + width - DIALOG_PAD - DIALOG_BUTTON.width,
            buttons_y,
            DIALOG_BUTTON.width,
            DIALOG_BUTTON.height,
        );
        let cancel = dialog
            .can_cancel()
            .then(|| Rect::new(ok.x - 8.0 - DIALOG_BUTTON.width, ok.y, ok.width, ok.height));
        DialogLayout {
            rect: Rect::new(x, y, width, ok.max_y() + DIALOG_PAD - y),
            ok,
            cancel,
            field,
            lines,
            title_y,
            lines_y,
        }
    }

    pub fn hit(&self, p: Point) -> DialogHit {
        if self.ok.contains(p) {
            DialogHit::Ok
        } else if self.cancel.is_some_and(|c| c.contains(p)) {
            DialogHit::Cancel
        } else if self.field.is_some_and(|f| f.contains(p)) {
            DialogHit::Field
        } else if self.rect.contains(p) {
            DialogHit::Card
        } else {
            DialogHit::None
        }
    }

    /// Text area inside the prompt field.
    pub fn field_text_rect(&self) -> Option<Rect> {
        self.field
            .map(|f| Rect::new(f.x + 8.0, f.y, (f.width - 16.0).max(1.0), f.height))
    }
}

/// Caret offset for a click at window x inside the prompt field.
pub fn dialog_field_offset_at(
    layout: &DialogLayout,
    field: &Omnibox,
    text: &dyn TextSystem,
    fonts: &Fonts,
    x: f32,
) -> usize {
    let Some(area) = layout.field_text_rect() else {
        return 0;
    };
    let shaped = text.shape(field.text(), &fonts.omnibox);
    let shift = omnibox_shift(&shaped, field.caret(), area.width);
    omnibox::offset_at_x(&shaped, field.text(), x - area.x + shift)
}

/// Draw the dialog card. Returns a list in window CSS px whose background is
/// the card; rasterize with `dest = layout.rect` and `scroll = rect.origin()`.
/// `focused`: the dialog (not the omnibox) has keyboard focus.
pub fn build_dialog(
    layout: &DialogLayout,
    dialog: &Dialog,
    focused: bool,
    text: &dyn TextSystem,
    theme: &Theme,
    fonts: &Fonts,
) -> DisplayList {
    let rect = layout.rect;
    let mut list = DisplayList::new(rect.size(), theme.surface);
    list.push(DisplayItem::Border {
        rect,
        widths: Edges::all(1.0),
        colors: Edges::all(theme.surface_line),
        styles: Edges::all(BorderStyle::Solid),
        radii: CornerRadii::ZERO,
    });
    let inner = Rect::new(
        rect.x + DIALOG_PAD,
        rect.y,
        rect.width - 2.0 * DIALOG_PAD,
        rect.height,
    );
    list.push(DisplayItem::PushClip {
        rect: inner,
        radii: CornerRadii::ZERO,
    });
    let title = dialog.title();
    let title_bounds = Rect::new(inner.x, layout.title_y, inner.width, DIALOG_LINE_H);
    push_text(
        &mut list,
        text,
        title,
        &fonts.bold,
        inner.x,
        title_bounds,
        theme.surface_text,
    );
    for (i, line) in layout.lines.iter().enumerate() {
        let y = layout.lines_y + i as f32 * DIALOG_LINE_H;
        let bounds = Rect::new(inner.x, y, inner.width, DIALOG_LINE_H);
        push_text(
            &mut list,
            text,
            line,
            &fonts.omnibox,
            inner.x,
            bounds,
            theme.surface_text,
        );
    }
    list.push(DisplayItem::PopClip);

    if let (Some(f), Some(area), Some(field)) =
        (layout.field, layout.field_text_rect(), dialog.field())
    {
        list.push(DisplayItem::Border {
            rect: f,
            widths: Edges::all(if focused { 2.0 } else { 1.0 }),
            colors: Edges::all(if focused {
                theme.accent
            } else {
                theme.surface_line
            }),
            styles: Edges::all(BorderStyle::Solid),
            radii: CornerRadii::uniform(4.0),
        });
        list.push(DisplayItem::PushClip {
            rect: area,
            radii: CornerRadii::ZERO,
        });
        draw_field_text(
            &mut list,
            text,
            field,
            area,
            &fonts.omnibox,
            focused,
            theme.surface_text,
            theme,
        );
        list.push(DisplayItem::PopClip);
    }

    list.push(DisplayItem::Rect {
        rect: layout.ok,
        color: theme.accent,
        radii: CornerRadii::uniform(4.0),
    });
    push_centered(
        &mut list,
        text,
        dialog.accept_label(),
        &fonts.omnibox,
        layout.ok,
        theme.highlight_text,
    );
    if let Some(c) = layout.cancel {
        list.push(DisplayItem::Border {
            rect: c,
            widths: Edges::all(1.0),
            colors: Edges::all(theme.surface_line),
            styles: Edges::all(BorderStyle::Solid),
            radii: CornerRadii::uniform(4.0),
        });
        let label = dialog.decline_label();
        push_centered(&mut list, text, label, &fonts.omnibox, c, theme.accent);
    }
    list
}

/// Greedy word wrap of `s` to `width` (explicit `\n` breaks kept, words wider
/// than a line broken between characters), at most `max_lines` lines (the
/// last one ends with "…" when text was dropped).
fn wrap_lines(
    s: &str,
    width: f32,
    text: &dyn TextSystem,
    font: &FontDescriptor,
    max_lines: usize,
) -> Vec<String> {
    let space = text.shape(" ", font).width;
    let mut lines: Vec<String> = Vec::new();
    'paragraphs: for para in s.split('\n') {
        let mut line = String::new();
        let mut line_w = 0.0;
        for word in para.split([' ', '\t', '\r']).filter(|w| !w.is_empty()) {
            if lines.len() > max_lines {
                break 'paragraphs;
            }
            let shaped = text.shape(word, font);
            let gap = if line.is_empty() { 0.0 } else { space };
            if line_w + gap + shaped.width <= width {
                if !line.is_empty() {
                    line.push(' ');
                }
                line.push_str(word);
                line_w += gap + shaped.width;
                continue;
            }
            if !line.is_empty() {
                lines.push(std::mem::take(&mut line));
            }
            // The word starts a line; break it where it overflows.
            let (mut start, mut acc) = (0usize, 0.0f32);
            for g in &shaped.glyphs {
                let c = (g.cluster as usize).min(word.len());
                if acc + g.x_advance > width && c > start && word.is_char_boundary(c) {
                    lines.push(word[start..c].to_owned());
                    (start, acc) = (c, 0.0);
                }
                acc += g.x_advance;
            }
            line = word[start..].to_owned();
            line_w = acc;
        }
        lines.push(line);
    }
    if lines.len() > max_lines {
        lines.truncate(max_lines);
        if let Some(last) = lines.last_mut() {
            last.push('\u{2026}');
        }
    }
    lines
}

/// The status bubble for a hovered link, anchored bottom-left of `page`
/// (window CSS px). Returns the list and its rect; rasterize with
/// `scroll = rect.origin()` so the list's own background fills it.
pub fn build_status_bubble(
    label: &str,
    page: Rect,
    text: &dyn TextSystem,
    theme: &Theme,
    fonts: &Fonts,
) -> (DisplayList, Rect) {
    let shaped = text.shape(label, &fonts.small);
    let h = 22.0;
    let w = (shaped.width + 16.0)
        .min((page.width * 0.6).max(40.0))
        .round();
    let rect = Rect::new(page.x, (page.max_y() - h).max(page.y), w, h);
    let mut list = DisplayList::new(rect.size(), theme.status_bubble);
    list.push(DisplayItem::Border {
        rect,
        widths: Edges::new(1.0, 1.0, 0.0, 0.0),
        colors: Edges::all(theme.toolbar_line),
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
        theme.status_text,
    );
    list.push(DisplayItem::PopClip);
    (list, rect)
}

/// Shown instead of a blank page: some sites render nothing without (or with
/// unsupported) JavaScript, and a white rectangle is indistinguishable from a
/// broken browser. `js_enabled` picks the explanation.
///
/// Returns the list and the card's rect (in page CSS px).
pub fn build_page_notice(
    title: &str,
    url: &str,
    js_enabled: bool,
    page: Rect,
    text: &dyn TextSystem,
    theme: &Theme,
    fonts: &Fonts,
) -> (DisplayList, Rect) {
    let padding = 24.0;
    let width = (page.width - 48.0).clamp(240.0, 520.0);
    let (heading, why, hint) = if js_enabled {
        (
            "This page rendered nothing",
            "Its scripts may rely on features Lumen does not support yet.",
            "Script errors are printed to the console (stderr).",
        )
    } else {
        (
            "This page needs JavaScript",
            "JavaScript is disabled (--disable-javascript), so it rendered nothing.",
            "Pages with HTML content work normally.",
        )
    };
    let lines = [
        heading.to_owned(),
        truncate(title, 56),
        why.to_owned(),
        hint.to_owned(),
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
    let mut list = DisplayList::new(rect.size(), theme.surface);
    list.push(DisplayItem::Border {
        rect,
        widths: Edges::new(1.0, 1.0, 1.0, 1.0),
        colors: Edges::all(theme.surface_line),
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
        let color = if i == count - 1 {
            theme.accent
        } else {
            theme.surface_text
        };
        let bounds = Rect::new(inner.x, inner.y + i as f32 * line_h, inner.width, line_h);
        push_shaped(&mut list, line, &fonts.small, inner.x, bounds, color);
    }
    list.push(DisplayItem::PopClip);
    (list, rect)
}

const BUBBLE_W: f32 = 320.0;

/// The font of a select list's rows (`font_size` from the `<select>`).
fn popup_font(popup: &Popup, bold: bool) -> FontDescriptor {
    let weight = if bold {
        FontWeight::BOLD
    } else {
        FontWeight::NORMAL
    };
    ui_font(popup.font_size().clamp(8.0, 40.0), weight)
}

/// Widest row label of a select list plus its indent (CSS px).
pub fn popup_content_width(popup: &Popup, text: &dyn TextSystem) -> f32 {
    let (normal, bold) = (popup_font(popup, false), popup_font(popup, true));
    popup
        .items()
        .iter()
        .map(|it| {
            let font = if it.group { &bold } else { &normal };
            let indent = if it.indented { 2.0 * ROW_PAD } else { 0.0 };
            text.shape(&it.label, font).width + indent
        })
        .fold(0.0, f32::max)
}

/// Draw a `<select>` list at `g` (window CSS px): the visible rows, the
/// highlighted one in the accent color, group headings bold, disabled rows
/// gray, a scroll bar when not every row fits. Rasterize with
/// `dest = g.rect` (scaled) and `scroll = g.rect.origin()`.
pub fn build_select_popup(
    popup: &Popup,
    g: &PopupGeometry,
    text: &dyn TextSystem,
    theme: &Theme,
) -> DisplayList {
    let rect = g.rect;
    let mut list = DisplayList::new(rect.size(), theme.surface);
    list.push(DisplayItem::Border {
        rect,
        widths: Edges::all(1.0),
        colors: Edges::all(theme.surface_line),
        styles: Edges::all(BorderStyle::Solid),
        radii: CornerRadii::ZERO,
    });
    let scrollbar = if g.scrollbar { SCROLLBAR_W } else { 0.0 };
    let inner = Rect::new(
        rect.x + 1.0,
        rect.y + 1.0,
        rect.width - 2.0 - scrollbar,
        rect.height - 2.0,
    );
    list.push(DisplayItem::PushClip {
        rect: inner,
        radii: CornerRadii::ZERO,
    });
    let (normal, bold) = (popup_font(popup, false), popup_font(popup, true));
    let end = (popup.top() + popup.rows()).min(popup.items().len());
    for (row, i) in (popup.top()..end).enumerate() {
        let item = &popup.items()[i];
        let bounds = Rect::new(
            inner.x,
            inner.y + row as f32 * g.row_h,
            inner.width,
            g.row_h,
        );
        let highlighted = popup.highlighted() == Some(i);
        if highlighted {
            list.push(DisplayItem::Rect {
                rect: bounds,
                color: theme.highlight,
                radii: CornerRadii::ZERO,
            });
        }
        let color = if highlighted {
            theme.highlight_text
        } else if item.enabled || item.group {
            theme.surface_text
        } else {
            theme.surface_muted
        };
        let indent = if item.indented { 2.0 * ROW_PAD } else { 0.0 };
        let font = if item.group { &bold } else { &normal };
        push_text(
            &mut list,
            text,
            &item.label,
            font,
            bounds.x + ROW_PAD + indent,
            bounds,
            color,
        );
    }
    list.push(DisplayItem::PopClip);
    if g.scrollbar {
        let track = Rect::new(inner.max_x(), inner.y, scrollbar, inner.height);
        list.push(DisplayItem::Rect {
            rect: track,
            color: theme.button_hover,
            radii: CornerRadii::ZERO,
        });
        let n = popup.items().len().max(1) as f32;
        let thumb_h = (track.height * popup.rows() as f32 / n).max(12.0);
        let thumb_y = track.y
            + (track.height - thumb_h) * popup.top() as f32 / (n - popup.rows() as f32).max(1.0);
        list.push(DisplayItem::Rect {
            rect: Rect::new(track.x + 1.0, thumb_y, scrollbar - 2.0, thumb_h),
            color: theme.surface_muted,
            radii: CornerRadii::uniform(2.0),
        });
    }
    list
}

/// Width of the context menu for `menu`'s labels and shortcuts in `font`.
pub fn context_menu_width(
    entries: &[MenuEntry],
    text: &dyn TextSystem,
    font: &FontDescriptor,
) -> f32 {
    let (mut label_w, mut shortcut_w) = (0.0f32, 0.0f32);
    for e in entries {
        if let MenuEntry::Note { text: note, .. } = e {
            label_w = label_w.max(text.shape(note, font).width);
        }
        if let MenuEntry::Item {
            label, shortcut, ..
        } = e
        {
            label_w = label_w.max(text.shape(label, font).width);
            if let Some(s) = shortcut {
                shortcut_w = shortcut_w.max(text.shape(s, font).width);
            }
        }
    }
    context_menu::menu_width(label_w.ceil(), shortcut_w.ceil())
}

/// Draw the context menu at `rect` (window CSS px): rows with labels and
/// muted right-aligned shortcuts, separators as hairlines, the highlighted
/// row as an inset rounded surface step. Rasterize with `scroll =
/// rect.origin()`.
pub fn build_context_menu(
    menu: &ContextMenu,
    rect: Rect,
    text: &dyn TextSystem,
    theme: &Theme,
    font: &FontDescriptor,
) -> DisplayList {
    let mut list = DisplayList::new(rect.size(), theme.surface);
    list.push(DisplayItem::Border {
        rect,
        widths: Edges::all(1.0),
        colors: Edges::all(theme.surface_line),
        styles: Edges::all(BorderStyle::Solid),
        radii: CornerRadii::ZERO,
    });
    let pad = context_menu::ROW_INSET + context_menu::LABEL_PAD;
    for (i, (entry, row)) in menu.rows(rect).enumerate() {
        if let MenuEntry::Note { text: note, strong } = entry {
            let color = if *strong {
                theme.surface_text
            } else {
                theme.surface_muted
            };
            let shaped = ellipsize(text, note, font, (row.width - 2.0 * pad).max(0.0));
            push_shaped(&mut list, &shaped, font, row.x + pad, row, color);
            continue;
        }
        let MenuEntry::Item {
            label,
            shortcut,
            enabled,
            ..
        } = entry
        else {
            list.push(DisplayItem::Rect {
                rect: Rect::new(
                    row.x + 1.0,
                    row.y + context_menu::SEPARATOR_GAP,
                    row.width - 2.0,
                    1.0,
                ),
                color: theme.surface_line,
                radii: CornerRadii::ZERO,
            });
            continue;
        };
        if menu.highlighted() == Some(i) {
            list.push(DisplayItem::Rect {
                rect: Rect::new(
                    row.x + context_menu::ROW_INSET,
                    row.y,
                    row.width - 2.0 * context_menu::ROW_INSET,
                    row.height,
                ),
                color: theme.button_hover,
                radii: CornerRadii::uniform(4.0),
            });
        }
        let mut right = row.max_x() - pad;
        if let Some(s) = shortcut {
            let shaped = text.shape(s, font);
            right -= shaped.width;
            push_shaped(
                &mut list,
                &shaped,
                font,
                right.round(),
                row,
                theme.surface_muted,
            );
            right -= context_menu::SHORTCUT_GAP;
        }
        let color = if *enabled {
            theme.surface_text
        } else {
            theme.surface_muted
        };
        let shaped = ellipsize(text, label, font, (right - row.x - pad).max(0.0));
        push_shaped(&mut list, &shaped, font, row.x + pad, row, color);
    }
    list
}

/// The toolbar's downloads button: an arrow into a tray, with a progress
/// ring around it while downloads are active.
fn draw_downloads_button(list: &mut DisplayList, button: Rect, view: &ChromeView<'_>) {
    let theme = view.theme;
    if view.hover == Hit::Downloads || view.downloads_open {
        list.push(DisplayItem::Rect {
            rect: button,
            color: theme.button_hover,
            radii: CornerRadii::uniform(14.0),
        });
    }
    let c = Point::new(
        button.x + button.width / 2.0,
        button.y + button.height / 2.0,
    );
    let icon = theme.icon;
    if let Some(progress) = view.download_progress {
        let ring = Rect::new(c.x - 12.0, c.y - 12.0, 24.0, 24.0);
        list.push(DisplayItem::Border {
            rect: ring,
            widths: Edges::all(2.0),
            colors: Edges::all(theme.surface_line),
            styles: Edges::all(BorderStyle::Solid),
            radii: CornerRadii::uniform(12.0),
        });
        // Unknown size: a fixed quarter arc.
        let fraction = progress.unwrap_or(0.25).clamp(0.0, 1.0);
        if fraction > 0.0 {
            list.push(DisplayItem::PushClipPolygon {
                points: pie_points(c, 14.0, fraction),
            });
            list.push(DisplayItem::Border {
                rect: ring,
                widths: Edges::all(2.0),
                colors: Edges::all(theme.accent),
                styles: Edges::all(BorderStyle::Solid),
                radii: CornerRadii::uniform(12.0),
            });
            list.push(DisplayItem::PopClip);
        }
    }
    // Shaft, head and tray (12 px wide, 2 px strokes).
    list.push(DisplayItem::Rect {
        rect: Rect::new(c.x - 1.0, c.y - 6.0, 2.0, 7.0),
        color: icon,
        radii: CornerRadii::ZERO,
    });
    push_chevron(list, Point::new(c.x, c.y), false, icon);
    list.push(DisplayItem::Rect {
        rect: Rect::new(c.x - 6.0, c.y + 5.0, 12.0, 2.0),
        color: icon,
        radii: CornerRadii::uniform(1.0),
    });
}

/// A pie slice from 12 o'clock clockwise over `fraction` of a circle of
/// `radius` around `c` (a clip for progress arcs).
fn pie_points(c: Point, radius: f32, fraction: f32) -> Arc<[Point]> {
    let steps = (fraction * 48.0).ceil().max(1.0) as usize;
    let mut points = Vec::with_capacity(steps + 2);
    points.push(c);
    for i in 0..=steps {
        let a = std::f32::consts::TAU * fraction * i as f32 / steps as f32;
        points.push(Point::new(c.x + radius * a.sin(), c.y - radius * a.cos()));
    }
    points.into()
}

/// A 16 × 12 px folder outline centred on `c` (`Show in folder`).
fn push_folder(list: &mut DisplayList, c: Point, color: Color) {
    list.push(DisplayItem::Border {
        rect: Rect::new(c.x - 8.0, c.y - 4.0, 16.0, 10.0),
        widths: Edges::all(1.5),
        colors: Edges::all(color),
        styles: Edges::all(BorderStyle::Solid),
        radii: CornerRadii::uniform(2.0),
    });
    list.push(DisplayItem::Rect {
        rect: Rect::new(c.x - 8.0, c.y - 6.0, 7.0, 3.0),
        color,
        radii: CornerRadii::circular([1.5, 1.5, 0.0, 0.0]),
    });
}

/// Draw the downloads bubble: `Recent downloads`, then one row per item
/// (newest first): its name, the muted status line and the row's button
/// (`Show in folder` when complete, cancel while in progress). Rasterize
/// with `scroll = layout.rect.origin()`.
pub fn build_downloads_bubble(
    layout: &BubbleLayout,
    items: &[&Download],
    hover: Option<BubbleHit>,
    text: &dyn TextSystem,
    theme: &Theme,
    fonts: &Fonts,
) -> DisplayList {
    let rect = layout.rect;
    let mut list = DisplayList::new(rect.size(), theme.surface);
    list.push(DisplayItem::Border {
        rect,
        widths: Edges::all(1.0),
        colors: Edges::all(theme.surface_line),
        styles: Edges::all(BorderStyle::Solid),
        radii: CornerRadii::ZERO,
    });
    push_text(
        &mut list,
        text,
        "Recent downloads",
        &fonts.omnibox,
        layout.title.x,
        layout.title,
        theme.surface_text,
    );
    for (i, (row, item)) in layout.rows.iter().zip(items).enumerate() {
        let (row, buttons) = (row.rect, &row.buttons);
        let over = match hover {
            Some(BubbleHit::Button(r, action)) if r == i => Some(action),
            _ => None,
        };
        if over.is_some() || hover == Some(BubbleHit::Row(i)) {
            list.push(DisplayItem::Rect {
                rect: row,
                color: theme.button_hover,
                radii: CornerRadii::uniform(4.0),
            });
        }
        let text_x = row.x + 12.0;
        let end = buttons.first().map_or(row.max_x() - 4.0, |b| b.1.x);
        let text_w = (end - 8.0 - text_x).max(0.0);
        let name = ellipsize(text, &item.name, &fonts.omnibox, text_w);
        let name_line = Rect::new(text_x, row.y + 8.0, text_w, 20.0);
        push_shaped(
            &mut list,
            &name,
            &fonts.omnibox,
            text_x,
            name_line,
            theme.surface_text,
        );
        // (The buttons are pictures: the line says what the one under the
        // pointer does.)
        let status = over.map_or_else(|| item.status_text(), |a| a.label().to_owned());
        let status = ellipsize(text, &status, &fonts.small, text_w);
        let status_line = Rect::new(text_x, row.y + 30.0, text_w, 16.0);
        push_shaped(
            &mut list,
            &status,
            &fonts.small,
            text_x,
            status_line,
            theme.surface_muted,
        );
        for &(action, button) in buttons {
            if over == Some(action) {
                list.push(DisplayItem::Rect {
                    rect: button,
                    color: theme.surface_line,
                    radii: CornerRadii::uniform(4.0),
                });
            }
            push_download_action(&mut list, action, button, text, theme, fonts);
        }
    }
    list
}

fn push_download_action(
    list: &mut DisplayList,
    action: DownloadAction,
    button: Rect,
    text: &dyn TextSystem,
    theme: &Theme,
    fonts: &Fonts,
) {
    let c = Point::new(
        button.x + button.width / 2.0,
        button.y + button.height / 2.0,
    );
    let color = theme.icon;
    match action {
        DownloadAction::ShowInFolder => push_folder(list, c, color),
        DownloadAction::Cancel => list.push(DisplayItem::Icon {
            rect: Rect::new(c.x - 5.0, c.y - 5.0, 10.0, 10.0),
            icon: Icon::Close,
            color,
        }),
        DownloadAction::Pause => {
            for x in [-4.0, 1.0] {
                list.push(DisplayItem::Rect {
                    rect: Rect::new(c.x + x, c.y - 5.0, 3.0, 10.0),
                    color,
                    radii: CornerRadii::uniform(1.0),
                });
            }
        }
        DownloadAction::Resume => {
            list.push(DisplayItem::PushClipPolygon {
                points: [(-4.0, -6.0), (6.0, 0.0), (-4.0, 6.0)]
                    .map(|(x, y)| Point::new(c.x + x, c.y + y))
                    .to_vec()
                    .into(),
            });
            list.push(DisplayItem::Rect {
                rect: Rect::new(c.x - 6.0, c.y - 6.0, 12.0, 12.0),
                color,
                radii: CornerRadii::ZERO,
            });
            list.push(DisplayItem::PopClip);
        }
        DownloadAction::Retry => {
            push_centered(list, text, "\u{21BB}", &fonts.icon, button, color);
        }
        DownloadAction::Keep | DownloadAction::Delete => {
            let label = text.shape(action.label(), &fonts.small);
            let x = c.x - label.width / 2.0;
            let color = if action == DownloadAction::Keep {
                theme.surface_muted
            } else {
                theme.accent
            };
            push_shaped(list, &label, &fonts.small, x, button, color);
        }
    }
}

/// The transient zoom bubble under the omnibox's right end: the level and a
/// `Reset` button (window CSS px).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ZoomBubbleLayout {
    pub rect: Rect,
    pub label: Rect,
    pub reset: Rect,
}

impl ZoomBubbleLayout {
    /// Below `omnibox` (window CSS px), right-aligned with it, inside a
    /// window `width` wide.
    pub fn new(omnibox: Rect, width: f32, label_w: f32, reset_w: f32) -> ZoomBubbleLayout {
        let reset_w = reset_w + 24.0;
        let w = 12.0 + label_w + 16.0 + reset_w + 8.0;
        let x = (omnibox.max_x() - w).min(width - w - 8.0).max(0.0);
        let rect = Rect::new(x, omnibox.max_y() + 8.0, w, 44.0);
        ZoomBubbleLayout {
            rect,
            label: Rect::new(rect.x + 12.0, rect.y, label_w, rect.height),
            reset: Rect::new(rect.max_x() - 8.0 - reset_w, rect.y + 8.0, reset_w, 28.0),
        }
    }

    /// Text widths for `level` and the `Reset` label.
    pub fn measure(level: u16, text: &dyn TextSystem, fonts: &Fonts) -> (String, f32, f32) {
        let label = format!("{level}%");
        let label_w = text.shape(&label, &fonts.omnibox).width.ceil();
        let reset_w = text.shape("Reset", &fonts.omnibox).width.ceil();
        (label, label_w, reset_w)
    }
}

/// Draw the zoom bubble (`reset_hover`: the pointer is on `Reset`).
/// Rasterize with `scroll = layout.rect.origin()`.
pub fn build_zoom_bubble(
    layout: &ZoomBubbleLayout,
    label: &str,
    reset_hover: bool,
    text: &dyn TextSystem,
    theme: &Theme,
    fonts: &Fonts,
) -> DisplayList {
    let rect = layout.rect;
    let mut list = DisplayList::new(rect.size(), theme.surface);
    list.push(DisplayItem::Border {
        rect,
        widths: Edges::all(1.0),
        colors: Edges::all(theme.surface_line),
        styles: Edges::all(BorderStyle::Solid),
        radii: CornerRadii::ZERO,
    });
    push_text(
        &mut list,
        text,
        label,
        &fonts.omnibox,
        layout.label.x,
        layout.label,
        theme.surface_text,
    );
    if reset_hover {
        list.push(DisplayItem::Rect {
            rect: layout.reset,
            color: theme.button_hover,
            radii: CornerRadii::uniform(4.0),
        });
    }
    list.push(DisplayItem::Border {
        rect: layout.reset,
        widths: Edges::all(1.0),
        colors: Edges::all(theme.surface_line),
        styles: Edges::all(BorderStyle::Solid),
        radii: CornerRadii::uniform(4.0),
    });
    push_centered(
        &mut list,
        text,
        "Reset",
        &fonts.omnibox,
        layout.reset,
        theme.surface_text,
    );
    list
}

/// Draw the permission prompt ([`crate::permissions::PromptLayout`]): the
/// title, one line per requested permission, Chrome's buttons and ✕; quiet
/// surface, hairline border, square corners (`hover`: the part under the
/// pointer). Rasterize with `scroll = layout.rect.origin()`.
pub fn build_permission_prompt(
    layout: &crate::permissions::PromptLayout,
    title: &str,
    lines: &[&str],
    hover: Option<crate::permissions::PromptHit>,
    text: &dyn TextSystem,
    theme: &Theme,
    fonts: &Fonts,
) -> DisplayList {
    let labels = |&(answer, r)| (crate::permissions::button_label(answer, layout.stacked), r);
    let buttons: Vec<(&str, Rect)> = layout.buttons.iter().map(labels).collect();
    let lines: Vec<(&str, Rect)> = lines.iter().copied().zip(layout.lines.clone()).collect();
    build_question(
        layout.rect,
        (title, layout.title),
        layout.close,
        &lines,
        &buttons,
        hover,
        text,
        theme,
        fonts,
    )
}

/// Draw a question in `rect`: its title, a close mark, lines and buttons.
/// Rasterize with `scroll = rect.origin()`.
#[allow(clippy::too_many_arguments)]
pub fn build_question(
    rect: Rect,
    (title, title_area): (&str, Rect),
    close: Rect,
    lines: &[(&str, Rect)],
    buttons: &[(&str, Rect)],
    hover: Option<crate::permissions::PromptHit>,
    text: &dyn TextSystem,
    theme: &Theme,
    fonts: &Fonts,
) -> DisplayList {
    use crate::permissions::PromptHit;
    let mut list = DisplayList::new(rect.size(), theme.surface);
    list.push(DisplayItem::Border {
        rect,
        widths: Edges::all(1.0),
        colors: Edges::all(theme.surface_line),
        styles: Edges::all(BorderStyle::Solid),
        radii: CornerRadii::ZERO,
    });
    let shaped = ellipsize(text, title, &fonts.omnibox, title_area.width);
    push_shaped(
        &mut list,
        &shaped,
        &fonts.omnibox,
        title_area.x,
        title_area,
        theme.surface_text,
    );
    if hover == Some(PromptHit::Close) {
        list.push(DisplayItem::Rect {
            rect: close,
            color: theme.button_hover,
            radii: CornerRadii::uniform(4.0),
        });
    }
    let c = Point::new(close.x + close.width / 2.0, close.y + close.height / 2.0);
    list.push(DisplayItem::Icon {
        rect: Rect::new(c.x - 5.0, c.y - 5.0, 10.0, 10.0),
        icon: Icon::Close,
        color: theme.icon,
    });
    for (line, r) in lines {
        let shaped = ellipsize(text, line, &fonts.omnibox, r.width);
        push_shaped(
            &mut list,
            &shaped,
            &fonts.omnibox,
            r.x,
            *r,
            theme.surface_muted,
        );
    }
    for (i, &(label, r)) in buttons.iter().enumerate() {
        if hover == Some(PromptHit::Button(i)) {
            list.push(DisplayItem::Rect {
                rect: r,
                color: theme.button_hover,
                radii: CornerRadii::uniform(4.0),
            });
        }
        list.push(DisplayItem::Border {
            rect: r,
            widths: Edges::all(1.0),
            colors: Edges::all(theme.surface_line),
            styles: Edges::all(BorderStyle::Solid),
            radii: CornerRadii::uniform(4.0),
        });
        push_centered(
            &mut list,
            text,
            label,
            &fonts.omnibox,
            r,
            theme.surface_text,
        );
    }
    list
}

/// The print status bubble (one line of progress) under the omnibox's right
/// end, like the zoom bubble: quiet surface, hairline border, square
/// corners. Returns the list (rasterize with `scroll = rect.origin()`) and
/// its rect (window CSS px).
pub fn build_print_bubble(
    label: &str,
    omnibox: Rect,
    width: f32,
    text: &dyn TextSystem,
    theme: &Theme,
    fonts: &Fonts,
) -> (DisplayList, Rect) {
    let label_w = text.shape(label, &fonts.omnibox).width.ceil();
    let w = 16.0 + label_w + 16.0;
    let x = (omnibox.max_x() - w).min(width - w - 8.0).max(0.0);
    let rect = Rect::new(x, omnibox.max_y() + 8.0, w, 36.0);
    let mut list = DisplayList::new(rect.size(), theme.surface);
    list.push(DisplayItem::Border {
        rect,
        widths: Edges::all(1.0),
        colors: Edges::all(theme.surface_line),
        styles: Edges::all(BorderStyle::Solid),
        radii: CornerRadii::ZERO,
    });
    let area = Rect::new(rect.x + 16.0, rect.y, label_w, rect.height);
    push_text(
        &mut list,
        text,
        label,
        &fonts.omnibox,
        area.x,
        area,
        theme.surface_text,
    );
    (list, rect)
}

/// Width of the find bar's count label `label`.
pub fn find_count_width(label: &str, text: &dyn TextSystem, fonts: &Fonts) -> f32 {
    text.shape(label, &fonts.omnibox).width.ceil()
}

/// Caret offset for a click at window x in the find bar's field.
pub fn find_field_offset_at(
    layout: &FindLayout,
    field: &Omnibox,
    text: &dyn TextSystem,
    fonts: &Fonts,
    x: f32,
) -> usize {
    let area = layout.field;
    let shaped = text.shape(field.text(), &fonts.omnibox);
    let shift = omnibox_shift(&shaped, field.caret(), area.width);
    omnibox::offset_at_x(&shaped, field.text(), x - area.x + shift)
}

/// Draw the find bar at `layout` (window CSS px): the query field (caret
/// when `focused`), the muted `active/matches` count, a divider and the
/// previous/next/close buttons (`hover` highlighted; the chevrons disabled
/// without matches). Rasterize with `scroll = layout.rect.origin()`.
pub fn build_find_bar(
    layout: &FindLayout,
    bar: &FindBar,
    focused: bool,
    hover: Option<FindHit>,
    text: &dyn TextSystem,
    theme: &Theme,
    fonts: &Fonts,
) -> DisplayList {
    let rect = layout.rect;
    let mut list = DisplayList::new(rect.size(), theme.surface);
    list.push(DisplayItem::Border {
        rect,
        widths: Edges::all(1.0),
        colors: Edges::all(theme.surface_line),
        styles: Edges::all(BorderStyle::Solid),
        radii: CornerRadii::ZERO,
    });
    list.push(DisplayItem::PushClip {
        rect: layout.field,
        radii: CornerRadii::ZERO,
    });
    draw_field_text(
        &mut list,
        text,
        bar.field(),
        layout.field,
        &fonts.omnibox,
        focused,
        theme.surface_text,
        theme,
    );
    list.push(DisplayItem::PopClip);
    if let Some(label) = bar.label() {
        let shaped = text.shape(&label, &fonts.omnibox);
        let x = (layout.count.max_x() - shaped.width).round();
        push_shaped(
            &mut list,
            &shaped,
            &fonts.omnibox,
            x,
            layout.count,
            theme.surface_muted,
        );
    }
    list.push(DisplayItem::Rect {
        rect: layout.divider,
        color: theme.surface_line,
        radii: CornerRadii::ZERO,
    });
    let has_matches = bar.matches() > 0;
    for (button, hit, enabled) in [
        (layout.previous, FindHit::Previous, has_matches),
        (layout.next, FindHit::Next, has_matches),
        (layout.close, FindHit::Close, true),
    ] {
        if enabled && hover == Some(hit) {
            list.push(DisplayItem::Rect {
                rect: button,
                color: theme.button_hover,
                radii: CornerRadii::uniform(4.0),
            });
        }
        let color = if enabled {
            theme.icon
        } else {
            theme.icon_disabled
        };
        let c = Point::new(
            button.x + button.width / 2.0,
            button.y + button.height / 2.0,
        );
        if hit == FindHit::Close {
            list.push(DisplayItem::Icon {
                rect: Rect::new(c.x - 5.0, c.y - 5.0, 10.0, 10.0),
                icon: Icon::Close,
                color,
            });
        } else {
            push_chevron(&mut list, c, hit == FindHit::Previous, color);
        }
    }
    list
}

/// A 12 × 6 px chevron centred on `c`, pointing up or down (2 px stroke, measured vertically).
pub(crate) fn push_chevron(list: &mut DisplayList, c: Point, up: bool, color: Color) {
    let (half_w, half_h, t) = (6.0, 3.0, 2.0);
    // Tip and arm ends of the V's upper edge; the lower edge is `t` below.
    let (tip_y, end_y) = if up {
        (c.y - half_h - t / 2.0, c.y + half_h - t / 2.0)
    } else {
        (c.y + half_h - t / 2.0, c.y - half_h - t / 2.0)
    };
    let points: Arc<[Point]> = Arc::from([
        Point::new(c.x - half_w, end_y),
        Point::new(c.x, tip_y),
        Point::new(c.x + half_w, end_y),
        Point::new(c.x + half_w, end_y + t),
        Point::new(c.x, tip_y + t),
        Point::new(c.x - half_w, end_y + t),
    ]);
    list.push(DisplayItem::PushClipPolygon { points });
    list.push(DisplayItem::Rect {
        rect: Rect::new(
            c.x - half_w,
            c.y - half_h - t,
            2.0 * half_w,
            2.0 * (half_h + t),
        ),
        color,
        radii: CornerRadii::ZERO,
    });
    list.push(DisplayItem::PopClip);
}

/// The constraint-validation bubble for `message` under `anchor` (the
/// control's border box in window CSS px; above it when there is no room
/// below), inside `window`: a warning mark and the message on at most two
/// lines. Returns the list and its rect; rasterize with `scroll =
/// rect.origin()`.
pub fn build_validation_bubble(
    message: &str,
    anchor: Rect,
    window: Rect,
    text: &dyn TextSystem,
    theme: &Theme,
    fonts: &Fonts,
) -> (DisplayList, Rect) {
    let (pad, icon, line_h) = (10.0, 18.0, 18.0);
    let max_text_w = BUBBLE_W - 3.0 * pad - icon;
    let lines = wrap_lines(message, max_text_w, text, &fonts.small, 2);
    let text_w = lines
        .iter()
        .map(|l| text.shape(l, &fonts.small).width)
        .fold(0.0, f32::max);
    let width = (text_w + 3.0 * pad + icon).ceil().min(window.width);
    let height = (lines.len() as f32 * line_h).max(icon) + 2.0 * pad;
    let gap = 4.0;
    let y = if anchor.max_y() + gap + height <= window.max_y() || anchor.y - gap - height < window.y
    {
        anchor.max_y() + gap
    } else {
        anchor.y - gap - height
    };
    let x = anchor.x.min(window.max_x() - width).max(window.x);
    let rect = Rect::new(x.round(), y.round(), width, height);
    let mut list = DisplayList::new(rect.size(), theme.surface);
    list.push(DisplayItem::Border {
        rect,
        widths: Edges::all(1.0),
        colors: Edges::all(theme.surface_line),
        styles: Edges::all(BorderStyle::Solid),
        radii: CornerRadii::ZERO,
    });
    let mark = Rect::new(rect.x + pad, rect.y + pad, icon, icon);
    list.push(DisplayItem::Rect {
        rect: mark,
        color: theme.warning,
        radii: CornerRadii::uniform(3.0),
    });
    push_centered(&mut list, text, "!", &fonts.bold, mark, theme.surface);
    let text_x = mark.max_x() + pad;
    let clip = Rect::new(text_x, rect.y, rect.max_x() - pad - text_x, rect.height);
    list.push(DisplayItem::PushClip {
        rect: clip,
        radii: CornerRadii::ZERO,
    });
    for (i, line) in lines.iter().enumerate() {
        let bounds = Rect::new(text_x, rect.y + pad + i as f32 * line_h, clip.width, line_h);
        push_text(
            &mut list,
            text,
            line,
            &fonts.small,
            text_x,
            bounds,
            theme.surface_text,
        );
    }
    list.push(DisplayItem::PopClip);
    (list, rect)
}

/// The IME composition (preedit) string in a small box at the caret
/// (`caret`: window CSS px), underlined, with the IME's cursor at byte
/// offset `cursor`. Returns the list and its rect (inside `window`).
pub fn build_preedit(
    preedit: &str,
    cursor: Option<usize>,
    caret: Rect,
    window: Rect,
    text: &dyn TextSystem,
    theme: &Theme,
) -> (DisplayList, Rect) {
    let font = ui_font((caret.height / 1.25).clamp(10.0, 32.0), FontWeight::NORMAL);
    let shaped = text.shape(preedit, &font);
    let (ascent, descent) = (shaped.metrics.ascent, shaped.metrics.descent);
    let line_h = (ascent + descent).max(font.size).ceil();
    let (pad_x, pad_y) = (4.0, 2.0);
    let width = (shaped.width + 2.0 * pad_x + 1.0).ceil().min(window.width);
    let height = line_h + 2.0 * pad_y + 2.0;
    let x = caret.x.min(window.max_x() - width).max(window.x);
    let y = (caret.y + (caret.height - height) / 2.0)
        .min(window.max_y() - height)
        .max(window.y);
    let rect = Rect::new(x.round(), y.round(), width, height);
    let mut list = DisplayList::new(rect.size(), theme.surface);
    list.push(DisplayItem::Border {
        rect,
        widths: Edges::all(1.0),
        colors: Edges::all(theme.accent),
        styles: Edges::all(BorderStyle::Solid),
        radii: CornerRadii::ZERO,
    });
    let x0 = rect.x + pad_x;
    let line = Rect::new(x0, rect.y + pad_y + 1.0, shaped.width, line_h);
    push_shaped(&mut list, &shaped, &font, x0, line, theme.surface_text);
    list.push(DisplayItem::Rect {
        rect: Rect::new(x0, line.max_y() - 1.0, shaped.width, 1.0),
        color: theme.surface_text,
        radii: CornerRadii::ZERO,
    });
    if let Some(c) = cursor.filter(|&c| preedit.is_char_boundary(c)) {
        let cx = (x0 + omnibox::x_of_offset(&shaped, c)).round();
        list.push(DisplayItem::Rect {
            rect: Rect::new(cx, line.y, 1.0, line_h - 2.0),
            color: theme.surface_text,
            radii: CornerRadii::ZERO,
        });
    }
    (list, rect)
}

/// The text area inside the save bubble's username field.
pub fn bubble_field_area(layout: &crate::autofill::BubbleLayout) -> Rect {
    let r = layout.user_value;
    Rect::new(
        r.x + 8.0,
        r.y + 1.0,
        (r.width - 16.0).max(1.0),
        r.height - 2.0,
    )
}

/// Fonts of the autofill list: (value, label) — Chrome's 13/12 px.
fn suggestion_fonts() -> (FontDescriptor, FontDescriptor) {
    (
        ui_font(13.0, FontWeight::NORMAL),
        ui_font(12.0, FontWeight::NORMAL),
    )
}

/// Widest value or label of the autofill list (CSS px).
pub fn suggestions_content_width(s: &crate::autofill::Suggestions, text: &dyn TextSystem) -> f32 {
    let (main, label) = suggestion_fonts();
    s.rows
        .iter()
        .map(|r| {
            let w = text.shape(&r.value, &main).width;
            if r.label.is_empty() {
                w
            } else {
                w.max(text.shape(&r.label, &label).width)
            }
        })
        .fold(0.0, f32::max)
        .ceil()
}

/// The list under the omnibox (window CSS px); `engine`: the search engine's
/// name.
pub fn build_omnibox_list(
    open: &suggest::List,
    rect: Rect,
    engine: Option<&str>,
    text: &dyn TextSystem,
    theme: &Theme,
    fonts: &Fonts,
) -> DisplayList {
    let mut list = DisplayList::new(rect.size(), theme.surface);
    push_outline(&mut list, rect, 1.0, 0.0, theme.surface_line);
    let search = engine.map_or_else(|| "Search".to_owned(), |e| format!("Search {e}"));
    for (i, row) in open.rows.iter().enumerate() {
        let r = suggest::List::row_rect(rect, i);
        let hover = open.hover.is_some_and(|h| match h {
            suggest::Part::Row(at) | suggest::Part::Remove(at) => at == i,
        });
        if i == open.chosen || hover {
            list.push(DisplayItem::Rect {
                rect: r,
                color: theme.button_hover,
                radii: CornerRadii::ZERO,
            });
        }
        if i == open.chosen {
            // (The pointer's row looks the same but for this.)
            list.push(DisplayItem::Rect {
                rect: Rect::new(r.x, r.y + 6.0, 3.0, r.height - 12.0),
                color: theme.accent,
                radii: CornerRadii::ZERO,
            });
        }
        let middle = Point::new(r.x + 20.0, r.y + r.height / 2.0);
        let page = Mark::of(&row.url, row.icon.as_ref());
        match (row.source, page) {
            (suggest::Source::Search, _) => push_magnifier(&mut list, middle, theme.surface_muted),
            (suggest::Source::Bookmark, Mark::Site) => {
                push_star(&mut list, middle, 8.0, theme.surface_muted);
            }
            (_, mark) => push_mark(&mut list, middle, mark, theme.surface_muted),
        }
        let mut end = r.max_x() - 12.0;
        if open.shows_remove(i) {
            let button = suggest::List::remove_rect(r);
            let c = center(button);
            if open.hover == Some(suggest::Part::Remove(i)) {
                list.push(DisplayItem::Rect {
                    rect: Rect::new(c.x - 11.0, c.y - 11.0, 22.0, 22.0),
                    color: theme.surface_line,
                    radii: CornerRadii::uniform(11.0),
                });
            }
            list.push(DisplayItem::Icon {
                rect: Rect::new(c.x - 4.0, c.y - 4.0, 8.0, 8.0),
                icon: Icon::Close,
                color: theme.surface_muted,
            });
            end = button.x - 4.0;
        }
        if let suggest::Source::Tab(_) = row.source {
            let note = text.shape("Switch to this tab", &fonts.small);
            let x = end - note.width;
            push_shaped(&mut list, &note, &fonts.small, x, r, theme.surface_muted);
            end = x - 12.0;
        }
        let x = r.x + 40.0;
        let (first, second, second_color) = match row.source {
            suggest::Source::Search => (row.title.as_str(), search.as_str(), theme.surface_muted),
            _ if row.title.is_empty() => (row.address(), "", theme.accent),
            _ => (row.title.as_str(), row.address(), theme.accent),
        };
        // The title leaves the address a third of the row.
        let room = (end - x).max(0.0);
        let most = if second.is_empty() { room } else { room * 0.66 };
        let shaped = ellipsize(text, first, &fonts.omnibox, most);
        push_shaped(&mut list, &shaped, &fonts.omnibox, x, r, theme.surface_text);
        let x = x + shaped.width + 10.0;
        if !second.is_empty() && end - x > 24.0 {
            let shaped = ellipsize(text, second, &fonts.small, end - x);
            push_shaped(&mut list, &shaped, &fonts.small, x, r, second_color);
        }
    }
    list
}

/// Draw the card of a group at `layout` (window CSS px): its name and the
/// colors to choose from. Rasterize with `scroll = layout.rect.origin()`.
pub fn build_group_card(
    card: &Card,
    layout: &CardLayout,
    text: &dyn TextSystem,
    theme: &Theme,
    fonts: &Fonts,
) -> DisplayList {
    let rect = layout.rect;
    let mut list = DisplayList::new(rect.size(), theme.surface);
    push_outline(&mut list, rect, 1.0, 0.0, theme.surface_line);
    let line = if card.on_colors {
        theme.surface_line
    } else {
        theme.accent
    };
    push_outline(&mut list, layout.field, 1.0, 4.0, line);
    let area = layout.text();
    list.push(DisplayItem::PushClip {
        rect: area,
        radii: CornerRadii::ZERO,
    });
    if card.name.text().is_empty() {
        let (font, color) = (&fonts.omnibox, theme.surface_muted);
        push_text(
            &mut list,
            text,
            "Name this group",
            font,
            area.x,
            area,
            color,
        );
    }
    draw_field_text(
        &mut list,
        text,
        &card.name,
        area,
        &fonts.omnibox,
        !card.on_colors,
        theme.surface_text,
        theme,
    );
    list.push(DisplayItem::PopClip);
    for (i, (dot, color)) in layout.dots.iter().zip(theme.groups).enumerate() {
        let around = |by: f32| {
            Rect::new(
                dot.x - by,
                dot.y - by,
                dot.width + 2.0 * by,
                dot.height + 2.0 * by,
            )
        };
        if card.hover == Some(CardPart::Color(i)) {
            list.push(DisplayItem::Rect {
                rect: around(4.0),
                color: theme.button_hover,
                radii: CornerRadii::uniform(14.0),
            });
        }
        if card.color as usize == i {
            let ring = if card.on_colors {
                theme.accent
            } else {
                theme.surface_muted
            };
            push_outline(&mut list, around(4.0), 2.0, 14.0, ring);
        }
        list.push(DisplayItem::Rect {
            rect: *dot,
            color,
            radii: CornerRadii::uniform(10.0),
        });
    }
    list
}

/// What the search says instead of a list.
pub const NO_TABS_FOUND: &str = "No matching tabs";

/// Draw the tab search at `layout` (window CSS px): the field, then the
/// headings and the entries, each with its title over its address. Rasterize
/// with `scroll = layout.rect.origin()`.
pub fn build_tab_search(
    search: &Search,
    layout: &tab_search::Layout,
    text: &dyn TextSystem,
    theme: &Theme,
    fonts: &Fonts,
) -> DisplayList {
    let rect = layout.rect;
    let mut list = DisplayList::new(rect.size(), theme.surface);
    let middle = Point::new(rect.x + 20.0, rect.y + tab_search::FIELD_H / 2.0);
    push_magnifier(&mut list, middle, theme.surface_muted);
    list.push(DisplayItem::PushClip {
        rect: layout.field,
        radii: CornerRadii::ZERO,
    });
    if search.field.text().is_empty() {
        push_text(
            &mut list,
            text,
            "Search tabs",
            &fonts.omnibox,
            layout.field.x,
            layout.field,
            theme.surface_muted,
        );
    }
    draw_field_text(
        &mut list,
        text,
        &search.field,
        layout.field,
        &fonts.omnibox,
        true,
        theme.surface_text,
        theme,
    );
    list.push(DisplayItem::PopClip);
    list.push(DisplayItem::Rect {
        rect: Rect::new(rect.x, layout.list.y - 1.0, rect.width, 1.0),
        color: theme.surface_line,
        radii: CornerRadii::ZERO,
    });
    list.push(DisplayItem::PushClip {
        rect: layout.list,
        radii: CornerRadii::ZERO,
    });
    if search.rows.is_empty() {
        let row = Rect::new(rect.x, layout.list.y, rect.width, tab_search::ROW_H);
        push_text(
            &mut list,
            text,
            NO_TABS_FOUND,
            &fonts.omnibox,
            row.x + 16.0,
            row,
            theme.surface_muted,
        );
    }
    for (i, row, r) in search.shown(layout) {
        match row {
            tab_search::Row::Heading(heading) => {
                let line = Rect::new(r.x, r.y + 4.0, r.width, r.height - 4.0);
                let (font, color) = (&fonts.small, theme.surface_muted);
                push_text(&mut list, text, heading, font, r.x + 12.0, line, color);
            }
            tab_search::Row::Entry(entry) => {
                draw_found(&mut list, search, i, entry, r, text, theme, fonts);
            }
        }
    }
    list.push(DisplayItem::PopClip);
    if let Some(thumb) = search.thumb(layout) {
        list.push(DisplayItem::Rect {
            rect: thumb,
            color: theme.surface_line,
            radii: CornerRadii::uniform(1.5),
        });
    }
    push_outline(&mut list, rect, 1.0, 0.0, theme.surface_line);
    list
}

#[allow(clippy::too_many_arguments)]
fn draw_found(
    list: &mut DisplayList,
    search: &Search,
    i: usize,
    entry: &tab_search::Entry,
    r: Rect,
    text: &dyn TextSystem,
    theme: &Theme,
    fonts: &Fonts,
) {
    use tab_search::Part;
    let chosen = search.chosen == Some(i);
    let hover = matches!(search.hover, Some(Part::Row(h) | Part::Close(h)) if h == i);
    if chosen || hover {
        list.push(DisplayItem::Rect {
            rect: Rect::new(r.x + 1.0, r.y, r.width - 2.0, r.height),
            color: theme.button_hover,
            radii: CornerRadii::ZERO,
        });
    }
    if chosen {
        list.push(DisplayItem::Rect {
            rect: Rect::new(r.x + 1.0, r.y + 8.0, 3.0, r.height - 16.0),
            color: theme.accent,
            radii: CornerRadii::ZERO,
        });
    }
    let middle = Point::new(r.x + 20.0, r.y + r.height / 2.0);
    match &entry.url {
        Some(url) => {
            let mark = Mark::of(url, entry.icon.as_ref());
            push_mark(list, middle, mark, theme.surface_muted);
        }
        None => {
            // Two windows, one behind the other.
            let back = Rect::new(middle.x - 3.5, middle.y - 6.5, 10.0, 8.0);
            let front = Rect::new(middle.x - 6.5, middle.y - 2.5, 10.0, 8.0);
            push_outline(list, back, 1.2, 1.5, theme.surface_muted);
            list.push(DisplayItem::Rect {
                rect: front,
                color: if chosen || hover {
                    theme.button_hover
                } else {
                    theme.surface
                },
                radii: CornerRadii::uniform(1.5),
            });
            push_outline(list, front, 1.2, 1.5, theme.surface_muted);
        }
    }
    let mut end = r.max_x() - 12.0;
    if search.shows_close(i) {
        let c = center(tab_search::close_rect(r));
        if search.hover == Some(Part::Close(i)) {
            list.push(DisplayItem::Rect {
                rect: Rect::new(c.x - 11.0, c.y - 11.0, 22.0, 22.0),
                color: theme.surface_line,
                radii: CornerRadii::uniform(11.0),
            });
        }
        list.push(DisplayItem::Icon {
            rect: Rect::new(c.x - 4.0, c.y - 4.0, 8.0, 8.0),
            icon: Icon::Close,
            color: theme.surface_muted,
        });
        end = tab_search::close_rect(r).x;
    }
    if entry.audible || entry.muted {
        end -= 20.0;
        list.push(DisplayItem::Icon {
            rect: Rect::new(end + 4.0, r.y + r.height / 2.0 - 6.0, 12.0, 12.0),
            icon: if entry.muted {
                Icon::SpeakerOff
            } else {
                Icon::Speaker
            },
            color: theme.surface_muted,
        });
    }
    let x = r.x + 40.0;
    let room = (end - 4.0 - x).max(0.0);
    let title = ellipsize(text, &entry.title, &fonts.omnibox, room);
    let (mut top, height) = (r.y + 4.0, 19.0);
    let below = entry.below();
    if below.is_empty() {
        top = r.y + (r.height - height) / 2.0;
    }
    let line = Rect::new(x, top, room, height);
    push_shaped(list, &title, &fonts.omnibox, x, line, theme.surface_text);
    let detail = ellipsize(text, &below, &fonts.small, room);
    let line = Rect::new(x, r.y + 23.0, room, 16.0);
    push_shaped(list, &detail, &fonts.small, x, line, theme.surface_muted);
}

/// Draw the autofill suggestion list at `g` (window CSS px): rows with
/// the value and an optional muted second line (datalist label, password
/// dots), the highlighted row as a surface step, hairlines between the
/// entry, datalist and footer groups, a thin thumb when it scrolls.
/// Rasterize with `scroll = g.rect.origin()`.
pub fn build_suggestions(
    s: &crate::autofill::Suggestions,
    g: &crate::autofill::SuggestGeometry,
    text: &dyn TextSystem,
    theme: &Theme,
) -> DisplayList {
    use crate::autofill::ROW_PAD as PAD;
    let rect = g.rect;
    let mut list = DisplayList::new(rect.size(), theme.surface);
    list.push(DisplayItem::Border {
        rect,
        widths: Edges::all(1.0),
        colors: Edges::all(theme.surface_line),
        styles: Edges::all(BorderStyle::Solid),
        radii: CornerRadii::ZERO,
    });
    let inner = rect.deflate(&Edges::all(1.0));
    list.push(DisplayItem::PushClip {
        rect: inner,
        radii: CornerRadii::ZERO,
    });
    let (main, small) = suggestion_fonts();
    let text_w = (rect.width - 2.0 * PAD).max(1.0);
    for &(i, r) in &g.rows {
        let row = &s.rows[i];
        if s.highlighted() == Some(i) {
            list.push(DisplayItem::Rect {
                rect: Rect::new(inner.x, r.y, inner.width, r.height),
                color: theme.button_hover,
                radii: CornerRadii::ZERO,
            });
        }
        let x = r.x + PAD;
        let value = ellipsize(text, &row.value, &main, text_w);
        if row.label.is_empty() {
            push_shaped(&mut list, &value, &main, x, r, theme.surface_text);
        } else {
            let top = Rect::new(r.x, r.y + 5.0, r.width, 18.0);
            push_shaped(&mut list, &value, &main, x, top, theme.surface_text);
            let label = ellipsize(text, &row.label, &small, text_w);
            let bottom = Rect::new(r.x, r.y + 23.0, r.width, 16.0);
            push_shaped(&mut list, &label, &small, x, bottom, theme.surface_muted);
        }
    }
    for sep in &g.separators {
        list.push(DisplayItem::Rect {
            rect: Rect::new(
                inner.x,
                (sep.y + sep.height / 2.0).floor(),
                inner.width,
                1.0,
            ),
            color: theme.surface_line,
            radii: CornerRadii::ZERO,
        });
    }
    if g.scrollbar
        && let (Some(&(first, _)), Some(&(last, _))) = (g.rows.first(), g.rows.last())
    {
        let n = s.rows.len().max(1) as f32;
        let track = Rect::new(inner.max_x() - 4.0, inner.y + 2.0, 3.0, inner.height - 4.0);
        let h = (track.height * (last + 1 - first) as f32 / n).max(16.0);
        let y =
            track.y + (track.height - h) * first as f32 / (n - (last + 1 - first) as f32).max(1.0);
        list.push(DisplayItem::Rect {
            rect: Rect::new(track.x, y, track.width, h),
            color: theme.surface_muted,
            radii: CornerRadii::uniform(1.5),
        });
    }
    list.push(DisplayItem::PopClip);
    list
}

/// The omnibox key icon (a saved or offered password) at `rect`; `open`:
/// its bubble is showing. Rasterize with `scroll = rect.origin()`.
pub fn build_key_icon(rect: Rect, open: bool, hover: bool, theme: &Theme) -> DisplayList {
    let mut list = DisplayList::new(rect.size(), theme.omnibox);
    if open || hover {
        list.push(DisplayItem::Rect {
            rect,
            color: theme.button_hover,
            radii: CornerRadii::uniform(rect.height / 2.0),
        });
    }
    let c = Point::new(rect.x + rect.width / 2.0, rect.y + rect.height / 2.0);
    let color = theme.icon;
    // Bow: a ring left of centre; shaft and two teeth to the right.
    let bow = Rect::new(c.x - 7.0, c.y - 4.0, 8.0, 8.0);
    list.push(DisplayItem::Border {
        rect: bow,
        widths: Edges::all(1.5),
        colors: Edges::all(color),
        styles: Edges::all(BorderStyle::Solid),
        radii: CornerRadii::uniform(4.0),
    });
    for r in [
        Rect::new(c.x + 1.0, c.y - 0.75, 7.0, 1.5),
        Rect::new(c.x + 6.5, c.y + 0.75, 1.5, 2.5),
        Rect::new(c.x + 3.5, c.y + 0.75, 1.5, 2.0),
    ] {
        list.push(DisplayItem::Rect {
            rect: r,
            color,
            radii: CornerRadii::ZERO,
        });
    }
    list
}

/// Draw the "Save password?" bubble: title and ✕, the username and dotted
/// password rows, the secondary (Never / Not now) and primary (Save /
/// Update, accent) buttons. Rasterize with `scroll = layout.rect.origin()`.
#[expect(clippy::too_many_arguments, reason = "plain drawing helper")]
pub fn build_password_bubble(
    bubble: &crate::autofill::SaveBubble,
    layout: &crate::autofill::BubbleLayout,
    username: &Omnibox,
    username_focused: bool,
    reveal: bool,
    hover: Option<crate::autofill::BubbleHit>,
    text: &dyn TextSystem,
    theme: &Theme,
    fonts: &Fonts,
) -> DisplayList {
    use crate::autofill::BubbleHit as Hit;
    let rect = layout.rect;
    let mut list = DisplayList::new(rect.size(), theme.surface);
    list.push(DisplayItem::Border {
        rect,
        widths: Edges::all(1.0),
        colors: Edges::all(theme.surface_line),
        styles: Edges::all(BorderStyle::Solid),
        radii: CornerRadii::ZERO,
    });
    let title_font = ui_font(15.0, FontWeight::NORMAL);
    push_text(
        &mut list,
        text,
        bubble.title(),
        &title_font,
        layout.title.x,
        layout.title,
        theme.surface_text,
    );
    if hover == Some(Hit::Close) {
        list.push(DisplayItem::Rect {
            rect: layout.close,
            color: theme.button_hover,
            radii: CornerRadii::uniform(4.0),
        });
    }
    let c = Point::new(
        layout.close.x + layout.close.width / 2.0,
        layout.close.y + layout.close.height / 2.0,
    );
    list.push(DisplayItem::Icon {
        rect: Rect::new(c.x - 5.0, c.y - 5.0, 10.0, 10.0),
        icon: Icon::Close,
        color: theme.icon,
    });
    for (label, r) in [
        ("Username", layout.user_label),
        ("Password", layout.pass_label),
    ] {
        push_text(
            &mut list,
            text,
            label,
            &fonts.small,
            r.x,
            r,
            theme.surface_muted,
        );
    }
    // The username is an editable field (hairline box, accent when focused).
    list.push(DisplayItem::Border {
        rect: layout.user_value,
        widths: Edges::all(1.0),
        colors: Edges::all(if username_focused {
            theme.accent
        } else {
            theme.surface_line
        }),
        styles: Edges::all(BorderStyle::Solid),
        radii: CornerRadii::uniform(4.0),
    });
    let area = bubble_field_area(layout);
    list.push(DisplayItem::PushClip {
        rect: area,
        radii: CornerRadii::ZERO,
    });
    draw_field_text(
        &mut list,
        text,
        username,
        area,
        &fonts.omnibox,
        username_focused,
        theme.surface_text,
        theme,
    );
    list.push(DisplayItem::PopClip);
    let password = if reveal {
        bubble.password.as_str()
    } else {
        crate::autofill::DOTS
    };
    let r = Rect::new(
        layout.pass_value.x + 8.0,
        layout.pass_value.y,
        layout.pass_value.width - 8.0,
        layout.pass_value.height,
    );
    let shaped = ellipsize(text, password, &fonts.omnibox, r.width);
    push_shaped(
        &mut list,
        &shaped,
        &fonts.omnibox,
        r.x,
        r,
        theme.surface_text,
    );
    if hover == Some(Hit::Reveal) {
        list.push(DisplayItem::Rect {
            rect: layout.reveal,
            color: theme.button_hover,
            radii: CornerRadii::uniform(4.0),
        });
    }
    push_centered(
        &mut list,
        text,
        if reveal { "Hide" } else { "Show" },
        &fonts.small,
        layout.reveal,
        theme.accent,
    );
    let (primary, secondary) = bubble.buttons();
    let secondary_state = (false, hover == Some(Hit::Secondary));
    push_button(
        &mut list,
        text,
        secondary,
        layout.secondary,
        secondary_state,
        theme,
        fonts,
    );
    push_button(
        &mut list,
        text,
        primary,
        layout.primary,
        (true, false),
        theme,
        fonts,
    );
    list
}

/// The text of the address bubble's third answer.
pub const NEVER_FOR_SITE: &str = "Never for this site";

/// The omnibox pin icon (an address is offered for saving) at `rect`.
/// Rasterize with `scroll = rect.origin()`.
pub fn build_pin_icon(rect: Rect, open: bool, hover: bool, theme: &Theme) -> DisplayList {
    let mut list = DisplayList::new(rect.size(), theme.omnibox);
    let mut behind = theme.omnibox;
    if open || hover {
        behind = theme.button_hover;
        list.push(DisplayItem::Rect {
            rect,
            color: behind,
            radii: CornerRadii::uniform(rect.height / 2.0),
        });
    }
    // A round head running into a point below, with a hole.
    let c = Point::new(rect.x + rect.width / 2.0, rect.y + rect.height / 2.0 - 2.0);
    let r = 5.5;
    let mut points: Vec<Point> = (0..=24)
        .map(|i| {
            let a = std::f32::consts::PI * (0.85 + 1.3 * i as f32 / 24.0);
            Point::new(c.x + r * a.cos(), c.y + r * a.sin())
        })
        .collect();
    points.push(Point::new(c.x, c.y + 10.0));
    list.push(DisplayItem::PushClipPolygon {
        points: points.into(),
    });
    list.push(DisplayItem::Rect {
        rect: Rect::new(c.x - r, c.y - r, 2.0 * r, r + 10.0),
        color: theme.icon,
        radii: CornerRadii::ZERO,
    });
    list.push(DisplayItem::PopClip);
    list.push(DisplayItem::Rect {
        rect: Rect::new(c.x - 2.0, c.y - 2.0, 4.0, 4.0),
        color: behind,
        radii: CornerRadii::uniform(2.0),
    });
    list
}

/// A bubble's flat button: hairline, or filled with the accent.
fn push_button(
    list: &mut DisplayList,
    text: &dyn TextSystem,
    label: &str,
    rect: Rect,
    (primary, hover): (bool, bool),
    theme: &Theme,
    fonts: &Fonts,
) {
    let radii = CornerRadii::uniform(4.0);
    if primary || hover {
        list.push(DisplayItem::Rect {
            rect,
            color: if primary {
                theme.accent
            } else {
                theme.button_hover
            },
            radii,
        });
    }
    if !primary {
        list.push(DisplayItem::Border {
            rect,
            widths: Edges::all(1.0),
            colors: Edges::all(theme.surface_line),
            styles: Edges::all(BorderStyle::Solid),
            radii,
        });
    }
    let color = if primary {
        theme.highlight_text
    } else {
        theme.accent
    };
    push_centered(list, text, label, &fonts.omnibox, rect, color);
}

/// Draw the "Save address?" bubble: title and ✕, the address with an Edit
/// button (or its form), and the answers. Rasterize with
/// `scroll = layout.rect.origin()`.
pub fn build_address_bubble(
    bubble: &crate::address_bubble::AddressBubble,
    layout: &crate::address_bubble::AddressLayout,
    hover: Option<crate::address_bubble::AddressHit>,
    text: &dyn TextSystem,
    theme: &Theme,
    fonts: &Fonts,
) -> DisplayList {
    use crate::address_bubble::{AddressHit as Hit, AddressLayout, FORM};
    let rect = layout.rect;
    let mut list = DisplayList::new(rect.size(), theme.surface);
    let hairline = |rect: Rect, color: Color, radius: f32| DisplayItem::Border {
        rect,
        widths: Edges::all(1.0),
        colors: Edges::all(color),
        styles: Edges::all(BorderStyle::Solid),
        radii: CornerRadii::uniform(radius),
    };
    list.push(hairline(rect, theme.surface_line, 0.0));
    push_text(
        &mut list,
        text,
        bubble.title(),
        &ui_font(15.0, FontWeight::NORMAL),
        layout.title.x,
        layout.title,
        theme.surface_text,
    );
    let hovered = |list: &mut DisplayList, part: Hit, rect: Rect| {
        if hover == Some(part) {
            list.push(DisplayItem::Rect {
                rect,
                color: theme.button_hover,
                radii: CornerRadii::uniform(4.0),
            });
        }
    };
    hovered(&mut list, Hit::Close, layout.close);
    let c = layout.close;
    list.push(DisplayItem::Icon {
        rect: Rect::new(
            c.x + (c.width - 10.0) / 2.0,
            c.y + (c.height - 10.0) / 2.0,
            10.0,
            10.0,
        ),
        icon: Icon::Close,
        color: theme.icon,
    });
    let cut = |list: &mut DisplayList, s: &str, font: &FontDescriptor, r: Rect, color: Color| {
        let shaped = ellipsize(text, s, font, r.width);
        push_shaped(list, &shaped, font, r.x, r, color);
    };
    for (line, r) in bubble.lines().iter().zip(&layout.lines) {
        let top = Rect::new(r.x, r.y, r.width, 24.0);
        cut(
            &mut list,
            &line.text,
            &fonts.omnibox,
            top,
            theme.surface_text,
        );
        if let Some(before) = &line.before {
            let below = Rect::new(r.x, r.y + 22.0, r.width, 16.0);
            let before = format!("Saved: {before}");
            cut(&mut list, &before, &fonts.small, below, theme.surface_muted);
        }
    }
    if let Some(r) = layout.edit {
        hovered(&mut list, Hit::Edit, r);
        push_centered(&mut list, text, "Edit", &fonts.small, r, theme.accent);
    }
    if let Some(form) = &bubble.form {
        for &(i, label, value) in &layout.fields {
            let focused = form.focused == Some(i);
            let label_text = FORM[i].1;
            cut(
                &mut list,
                label_text,
                &fonts.small,
                label,
                theme.surface_muted,
            );
            let line = if focused {
                theme.accent
            } else {
                theme.surface_line
            };
            list.push(hairline(value, line, 4.0));
            let area = AddressLayout::field_area(value);
            list.push(DisplayItem::PushClip {
                rect: area,
                radii: CornerRadii::ZERO,
            });
            draw_field_text(
                &mut list,
                text,
                &form.fields[i],
                area,
                &fonts.omnibox,
                focused,
                theme.surface_text,
                theme,
            );
            list.push(DisplayItem::PopClip);
        }
        if let Some(problem) = form.problem {
            let r = layout.problem;
            // The mark takes the color, the text stays readable.
            list.push(DisplayItem::Rect {
                rect: Rect::new(r.x, r.y + 4.0, 3.0, r.height - 6.0),
                color: theme.warning,
                radii: CornerRadii::ZERO,
            });
            let words = Rect::new(r.x + 12.0, r.y, r.width - 12.0, r.height);
            cut(&mut list, problem, &fonts.small, words, theme.surface_text);
        }
    }
    if let Some(r) = layout.never {
        hovered(&mut list, Hit::Never, r);
        push_centered(
            &mut list,
            text,
            NEVER_FOR_SITE,
            &fonts.small,
            r,
            theme.accent,
        );
    }
    let (accept, decline) = bubble.buttons();
    let decline_state = (false, hover == Some(Hit::Decline));
    push_button(
        &mut list,
        text,
        decline,
        layout.decline,
        decline_state,
        theme,
        fonts,
    );
    push_button(
        &mut list,
        text,
        accept,
        layout.accept,
        (true, false),
        theme,
        fonts,
    );
    list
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

/// `s` shaped in `font`, cut at a cluster boundary and ended with "…" when
/// it is wider than `max_w`.
pub(crate) fn ellipsize(
    text: &dyn TextSystem,
    s: &str,
    font: &FontDescriptor,
    max_w: f32,
) -> ShapedText {
    let shaped = text.shape(s, font);
    if shaped.width <= max_w {
        return shaped;
    }
    let room = max_w - text.shape("\u{2026}", font).width;
    // Longest prefix (ending at a cluster boundary) that fits `room`.
    let (mut end, mut acc) = (0usize, 0.0f32);
    for g in &shaped.glyphs {
        let c = (g.cluster as usize).min(s.len());
        if c > end && s.is_char_boundary(c) {
            if acc > room {
                break;
            }
            end = c;
        }
        acc += g.x_advance;
    }
    let mut cut = s[..end].trim_end().to_owned();
    cut.push('\u{2026}');
    text.shape(&cut, font)
}

/// Shape and draw `s` starting at `x`, vertically centred in `bounds`.
pub(crate) fn push_text(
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

pub(crate) fn push_centered(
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

pub(crate) fn push_shaped(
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
                cluster: 0,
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

    static THEME: std::sync::LazyLock<Theme> = std::sync::LazyLock::new(crate::theme::light);

    #[test]
    fn pinned_tabs_take_the_room_of_their_icon() {
        let options = LayoutOptions {
            pinned: 2,
            ..LayoutOptions::default()
        };
        let l = ChromeLayout::new(1000.0, 4, &options);
        assert_eq!(l.tabs[1].width, PINNED_TAB_W);
        assert_eq!(l.tabs[2].x, l.tabs[1].max_x());
        // There is nothing to close them with.
        let at = ChromeLayout::close_button(l.tabs[0]);
        assert_eq!(l.hit(Point::new(at.x + 12.0, at.y + 8.0), 0), Hit::Tab(0));
        let l = ChromeLayout::new(1000.0, 60, &options);
        assert_eq!(l.tabs[2].width, MIN_TAB_W);
        assert!(l.max_tab_scroll > 0.0);
    }

    #[test]
    fn layout_and_hit_testing() {
        let l = ChromeLayout::new(1000.0, 3, &LayoutOptions::default());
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
        assert_eq!(l.hit(Point::new(l.menu.x + 4.0, 55.0), 0), Hit::Menu);
        // Strip space between the new-tab button and the caption buttons.
        let gap_x = l.width - l.caption.reserved_width() - 4.0;
        assert!(gap_x > l.new_tab.max_x());
        assert_eq!(l.hit(Point::new(gap_x, 20.0), 0), Hit::Drag);
        assert!(
            l.omnibox.max_x() < l.menu.x,
            "omnibox leaves room for the menu"
        );
        assert_eq!(
            l.hit(Point::new(990.0, 20.0), 0),
            Hit::Caption(CaptionButton::Close)
        );
        assert_eq!(l.hit(Point::new(990.0, 55.0), 0), Hit::None);

        // Many tabs shrink; narrow inactive tabs hide their close button.
        let l = ChromeLayout::new(500.0, 4, &LayoutOptions::default());
        let avail = 500.0 - l.caption.reserved_width() - STRIP_LEFT - 72.0;
        assert!((l.tabs[0].width - avail / 4.0).abs() < 1e-3);
        let l = ChromeLayout::new(800.0, 9, &LayoutOptions::default());
        assert!(l.tabs[0].width < 72.0 && l.max_tab_scroll == 0.0);
        assert!(
            l.new_tab.x >= l.tabs[8].max_x(),
            "new-tab button follows the last tab"
        );
        let close = ChromeLayout::close_button(l.tabs[1]);
        assert_eq!(
            l.hit(Point::new(close.x + 4.0, close.y + 4.0), 0),
            Hit::Tab(1)
        );
        assert_eq!(l.hit(Point::new(l.site_icon().x + 3.0, 55.0), 0), Hit::Site);
    }

    #[test]
    fn more_tabs_than_fit_scroll_and_stay_out_of_the_buttons() {
        let at = |tab_scroll| {
            let options = LayoutOptions {
                tab_scroll,
                ..LayoutOptions::default()
            };
            ChromeLayout::new(1000.0, 80, &options)
        };
        let l = at(0.0);
        assert_eq!(l.tabs[0].width, MIN_TAB_W);
        assert!(l.new_tab.x >= l.strip.max_x());
        assert!(l.new_tab.max_x() <= 1000.0 - l.caption.reserved_width());
        assert_eq!(l.hit(Point::new(l.new_tab.x + 5.0, 20.0), 0), Hit::NewTab);
        assert_eq!(l.scroll_to_tab(0), 0.0);
        // Any tab can be brought into view, from wherever the strip is.
        for from in [0.0, 1500.0, l.max_tab_scroll, 1e9] {
            for idx in [0, 1, 40, 78, 79] {
                let shown = at(at(from).scroll_to_tab(idx));
                let tab = shown.tabs[idx];
                assert!(tab.x >= shown.strip.x - 0.01, "{idx} from {from}");
                assert!(
                    tab.max_x() <= shown.strip.max_x() + 0.01,
                    "{idx} from {from}"
                );
                let middle = Point::new(tab.x + 20.0, 20.0);
                assert_eq!(shown.hit(middle, idx), Hit::Tab(idx));
                assert_eq!(shown.scroll_to_tab(idx), at(from).scroll_to_tab(idx));
            }
        }
    }

    #[test]
    fn narrow_tabs_bring_the_search_button() {
        let at = |n| ChromeLayout::new(1000.0, n, &LayoutOptions::default());
        assert_eq!(at(4).search, None);
        for n in [9, 80] {
            let l = at(n);
            let button = l.search.expect("narrow tabs");
            assert!(button.x >= l.new_tab.max_x());
            assert!(button.max_x() <= 1000.0 - l.caption.reserved_width());
            let middle = Point::new(button.x + 12.0, 20.0);
            assert_eq!(l.hit(middle, 0), Hit::SearchTabs);
        }
    }

    #[test]
    fn groups_stand_in_front_of_their_tabs() {
        let group = |first, count, label_w, folded| GroupPlace {
            first,
            count,
            label_w,
            folded,
        };
        let groups = [group(1, 2, 40.0, false), group(3, 4, 0.0, true)];
        let options = LayoutOptions {
            groups: &groups,
            ..LayoutOptions::default()
        };
        let l = ChromeLayout::new(1000.0, 8, &options);
        let (named, bare) = (l.groups[0], l.groups[1]);
        assert_eq!(l.tabs[0].max_x(), named.slot.x);
        assert_eq!(named.slot.max_x(), l.tabs[1].x);
        assert_eq!(named.label.width, 40.0 + 2.0 * GROUP_PAD);
        assert_eq!((named.end, named.end), (l.tabs[2].max_x(), bare.slot.x));
        // Four tabs are folded away: they take no room and are nowhere.
        assert!(l.tabs[3..7].iter().all(|t| t.width == 0.0));
        assert_eq!(l.tabs[7].x, bare.slot.max_x());
        assert_eq!(l.tabs[7].width, MAX_TAB_W.min(l.tabs[0].width));
        let hit = |r: Rect| l.hit(Point::new(r.x + r.width / 2.0, 20.0), 0);
        assert_eq!(hit(named.label), Hit::Group(0));
        assert_eq!(hit(bare.label), Hit::Group(1));
        assert_eq!(hit(l.tabs[7]), Hit::Tab(7));
        assert!(l.new_tab.x > l.tabs[7].max_x());
        // So many that they scroll: the last one can still be reached.
        let l = ChromeLayout::new(1000.0, 200, &options);
        let options = LayoutOptions {
            tab_scroll: l.scroll_to_tab(199),
            ..options
        };
        let l = ChromeLayout::new(1000.0, 200, &options);
        assert!(l.tabs[199].max_x() <= l.strip.max_x() + 0.01);
        assert_eq!(l.tab_scroll, l.max_tab_scroll);
        assert_eq!(group_text(" Work ", None), "Work");
        assert_eq!(group_text("Work", Some(3)), "Work \u{00b7} 3");
        assert_eq!(group_text("", Some(3)), "3");
    }

    #[test]
    fn small_windows_have_a_title_and_an_address() {
        let options = LayoutOptions {
            small: true,
            ..LayoutOptions::default()
        };
        let l = ChromeLayout::new(300.0, 1, &options);
        assert_eq!(l.height, SMALL_CHROME_H);
        let at = |x, y| l.hit(Point::new(x, y), 0);
        assert_eq!(at(20.0, 10.0), Hit::Drag);
        assert_eq!(at(20.0, 52.0), Hit::Site);
        assert_eq!(at(150.0, 52.0), Hit::None, "nobody edits the address");
        assert!(matches!(at(290.0, 10.0), Hit::Caption(_)));
        // The end of a long address is what shows.
        let omnibox = Omnibox::new();
        let address = format!("{}evil.test", "www.bank.test.".repeat(9));
        let view = ChromeView {
            tabs: vec![TabView {
                title: "Sign in",
                loading: false,
                audible: false,
                muted: false,
                capturing: false,
                sharing: false,
                icon: Mark::Site,
            }],
            groups: Vec::new(),
            strip_focus: None,
            active: 0,
            can_back: false,
            can_forward: false,
            loading: false,
            omnibox: &omnibox,
            url_text: &address,
            connection: Connection::NotSecure,
            hover: Hit::None,
            theme: &THEME,
            caption: CaptionState::default(),
            bookmarks: &[],
            bookmark_icons: &[],
            download_progress: None,
            downloads_open: false,
            searching: false,
            bookmarked: None,
            shares: Vec::new(),
        };
        let list = build_chrome(&l, &view, &FixedWidthText, &Fonts::default());
        let ends = list.items.iter().filter_map(|i| match i {
            DisplayItem::Glyphs { glyphs, .. } if glyphs.len() == address.len() => {
                Some(glyphs.last()?.x)
            }
            _ => None,
        });
        let ends: Vec<f32> = ends.collect();
        assert!(
            matches!(ends[..], [x] if x > 200.0 && x < 300.0),
            "{ends:?}"
        );
    }

    #[test]
    fn chrome_list_is_balanced_and_draws_text() {
        let l = ChromeLayout::new(800.0, 2, &LayoutOptions::default());
        let mut o = Omnibox::new();
        let fonts = Fonts::default();
        fn view(o: &Omnibox) -> ChromeView<'_> {
            ChromeView {
                tabs: vec![
                    TabView {
                        title: "Example",
                        icon: Mark::Site,
                        loading: true,
                        audible: false,
                        muted: false,
                        capturing: false,
                        sharing: false,
                    },
                    TabView {
                        title: "Other",
                        icon: Mark::Site,
                        loading: false,
                        audible: false,
                        muted: false,
                        capturing: false,
                        sharing: false,
                    },
                ],
                groups: Vec::new(),
                strip_focus: None,
                active: 0,
                can_back: true,
                can_forward: false,
                loading: true,
                omnibox: o,
                url_text: "https://example.com/",
                connection: Connection::Secure,
                hover: Hit::Tab(1),
                theme: &THEME,
                caption: CaptionState::default(),
                bookmarks: &[],
                bookmark_icons: &[],
                download_progress: None,
                downloads_open: false,
                searching: false,
                bookmarked: None,
                shares: Vec::new(),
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
                .any(|i| matches!(i, DisplayItem::Rect { color, .. } if *color == THEME.selection))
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
    fn a_tab_that_captures_shows_a_dot_even_while_it_loads() {
        let l = ChromeLayout::new(800.0, 1, &LayoutOptions::default());
        let o = Omnibox::new();
        let fonts = Fonts::default();
        let dots = |loading, capturing| {
            let view = ChromeView {
                tabs: vec![TabView {
                    title: "Call",
                    icon: Mark::Site,
                    loading,
                    audible: true,
                    muted: false,
                    capturing,
                    sharing: false,
                }],
                groups: Vec::new(),
                strip_focus: None,
                active: 0,
                can_back: false,
                can_forward: false,
                loading,
                omnibox: &o,
                url_text: "",
                connection: Connection::Secure,
                hover: Hit::None,
                theme: &THEME,
                caption: CaptionState::default(),
                bookmarks: &[],
                bookmark_icons: &[],
                download_progress: None,
                downloads_open: false,
                searching: false,
                bookmarked: None,
                shares: Vec::new(),
            };
            build_chrome(&l, &view, &FixedWidthText, &fonts)
                .items
                .iter()
                .filter(|i| matches!(i, DisplayItem::Rect { color, .. } if *color == THEME.capture))
                .count()
        };
        assert_eq!(dots(false, true), 1);
        assert_eq!(dots(true, true), 1);
        assert_eq!(dots(false, false), 0);
    }

    #[test]
    fn audible_tab_draws_a_speaker_before_the_title() {
        let l = ChromeLayout::new(800.0, 1, &LayoutOptions::default());
        let o = Omnibox::new();
        let fonts = Fonts::default();
        let tabs = |audible| {
            vec![TabView {
                title: "Playing",
                icon: Mark::Site,
                loading: false,
                audible,
                muted: false,
                capturing: false,
                sharing: false,
            }]
        };
        let view = |audible| ChromeView {
            tabs: tabs(audible),
            groups: Vec::new(),
            strip_focus: None,
            active: 0,
            can_back: false,
            can_forward: false,
            loading: false,
            omnibox: &o,
            url_text: "",
            connection: Connection::Secure,
            hover: Hit::None,
            theme: &THEME,
            caption: CaptionState::default(),
            bookmarks: &[],
            bookmark_icons: &[],
            download_progress: None,
            downloads_open: false,
            searching: false,
            bookmarked: None,
            shares: Vec::new(),
        };
        let speakers = |list: &DisplayList| {
            list.items
                .iter()
                .filter(|i| {
                    matches!(
                        i,
                        DisplayItem::Icon {
                            icon: Icon::Speaker,
                            ..
                        }
                    )
                })
                .count()
        };
        assert_eq!(
            speakers(&build_chrome(&l, &view(true), &FixedWidthText, &fonts)),
            1
        );
        assert_eq!(
            speakers(&build_chrome(&l, &view(false), &FixedWidthText, &fonts)),
            0
        );
    }

    #[test]
    fn status_bubble_sits_bottom_left() {
        let page = Rect::new(0.0, CHROME_H, 800.0, 500.0);
        let (list, rect) = build_status_bubble(
            "https://example.com/x",
            page,
            &FixedWidthText,
            &THEME,
            &Fonts::default(),
        );
        assert_eq!(rect.max_y(), page.max_y());
        assert_eq!(rect.x, 0.0);
        assert!(rect.width <= 480.0);
        assert_eq!(list.background, THEME.status_bubble);
    }

    fn glyph_runs(list: &DisplayList) -> usize {
        list.items
            .iter()
            .filter(|i| matches!(i, DisplayItem::Glyphs { .. }))
            .count()
    }

    #[test]
    fn validation_bubble_below_anchor_two_lines_max() {
        let page = Rect::new(0.0, CHROME_H, 800.0, 500.0);
        let anchor = Rect::new(100.0, 200.0, 150.0, 24.0);
        let fonts = Fonts::default();
        let (list, rect) = build_validation_bubble(
            "Please fill out this field.",
            anchor,
            page,
            &FixedWidthText,
            &THEME,
            &fonts,
        );
        assert!(rect.y >= anchor.max_y() && rect.x == anchor.x);
        assert!(rect.width <= BUBBLE_W);
        assert_eq!(glyph_runs(&list), 2, "the mark's '!' and one line");
        let long = "word ".repeat(80);
        let (list, _) =
            build_validation_bubble(&long, anchor, page, &FixedWidthText, &THEME, &fonts);
        assert_eq!(glyph_runs(&list), 3, "at most two lines");
        // No room below: above the anchor.
        let low = Rect::new(100.0, page.max_y() - 10.0, 150.0, 10.0);
        let (_, rect) = build_validation_bubble("x", low, page, &FixedWidthText, &THEME, &fonts);
        assert!(rect.max_y() <= low.y);
    }

    #[test]
    fn select_popup_draws_visible_rows_and_highlight() {
        use lumen_common::msg::{SelectPopup, SelectPopupItem};
        let items = (0..30)
            .map(|i| SelectPopupItem {
                label: format!("a longer option label {i}"),
                group: i == 0,
                indented: i > 0,
                enabled: true,
            })
            .collect();
        let mut popup = Popup::new(SelectPopup {
            anchor: Rect::new(10.0, 100.0, 80.0, 20.0),
            items,
            selected: Some(3),
            font_size: 13.0,
        });
        let window = Rect::new(0.0, 0.0, 800.0, 600.0);
        let w = popup_content_width(&popup, &FixedWidthText);
        assert!(w > 80.0, "labels wider than the select");
        let g = popup.place(Rect::new(10.0, 100.0, 80.0, 20.0), window, w);
        assert!(g.scrollbar && g.rect.width > 80.0);
        let list = build_select_popup(&popup, &g, &FixedWidthText, &THEME);
        assert_eq!(glyph_runs(&list), crate::popup::MAX_ROWS);
        let highlight = list
            .items
            .iter()
            .any(|i| matches!(i, DisplayItem::Rect { color, .. } if *color == THEME.highlight));
        assert!(highlight);
    }

    #[test]
    fn preedit_box_sits_at_the_caret() {
        let caret = Rect::new(120.0, 300.0, 1.0, 18.0);
        let window = Rect::new(0.0, 0.0, 800.0, 600.0);
        let (list, rect) = build_preedit("にほん", Some(3), caret, window, &FixedWidthText, &THEME);
        assert_eq!(rect.x, 120.0);
        assert!(rect.y <= caret.y && rect.max_y() >= caret.max_y());
        assert_eq!(glyph_runs(&list), 1);
        // Underline + IME cursor.
        let rects = list
            .items
            .iter()
            .filter(|i| matches!(i, DisplayItem::Rect { .. }))
            .count();
        assert_eq!(rects, 2);
    }

    fn dialog(kind: lumen_common::msg::DialogKind, message: &str) -> Dialog {
        Dialog::new(
            lumen_common::msg::DialogRequest {
                kind,
                message: message.into(),
                default_text: "abc".into(),
            },
            "a.test".into(),
        )
    }

    #[test]
    fn dialog_layout_hits_and_draws() {
        use lumen_common::msg::DialogKind;
        let fonts = Fonts::default();
        let page = Rect::new(0.0, CHROME_H, 1000.0, 600.0);
        let alert = dialog(DialogKind::Alert, "hello");
        let l = DialogLayout::new(page, &alert, &FixedWidthText, &fonts);
        assert!(l.cancel.is_none() && l.field.is_none());
        assert!(page.contains(l.rect.origin()) && l.rect.max_x() <= page.max_x());
        assert_eq!(l.rect.x, ((1000.0 - DIALOG_W) / 2.0f32).round(), "centred");
        let centre = |r: Rect| Point::new(r.x + r.width / 2.0, r.y + r.height / 2.0);
        assert_eq!(l.hit(centre(l.ok)), DialogHit::Ok);
        assert_eq!(
            l.hit(Point::new(l.rect.x + 2.0, l.rect.y + 2.0)),
            DialogHit::Card
        );
        assert_eq!(l.hit(Point::new(5.0, page.max_y() - 5.0)), DialogHit::None);

        let prompt = dialog(DialogKind::Prompt, "name?");
        let l = DialogLayout::new(page, &prompt, &FixedWidthText, &fonts);
        let (cancel, field) = (l.cancel.unwrap(), l.field.unwrap());
        assert_eq!(l.hit(centre(cancel)), DialogHit::Cancel);
        assert_eq!(l.hit(centre(field)), DialogHit::Field);
        assert!(cancel.max_x() < l.ok.x && field.max_y() < l.ok.y);
        let area = l.field_text_rect().unwrap();
        let f = prompt.field().unwrap();
        assert_eq!(
            dialog_field_offset_at(&l, f, &FixedWidthText, &fonts, area.x),
            0
        );
        assert_eq!(
            dialog_field_offset_at(&l, f, &FixedWidthText, &fonts, area.max_x()),
            3
        );

        let list = build_dialog(&l, &prompt, true, &FixedWidthText, &THEME, &fonts);
        let count = |pred: fn(&DisplayItem) -> bool| list.items.iter().filter(|i| pred(i)).count();
        assert_eq!(
            count(|i| matches!(i, DisplayItem::PushClip { .. })),
            count(|i| matches!(i, DisplayItem::PopClip))
        );
        let glyphs: usize = list
            .items
            .iter()
            .map(|i| match i {
                DisplayItem::Glyphs { glyphs, .. } => glyphs.len(),
                _ => 0,
            })
            .sum();
        let expected = ["a.test says", "name?", "abc", "OK", "Cancel"];
        let chars: usize = expected.iter().map(|s| s.replace(' ', "").len()).sum();
        assert!(glyphs >= chars, "{glyphs} glyphs");
        assert!(
            list.items
                .iter()
                .any(|i| matches!(i, DisplayItem::Rect { color, .. } if *color == THEME.selection)),
            "the default text starts selected"
        );
    }

    #[test]
    fn dialog_messages_wrap_and_are_capped() {
        let font = Fonts::default().omnibox;
        // FixedWidthText: 7 px per char at 14 px.
        let lines = wrap_lines("aaaa bbbb cccc\nd", 62.0, &FixedWidthText, &font, 12);
        assert_eq!(lines, ["aaaa", "bbbb", "cccc", "d"]);
        let lines = wrap_lines("aaaa bb cc", 60.0, &FixedWidthText, &font, 12);
        assert_eq!(lines, ["aaaa bb", "cc"]);
        let lines = wrap_lines(&"x".repeat(25), 70.0, &FixedWidthText, &font, 12);
        assert_eq!(
            lines,
            ["xxxxxxxxxx", "xxxxxxxxxx", "xxxxx"],
            "long words break"
        );
        let lines = wrap_lines(&"w ".repeat(100), 7.0, &FixedWidthText, &font, 3);
        assert_eq!(lines, ["w", "w", "w\u{2026}"]);
        assert_eq!(wrap_lines("", 70.0, &FixedWidthText, &font, 3), [""]);
    }

    fn bar(n: usize) -> Vec<BarItem> {
        (0..n)
            .map(|i| BarItem {
                title: if i == 1 {
                    String::new()
                } else {
                    format!("Bookmark number {i} with a rather long title")
                },
                url: Url::parse(&format!("https://site{i}.test/")).unwrap(),
            })
            .collect()
    }

    #[test]
    fn bookmarks_bar_layout_and_hits() {
        let hidden = ChromeLayout::new(1000.0, 2, &LayoutOptions::default());
        assert_eq!(hidden.height, CHROME_H);
        assert!(hidden.bookmarks.is_empty() && !hidden.has_bookmarks_bar());

        let options = LayoutOptions {
            bookmarks_bar: Some(3),
            downloads: false,
            incognito: false,
            shares: 0,
            tab_scroll: 0.0,
            offers: 0,
            small: false,
            pinned: 0,
            groups: &[],
        };
        let l = ChromeLayout::new(1000.0, 2, &options);
        assert_eq!(l.height, CHROME_H + BOOKMARKS_BAR_H);
        assert_eq!(l.bookmarks.len(), 3);
        for (i, r) in l.bookmarks.iter().enumerate() {
            assert!(r.width <= BAR_ITEM_MAX_W);
            assert!(r.y >= CHROME_H && r.max_y() <= l.height);
            let p = Point::new(r.x + r.width / 2.0, r.y + r.height / 2.0);
            assert_eq!(l.hit(p, 0), Hit::Bookmark(i));
        }
        // Bar background past the last item, and the toolbar above it.
        assert_eq!(l.hit(Point::new(900.0, CHROME_H + 14.0), 0), Hit::None);
        assert_eq!(l.hit(Point::new(20.0, 55.0), 0), Hit::Back);
        // An empty bar still takes its row.
        let empty = ChromeLayout::new(
            1000.0,
            1,
            &LayoutOptions {
                bookmarks_bar: Some(0),
                downloads: false,
                incognito: false,
                shares: 0,
                tab_scroll: 0.0,
                offers: 0,
                small: false,
                pinned: 0,
                groups: &[],
            },
        );
        assert_eq!(empty.height, CHROME_H + BOOKMARKS_BAR_H);
        // Many items shrink to the minimum, then the overflow is hidden.
        let many = ChromeLayout::new(
            800.0,
            1,
            &LayoutOptions {
                bookmarks_bar: Some(50),
                downloads: false,
                incognito: false,
                shares: 0,
                tab_scroll: 0.0,
                offers: 0,
                small: false,
                pinned: 0,
                groups: &[],
            },
        );
        assert!(!many.bookmarks.is_empty() && many.bookmarks.len() < 50);
        assert!(
            many.bookmarks
                .iter()
                .all(|r| r.width >= BAR_ITEM_MIN_W && r.max_x() <= 800.0)
        );
    }

    #[test]
    fn bookmarks_bar_draws_ellipsized_titles() {
        let items = bar(3);
        let l = ChromeLayout::new(
            1000.0,
            1,
            &LayoutOptions {
                bookmarks_bar: Some(items.len()),
                downloads: false,
                incognito: false,
                shares: 0,
                tab_scroll: 0.0,
                offers: 0,
                small: false,
                pinned: 0,
                groups: &[],
            },
        );
        let o = Omnibox::new();
        let view = ChromeView {
            tabs: vec![TabView {
                title: "Tab",
                icon: Mark::Site,
                loading: false,
                audible: false,
                muted: false,
                capturing: false,
                sharing: false,
            }],
            groups: Vec::new(),
            strip_focus: None,
            active: 0,
            can_back: false,
            can_forward: false,
            loading: false,
            omnibox: &o,
            url_text: "",
            connection: Connection::Secure,
            hover: Hit::Bookmark(2),
            theme: &THEME,
            caption: CaptionState::default(),
            bookmarks: &items,
            bookmark_icons: &[],
            download_progress: None,
            downloads_open: false,
            searching: false,
            bookmarked: None,
            shares: Vec::new(),
        };
        let list = build_chrome(&l, &view, &FixedWidthText, &Fonts::default());
        let runs: Vec<usize> = list
            .items
            .iter()
            .filter_map(|i| match i {
                DisplayItem::Glyphs { color, glyphs, .. }
                    if *color == THEME.bookmark_text && glyphs[0].y > CHROME_H =>
                {
                    Some(glyphs.len())
                }
                _ => None,
            })
            .collect();
        // 12 px font: 6 px per char; 120 px of text room → 19 chars + "…".
        let cut = "Bookmark number 0 w\u{2026}".chars().count();
        assert_eq!(runs, [cut, "https://site1.test/".len(), cut]);
        let hovered = list.items.iter().any(
            |i| matches!(i, DisplayItem::Rect { rect, color, .. } if *rect == l.bookmarks[2] && *color == THEME.button_hover),
        );
        assert!(hovered);
        // The chrome's bottom line moves below the bar.
        assert!(list.items.iter().any(|i| matches!(
            i,
            DisplayItem::Rect { rect, color, .. }
                if *color == THEME.toolbar_line && rect.max_y() == l.height
        )));
        let shaped = ellipsize(&FixedWidthText, "short", &Fonts::default().tab, 144.0);
        assert_eq!(shaped.glyphs.len(), 5, "fits: unchanged");
    }

    /// Every color a list paints with.
    fn colors_of(list: &DisplayList) -> Vec<Color> {
        let mut out = vec![list.background];
        for item in &list.items {
            match item {
                DisplayItem::Rect { color, .. }
                | DisplayItem::Glyphs { color, .. }
                | DisplayItem::Icon { color, .. } => out.push(*color),
                DisplayItem::Border { colors, .. } => {
                    out.extend([colors.top, colors.right, colors.bottom, colors.left]);
                }
                _ => {}
            }
        }
        out
    }

    #[test]
    fn every_builder_paints_only_palette_colors() {
        use crate::theme::{ThemeId, resolve};
        use lumen_common::msg::{DialogKind, SelectPopup, SelectPopupItem};
        use lumen_common::style::ColorScheme;
        let fonts = Fonts::default();
        let items = bar(4);
        let page = Rect::new(0.0, CHROME_H, 1000.0, 600.0);
        for id in ThemeId::ALL {
            for os in [ColorScheme::Light, ColorScheme::Dark] {
                let theme = resolve(id, os);
                let palette = theme.colors();
                let check = |what: &str, list: &DisplayList| {
                    for c in colors_of(list) {
                        assert!(palette.contains(&c), "{id:?}/{os:?} {what}: {c:?}");
                    }
                };
                let l = ChromeLayout::new(
                    1000.0,
                    3,
                    &LayoutOptions {
                        bookmarks_bar: Some(items.len()),
                        downloads: false,
                        incognito: false,
                        shares: 0,
                        tab_scroll: 0.0,
                        offers: 0,
                        small: false,
                        pinned: 0,
                        groups: &[],
                    },
                );
                let mut o = Omnibox::new();
                for (focused, active, hover) in [
                    (false, true, Hit::Tab(1)),
                    (true, false, Hit::Bookmark(0)),
                    (false, true, Hit::CloseTab(2)),
                    (false, false, Hit::Omnibox),
                ] {
                    if focused {
                        o.focus("abc");
                    }
                    let view = ChromeView {
                        tabs: ["A", "B", "C"]
                            .map(|title| TabView {
                                title,
                                icon: Mark::Site,
                                loading: title == "A",
                                audible: false,
                                muted: false,
                                capturing: false,
                                sharing: false,
                            })
                            .to_vec(),
                        groups: Vec::new(),
                        strip_focus: None,
                        active: 0,
                        can_back: true,
                        can_forward: false,
                        loading: true,
                        omnibox: &o,
                        url_text: "",
                        connection: Connection::Secure,
                        hover,
                        theme: &theme,
                        caption: CaptionState {
                            active,
                            ..CaptionState::default()
                        },
                        bookmarks: &items,
                        bookmark_icons: &[],
                        download_progress: None,
                        downloads_open: false,
                        searching: false,
                        bookmarked: None,
                        shares: Vec::new(),
                    };
                    let list = build_chrome(&l, &view, &FixedWidthText, &fonts);
                    check("chrome", &list);
                    let bg = if active {
                        theme.frame
                    } else {
                        theme.frame_inactive
                    };
                    assert_eq!(list.background, bg);
                }
                let groups = [0, 1].map(|n| GroupPlace {
                    first: n,
                    count: 1,
                    label_w: 20.0,
                    folded: n == 1,
                });
                let options = LayoutOptions {
                    groups: &groups,
                    ..LayoutOptions::default()
                };
                let l = ChromeLayout::new(300.0, 2, &options);
                for color in 0..theme.groups.len() {
                    let mut list = DisplayList::new(Size::new(300.0, 36.0), theme.frame);
                    let view = ChromeView {
                        tabs: Vec::new(),
                        groups: [false, true]
                            .map(|folded| GroupView {
                                text: "g".to_owned(),
                                color,
                                folded,
                            })
                            .to_vec(),
                        strip_focus: Some(Hit::Group(0)),
                        active: 0,
                        can_back: false,
                        can_forward: false,
                        loading: false,
                        omnibox: &o,
                        url_text: "",
                        connection: Connection::Secure,
                        hover: Hit::Group(1),
                        theme: &theme,
                        caption: CaptionState::default(),
                        bookmarks: &[],
                        bookmark_icons: &[],
                        download_progress: None,
                        downloads_open: false,
                        searching: false,
                        bookmarked: None,
                        shares: Vec::new(),
                    };
                    draw_groups(&mut list, &l, &view, &FixedWidthText, &fonts);
                    check("groups", &list);
                }
                let mut card = Card::new(
                    crate::tabs::GroupId::fresh(),
                    "",
                    crate::tabs::GroupColor::Red,
                );
                card.hover = Some(CardPart::Color(1));
                let at = CardLayout::new(l.groups[0].label, 300.0);
                check(
                    "group card",
                    &build_group_card(&card, &at, &FixedWidthText, &theme, &fonts),
                );
                let mut search = Search::new(Vec::new());
                let window = Rect::new(0.0, 0.0, 600.0, 400.0);
                let tab = |n: u64| tab_search::Entry {
                    audible: n == 1,
                    ..tab_search::Entry::page(
                        tab_search::Target::Tab(lumen_common::msg::TabId(n)),
                        "T",
                        &Url::parse("https://x.test/").unwrap(),
                    )
                };
                for n in [0, 30] {
                    let known = tab_search::Known {
                        open: (0..n).map(tab).collect(),
                        closed: Vec::new(),
                    };
                    search.feed(known, 0, 0);
                    search.hover = Some(tab_search::Part::Close(2));
                    let at = search.layout(l.new_tab, window);
                    check(
                        "tab search",
                        &build_tab_search(&search, &at, &FixedWidthText, &theme, &fonts),
                    );
                }
                let prompt = dialog(DialogKind::Prompt, "name?");
                let dl = DialogLayout::new(page, &prompt, &FixedWidthText, &fonts);
                for focused in [false, true] {
                    let list = build_dialog(&dl, &prompt, focused, &FixedWidthText, &theme, &fonts);
                    check("dialog", &list);
                }
                let (list, _) =
                    build_status_bubble("https://x.test/", page, &FixedWidthText, &theme, &fonts);
                check("status bubble", &list);
                for js in [false, true] {
                    let (list, _) = build_page_notice(
                        "T",
                        "https://x.test/",
                        js,
                        page,
                        &FixedWidthText,
                        &theme,
                        &fonts,
                    );
                    check("page notice", &list);
                }
                let anchor = Rect::new(100.0, 200.0, 150.0, 24.0);
                let (list, _) = build_validation_bubble(
                    "Fill this",
                    anchor,
                    page,
                    &FixedWidthText,
                    &theme,
                    &fonts,
                );
                check("validation bubble", &list);
                let (list, _) =
                    build_preedit("abc", Some(1), anchor, page, &FixedWidthText, &theme);
                check("preedit", &list);
                for open in [false, true] {
                    check("pin", &build_pin_icon(anchor, open, false, &theme));
                }
                for form in [false, true] {
                    use crate::address_bubble::{AddressBubble, AddressHit, AddressLayout};
                    let mut b = AddressBubble::new(
                        lumen_common::msg::TabId(1),
                        "https://x.test".into(),
                        crate::addresses::AddressOffer::Save(Default::default()),
                    )
                    .unwrap();
                    if form {
                        b.edit();
                        assert!(!b.commit_form(), "shows what is missing");
                    }
                    let size = (1000.0, 700.0);
                    let l = AddressLayout::new(&mut b, anchor, size, (40.0, 60.0, 100.0));
                    for hover in [AddressHit::Edit, AddressHit::Decline, AddressHit::Never] {
                        let hover = Some(hover);
                        let list =
                            build_address_bubble(&b, &l, hover, &FixedWidthText, &theme, &fonts);
                        check("address bubble", &list);
                    }
                }
                let mut popup = Popup::new(SelectPopup {
                    anchor,
                    items: (0..30)
                        .map(|i| SelectPopupItem {
                            label: format!("option {i}"),
                            group: i == 0,
                            indented: i > 0,
                            enabled: i % 3 != 0,
                        })
                        .collect(),
                    selected: Some(4),
                    font_size: 13.0,
                });
                let g = popup.place(anchor, page, popup_content_width(&popup, &FixedWidthText));
                check(
                    "select popup",
                    &build_select_popup(&popup, &g, &FixedWidthText, &theme),
                );
            }
        }
    }

    #[test]
    fn no_color_literals_outside_tests() {
        let source = include_str!("chrome.rs");
        let end = source.find("\nmod tests {").expect("test module");
        let code = &source[..end];
        for literal in [
            "Color::rgb",
            "Color::rgba",
            "Color::WHITE",
            "Color::BLACK",
            "Color {",
        ] {
            assert!(!code.contains(literal), "chrome.rs uses {literal}");
        }
    }
}
