//! The `<select>` drop-down list (PLAN.md §9.2 "Select popup"), window-free:
//! highlight, scrolling, keys, type-ahead, hover and geometry. The page
//! asks for it with `SelectPopup(Some)`; [`crate::tabs::TabManager`] keeps it
//! on the tab and answers `SelectPopupReply`; `chrome` draws it. Items live
//! only while the list is open (PLAN.md §9.4).

use std::time::{Duration, Instant};

use lumen_common::msg::{Key, Modifiers, NamedKey, SelectPopup, SelectPopupItem};
use lumen_common::{Point, Rect};

/// Most rows shown at once; longer lists scroll.
pub const MAX_ROWS: usize = 20;
/// Type-ahead keys further apart than this start a new search.
const TYPEAHEAD_RESET: Duration = Duration::from_secs(1);
/// Horizontal padding of a row's label (CSS px); groups' children add one more.
pub const ROW_PAD: f32 = 6.0;
/// Width of the scroll bar drawn when not every row fits.
pub const SCROLLBAR_W: f32 = 6.0;

/// What an input event asks of the shell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PopupInput {
    /// Nothing visible changed.
    Ignored,
    /// Highlight or scroll changed: redraw.
    Changed,
    /// Close the list and answer the page with this item.
    Reply(Option<usize>),
    /// Close the list; where the keyboard went counts ([`Popup::moved_to`]).
    Close,
}

/// An open drop-down list.
#[derive(Clone, Debug)]
pub struct Popup {
    items: Vec<SelectPopupItem>,
    /// The `<select>`'s border box, document px.
    anchor: Rect,
    font_size: f32,
    highlighted: Option<usize>,
    /// The item last moved to with the keyboard.
    moved_to: Option<usize>,
    /// First visible row.
    top: usize,
    /// Rows that fit (≤ [`MAX_ROWS`]), set from the geometry.
    rows: usize,
    typeahead: String,
    typed_at: Option<Instant>,
    /// Widest label (CSS px), measured once by the drawing code.
    content_w: Option<f32>,
}

impl Popup {
    pub fn new(p: SelectPopup) -> Popup {
        let rows = p.items.len().clamp(1, MAX_ROWS);
        let highlighted = p
            .selected
            .filter(|&i| p.items.get(i).is_some_and(|it| it.enabled && !it.group));
        let mut popup = Popup {
            items: p.items,
            anchor: p.anchor,
            font_size: p.font_size,
            highlighted,
            moved_to: None,
            top: 0,
            rows,
            typeahead: String::new(),
            typed_at: None,
            content_w: None,
        };
        popup.reveal();
        popup
    }

    pub fn items(&self) -> &[SelectPopupItem] {
        &self.items
    }

    pub fn anchor(&self) -> Rect {
        self.anchor
    }

    pub fn font_size(&self) -> f32 {
        self.font_size
    }

    pub fn highlighted(&self) -> Option<usize> {
        self.highlighted
    }

    /// The item last moved to with the keyboard: the select takes it however
    /// the list closes (Chrome).
    pub fn moved_to(&self) -> Option<usize> {
        self.moved_to
    }

    /// First visible row.
    pub fn top(&self) -> usize {
        self.top
    }

    /// Rows visible at once.
    pub fn rows(&self) -> usize {
        self.rows
    }

    /// The widest label, measured by `measure` the first time.
    pub fn content_width(&mut self, measure: impl FnOnce(&Popup) -> f32) -> f32 {
        if let Some(w) = self.content_w {
            return w;
        }
        let w = measure(self);
        self.content_w = Some(w);
        w
    }

    /// Row height for the select's font size (CSS px).
    pub fn row_height(&self) -> f32 {
        (self.font_size.clamp(8.0, 40.0) * 1.25 + 4.0).round()
    }

    fn selectable(&self, i: usize) -> bool {
        self.items.get(i).is_some_and(|it| it.enabled && !it.group)
    }

    /// Scroll so the highlighted row is visible.
    fn reveal(&mut self) {
        let max_top = self.items.len().saturating_sub(self.rows);
        if let Some(h) = self.highlighted {
            if h < self.top {
                self.top = h;
            } else if h >= self.top + self.rows {
                self.top = h + 1 - self.rows;
            }
        }
        self.top = self.top.min(max_top);
    }

    /// The first selectable item from `from` stepping by `dir` (±1), else
    /// `None`.
    fn find(&self, from: isize, dir: isize) -> Option<usize> {
        let mut i = from;
        while i >= 0 && (i as usize) < self.items.len() {
            if self.selectable(i as usize) {
                return Some(i as usize);
            }
            i += dir;
        }
        None
    }

    /// Highlight the selectable item nearest to `target` in direction `dir`
    /// (falling back to the other direction).
    fn move_to(&mut self, target: isize, dir: isize) -> PopupInput {
        let n = self.items.len() as isize;
        let target = target.clamp(0, (n - 1).max(0));
        let found = self.find(target, dir).or_else(|| self.find(target, -dir));
        if found.is_none() || found == self.highlighted {
            return PopupInput::Ignored;
        }
        self.highlighted = found;
        self.moved_to = found;
        self.reveal();
        PopupInput::Changed
    }

    /// Keyboard input while the list is open (all keys go here).
    pub fn key(&mut self, key: &Key, m: Modifiers, now: Instant) -> PopupInput {
        let cur = self.highlighted.map_or(-1, |h| h as isize);
        let page = self.rows.saturating_sub(1).max(1) as isize;
        match key {
            Key::Named(NamedKey::Escape) => PopupInput::Close,
            Key::Named(NamedKey::Enter | NamedKey::Tab) => PopupInput::Reply(self.highlighted),
            Key::Named(NamedKey::ArrowUp | NamedKey::ArrowDown) if m.alt => PopupInput::Close,
            Key::Named(NamedKey::F(4)) => PopupInput::Close,
            Key::Named(NamedKey::ArrowDown) => {
                if cur < 0 {
                    self.move_to(0, 1)
                } else {
                    match self.find(cur + 1, 1) {
                        Some(_) => self.move_to(cur + 1, 1),
                        None => PopupInput::Ignored,
                    }
                }
            }
            Key::Named(NamedKey::ArrowUp) => match self.find(cur - 1, -1) {
                Some(_) => self.move_to(cur - 1, -1),
                None if cur < 0 => self.move_to(0, 1),
                None => PopupInput::Ignored,
            },
            Key::Named(NamedKey::Home) => self.move_to(0, 1),
            Key::Named(NamedKey::End) => self.move_to(self.items.len() as isize - 1, -1),
            Key::Named(NamedKey::PageDown) => self.move_to(cur.max(0) + page, 1),
            Key::Named(NamedKey::PageUp) => self.move_to(cur - page, -1),
            Key::Character(' ') if self.typeahead_live(now).is_none() => PopupInput::Ignored,
            Key::Character(c) if !m.ctrl && !m.alt && !m.meta => self.type_char(*c, now),
            _ => PopupInput::Ignored,
        }
    }

    /// The type-ahead buffer if the last key was recent enough.
    fn typeahead_live(&self, now: Instant) -> Option<&str> {
        self.typed_at
            .filter(|t| now.saturating_duration_since(*t) < TYPEAHEAD_RESET)
            .map(|_| self.typeahead.as_str())
            .filter(|s| !s.is_empty())
    }

    /// Type-ahead: highlight the next item whose label starts with what was
    /// typed (repeating one letter cycles through the items starting with it).
    fn type_char(&mut self, c: char, now: Instant) -> PopupInput {
        if self.typeahead_live(now).is_none() {
            self.typeahead.clear();
        }
        self.typed_at = Some(now);
        self.typeahead.extend(c.to_lowercase());
        let first = self.typeahead.chars().next().unwrap_or(c);
        let repeated = self.typeahead.chars().all(|x| x == first);
        let (needle, start) = if repeated {
            // "a", "aa", …: cycle through items starting with "a".
            let mut b = [0; 4];
            let needle: String = first.encode_utf8(&mut b).to_owned();
            (needle, self.highlighted.map_or(0, |h| h + 1))
        } else {
            (self.typeahead.clone(), self.highlighted.unwrap_or(0))
        };
        let n = self.items.len();
        let found = (0..n).map(|k| (start + k) % n).find(|&i| {
            self.selectable(i)
                && self.items[i]
                    .label
                    .trim_start()
                    .to_lowercase()
                    .starts_with(&needle)
        });
        match found {
            Some(i) if Some(i) != self.highlighted => {
                self.highlighted = Some(i);
                self.moved_to = Some(i);
                self.reveal();
                PopupInput::Changed
            }
            _ => PopupInput::Ignored,
        }
    }

    /// The pointer is over `row` (an item index) or outside (`None`):
    /// highlight it if selectable.
    pub fn hover(&mut self, row: Option<usize>) -> PopupInput {
        match row {
            Some(i) if self.selectable(i) && self.highlighted != Some(i) => {
                self.highlighted = Some(i);
                PopupInput::Changed
            }
            _ => PopupInput::Ignored,
        }
    }

    /// A click released on `row`: choose it if selectable.
    pub fn click(&self, row: usize) -> PopupInput {
        if self.selectable(row) {
            PopupInput::Reply(Some(row))
        } else {
            PopupInput::Ignored
        }
    }

    /// Wheel over the list: scroll by `rows` (positive = down).
    pub fn scroll(&mut self, rows: isize) -> PopupInput {
        let max_top = self.items.len().saturating_sub(self.rows) as isize;
        let top = (self.top as isize + rows).clamp(0, max_top) as usize;
        if top == self.top {
            return PopupInput::Ignored;
        }
        self.top = top;
        PopupInput::Changed
    }

    /// Where the list goes, in window CSS px: below `anchor` (the select's
    /// border box in window px), above it when there is no room below, at
    /// least as wide as the anchor and `content_w` (widest label), inside
    /// `window`. Also fits [`Popup::rows`] to the space.
    pub fn place(&mut self, anchor: Rect, window: Rect, content_w: f32) -> PopupGeometry {
        let row_h = self.row_height();
        let wanted = self.items.len().clamp(1, MAX_ROWS);
        let below = (window.max_y() - anchor.max_y()).max(0.0);
        let above = (anchor.y - window.y).max(0.0);
        let need = wanted as f32 * row_h + 2.0;
        let (space, down) = if need <= below || below >= above {
            (below, true)
        } else {
            (above, false)
        };
        let rows = (((space - 2.0) / row_h).floor() as usize).clamp(1, wanted);
        self.rows = rows;
        self.reveal();
        let height = rows as f32 * row_h + 2.0;
        let scrollbar = if rows < self.items.len() {
            SCROLLBAR_W
        } else {
            0.0
        };
        let width = (content_w + 4.0 * ROW_PAD + scrollbar)
            .max(anchor.width)
            .min(window.width)
            .round();
        let x = anchor.x.min(window.max_x() - width).max(window.x);
        let y = if down {
            anchor.max_y()
        } else {
            anchor.y - height
        };
        PopupGeometry {
            rect: Rect::new(x, y, width, height),
            row_h,
            scrollbar: scrollbar > 0.0,
        }
    }

    /// The item under `p` (window px) for the geometry from [`Popup::place`].
    pub fn item_at(&self, g: &PopupGeometry, p: Point) -> Option<usize> {
        if !g.rect.contains(p) {
            return None;
        }
        let row = ((p.y - g.rect.y - 1.0) / g.row_h).floor();
        if row < 0.0 {
            return None;
        }
        let i = self.top + row as usize;
        (i < self.items.len() && (row as usize) < self.rows).then_some(i)
    }
}

/// The list's placement in window CSS px.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PopupGeometry {
    pub rect: Rect,
    pub row_h: f32,
    /// Not every row fits: a scroll bar is drawn at the inline end.
    pub scrollbar: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(label: &str) -> SelectPopupItem {
        SelectPopupItem {
            label: label.into(),
            group: false,
            indented: false,
            enabled: true,
        }
    }

    fn popup(labels: &[&str], selected: Option<usize>) -> Popup {
        Popup::new(SelectPopup {
            anchor: Rect::new(10.0, 100.0, 120.0, 20.0),
            items: labels.iter().map(|l| item(l)).collect(),
            selected,
            font_size: 13.0,
        })
    }

    fn named(k: NamedKey) -> Key {
        Key::Named(k)
    }

    const NONE: Modifiers = Modifiers {
        shift: false,
        ctrl: false,
        alt: false,
        meta: false,
    };

    #[test]
    fn arrows_home_end_skip_disabled_and_groups() {
        let mut p = popup(&["G", "a", "b", "c", "d"], Some(1));
        p.items[0].group = true;
        p.items[2].enabled = false;
        let now = Instant::now();
        assert_eq!(p.highlighted(), Some(1));
        assert_eq!(
            p.key(&named(NamedKey::ArrowDown), NONE, now),
            PopupInput::Changed
        );
        assert_eq!(p.highlighted(), Some(3), "disabled 'b' skipped");
        assert_eq!(
            p.key(&named(NamedKey::ArrowUp), NONE, now),
            PopupInput::Changed
        );
        assert_eq!(p.highlighted(), Some(1));
        assert_eq!(
            p.key(&named(NamedKey::ArrowUp), NONE, now),
            PopupInput::Ignored,
            "group heading never highlighted"
        );
        assert_eq!(p.key(&named(NamedKey::End), NONE, now), PopupInput::Changed);
        assert_eq!(p.highlighted(), Some(4));
        assert_eq!(
            p.key(&named(NamedKey::ArrowDown), NONE, now),
            PopupInput::Ignored
        );
        assert_eq!(
            p.key(&named(NamedKey::Home), NONE, now),
            PopupInput::Changed
        );
        assert_eq!(p.highlighted(), Some(1));
        assert_eq!(
            p.key(&named(NamedKey::Enter), NONE, now),
            PopupInput::Reply(Some(1))
        );
        assert_eq!(
            p.key(&named(NamedKey::Tab), NONE, now),
            PopupInput::Reply(Some(1))
        );
        assert_eq!(
            p.key(&named(NamedKey::Escape), NONE, now),
            PopupInput::Close
        );
        assert_eq!(p.moved_to(), Some(1), "Escape keeps the keyboard's choice");
        let alt = Modifiers { alt: true, ..NONE };
        assert_eq!(
            p.key(&named(NamedKey::ArrowUp), alt, now),
            PopupInput::Close
        );
    }

    #[test]
    fn page_keys_and_scrolling_keep_highlight_visible() {
        let labels: Vec<String> = (0..50).map(|i| format!("item {i}")).collect();
        let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
        let mut p = popup(&refs, Some(45));
        assert_eq!(p.rows(), MAX_ROWS);
        assert_eq!(
            p.top(),
            45 + 1 - MAX_ROWS,
            "initially scrolled to the selection"
        );
        let now = Instant::now();
        p.key(&named(NamedKey::Home), NONE, now);
        assert_eq!((p.highlighted(), p.top()), (Some(0), 0));
        p.key(&named(NamedKey::PageDown), NONE, now);
        assert_eq!(p.highlighted(), Some(MAX_ROWS - 1));
        p.key(&named(NamedKey::PageDown), NONE, now);
        assert_eq!(p.highlighted(), Some(2 * (MAX_ROWS - 1)));
        assert!(p.top() + p.rows() > 2 * (MAX_ROWS - 1));
        p.key(&named(NamedKey::PageUp), NONE, now);
        assert_eq!(p.highlighted(), Some(MAX_ROWS - 1));
        assert_eq!(p.scroll(100), PopupInput::Changed);
        assert_eq!(p.top(), 50 - MAX_ROWS);
        assert_eq!(p.scroll(1), PopupInput::Ignored);
    }

    #[test]
    fn typeahead_prefix_cycle_and_reset() {
        let mut p = popup(
            &["Apple", "Banana", "Blueberry", "Cherry", "bacon"],
            Some(0),
        );
        let t = Instant::now();
        let c = |ch| Key::Character(ch);
        assert_eq!(p.key(&c('b'), NONE, t), PopupInput::Changed);
        assert_eq!(p.highlighted(), Some(1));
        assert_eq!(p.key(&c('l'), NONE, t), PopupInput::Changed);
        assert_eq!(p.highlighted(), Some(2), "\"bl\" → Blueberry");
        // A new search after a pause; repeating a letter cycles.
        let t2 = t + Duration::from_secs(2);
        p.key(&c('b'), NONE, t2);
        assert_eq!(p.highlighted(), Some(4), "next 'b' after Blueberry");
        p.key(&c('b'), NONE, t2);
        assert_eq!(p.highlighted(), Some(1), "wraps around");
        // Space during type-ahead searches; otherwise it does nothing.
        let mut q = popup(&["New York", "New Delhi", "Newark"], None);
        q.key(&c('n'), NONE, t);
        q.key(&c('e'), NONE, t);
        q.key(&c('w'), NONE, t);
        q.key(&c(' '), NONE, t);
        q.key(&c('d'), NONE, t);
        assert_eq!(q.highlighted(), Some(1));
        let later = t + Duration::from_secs(3);
        assert_eq!(q.key(&c(' '), NONE, later), PopupInput::Ignored);
    }

    #[test]
    fn placement_hover_and_click() {
        let mut p = popup(&["a", "b", "c"], None);
        p.items[2].enabled = false;
        let window = Rect::new(0.0, 0.0, 800.0, 600.0);
        let anchor = Rect::new(10.0, 100.0, 120.0, 20.0);
        let g = p.place(anchor, window, 40.0);
        let row_h = p.row_height();
        assert_eq!(g.rect, Rect::new(10.0, 120.0, 120.0, 3.0 * row_h + 2.0));
        assert!(!g.scrollbar);
        let row1 = Point::new(20.0, 121.0 + row_h * 1.5);
        assert_eq!(p.item_at(&g, row1), Some(1));
        assert_eq!(p.hover(Some(1)), PopupInput::Changed);
        assert_eq!(p.moved_to(), None, "hovering chooses nothing");
        assert_eq!(p.hover(Some(2)), PopupInput::Ignored, "disabled");
        assert_eq!(p.highlighted(), Some(1));
        assert_eq!(p.click(1), PopupInput::Reply(Some(1)));
        assert_eq!(p.click(2), PopupInput::Ignored);
        assert_eq!(p.item_at(&g, Point::new(500.0, 500.0)), None);
        // No room below: opens above the anchor.
        let low = Rect::new(10.0, 580.0, 120.0, 20.0);
        let g = p.place(low, window, 40.0);
        assert_eq!(g.rect.max_y(), 580.0);
        // Many rows in a short window: fewer rows, scroll bar.
        let labels: Vec<String> = (0..30).map(|i| i.to_string()).collect();
        let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
        let mut q = popup(&refs, Some(29));
        let small = Rect::new(0.0, 0.0, 300.0, 200.0);
        let g = q.place(Rect::new(0.0, 0.0, 50.0, 20.0), small, 300.0);
        assert!(g.scrollbar && q.rows() < MAX_ROWS);
        assert!(g.rect.max_y() <= 200.0 && g.rect.width <= 300.0);
        assert_eq!(q.top() + q.rows(), 30, "selection still visible");
    }
}
