//! Tab search (Ctrl+Shift+A): the open tabs of all windows, those closed
//! lately and the earlier sessions in one list, filtered by title and address
//! while typing. Window-free; `app_search` has it in the window and
//! `chrome::build_tab_search` draws it. Everything in it is gone when it
//! closes.

use std::sync::Arc;
use std::time::Instant;

use lumen_common::image::ImageRef;
use lumen_common::msg::TabId;
use lumen_common::{Point, Rect, Url};

use crate::backups::Backup;
use crate::listing;
use crate::omnibox::{NEW_TAB_URL, Omnibox};
use crate::settings::SavedTab;
use crate::suggest;

pub const WIDTH: f32 = 400.0;
/// The field above the list.
pub const FIELD_H: f32 = 44.0;
pub const ROW_H: f32 = 44.0;
const HEADING_H: f32 = 28.0;
/// Space below the last row.
const PAD: f32 = 6.0;
/// The list at most; longer ones scroll.
const LIST_MAX_H: f32 = 9.0 * ROW_H;
/// The button that closes a tab, at a row's right end.
const CLOSE_W: f32 = 36.0;

/// Closed tabs and windows, and sessions, shown before anything is typed.
const MAX_CLOSED: usize = 8;
const MAX_SESSIONS: usize = 6;
/// Tabs of earlier sessions found at once.
const MAX_FOUND: usize = 30;

/// What choosing an entry does.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    /// Go to the tab, in whatever window.
    Tab(TabId),
    /// Open a closed tab or window again (`TabManager::closed_tabs`).
    Closed(usize),
    ClosedWindow(usize),
    /// Open an earlier session, or one tab of it.
    Session(String),
    SessionTab(Box<SavedTab>),
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub target: Target,
    pub title: String,
    /// Below the title, after the group.
    pub detail: String,
    /// Of the page; `None`: it is several.
    pub url: Option<Url>,
    pub icon: Option<ImageRef>,
    pub audible: bool,
    pub muted: bool,
    /// When it was used or closed last (`None`: long ago).
    pub at: Option<Instant>,
    /// The tab shown in the window that searches.
    pub current: bool,
    /// What its group is called.
    pub group: String,
}

impl Entry {
    /// A page; its title may be missing.
    pub fn page(target: Target, title: &str, url: &Url) -> Entry {
        let short = suggest::short_address(url);
        let title = match title.trim() {
            "" => short,
            title => title,
        };
        Entry {
            target,
            title: title.to_owned(),
            detail: short.to_owned(),
            url: Some(url.clone()),
            icon: None,
            audible: false,
            muted: false,
            at: None,
            current: false,
            group: String::new(),
        }
    }

    fn several(target: Target, title: String, detail: String) -> Entry {
        Entry {
            target,
            title,
            detail,
            url: None,
            icon: None,
            audible: false,
            muted: false,
            at: None,
            current: false,
            group: String::new(),
        }
    }

    fn fit(&self, terms: &[String]) -> Option<f32> {
        let url = self.url.as_ref().map_or("", Url::as_str);
        if self.group.is_empty() {
            return suggest::matches(terms, url, &self.title);
        }
        suggest::matches(terms, url, &format!("{} {}", self.title, self.group))
    }

    /// The line below the title.
    pub fn below(&self) -> String {
        match (self.group.as_str(), self.detail.as_str()) {
            ("", detail) => detail.to_owned(),
            (group, "") => group.to_owned(),
            (group, detail) => format!("{group} \u{2022} {detail}"),
        }
    }

    fn same(&self, o: &Entry) -> bool {
        let icon = |e: &Entry| e.icon.as_ref().map(Arc::as_ptr);
        (
            &self.target,
            &self.title,
            &self.detail,
            self.current,
            &self.group,
        ) == (&o.target, &o.title, &o.detail, o.current, &o.group)
            && (self.audible, self.muted, self.at) == (o.audible, o.muted, o.at)
            && icon(self) == icon(o)
    }
}

/// What there is, before anything is typed.
#[derive(Clone, Debug, Default)]
pub struct Known {
    pub open: Vec<Entry>,
    /// Closed tabs and windows.
    pub closed: Vec<Entry>,
}

impl Known {
    fn same(&self, o: &Known) -> bool {
        let each = |a: &[Entry], b: &[Entry]| {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.same(b))
        };
        each(&self.open, &o.open) && each(&self.closed, &o.closed)
    }
}

#[derive(Clone, Debug)]
pub enum Row {
    Heading(&'static str),
    Entry(Entry),
}

impl Row {
    fn height(&self) -> f32 {
        match self {
            Row::Heading(_) => HEADING_H,
            Row::Entry(_) => ROW_H,
        }
    }
}

/// A part under the pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Field,
    Row(usize),
    /// The button that closes the tab of a row.
    Close(usize),
    Body,
}

/// The open search.
#[derive(Debug)]
pub struct Search {
    pub field: Omnibox,
    known: Known,
    sessions: Vec<Backup>,
    pub rows: Vec<Row>,
    /// The row Enter takes.
    pub chosen: Option<usize>,
    /// The arrows chose it: who reads the screen hears it.
    pub stepped: bool,
    pub scroll: f32,
    pub hover: Option<Part>,
    pub pressed: Option<Part>,
}

impl Search {
    /// `sessions`: the earlier ones, the last one first.
    pub fn new(sessions: Vec<Backup>) -> Search {
        let mut field = Omnibox::new();
        field.focus("");
        Search {
            field,
            known: Known::default(),
            sessions,
            rows: Vec::new(),
            chosen: None,
            stepped: false,
            scroll: 0.0,
            hover: None,
            pressed: None,
        }
    }

    /// What there is now; whether that changes the list.
    pub fn feed(&mut self, known: Known, now: u64, offset: i64) -> bool {
        if !self.rows.is_empty() && self.known.same(&known) {
            return false;
        }
        let chosen = self.chosen_entry().map(|e| e.target.clone());
        let (place, scroll) = (self.chosen, self.scroll);
        self.known = known;
        self.find(now, offset);
        // The same one stays chosen, or the one that took its place.
        let again = chosen.and_then(|t| self.place_of(&t));
        if let Some(place) = place {
            let next = (place..self.rows.len()).find(|&i| self.entry(i).is_some());
            self.chosen = again.or(next).or(self.last());
        }
        self.scroll = scroll;
        true
    }

    fn place_of(&self, target: &Target) -> Option<usize> {
        let is = |r: &Row| matches!(r, Row::Entry(e) if e.target == *target);
        self.rows.iter().position(is)
    }

    fn last(&self) -> Option<usize> {
        (0..self.rows.len())
            .rev()
            .find(|&i| self.entry(i).is_some())
    }

    /// The list for what is typed.
    pub fn find(&mut self, now: u64, offset: i64) {
        let terms: Vec<String> = self
            .field
            .text()
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();
        let mut rows = Vec::new();
        let mut section = |heading, entries: Vec<Entry>| {
            if !entries.is_empty() {
                rows.push(Row::Heading(heading));
                rows.extend(entries.into_iter().map(Row::Entry));
            }
        };
        // The best match first, then the one used last; the tab in front is
        // where one is already.
        let ranked = |of: &[Entry]| {
            let mut found: Vec<(f32, &Entry)> = of
                .iter()
                .filter_map(|e| Some((e.fit(&terms)?, e)))
                .collect();
            found.sort_by(|(fa, a), (fb, b)| {
                (a.current.cmp(&b.current))
                    .then(fb.total_cmp(fa))
                    .then(b.at.cmp(&a.at))
            });
            found
                .into_iter()
                .map(|(_, e)| e.clone())
                .collect::<Vec<_>>()
        };
        section("Open tabs", ranked(&self.known.open));
        let mut closed = ranked(&self.known.closed);
        closed.truncate(MAX_CLOSED);
        section("Recently closed", closed);
        section(
            "Earlier sessions",
            if terms.is_empty() {
                whole_sessions(&self.sessions, now, offset)
            } else {
                session_tabs(&self.sessions, &terms, now, offset)
            },
        );
        self.rows = rows;
        self.chosen = (0..self.rows.len()).find(|&i| self.entry(i).is_some());
        self.stepped = false;
        self.scroll = 0.0;
        self.hover = None;
        self.pressed = None;
    }

    pub fn entry(&self, i: usize) -> Option<&Entry> {
        match self.rows.get(i)? {
            Row::Entry(e) => Some(e),
            Row::Heading(_) => None,
        }
    }

    pub fn chosen_entry(&self) -> Option<&Entry> {
        self.entry(self.chosen?)
    }

    /// Whether the tab of row `i` can be closed from here.
    pub fn closes(&self, i: usize) -> Option<TabId> {
        match self.entry(i)?.target {
            Target::Tab(id) => Some(id),
            _ => None,
        }
    }

    /// `by` entries down (up), around the ends when it is one.
    pub fn step(&mut self, by: isize, layout: &Layout) {
        let entries: Vec<usize> = (0..self.rows.len())
            .filter(|&i| self.entry(i).is_some())
            .collect();
        let n = entries.len() as isize;
        if n == 0 {
            return;
        }
        let now = entries.iter().position(|&i| Some(i) == self.chosen);
        let to = match now.map(|n| n as isize) {
            None if by > 0 => 0,
            None => n - 1,
            Some(at) if by.abs() == 1 => (at + by).rem_euclid(n),
            Some(at) => (at + by).clamp(0, n - 1),
        };
        self.chosen = Some(entries[to as usize]);
        self.stepped = true;
        self.show_chosen(layout);
    }

    fn top(&self, i: usize) -> f32 {
        self.rows[..i].iter().map(Row::height).sum()
    }

    fn content_h(&self) -> f32 {
        self.top(self.rows.len()) + PAD
    }

    fn show_chosen(&mut self, layout: &Layout) {
        let Some(i) = self.chosen else { return };
        // (With the heading above the first one.)
        let heading = i > 0 && matches!(self.rows[i - 1], Row::Heading(_));
        let top = self.top(if heading { i - 1 } else { i });
        let end = self.top(i) + ROW_H + PAD;
        self.scroll = self.scroll.min(top).max(end - layout.list.height);
        self.scroll_by(0.0, layout);
    }

    /// Whether that moved the list.
    pub fn scroll_by(&mut self, by: f32, layout: &Layout) -> bool {
        let most = (self.content_h() - layout.list.height).max(0.0);
        let to = (self.scroll + by).clamp(0.0, most);
        std::mem::replace(&mut self.scroll, to) != to
    }

    /// Below `anchor` (its button, or the end of the tab strip) in `window`.
    pub fn layout(&self, anchor: Rect, window: Rect) -> Layout {
        let width = WIDTH.min(window.width - 16.0).max(120.0);
        let x = (anchor.max_x() - width).clamp(8.0, (window.max_x() - width - 8.0).max(8.0));
        let y = (anchor.max_y() + 4.0).round();
        let content = if self.rows.is_empty() {
            ROW_H
        } else {
            self.content_h()
        };
        let room = (window.max_y() - 8.0 - y - FIELD_H).max(ROW_H);
        let list_h = content.min(LIST_MAX_H).min(room);
        let rect = Rect::new(x.round(), y, width, FIELD_H + list_h);
        Layout {
            rect,
            field: Rect::new(rect.x + 40.0, y, width - 40.0 - 12.0, FIELD_H),
            list: Rect::new(rect.x, y + FIELD_H, width, list_h),
        }
    }

    /// The rows that can be seen, and where (parts may be out of the list).
    pub fn shown<'a>(&'a self, layout: &Layout) -> impl Iterator<Item = (usize, &'a Row, Rect)> {
        let list = layout.list;
        let mut y = list.y - self.scroll;
        let rows = self.rows.iter().enumerate().map(move |(i, row)| {
            let rect = Rect::new(list.x, y, list.width, row.height());
            y = rect.max_y();
            (i, row, rect)
        });
        rows.skip_while(move |(.., r)| r.max_y() <= list.y)
            .take_while(move |(.., r)| r.y < list.max_y())
    }

    /// Where the bar beside the list is, if it scrolls.
    pub fn thumb(&self, layout: &Layout) -> Option<Rect> {
        let list = layout.list;
        let all = self.content_h();
        if self.rows.is_empty() || all <= list.height {
            return None;
        }
        let track = list.height - 4.0;
        let h = (track * list.height / all).max(16.0);
        let y = list.y + 2.0 + (track - h) * self.scroll / (all - list.height);
        Some(Rect::new(list.max_x() - 5.0, y, 3.0, h))
    }

    pub fn part_at(&self, layout: &Layout, p: Point) -> Option<Part> {
        if !layout.rect.contains(p) {
            return None;
        }
        if p.y < layout.list.y {
            return Some(Part::Field);
        }
        let row = self.shown(layout).find(|(.., r)| r.contains(p));
        Some(match row {
            Some((i, Row::Entry(_), r)) => {
                if self.closes(i).is_some() && close_rect(r).contains(p) {
                    Part::Close(i)
                } else {
                    Part::Row(i)
                }
            }
            _ => Part::Body,
        })
    }

    /// Whether row `i` shows its button.
    pub fn shows_close(&self, i: usize) -> bool {
        let hovered = matches!(self.hover, Some(Part::Row(h) | Part::Close(h)) if h == i);
        self.closes(i).is_some() && (hovered || self.chosen == Some(i))
    }
}

pub fn close_rect(row: Rect) -> Rect {
    Rect::new(row.max_x() - CLOSE_W - 4.0, row.y, CLOSE_W, row.height)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
    pub rect: Rect,
    /// The text of the field.
    pub field: Rect,
    pub list: Rect,
}

fn when(b: &Backup, now: u64, offset: i64) -> String {
    let day = listing::day_label(b.at, now, offset);
    format!("{day}, {}", listing::time_label(b.at, offset))
}

fn whole_sessions(sessions: &[Backup], now: u64, offset: i64) -> Vec<Entry> {
    let entry = |b: &Backup| {
        let target = Target::Session(b.id.clone());
        Entry::several(
            target,
            when(b, now, offset),
            listing::session_size(&b.saved),
        )
    };
    sessions.iter().take(MAX_SESSIONS).map(entry).collect()
}

fn session_tabs(sessions: &[Backup], terms: &[String], now: u64, offset: i64) -> Vec<Entry> {
    let mut found: Vec<Entry> = Vec::new();
    for b in sessions {
        for t in b.saved.windows.iter().flat_map(|w| &w.tabs) {
            let again = || found.iter().any(|e| e.url.as_ref() == Some(&t.url));
            if t.url.as_str() == NEW_TAB_URL
                || suggest::matches(terms, t.url.as_str(), &t.title).is_none()
                || again()
            {
                continue;
            }
            let mut entry = Entry::page(Target::SessionTab(Box::new(t.clone())), &t.title, &t.url);
            entry.detail = format!("{} \u{2022} {}", when(b, now, offset), entry.detail);
            found.push(entry);
            if found.len() == MAX_FOUND {
                return found;
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{SavedSession, SavedWindows};
    use std::time::Duration;

    const NOW: u64 = 1_797_694_200;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    fn known() -> Known {
        let start = Instant::now();
        let tab = |id, title, url: &str, ago: u64| Entry {
            at: Some(start + Duration::from_secs(100 - ago)),
            ..Entry::page(Target::Tab(TabId(id)), title, &u(url))
        };
        let current = Entry {
            current: true,
            ..tab(1, "News of the day", "https://news.test/", 0)
        };
        Known {
            open: vec![
                current,
                tab(2, "Cats", "https://pets.test/cats", 9),
                tab(3, "", "https://docs.test/news", 5),
            ],
            closed: vec![Entry::page(
                Target::Closed(0),
                "Old news",
                &u("https://old.test/"),
            )],
        }
    }

    fn sessions() -> Vec<Backup> {
        let tab = |url: &str| SavedTab::of_user(u(url));
        let session = |id: &str, tabs| Backup {
            id: id.to_owned(),
            at: NOW - 86_400,
            saved: SavedWindows {
                windows: vec![SavedSession {
                    tabs,
                    ..SavedSession::default()
                }],
                running: false,
            },
        };
        vec![
            session("2-1", vec![tab("https://news.test/a"), tab("about:newtab")]),
            session(
                "1-1",
                vec![tab("https://news.test/a"), tab("https://b.test/")],
            ),
        ]
    }

    fn lines(s: &Search) -> Vec<String> {
        let line = |r: &Row| match r {
            Row::Heading(h) => format!("# {h}"),
            Row::Entry(e) => e.title.clone(),
        };
        s.rows.iter().map(line).collect()
    }

    fn search() -> Search {
        let mut s = Search::new(sessions());
        assert!(s.feed(known(), NOW, 0));
        s
    }

    fn type_in(s: &mut Search, text: &str) {
        s.field.focus("");
        s.field.insert(text, None);
        s.find(NOW, 0);
    }

    #[test]
    fn the_tab_used_last_comes_first_and_the_one_in_front_last() {
        let s = search();
        assert_eq!(
            lines(&s),
            [
                "# Open tabs",
                "docs.test/news",
                "Cats",
                "News of the day",
                "# Recently closed",
                "Old news",
                "# Earlier sessions",
                "Yesterday, 3:30 PM",
                "Yesterday, 3:30 PM",
            ]
        );
        assert_eq!(s.chosen, Some(1));
    }

    #[test]
    fn typing_filters_by_title_and_address() {
        let mut s = search();
        type_in(&mut s, "NEWS");
        assert_eq!(
            lines(&s),
            [
                "# Open tabs",
                "docs.test/news",
                "News of the day",
                "# Recently closed",
                "Old news",
                "# Earlier sessions",
                // (Once, though two sessions have it.)
                "news.test/a",
            ]
        );
        assert!(
            matches!(&s.entry(6).unwrap().target, Target::SessionTab(t) if t.url == u("https://news.test/a"))
        );
        type_in(&mut s, "cats pets");
        assert_eq!(lines(&s), ["# Open tabs", "Cats"]);
        type_in(&mut s, "nothing like it");
        assert!(s.rows.is_empty() && s.chosen_entry().is_none());
    }

    #[test]
    fn a_closed_tab_gives_its_place_to_the_next() {
        let mut s = search();
        s.chosen = Some(2);
        let mut less = known();
        less.open.remove(1);
        assert!(s.feed(less.clone(), NOW, 0));
        assert_eq!(s.chosen_entry().unwrap().title, "News of the day");
        less.open.clear();
        less.closed.clear();
        s.feed(less, NOW, 0);
        assert!(s.chosen_entry().is_some());
    }

    #[test]
    fn steps_scroll_and_wrap() {
        let mut s = Search::new(Vec::new());
        let start = Instant::now();
        let open = (0..40)
            .map(|i| Entry {
                at: Some(start + Duration::from_secs(100 - i)),
                ..Entry::page(
                    Target::Tab(TabId(i)),
                    &format!("t{i}"),
                    &u("https://a.test/"),
                )
            })
            .collect();
        s.feed(
            Known {
                open,
                closed: Vec::new(),
            },
            NOW,
            0,
        );
        let window = Rect::new(0.0, 0.0, 1000.0, 700.0);
        let layout = s.layout(Rect::new(960.0, 9.0, 24.0, 24.0), window);
        assert!(layout.rect.max_x() <= 992.0 && layout.rect.max_y() <= 692.0);
        assert!(s.thumb(&layout).is_some());
        for _ in 0..12 {
            s.step(1, &layout);
        }
        assert_eq!(s.chosen_entry().unwrap().title, "t12");
        let (.., rect) = s.shown(&layout).find(|r| Some(r.0) == s.chosen).unwrap();
        assert!(rect.y >= layout.list.y && rect.max_y() <= layout.list.max_y());
        s.step(-20, &layout);
        assert_eq!((s.chosen, s.scroll), (Some(1), 0.0));
        s.step(-1, &layout);
        assert_eq!(s.chosen_entry().unwrap().title, "t39");
        assert!(!s.scroll_by(999.0, &layout), "it is at the end");
        // Its parts.
        let (i, _, r) = s.shown(&layout).last().unwrap();
        let at = |x: f32, y: f32| s.part_at(&layout, Point::new(x, y));
        assert_eq!(at(r.x + 50.0, r.y + 5.0), Some(Part::Row(i)));
        assert_eq!(at(r.max_x() - 20.0, r.y + 5.0), Some(Part::Close(i)));
        assert_eq!(at(r.x + 50.0, layout.rect.y + 5.0), Some(Part::Field));
        assert_eq!(at(r.x - 5.0, r.y), None);
        // A narrow and low window.
        let window = Rect::new(0.0, 0.0, 300.0, 200.0);
        let layout = s.layout(Rect::new(200.0, 9.0, 24.0, 24.0), window);
        assert!(layout.rect.x >= 8.0 && layout.rect.max_x() <= 292.0);
        assert!(layout.rect.max_y() <= 192.0);
    }
}
