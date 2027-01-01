//! The browser's native context menu (right click on the page): which items
//! a [`ContextMenuRequest`] gets, where the menu is placed, hover and
//! keyboard state. Drawing lives in `chrome::build_context_menu`; the app
//! routes input here and runs the chosen [`MenuAction`].

use std::borrow::Cow;

use lumen_common::msg::{ContextMenuRequest, TabId};
use lumen_common::net::Initiator;
use lumen_common::permissions::{PermissionName, Setting};
use lumen_common::security::Sandbox;
use lumen_common::{Point, Rect, Size, Url};

use crate::keys::Action;
use crate::tabs::GroupId;

/// Vertical padding inside the menu's border.
pub const MENU_PAD_Y: f32 = 4.0;
/// Height of one item row.
pub const ITEM_H: f32 = 32.0;
/// The least height of a row, in windows too low for the whole menu.
const ITEM_MIN_H: f32 = 20.0;
/// Height of a line that is no item.
pub const NOTE_H: f32 = 24.0;
/// Space above and below a separator line.
pub const SEPARATOR_GAP: f32 = 4.0;
/// A separator row: gap, 1 px line, gap.
pub const SEPARATOR_H: f32 = 2.0 * SEPARATOR_GAP + 1.0;
/// Horizontal inset of the highlight inside the menu.
pub const ROW_INSET: f32 = 4.0;
/// Label (and shortcut) padding inside the highlight.
pub const LABEL_PAD: f32 = 12.0;
/// Space between the widest label and the shortcut column.
pub const SHORTCUT_GAP: f32 = 32.0;
pub const MIN_W: f32 = 220.0;
pub const MAX_W: f32 = 360.0;
/// Characters of the selection quoted in the search item.
const QUOTE_CHARS: usize = 32;

/// What an item does when chosen.
#[derive(Clone, Debug, PartialEq)]
pub enum MenuAction {
    Cut,
    Copy,
    Paste,
    SelectAll,
    /// Open in a background tab, for the document it is in.
    OpenInNewTab {
        url: Url,
        initiator: Box<Initiator>,
        sandbox: Sandbox,
    },
    /// Put the URL on the clipboard.
    CopyAddress(Url),
    /// Search for the full selection in a new foreground tab.
    Search(String),
    Back,
    Forward,
    Reload,
    /// Open `view-source:` of the page in a new tab.
    ViewSource,
    /// Print the page (Ctrl+P).
    Print,
    /// The page as a PDF file.
    SavePdf,
    /// A choice in the print preview.
    PrintOption(crate::preview::Choice),
    /// Write this in place of the misspelled word.
    Respell(String),
    /// This word is right.
    Learn(String),
    /// Open in a window of its own, for the document it is in.
    OpenInWindow {
        url: Url,
        initiator: Box<Initiator>,
        sandbox: Sandbox,
        incognito: bool,
    },
    /// Ask where to, then save what is at the address.
    SaveAs {
        url: Url,
        initiator: Box<Initiator>,
    },
    /// A browser command (the browser's own menus).
    Run(Action),
    OpenSettings,
    /// The menu of what can be opened again.
    RecentlyClosed,
    /// A tab of this window by its place in the list of closed ones.
    ReopenTab(usize),
    /// A closed window, the same way.
    ReopenWindow(usize),
    /// An earlier session.
    RestoreSession(String),
    /// What is known about the page's site.
    SiteInformation,
    /// The settings' "Site settings" section.
    SiteSettings,
    /// About the certificate this host showed.
    Certificate(String),
    Tab(TabId, TabAction),
    Group(GroupId, GroupAction),
    /// Ctrl+`char` in the omnibox.
    Omnibox(char),
    /// Allow or block for a site, as its page is.
    Permission {
        origin: String,
        name: PermissionName,
        setting: Setting,
    },
    ResetPermissions(String),
}

/// What the menu of a tab does with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabAction {
    /// Open a new tab right of it.
    NewRight,
    Reload,
    Duplicate,
    Pin(bool),
    Mute(bool),
    /// Into a window of its own.
    NewWindow,
    Close,
    CloseOthers,
    CloseRight,
    /// Into a new group of its own.
    NewGroup,
    /// The menu of the groups it can go to.
    ChooseGroup,
    ToGroup(GroupId),
    LeaveGroup,
}

/// What the menu of a group of tabs does with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupAction {
    NewTab,
    /// Its name and color.
    Edit,
    /// Fold it away, or show its tabs again.
    Fold,
    NewWindow,
    Ungroup,
    Close,
}

#[derive(Clone, Debug, PartialEq)]
pub enum MenuEntry {
    Item {
        label: String,
        /// Its keys, or something short about it.
        shortcut: Option<Cow<'static, str>>,
        enabled: bool,
        action: MenuAction,
    },
    Separator,
    /// A line that only says something; `strong`: the menu's heading.
    Note {
        text: String,
        strong: bool,
    },
}

impl MenuEntry {
    pub fn item(
        label: impl Into<String>,
        shortcut: Option<&'static str>,
        action: MenuAction,
    ) -> Self {
        MenuEntry::Item {
            label: label.into(),
            shortcut: shortcut.map(Cow::Borrowed),
            enabled: true,
            action,
        }
    }

    /// With `text` where the keys of others are.
    pub fn detail(mut self, text: String) -> Self {
        if let MenuEntry::Item { shortcut, .. } = &mut self {
            *shortcut = Some(Cow::Owned(text));
        }
        self
    }

    pub fn enabled(mut self, on: bool) -> Self {
        if let MenuEntry::Item { enabled, .. } = &mut self {
            *enabled = on;
        }
        self
    }

    pub fn label(&self) -> Option<&str> {
        match self {
            MenuEntry::Item { label, .. } => Some(label),
            MenuEntry::Note { text, .. } => Some(text),
            MenuEntry::Separator => None,
        }
    }

    /// Of a site's permission or switch: what its row says, and whether that
    /// is on.
    pub fn switched(&self) -> Option<(&str, bool)> {
        match self {
            MenuEntry::Item {
                shortcut: Some(says),
                action: MenuAction::Permission { .. },
                ..
            } => Some((says, matches!(&**says, "On" | "Allowed"))),
            _ => None,
        }
    }

    fn is_enabled(&self) -> bool {
        matches!(self, MenuEntry::Item { enabled: true, .. })
    }

    /// Its height among items of height `item`.
    fn height(&self, item: f32) -> f32 {
        match self {
            MenuEntry::Item { .. } => item,
            MenuEntry::Note { .. } => NOTE_H,
            MenuEntry::Separator => SEPARATOR_H,
        }
    }
}

/// The menu for `req`, in Chrome's order: editable field, else link and
/// image with the selection, else selection, else the page. `view_source`: the page's source
/// can be shown (not for internal pages). `search_name` is the search
/// engine's display name (`None`: "the web").
pub fn build_items(
    req: &ContextMenuRequest,
    can_back: bool,
    can_forward: bool,
    view_source: bool,
    search_name: Option<&str>,
) -> Vec<MenuEntry> {
    let selection = req.selection.as_deref().filter(|s| !s.trim().is_empty());
    let selection_items = |items: &mut Vec<MenuEntry>, s: &str| {
        items.push(MenuEntry::item("Copy", Some("Ctrl+C"), MenuAction::Copy));
        items.push(MenuEntry::item(
            format!(
                "Search {} for \u{201c}{}\u{201d}",
                search_name.unwrap_or("the web"),
                quote(s)
            ),
            None,
            MenuAction::Search(s.to_owned()),
        ));
    };
    let mut items = Vec::new();
    if req.editable {
        if let Some((word, suggestions)) = &req.misspelled {
            for s in suggestions {
                items.push(MenuEntry::item(s, None, MenuAction::Respell(s.clone())));
            }
            if suggestions.is_empty() {
                items.push(MenuEntry::Note {
                    text: "No spelling suggestions".to_owned(),
                    strong: false,
                });
            }
            let learn = MenuAction::Learn(word.clone());
            items.push(MenuEntry::item("Add to dictionary", None, learn));
            items.push(MenuEntry::Separator);
        }
        let has = selection.is_some();
        items.push(MenuEntry::item("Cut", Some("Ctrl+X"), MenuAction::Cut).enabled(has));
        items.push(MenuEntry::item("Copy", Some("Ctrl+C"), MenuAction::Copy).enabled(has));
        items.push(MenuEntry::item("Paste", Some("Ctrl+V"), MenuAction::Paste));
        items.push(MenuEntry::Separator);
        items.push(MenuEntry::item(
            "Select all",
            Some("Ctrl+A"),
            MenuAction::SelectAll,
        ));
        return items;
    }
    for (url, what) in [(&req.link, "link"), (&req.image, "image")] {
        let Some(url) = url else { continue };
        if !items.is_empty() {
            items.push(MenuEntry::Separator);
        }
        let initiator = || Box::new(req.initiator.clone());
        // (A page may not lead a tab to a `data:` address, the user may look at
        // a picture that has one.)
        let picture = url.as_str().starts_with("data:image/");
        items.push(MenuEntry::item(
            format!("Open {what} in new tab"),
            None,
            MenuAction::OpenInNewTab {
                url: url.clone(),
                initiator: if picture && what == "image" {
                    Box::new(Initiator::Browser)
                } else {
                    initiator()
                },
                sandbox: req.sandbox,
            },
        ));
        let web = matches!(url.scheme(), "http" | "https");
        if web && what == "link" {
            for (label, incognito) in [
                ("Open link in new window", false),
                ("Open link in Incognito window", true),
            ] {
                let action = MenuAction::OpenInWindow {
                    url: url.clone(),
                    initiator: initiator(),
                    sandbox: req.sandbox,
                    incognito,
                };
                items.push(MenuEntry::item(label, None, action));
            }
        }
        if web || url.scheme() == "data" {
            let action = MenuAction::SaveAs {
                url: url.clone(),
                initiator: initiator(),
            };
            items.push(MenuEntry::item(
                format!("Save {what} as\u{2026}"),
                None,
                action,
            ));
        }
        items.push(MenuEntry::item(
            format!("Copy {what} address"),
            None,
            MenuAction::CopyAddress(url.clone()),
        ));
    }
    if !items.is_empty() {
        if let Some(s) = selection {
            items.push(MenuEntry::Separator);
            selection_items(&mut items, s);
        }
        return items;
    }
    if let Some(s) = selection {
        selection_items(&mut items, s);
        return items;
    }
    items.push(MenuEntry::item("Back", Some("Alt+Left"), MenuAction::Back).enabled(can_back));
    items.push(
        MenuEntry::item("Forward", Some("Alt+Right"), MenuAction::Forward).enabled(can_forward),
    );
    items.push(MenuEntry::item(
        "Reload",
        Some("Ctrl+R"),
        MenuAction::Reload,
    ));
    items.push(MenuEntry::Separator);
    items.push(
        MenuEntry::item(
            "Save as\u{2026}",
            Some("Ctrl+S"),
            MenuAction::Run(Action::SavePage),
        )
        .enabled(view_source),
    );
    items.push(MenuEntry::item(
        "Print\u{2026}",
        Some("Ctrl+P"),
        MenuAction::Print,
    ));
    items.push(MenuEntry::item(
        "Save as PDF\u{2026}",
        None,
        MenuAction::SavePdf,
    ));
    items.push(MenuEntry::item(
        "Select all",
        Some("Ctrl+A"),
        MenuAction::SelectAll,
    ));
    items.push(
        MenuEntry::item("View page source", Some("Ctrl+U"), MenuAction::ViewSource)
            .enabled(view_source),
    );
    items
}

/// `s` with whitespace runs collapsed to one space, cut to
/// [`QUOTE_CHARS`] characters with "…".
fn quote(s: &str) -> String {
    let collapsed = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= QUOTE_CHARS {
        return collapsed;
    }
    let mut out: String = collapsed.chars().take(QUOTE_CHARS - 1).collect();
    out.truncate(out.trim_end().len());
    out.push('\u{2026}');
    out
}

/// The menu's rect for content `size` opened at `at` (window CSS px): below
/// and right of the pointer, flipped up/left when there is no room, then
/// clamped inside `window`.
pub fn place(at: Point, size: Size, window: Rect) -> Rect {
    let axis = |p: f32, len: f32, lo: f32, hi: f32| {
        let start = if p + len > hi && p - len >= lo {
            p - len
        } else {
            p
        };
        start.min(hi - len).max(lo)
    };
    Rect::new(
        axis(at.x, size.width, window.x, window.max_x()),
        axis(at.y, size.height, window.y, window.max_y()),
        size.width,
        size.height,
    )
}

/// Width for the widest label and shortcut (CSS px).
pub fn menu_width(label_w: f32, shortcut_w: f32) -> f32 {
    let shortcut = if shortcut_w > 0.0 {
        SHORTCUT_GAP + shortcut_w
    } else {
        0.0
    };
    (2.0 * (ROW_INSET + LABEL_PAD) + label_w + shortcut).clamp(MIN_W, MAX_W)
}

/// An open context menu.
#[derive(Clone, Debug)]
pub struct ContextMenu {
    entries: Vec<MenuEntry>,
    highlighted: Option<usize>,
    /// Where it was opened (window CSS px).
    at: Point,
    width: f32,
}

impl ContextMenu {
    pub fn new(entries: Vec<MenuEntry>, at: Point, width: f32) -> ContextMenu {
        ContextMenu {
            entries,
            highlighted: None,
            at,
            width,
        }
    }

    pub fn highlighted(&self) -> Option<usize> {
        self.highlighted
    }

    /// The height of everything but the items, and how many items there are.
    fn fixed(&self) -> (f32, f32) {
        let items = self.entries.iter();
        let items = items
            .filter(|e| matches!(e, MenuEntry::Item { .. }))
            .count();
        let rest: f32 = self.entries.iter().map(|e| e.height(0.0)).sum();
        (rest + 2.0 * MENU_PAD_Y, items as f32)
    }

    /// The menu's rect inside `window`; its rows move together when they do
    /// not fit in otherwise.
    pub fn rect(&self, window: Rect) -> Rect {
        let (rest, items) = self.fixed();
        let item = ((window.height - rest) / items.max(1.0)).clamp(ITEM_MIN_H, ITEM_H);
        let size = Size::new(self.width, rest + items * item);
        place(self.at, size, window)
    }

    /// Each entry's row inside `rect` (full menu width).
    pub fn rows(&self, rect: Rect) -> impl Iterator<Item = (&MenuEntry, Rect)> {
        let mut y = rect.y + MENU_PAD_Y;
        let (rest, items) = self.fixed();
        let item = (rect.height - rest) / items.max(1.0);
        self.entries.iter().map(move |e| {
            let h = e.height(item);
            let row = Rect::new(rect.x, y, rect.width, h);
            y += h;
            (e, row)
        })
    }

    /// The enabled item under `p`.
    pub fn item_at(&self, rect: Rect, p: Point) -> Option<usize> {
        self.rows(rect)
            .position(|(_, r)| r.contains(p))
            .filter(|&i| self.entries[i].is_enabled())
    }

    /// Set the highlight; whether it changed.
    pub fn hover(&mut self, item: Option<usize>) -> bool {
        std::mem::replace(&mut self.highlighted, item) != item
    }

    /// Move the highlight to the next (or previous) enabled item, wrapping.
    pub fn step(&mut self, down: bool) -> bool {
        let n = self.entries.len();
        if n == 0 {
            return false;
        }
        let start = self.highlighted.unwrap_or(if down { n - 1 } else { 0 });
        let next = (1..=n)
            .map(|k| {
                if down {
                    (start + k) % n
                } else {
                    (start + n - k) % n
                }
            })
            .find(|&i| self.entries[i].is_enabled());
        next.is_some_and(|i| self.hover(Some(i)))
    }

    /// The action of enabled item `i`.
    pub fn action(&self, i: usize) -> Option<MenuAction> {
        match self.entries.get(i)? {
            MenuEntry::Item {
                enabled: true,
                action,
                ..
            } => Some(action.clone()),
            _ => None,
        }
    }

    /// `label|label|-|…` for the automation channel.
    pub fn summary(&self) -> String {
        self.entries
            .iter()
            .map(|e| e.label().unwrap_or("-"))
            .collect::<Vec<_>>()
            .join("|")
    }

    /// The index of the item labelled exactly `label`.
    pub fn find(&self, label: &str) -> Option<usize> {
        self.entries.iter().position(|e| e.label() == Some(label))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req() -> ContextMenuRequest {
        ContextMenuRequest {
            link: None,
            image: None,
            selection: None,
            editable: false,
            misspelled: None,
            initiator: Initiator::Browser,
            sandbox: Sandbox::NONE,
        }
    }

    fn summary(items: Vec<MenuEntry>) -> String {
        ContextMenu::new(items, Point::ZERO, MIN_W).summary()
    }

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn page_items_follow_history() {
        let items = build_items(&req(), false, true, true, Some("Google"));
        assert_eq!(
            summary(items.clone()),
            "Back|Forward|Reload|-|Save as\u{2026}|Print\u{2026}|Save as PDF\u{2026}|Select all|View page source"
        );
        assert!(!items[0].is_enabled());
        assert!(items[1].is_enabled());
        assert_eq!(
            ContextMenu::new(items, Point::ZERO, MIN_W).action(8),
            Some(MenuAction::ViewSource)
        );
        let internal = build_items(&req(), false, false, false, None);
        assert!(!internal[8].is_enabled(), "no source for internal pages");
        assert!(!internal[4].is_enabled(), "nor a file");
    }

    #[test]
    fn editable_items_need_a_selection_to_cut_or_copy() {
        let mut r = req();
        r.editable = true;
        r.link = Some(url("https://a.test/"));
        let items = build_items(&r, true, true, true, None);
        assert_eq!(summary(items.clone()), "Cut|Copy|Paste|-|Select all");
        assert!(!items[0].is_enabled() && !items[1].is_enabled());
        assert!(items[2].is_enabled());
        r.selection = Some("x".into());
        let items = build_items(&r, true, true, true, None);
        assert!(items[0].is_enabled() && items[1].is_enabled());
    }

    #[test]
    fn a_linked_image_has_both_menus_and_a_selection_its_own() {
        let mut r = req();
        r.link = Some(url("https://a.test/l"));
        r.image = Some(url("data:image/png;base64,AA=="));
        let items = build_items(&r, true, true, true, Some("Google"));
        assert_eq!(
            summary(items.clone()),
            "Open link in new tab|Open link in new window|Open link in Incognito window|\
             Save link as\u{2026}|Copy link address|-|\
             Open image in new tab|Save image as\u{2026}|Copy image address"
        );
        let page = Initiator::Origin(url("https://a.test/").origin().into());
        r.initiator = page.clone();
        let menu = ContextMenu::new(build_items(&r, true, true, true, None), Point::ZERO, MIN_W);
        for (item, who) in [(0, page), (6, Initiator::Browser)] {
            assert!(matches!(
                menu.action(item),
                Some(MenuAction::OpenInNewTab { initiator, .. }) if *initiator == who
            ));
        }
        assert_eq!(
            menu.action(4),
            Some(MenuAction::CopyAddress(url("https://a.test/l")))
        );
        r.link = Some(url("mailto:a@b.test"));
        r.image = None;
        r.selection = Some("hi".into());
        assert_eq!(
            summary(build_items(&r, true, true, true, Some("Google"))),
            "Open link in new tab|Copy link address|-|Copy|Search Google for \u{201c}hi\u{201d}"
        );
    }

    #[test]
    fn a_low_window_moves_the_rows_together() {
        let rows = (0..12).map(|i| MenuEntry::item(format!("{i}"), None, MenuAction::Reload));
        let mut entries: Vec<_> = rows.collect();
        entries.insert(3, MenuEntry::Separator);
        let m = ContextMenu::new(entries, Point::new(700.0, 40.0), MIN_W);
        let high = m.rect(Rect::new(0.0, 0.0, 800.0, 600.0));
        assert_eq!(high.height, 12.0 * ITEM_H + SEPARATOR_H + 2.0 * MENU_PAD_Y);
        let low = m.rect(Rect::new(0.0, 0.0, 800.0, 320.0));
        assert!(low.y >= 0.0 && low.max_y() <= 320.0);
        let last = m.rows(low).last().unwrap().1;
        assert!((last.max_y() + MENU_PAD_Y - low.max_y()).abs() < 0.01);
        let middle = Point::new(last.x + 5.0, last.y + last.height / 2.0);
        assert_eq!(m.item_at(low, middle), Some(12));
    }

    #[test]
    fn selection_search_quotes_collapsed_truncated_text() {
        let mut r = req();
        let long = "lorem   ipsum\n dolor sit amet, consectetur adipiscing elit";
        r.selection = Some(long.into());
        let items = build_items(&r, true, true, true, Some("Google"));
        assert_eq!(
            items[1],
            MenuEntry::Item {
                label: "Search Google for \u{201c}lorem ipsum dolor sit amet, con\u{2026}\u{201d}"
                    .into(),
                shortcut: None,
                enabled: true,
                action: MenuAction::Search(long.into()),
            }
        );
        r.selection = Some("  \n ".into());
        assert_eq!(
            summary(build_items(&r, false, false, true, None)),
            "Back|Forward|Reload|-|Save as\u{2026}|Print\u{2026}|Save as PDF\u{2026}|Select all|View page source"
        );
    }

    #[test]
    fn placement_flips_and_clamps() {
        let window = Rect::new(0.0, 0.0, 800.0, 600.0);
        let size = Size::new(220.0, 200.0);
        assert_eq!(
            place(Point::new(10.0, 20.0), size, window),
            Rect::new(10.0, 20.0, 220.0, 200.0)
        );
        // No room right/below: flips left/up of the pointer.
        assert_eq!(
            place(Point::new(700.0, 500.0), size, window),
            Rect::new(480.0, 300.0, 220.0, 200.0)
        );
        // No room either way: clamped inside the window.
        let small = Rect::new(0.0, 0.0, 300.0, 250.0);
        assert_eq!(
            place(Point::new(150.0, 120.0), size, small),
            Rect::new(80.0, 50.0, 220.0, 200.0)
        );
        // Larger than the window: pinned to its origin.
        assert_eq!(
            place(Point::new(50.0, 50.0), Size::new(400.0, 300.0), small).origin(),
            Point::ZERO
        );
    }

    #[test]
    fn width_is_clamped() {
        assert_eq!(menu_width(10.0, 0.0), MIN_W);
        assert_eq!(menu_width(1000.0, 50.0), MAX_W);
        assert_eq!(menu_width(150.0, 40.0), 32.0 + 150.0 + 32.0 + 40.0);
    }

    #[test]
    fn keyboard_skips_separators_and_disabled_rows() {
        let items = build_items(&req(), false, false, false, None);
        let mut m = ContextMenu::new(items, Point::ZERO, MIN_W);
        assert!(m.step(true));
        assert_eq!(m.highlighted(), Some(2)); // Reload
        assert!(m.step(true));
        assert_eq!(m.highlighted(), Some(5)); // Print…
        assert!(m.step(true));
        assert_eq!(m.highlighted(), Some(6)); // Save as PDF…
        assert!(m.step(true));
        assert_eq!(m.highlighted(), Some(7)); // Select all
        assert!(m.step(true));
        assert_eq!(m.highlighted(), Some(2)); // wraps past disabled rows
        assert!(m.step(false));
        assert_eq!(m.highlighted(), Some(7));
        let rect = m.rect(Rect::new(0.0, 0.0, 800.0, 600.0));
        assert_eq!(m.item_at(rect, Point::new(5.0, MENU_PAD_Y + 1.0)), None);
        assert_eq!(
            m.item_at(rect, Point::new(5.0, MENU_PAD_Y + 2.0 * ITEM_H + 1.0)),
            Some(2)
        );
    }
}
