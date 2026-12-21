//! Find in page (Ctrl+F): the per-tab find bar state, its keyboard handling
//! and geometry (window-free, unit-tested). The engine searches and answers
//! with `EngineEvent::FindReply`; the app routes input here and draws the bar
//! with `chrome::build_find_bar`.

use lumen_common::msg::{Key, Modifiers, NamedKey};
use lumen_common::{Point, Rect};

use crate::omnibox::{Edit, Omnibox};

/// Bar size (narrower when the page area is).
pub const BAR_W: f32 = 380.0;
pub const BAR_H: f32 = 44.0;
/// Space between the bar and the page area's right edge.
const BAR_MARGIN: f32 = 8.0;
/// Inner padding (field left, buttons right and top/bottom).
const PAD: f32 = 8.0;
const FIELD_PAD: f32 = 12.0;
pub const BUTTON: f32 = 28.0;
const BUTTON_GAP: f32 = 4.0;
/// Space on both sides of the divider and between the field and the count.
const GAP: f32 = 8.0;
const DIVIDER_H: f32 = 24.0;

/// One tab's find bar: open or not, the query (kept after closing, so the
/// next Ctrl+F starts from it) and the engine's last counts.
#[derive(Clone, Debug, Default)]
pub struct FindBar {
    open: bool,
    field: Omnibox,
    matches: u32,
    active: u32,
}

/// What a key in the focused find field asks the app to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FindInput {
    /// The query changed: start a new search.
    Search,
    /// Move to the next (`forward`) or previous match.
    Step {
        forward: bool,
    },
    Close,
    Copy(String),
    /// Copy the cut text and search for what is left.
    Cut(String),
    Paste,
    /// Caret or selection moved.
    Edited,
    Ignored,
}

impl FindBar {
    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn query(&self) -> &str {
        self.field.text()
    }

    pub fn field(&self) -> &Omnibox {
        &self.field
    }

    pub fn field_mut(&mut self) -> &mut Omnibox {
        &mut self.field
    }

    pub fn matches(&self) -> u32 {
        self.matches
    }

    /// Open (or, when open, keep) the bar with the whole query selected.
    /// Whether a search has to be sent (newly opened with a query).
    pub fn open(&mut self) -> bool {
        let opened = !self.open;
        self.open = true;
        self.field.select_all();
        opened && !self.query().is_empty()
    }

    /// Close the bar (the query stays); whether it was open.
    pub fn close(&mut self) -> bool {
        let was = self.open;
        self.open = false;
        self.matches = 0;
        self.active = 0;
        was
    }

    /// The engine's reply; whether the shown counts changed.
    pub fn reply(&mut self, matches: u32, active: u32) -> bool {
        let changed = (self.matches, self.active) != (matches, active);
        self.matches = matches;
        self.active = active;
        changed && self.open
    }

    /// `active/matches`, or nothing while the query is empty.
    pub fn label(&self) -> Option<String> {
        (!self.query().is_empty()).then(|| format!("{}/{}", self.active, self.matches))
    }

    /// Insert pasted or committed text; whether the query changed.
    pub fn insert(&mut self, s: &str) -> bool {
        let before = self.query().len();
        let sel = self.field.selection();
        self.field.insert(s, None);
        let changed = !sel.is_empty() || self.query().len() != before;
        if changed {
            self.clear_counts_if_empty();
        }
        changed
    }

    /// A key while the field has focus: Enter / Shift+Enter step, Escape
    /// closes, the rest edits the query.
    pub fn key(&mut self, key: Key, m: Modifiers, text: Option<&str>) -> FindInput {
        match key {
            Key::Named(NamedKey::Enter) => FindInput::Step { forward: !m.shift },
            Key::Named(NamedKey::Escape) => FindInput::Close,
            key => {
                let before = self.query().to_owned();
                let edit = self.field.edit_key(key, m, text, None);
                let changed = self.query() != before;
                if changed {
                    self.clear_counts_if_empty();
                }
                match edit {
                    Edit::Copy(s) if changed => FindInput::Cut(s),
                    Edit::Copy(s) => FindInput::Copy(s),
                    Edit::Paste => FindInput::Paste,
                    Edit::Handled if changed => FindInput::Search,
                    Edit::Handled => FindInput::Edited,
                    Edit::Unhandled => FindInput::Ignored,
                }
            }
        }
    }

    fn clear_counts_if_empty(&mut self) {
        if self.query().is_empty() {
            self.matches = 0;
            self.active = 0;
        }
    }
}

/// A part of the find bar under the pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FindHit {
    Field,
    Previous,
    Next,
    Close,
    /// The bar's background (padding, count, divider).
    Bar,
}

/// Where the find bar and its parts are (window CSS px).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FindLayout {
    pub rect: Rect,
    /// The query's text area.
    pub field: Rect,
    /// The `active/matches` label (right-aligned in it).
    pub count: Rect,
    pub divider: Rect,
    pub previous: Rect,
    pub next: Rect,
    pub close: Rect,
}

impl FindLayout {
    /// The bar at the top right of `page` with room for a count label
    /// `count_w` wide.
    pub fn new(page: Rect, count_w: f32) -> FindLayout {
        let w = BAR_W.min(page.width - 2.0 * BAR_MARGIN).max(0.0);
        let rect = Rect::new(page.max_x() - BAR_MARGIN - w, page.y, w, BAR_H);
        let button_y = rect.y + (BAR_H - BUTTON) / 2.0;
        let button = |x: f32| Rect::new(x, button_y, BUTTON, BUTTON);
        let close = button(rect.max_x() - PAD - BUTTON);
        let next = button(close.x - BUTTON_GAP - BUTTON);
        let previous = button(next.x - BUTTON_GAP - BUTTON);
        let divider = Rect::new(
            previous.x - GAP - 1.0,
            rect.y + (BAR_H - DIVIDER_H) / 2.0,
            1.0,
            DIVIDER_H,
        );
        let count_right = divider.x - GAP;
        let count = Rect::new(count_right - count_w, button_y, count_w, BUTTON);
        let field_x = rect.x + FIELD_PAD;
        let field_end = if count_w > 0.0 {
            count.x - GAP
        } else {
            count_right
        };
        let field = Rect::new(field_x, button_y, (field_end - field_x).max(0.0), BUTTON);
        FindLayout {
            rect,
            field,
            count,
            divider,
            previous,
            next,
            close,
        }
    }

    pub fn hit(&self, p: Point) -> Option<FindHit> {
        if !self.rect.contains(p) {
            return None;
        }
        Some(if self.previous.contains(p) {
            FindHit::Previous
        } else if self.next.contains(p) {
            FindHit::Next
        } else if self.close.contains(p) {
            FindHit::Close
        } else if p.x < self.count.x.min(self.divider.x) {
            FindHit::Field
        } else {
            FindHit::Bar
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: Modifiers = Modifiers {
        shift: false,
        ctrl: false,
        alt: false,
        meta: false,
    };
    const SHIFT: Modifiers = Modifiers {
        shift: true,
        ..NONE
    };
    const CTRL: Modifiers = Modifiers { ctrl: true, ..NONE };

    fn ch(c: char) -> Key {
        Key::Character(c)
    }

    fn typed(bar: &mut FindBar, s: &str) -> Vec<FindInput> {
        s.chars()
            .map(|c| bar.key(ch(c), NONE, Some(&c.to_string())))
            .collect()
    }

    #[test]
    fn typing_searches_and_counts_follow_replies() {
        let mut bar = FindBar::default();
        assert!(!bar.open(), "nothing to search yet");
        assert_eq!(bar.label(), None);
        assert_eq!(
            typed(&mut bar, "ab"),
            [FindInput::Search, FindInput::Search]
        );
        assert_eq!(bar.label().as_deref(), Some("0/0"));
        assert!(bar.reply(15, 3));
        assert_eq!(bar.label().as_deref(), Some("3/15"));
        assert!(!bar.reply(15, 3), "unchanged");
        assert_eq!(
            bar.key(Key::Named(NamedKey::ArrowLeft), NONE, None),
            FindInput::Edited
        );
        assert_eq!(
            bar.key(Key::Named(NamedKey::Enter), NONE, None),
            FindInput::Step { forward: true }
        );
        assert_eq!(
            bar.key(Key::Named(NamedKey::Enter), SHIFT, None),
            FindInput::Step { forward: false }
        );
        assert_eq!(
            bar.key(Key::Named(NamedKey::Escape), NONE, None),
            FindInput::Close
        );
    }

    #[test]
    fn clearing_the_query_hides_the_count() {
        let mut bar = FindBar::default();
        bar.open();
        typed(&mut bar, "x");
        bar.reply(2, 1);
        assert_eq!(bar.key(ch('a'), CTRL, None), FindInput::Edited);
        assert_eq!(bar.key(ch('x'), CTRL, None), FindInput::Cut("x".into()));
        assert_eq!(bar.query(), "");
        assert_eq!(bar.label(), None);
        assert_eq!(bar.matches(), 0);
        assert_eq!(bar.key(ch('c'), CTRL, None), FindInput::Copy(String::new()));
        assert_eq!(bar.key(ch('v'), CTRL, None), FindInput::Paste);
        assert!(bar.insert("pasted"));
        assert_eq!(bar.query(), "pasted");
    }

    #[test]
    fn reopening_keeps_the_query_selected_and_searches_again() {
        let mut bar = FindBar::default();
        bar.open();
        typed(&mut bar, "word");
        bar.reply(4, 2);
        assert!(!bar.open(), "already open: only refocus");
        assert_eq!(bar.field().selected_text(), "word");
        assert!(bar.close());
        assert!(!bar.close());
        assert!(!bar.is_open());
        assert!(!bar.reply(1, 1), "a late reply does not show while closed");
        assert!(bar.open(), "reopened with a query: search again");
        assert_eq!(bar.field().selected_text(), "word");
        // Typing replaces the selected query.
        assert_eq!(typed(&mut bar, "z"), [FindInput::Search]);
        assert_eq!(bar.query(), "z");
    }

    #[test]
    fn layout_sits_top_right_and_shrinks() {
        let page = Rect::new(0.0, 104.0, 1200.0, 700.0);
        let l = FindLayout::new(page, 40.0);
        assert_eq!(l.rect, Rect::new(812.0, 104.0, 380.0, 44.0));
        assert_eq!(l.close, Rect::new(1156.0, 112.0, 28.0, 28.0));
        assert_eq!(l.next.max_x() + 4.0, l.close.x);
        assert_eq!(l.previous.max_x() + 4.0, l.next.x);
        assert_eq!(l.divider.max_x() + 8.0, l.previous.x);
        assert_eq!(l.count.max_x() + 8.0, l.divider.x);
        assert_eq!(l.field.x, 824.0);
        assert_eq!(l.field.max_x() + 8.0, l.count.x);
        assert_eq!(l.hit(Point::new(830.0, 120.0)), Some(FindHit::Field));
        assert_eq!(l.hit(Point::new(1160.0, 120.0)), Some(FindHit::Close));
        assert_eq!(
            l.hit(Point::new(l.next.x + 1.0, 120.0)),
            Some(FindHit::Next)
        );
        assert_eq!(
            l.hit(Point::new(l.count.x + 1.0, 120.0)),
            Some(FindHit::Bar)
        );
        assert_eq!(l.hit(Point::new(800.0, 120.0)), None);
        let narrow = FindLayout::new(Rect::new(0.0, 0.0, 300.0, 400.0), 0.0);
        assert_eq!(narrow.rect, Rect::new(8.0, 0.0, 284.0, 44.0));
    }
}
