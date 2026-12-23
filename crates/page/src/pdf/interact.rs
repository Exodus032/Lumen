//! Text of the PDF viewer as the user meets it: find in page, selecting
//! with the mouse, copying and links. Positions are page and character
//! index; the highlights are drawn over the page images when a display list
//! is built.

use std::sync::Arc;

use lumen_common::Url;
use lumen_common::display::{CornerRadii, DisplayItem, DisplayList};
use lumen_common::dom::NodeId;
use lumen_common::geom::{Point, Rect};
use lumen_common::msg::{Disposition, EngineEvent, Modifiers, MouseButton};
use lumen_common::script::ScriptHost as _;
use lumen_common::style::{BlendMode, Color, Cursor, FilterOp, ObjectFit};

use super::PdfView;
use super::text::{Char, Link, PageText, SOFT_HYPHEN, Target};
use super::worker::{Done, Match, Position, append_text, plain_quote};
use crate::engine::Engine;
use crate::find::{ACTIVE_MATCH, MATCH, normalize_query};
use crate::selection::{SelectionDrag, is_word};
use crate::state::DocState;

/// The selection highlight of Chrome's PDF viewer (multiplied onto the
/// page).
const SELECTION: Color = Color::rgb(153, 193, 218);

/// A search: its matches by page, as far as they are known.
pub(super) struct Find {
    id: u64,
    query: String,
    pages: Vec<Vec<Match>>,
    total: usize,
    finished: bool,
    /// (page, index into its matches).
    active: Option<(usize, usize)>,
    /// Where the search started: a page and a row of it (units of
    /// [`Char`]). The first match from there becomes the active one.
    from: (usize, u16),
}

/// What a drag selects by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Unit {
    Char,
    Word,
    Line,
}

/// The viewer's text interaction state.
#[derive(Default)]
pub(super) struct Interaction {
    searches: u64,
    find: Option<Find>,
    /// Anchor and focus.
    selection: Option<(Position, Position)>,
    /// A drag: its unit and what the press selected.
    drag: Option<(Unit, Position, Position)>,
    /// A press on a page whose text is not there yet: where, the click
    /// count, and whether it extends the selection.
    pending: Option<(Point, u32, bool)>,
    /// The link pressed: the click follows it when it ends there too.
    pressed: Option<Link>,
}

fn ordered(a: Position, b: Position) -> (Position, Position) {
    if a <= b { (a, b) } else { (b, a) }
}

/// `t` of 65535 between `start` and `start + len`.
fn lerp(start: f32, len: f32, t: u16) -> f32 {
    start + len * f32::from(t) / 65_535.0
}

/// The character ranges `start..end` covers as rectangles, one per line (or
/// part of a line that is set apart).
fn line_boxes(chars: &[Char], start: usize, end: usize) -> Vec<Char> {
    let end = end.min(chars.len());
    let mut out: Vec<Char> = Vec::new();
    let mut open = false;
    for c in chars.get(start..end).unwrap_or_default() {
        if c.ch == '\n' {
            open = false;
            continue;
        }
        let height = |c: &Char| u32::from(c.y1.saturating_sub(c.y0));
        if let Some(last) = out.last_mut().filter(|_| open) {
            // The same line: rows shared, no jump back or far ahead.
            let shared = last.y1.min(c.y1).saturating_sub(last.y0.max(c.y0));
            let least = height(last).min(height(c));
            let gap = u32::from(
                c.x0.saturating_sub(last.x1)
                    .max(last.x0.saturating_sub(c.x1)),
            );
            if u32::from(shared) * 2 >= least && gap <= 2 * height(last).max(height(c)) + 1 {
                last.x0 = last.x0.min(c.x0);
                last.x1 = last.x1.max(c.x1);
                last.y0 = last.y0.min(c.y0);
                last.y1 = last.y1.max(c.y1);
                continue;
            }
        }
        out.push(*c);
        open = true;
    }
    out.retain(|b| b.x0 < b.x1 && b.y0 < b.y1);
    out
}

/// The word around character `at` (a word hyphenated at a line end is one),
/// else that character.
fn word(chars: &[Char], at: usize) -> (usize, usize) {
    let inside = |i: usize| {
        let c = chars[i].ch;
        let neighbour =
            |j: Option<usize>| j.and_then(|j| chars.get(j)).is_some_and(|c| is_word(c.ch));
        is_word(c)
            || c == SOFT_HYPHEN
            || matches!(c, '\'' | '\u{2019}')
                && neighbour(i.checked_sub(1))
                && neighbour(Some(i + 1))
    };
    if !inside(at) {
        return (at, at + 1);
    }
    let start = (0..at).rev().take_while(|&i| inside(i)).last();
    let end = (at..chars.len()).take_while(|&i| inside(i)).last();
    (start.unwrap_or(at), end.unwrap_or(at) + 1)
}

/// The line around character `at`, without its end.
fn line(chars: &[Char], at: usize) -> (usize, usize) {
    let start = chars[..at].iter().rposition(|c| c.ch == '\n');
    let end = chars[at..].iter().position(|c| c.ch == '\n');
    (
        start.map_or(0, |i| i + 1),
        end.map_or(chars.len(), |i| at + i),
    )
}

/// Whether the position after character `i` is nearer than the one before
/// it to `x`, `y` (units of [`Char`], scaled by `sx`, `sy` to CSS px).
fn past_middle(chars: &[Char], i: usize, x: f32, y: f32, sx: f32, sy: f32) -> bool {
    let middle = |c: &Char| {
        (
            (f32::from(c.x0) + f32::from(c.x1)) / 2.0 * sx,
            (f32::from(c.y0) + f32::from(c.y1)) / 2.0 * sy,
        )
    };
    let c = middle(&chars[i]);
    // The way the line runs, from its next or previous character.
    let (a, b) = match chars.get(i + 1).filter(|n| n.ch != '\n') {
        Some(n) => (c, middle(n)),
        None => match i.checked_sub(1).map(|p| &chars[p]).filter(|p| p.ch != '\n') {
            Some(p) => (middle(p), c),
            None => (c, (c.0 + 1.0, c.1)),
        },
    };
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let (x, y) = (x * sx - c.0, y * sy - c.1);
    if dx.abs() >= dy.abs() {
        x * dx > 0.0
    } else {
        y * dy > 0.0
    }
}

impl PdfView {
    /// The document rectangle of a box on page `page`.
    pub(super) fn page_box(&self, page: usize, b: (u16, u16, u16, u16)) -> Rect {
        let r = self.layout.pages.get(page).copied().unwrap_or_default();
        let (x0, x1, y0, y1) = b;
        let flip = |v: u16| u16::MAX - v;
        // The page as shown is turned clockwise.
        let (x0, x1, y0, y1) = match self.how.rotation {
            90 => (flip(y1), flip(y0), x0, x1),
            180 => (flip(x1), flip(x0), flip(y1), flip(y0)),
            270 => (y0, y1, flip(x1), flip(x0)),
            _ => (x0, x1, y0, y1),
        };
        let (left, top) = (lerp(r.x, r.width, x0), lerp(r.y, r.height, y0));
        Rect::new(
            left,
            top,
            lerp(r.x, r.width, x1) - left,
            lerp(r.y, r.height, y1) - top,
        )
    }

    /// The page at document point `p` (the nearest one with `nearest`), the
    /// point on it (units of [`Char`]) and those units' size in CSS px.
    fn page_point(&self, p: Point, nearest: bool) -> Option<(usize, f32, f32, f32, f32)> {
        let pages = &self.layout.pages;
        let page = if nearest {
            let away = |r: &Rect| {
                let (dx, dy) = (
                    (r.x - p.x).max(p.x - r.max_x()).max(0.0),
                    (r.y - p.y).max(p.y - r.max_y()).max(0.0),
                );
                dx.hypot(dy)
            };
            let all = pages.iter().map(away).enumerate();
            all.min_by(|a, b| a.1.total_cmp(&b.1))?.0
        } else {
            pages
                .iter()
                .position(|r| (r.x..r.max_x()).contains(&p.x) && (r.y..r.max_y()).contains(&p.y))?
        };
        let r = pages[page];
        if r.width <= 0.0 || r.height <= 0.0 {
            return None;
        }
        let (u, v) = ((p.x - r.x) / r.width, (p.y - r.y) / r.height);
        let (x, y, w, h) = match self.how.rotation {
            90 => (v, 1.0 - u, r.height, r.width),
            180 => (1.0 - u, 1.0 - v, r.width, r.height),
            270 => (1.0 - v, u, r.height, r.width),
            _ => (u, v, r.width, r.height),
        };
        const UNITS: f32 = 65_535.0;
        Some((page, x * UNITS, y * UNITS, w / UNITS, h / UNITS))
    }

    /// The character at a point of a page's text, or the nearest one: on
    /// the nearest line, then along it. The distances to its box in CSS px
    /// come along.
    fn nearest_char(
        text: &PageText,
        (x, y, sx, sy): (f32, f32, f32, f32),
    ) -> Option<(usize, f32, f32)> {
        let away = |v: f32, lo: u16, hi: u16| (f32::from(lo) - v).max(v - f32::from(hi)).max(0.0);
        text.chars
            .iter()
            .enumerate()
            .filter(|(_, c)| c.ch != '\n')
            .map(|(i, c)| (i, away(x, c.x0, c.x1) * sx, away(y, c.y0, c.y1) * sy))
            .min_by(|a, b| {
                (a.2, a.1)
                    .partial_cmp(&(b.2, b.1))
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
    }

    /// The link at document point `p`.
    fn link_at(&self, p: Point) -> Option<Link> {
        let (page, x, y, ..) = self.page_point(p, false)?;
        let text = self.text.page(page)?;
        let inside = |l: &&Link| {
            (f32::from(l.x0)..=f32::from(l.x1)).contains(&x)
                && (f32::from(l.y0)..=f32::from(l.y1)).contains(&y)
        };
        text.links.iter().rev().find(inside).cloned()
    }

    /// The web address `target` opens; none for other kinds of URLs (files,
    /// scripts) and for places in the document.
    fn web_url(&self, target: &Target) -> Option<Url> {
        let Target::Url(s) = target else {
            return None;
        };
        let url = match Url::parse(s) {
            Ok(url) => url,
            // Written without a scheme.
            Err(_) => Url::parse(&format!("http://{s}")).ok()?,
        };
        matches!(url.scheme(), "http" | "https" | "mailto" | "ftp").then_some(url)
    }

    /// What the pointer at document point `p` over element `target` is on:
    /// a link's address and the cursor; `None` off the pages.
    pub(crate) fn hover(&self, target: NodeId, p: Point) -> Option<(Option<Url>, Cursor)> {
        if !self.pages.contains(&target) {
            return None;
        }
        if let Some(link) = self.link_at(p) {
            return Some((self.web_url(&link.target), Cursor::Pointer));
        }
        let over_text = self
            .page_point(p, false)
            .is_some_and(|(page, x, y, sx, sy)| {
                self.text
                    .page(page)
                    .and_then(|t| Self::nearest_char(&t, (x, y, sx, sy)))
                    .is_some_and(|(_, dx, dy)| dx <= 0.0 && dy <= 0.0)
            });
        let cursor = if over_text {
            Cursor::Text
        } else {
            Cursor::Default
        };
        Some((None, cursor))
    }

    /// The unit of text at document point `p`: its first and last position,
    /// and the caret position nearest the point. `Err(())`: the page's text
    /// is not there yet; `Ok(None)`: no text to select there.
    #[allow(clippy::type_complexity)]
    fn unit_at(&self, p: Point, unit: Unit) -> Result<Option<(Position, Position, Position)>, ()> {
        let Some((page, x, y, sx, sy)) = self.page_point(p, true) else {
            return Ok(None);
        };
        let Some(text) = self.text.page(page) else {
            return if self.text.unreadable() {
                Ok(None)
            } else {
                Err(())
            };
        };
        let Some((i, ..)) = Self::nearest_char(&text, (x, y, sx, sy)) else {
            return Ok(None);
        };
        let at = |index| Position { page, index };
        let after = past_middle(&text.chars, i, x, y, sx, sy);
        let caret = at(i + usize::from(after));
        let (start, end) = match unit {
            Unit::Char => (caret.index, caret.index),
            Unit::Word => word(&text.chars, i),
            Unit::Line => line(&text.chars, i),
        };
        Ok(Some((at(start), at(end), caret)))
    }

    /// The selection from its start to its end, if it is not empty.
    fn selected(&self) -> Option<(Position, Position)> {
        let (a, b) = self.interaction.selection?;
        (a != b).then(|| ordered(a, b))
    }

    /// The selected text as far as it is at hand (the context menu).
    pub(crate) fn selection_text(&self) -> String {
        let mut out = String::new();
        if let Some((from, to)) = self.selected() {
            for page in from.page..=to.page.min(self.sizes.len().saturating_sub(1)) {
                let Some(text) = self.text.page(page) else {
                    break;
                };
                append_text(&mut out, page, &text, from, to);
                if out.len() > 64 << 10 {
                    break;
                }
            }
        }
        out
    }

    /// Draw what goes over the page images into `list`: the tiles of large
    /// pages, where form fields are, the find matches and the selection
    /// (multiplied so the text shows through). Only pages whose text is at
    /// hand (those on screen) have any. The form controls stay on top.
    pub(crate) fn paint_over(&self, list: &mut DisplayList, focused: Option<NodeId>) {
        let mut items = Vec::new();
        for (key, place) in &self.tiles {
            // After a change the old one stands in for the new.
            if let Some(image) = self.renderer.lookup(key, true) {
                items.push(DisplayItem::Image {
                    rect: *place,
                    image,
                    fit: ObjectFit::Fill,
                    position: Default::default(),
                    opacity: 1.0,
                });
            }
        }
        self.field_highlights(focused, &mut items);
        self.mark_text(&mut items);
        if items.is_empty() {
            return;
        }
        // After the last page's image, outside every clip.
        let (mut depth, mut at) = (0, None);
        for (i, item) in list.items.iter().enumerate() {
            match item {
                DisplayItem::PushFixed => break,
                DisplayItem::PushClip { .. }
                | DisplayItem::PushMask { .. }
                | DisplayItem::PushGradientMask { .. }
                | DisplayItem::PushTextMask { .. }
                | DisplayItem::PushClipPolygon { .. }
                | DisplayItem::PushFilter { .. } => depth += 1,
                DisplayItem::PopClip => depth -= 1,
                DisplayItem::Image { .. } => at = None,
                _ => {}
            }
            if depth == 0 && at.is_none() {
                at = Some(i + 1);
            }
        }
        let at = at.unwrap_or(0);
        list.items.splice(at..at, items);
    }

    /// The find matches and the selection.
    fn mark_text(&self, over: &mut Vec<DisplayItem>) {
        let find = self.interaction.find.as_ref().filter(|f| f.total > 0);
        let selected = self.selected();
        if find.is_none() && selected.is_none() {
            return;
        }
        let mut items = Vec::new();
        for &page in &self.shown {
            let Some(text) = self.text.page(page) else {
                continue;
            };
            let mut push = |start: usize, end: usize, color: Color| {
                for b in line_boxes(&text.chars, start, end) {
                    items.push(DisplayItem::Rect {
                        rect: self.page_box(page, (b.x0, b.x1, b.y0, b.y1)),
                        color,
                        radii: CornerRadii::ZERO,
                    });
                }
            };
            if let Some(f) = find {
                for (k, m) in f.pages[page].iter().enumerate() {
                    let color = if f.active == Some((page, k)) {
                        ACTIVE_MATCH
                    } else {
                        MATCH
                    };
                    push(m.start as usize, m.end as usize, color);
                }
            }
            if let Some((from, to)) = selected.filter(|s| (s.0.page..=s.1.page).contains(&page)) {
                let start = if page == from.page { from.index } else { 0 };
                let end = if page == to.page {
                    to.index
                } else {
                    usize::MAX
                };
                push(start, end, SELECTION);
            }
        }
        let bounds = items
            .iter()
            .filter_map(|i| match i {
                DisplayItem::Rect { rect, .. } => Some(*rect),
                _ => None,
            })
            .reduce(|a, b| a.union(&b));
        let Some(bounds) = bounds else { return };
        items.insert(
            0,
            DisplayItem::PushFilter {
                ops: Arc::from([FilterOp::Blend(BlendMode::Multiply)]),
                bounds,
            },
        );
        items.push(DisplayItem::PopClip);
        over.append(&mut items);
    }
}

impl Find {
    /// The active match when none is yet: the first one from where the
    /// search started, else (all pages searched) the first of the document.
    fn choose(&mut self) {
        if self.active.is_some() {
            return;
        }
        let (page, row) = self.from;
        let below = self.pages[page].iter().position(|m| m.y1 > row);
        let first = |mut pages: std::ops::Range<usize>| {
            pages.find(|&p| !self.pages[p].is_empty()).map(|p| (p, 0))
        };
        self.active = below
            .map(|k| (page, k))
            .or_else(|| first(page + 1..self.pages.len()))
            .or_else(|| self.finished.then(|| first(0..self.pages.len())).flatten());
    }

    /// The match after (before) the active one, around the ends.
    fn step(&mut self, forward: bool) {
        let Some((page, k)) = self.active else { return };
        let n = self.pages.len();
        self.active = Some(if forward && k + 1 < self.pages[page].len() {
            (page, k + 1)
        } else if !forward && k > 0 {
            (page, k - 1)
        } else {
            let next = (1..=n)
                .map(|d| (if forward { page + d } else { page + n - d }) % n)
                .find(|&p| !self.pages[p].is_empty())
                .unwrap_or(page);
            let k = if forward {
                0
            } else {
                self.pages[next].len() - 1
            };
            (next, k)
        });
    }

    /// The counts the find bar shows.
    fn reply(&self) -> EngineEvent {
        let active = self.active.map_or(0, |(page, k)| {
            self.pages[..page].iter().map(Vec::len).sum::<usize>() + k + 1
        });
        EngineEvent::FindReply {
            matches: self.total as u32,
            active: active as u32,
        }
    }
}

impl DocState {
    /// Replace the PDF selection (highlights follow).
    fn set_pdf_selection(&mut self, selection: Option<(Position, Position)>) {
        let Some(view) = self.pdf.as_deref_mut() else {
            return;
        };
        let before = view.selected();
        view.interaction.selection = selection;
        if view.selected() != before {
            self.highlights_changed();
        }
    }
}

impl Engine {
    /// `EngineCommand::Find` in the PDF viewer.
    pub(crate) fn pdf_find(&mut self, query: String, forward: bool, next: bool) {
        let (scroll, viewport) = (self.scroll, self.viewport);
        let Some(state) = self.state() else { return };
        let known = state.borrow_mut().with_pdf(|view, st| {
            // A locked document has no pages to search.
            if view.sizes.is_empty() {
                return None;
            }
            let it = &mut view.interaction;
            if let Some(f) = it.find.as_mut().filter(|f| f.query == query) {
                if next {
                    f.step(forward);
                    st.highlights_changed();
                }
                return Some(f.finished || f.total > 0);
            }
            st.highlights_changed();
            it.searches += 1;
            let needle =
                normalize_query(&query).map(|q| q.chars().map(plain_quote).collect::<String>());
            // From the top of what is on screen.
            let top = Point::new(
                scroll.x + (view.how.left + viewport.width) / 2.0,
                scroll.y + view.how.top,
            );
            let from = view
                .page_point(top, true)
                .filter(|_| view.how.rotation == 0)
                .map_or((view.current, 0), |(page, _, y, ..)| {
                    (page, y.clamp(0.0, 65_535.0) as u16)
                });
            let it = &mut view.interaction;
            it.find = Some(Find {
                id: it.searches,
                query,
                pages: vec![Vec::new(); view.sizes.len()],
                total: 0,
                finished: needle.is_none(),
                active: None,
                from,
            });
            match needle {
                Some(needle) => {
                    view.text.search(it.searches, needle, from.0);
                    Some(false)
                }
                None => {
                    view.text.stop_search();
                    Some(true)
                }
            }
        });
        // A new search answers as its matches arrive (`pdf_text_poll`).
        match known.flatten() {
            Some(true) => self.pdf_show_match(),
            Some(false) => {}
            None => self.emit(EngineEvent::FindReply {
                matches: 0,
                active: 0,
            }),
        }
    }

    /// Tell the find bar the counts and scroll the active match into view.
    fn pdf_show_match(&mut self) {
        let Some(state) = self.state() else { return };
        let (reply, rect, bar, side) = {
            let st = state.borrow();
            let Some(view) = st.pdf.as_deref() else {
                return;
            };
            let Some(f) = &view.interaction.find else {
                return;
            };
            let rect = f.active.map(|(page, k)| {
                let m = f.pages[page][k];
                view.page_box(page, (m.x0, m.x1, m.y0, m.y1))
            });
            (f.reply(), rect, view.how.top, view.how.left)
        };
        if let Some(r) = rect {
            let (scroll, v) = (self.scroll, self.viewport);
            let mut to = scroll;
            if r.y < scroll.y + bar || r.max_y() > scroll.y + v.height {
                let middle = bar + (v.height - bar) / 2.0;
                to.y = r.y + r.height / 2.0 - middle;
            }
            if r.x < scroll.x + side || r.max_x() > scroll.x + v.width {
                to.x = r.x + r.width / 2.0 - (side + v.width) / 2.0;
            }
            if to != scroll {
                self.pdf_scroll_to(to);
            }
        }
        self.emit(reply);
    }

    /// `EngineCommand::StopFind`: the highlights go, the active match
    /// becomes the selection.
    pub(crate) fn pdf_stop_find(&mut self) {
        let Some(state) = self.state() else { return };
        let mut st = state.borrow_mut();
        let selection = st.with_pdf(|view, st| {
            let f = view.interaction.find.take()?;
            view.text.stop_search();
            st.highlights_changed();
            let (page, k) = f.active?;
            let m = f.pages[page][k];
            let at = |index: u32| Position {
                page,
                index: index as usize,
            };
            Some((at(m.start), at(m.end)))
        });
        if let Some(Some(s)) = selection {
            st.set_pdf_selection(Some(s));
        }
    }

    /// Text, matches and copies the worker finished.
    pub(super) fn pdf_text_poll(&mut self) {
        let Some(state) = self.state() else { return };
        let mut copied = None;
        let (mut unlocked, mut files) = (None, Vec::new());
        let (mut arrived, mut found, mut chosen) = (false, false, false);
        let mut changed = false;
        state.borrow_mut().with_pdf(|view, st| {
            for done in view.text.take_done() {
                match done {
                    Done::Page => arrived = true,
                    Done::Copied(text) => copied = Some(text),
                    Done::Unlocked(doc) => unlocked = Some(doc),
                    Done::Overview(overview) => view.informed(st, *overview),
                    Done::Changed { doc, saved } => {
                        view.changed(doc, saved);
                        changed = true;
                    }
                    Done::Attachment(index, data) => files.push((index, data)),
                    Done::Found {
                        id,
                        page,
                        matches,
                        last,
                    } => {
                        let Some(f) = view.interaction.find.as_mut().filter(|f| f.id == id) else {
                            continue;
                        };
                        f.total += matches.len();
                        f.pages[page] = matches;
                        f.finished = last;
                        let none = f.active.is_none();
                        f.choose();
                        chosen |= none && f.active.is_some();
                        found |= f.finished || f.active.is_some();
                    }
                }
            }
            if arrived {
                view.place_fields(st);
            }
            if arrived || found {
                st.highlights_changed();
            }
        });
        if let Some(doc) = unlocked {
            self.pdf_unlocked(doc);
        }
        for (index, data) in files {
            self.pdf_attachment(index, data);
        }
        if changed {
            // Renders and fields of the pages on screen again.
            self.pdf_scrolled();
        }
        if let Some(text) = copied.filter(|t| !t.is_empty()) {
            self.emit(EngineEvent::SetClipboard(text));
        }
        if chosen {
            self.pdf_show_match();
        } else if found {
            let reply = state
                .borrow()
                .pdf
                .as_deref()
                .and_then(|v| v.interaction.find.as_ref().map(Find::reply));
            if let Some(reply) = reply {
                self.emit(reply);
            }
        }
        if arrived {
            self.pdf_pending_press();
        }
    }

    /// A press that waited for its page's text.
    fn pdf_pending_press(&mut self) {
        let Some(state) = self.state() else { return };
        let pending = state
            .borrow_mut()
            .pdf
            .as_deref_mut()
            .and_then(|v| v.interaction.pending.take());
        let Some((pos, count, extend)) = pending else {
            return;
        };
        self.pdf_press(pos, count, extend);
        if self.pointer.buttons & 1 != 0 {
            // The pointer went on meanwhile.
            self.pdf_drag(self.pointer.pos);
        } else {
            self.selection_mouse_up();
        }
    }

    /// Primary press in the viewer; `false` off the pages (the toolbar).
    pub(crate) fn pdf_mouse_down(
        &mut self,
        element: NodeId,
        pos: Point,
        modifiers: Modifiers,
    ) -> bool {
        let Some(state) = self.state() else {
            return false;
        };
        let on_link = {
            let mut st = state.borrow_mut();
            let st = &mut *st;
            let Some(view) = st.pdf.as_deref_mut() else {
                return false;
            };
            let menu = view.panel.menu_open(&st.doc);
            if view.is_control(element) || view.panel.holds(&st.doc, element) {
                return false;
            }
            if menu {
                // The press only closes it.
                view.panel.show_menu(&mut st.doc, None);
                return true;
            }
            view.interaction.pressed = view.link_at(pos);
            view.interaction.pressed.is_some()
        };
        if on_link {
            state.borrow_mut().set_pdf_selection(None);
        } else {
            self.pdf_press(pos, self.pointer.count, modifiers.shift);
        }
        true
    }

    /// Select what `count` clicks at `pos` select and start a drag.
    fn pdf_press(&mut self, pos: Point, count: u32, extend: bool) {
        let Some(state) = self.state() else { return };
        let mut st = state.borrow_mut();
        let unit = match count {
            1 => Unit::Char,
            2 => Unit::Word,
            _ => Unit::Line,
        };
        let Some(view) = st.pdf.as_deref_mut() else {
            return;
        };
        view.interaction.drag = None;
        let selection = match view.unit_at(pos, unit) {
            Err(()) => {
                view.interaction.pending = Some((pos, count, extend));
                return;
            }
            Ok(None) => None,
            Ok(Some((start, end, caret))) => {
                let anchor = view.interaction.selection.map(|s| s.0);
                match anchor.filter(|_| extend && unit == Unit::Char) {
                    Some(anchor) => {
                        view.interaction.drag = Some((unit, anchor, anchor));
                        Some((anchor, caret))
                    }
                    None => {
                        view.interaction.drag = Some((unit, start, end));
                        Some((start, end))
                    }
                }
            }
        };
        let dragging = view.interaction.drag.is_some();
        st.set_pdf_selection(selection);
        st.selection_drag = dragging.then_some(SelectionDrag::Pdf);
    }

    /// The pointer moved during a drag ([`SelectionDrag::Pdf`]).
    pub(crate) fn pdf_drag(&mut self, pos: Point) {
        let Some(state) = self.state() else { return };
        let mut st = state.borrow_mut();
        let Some(view) = st.pdf.as_deref() else {
            return;
        };
        let Some((unit, start, end)) = view.interaction.drag else {
            return;
        };
        // Over a page still being read: at the next move.
        let Ok(Some((from, to, _))) = view.unit_at(pos, unit) else {
            return;
        };
        let selection = if from < start {
            (end, from)
        } else {
            (start, to.max(end))
        };
        st.set_pdf_selection(Some(selection));
    }

    /// Secondary press outside the selection: it goes away, so the context
    /// menu is not about it.
    pub(crate) fn pdf_right_press(&mut self, pos: Point) {
        let Some(state) = self.state() else { return };
        let mut st = state.borrow_mut();
        let Some(view) = st.pdf.as_deref() else {
            return;
        };
        let inside = view.selected().is_some_and(|(from, to)| {
            view.page_point(pos, false)
                .is_some_and(|(page, x, y, sx, sy)| {
                    view.text
                        .page(page)
                        .and_then(|t| PdfView::nearest_char(&t, (x, y, sx, sy)))
                        .is_some_and(|(index, dx, dy)| {
                            let at = Position { page, index };
                            dx <= 0.0 && dy <= 0.0 && from <= at && at < to
                        })
                })
        });
        if !inside {
            st.set_pdf_selection(None);
        }
    }

    /// Ctrl+A: the whole document.
    pub(crate) fn pdf_select_all(&mut self) {
        let Some(state) = self.state() else { return };
        let mut st = state.borrow_mut();
        let pages = st.pdf.as_deref().map_or(0, |v| v.sizes.len());
        let start = Position { page: 0, index: 0 };
        let end = Position {
            page: pages.saturating_sub(1),
            index: usize::MAX,
        };
        st.set_pdf_selection(Some((start, end)));
    }

    /// Ctrl+C: the selected text goes to the clipboard once the worker has
    /// collected it; `false` when nothing is selected.
    pub(crate) fn pdf_copy(&mut self) -> bool {
        let Some(state) = self.state() else {
            return false;
        };
        let st = state.borrow();
        let Some(view) = st.pdf.as_deref() else {
            return false;
        };
        let Some((from, to)) = view.selected() else {
            return false;
        };
        view.text.copy(from, to);
        true
    }

    /// A click (primary or middle) at `pos` on a page: follow the link
    /// there. The primary button must have been pressed on it.
    pub(super) fn pdf_click_link(
        &mut self,
        button: MouseButton,
        modifiers: Modifiers,
        pos: Point,
    ) -> bool {
        let Some(state) = self.state() else {
            return false;
        };
        let link = {
            let mut st = state.borrow_mut();
            let Some(view) = st.pdf.as_deref_mut() else {
                return false;
            };
            let pressed = view.interaction.pressed.take();
            let Some(link) = view.link_at(pos) else {
                return false;
            };
            if button == MouseButton::Left && pressed.as_ref() != Some(&link) {
                return false;
            }
            link
        };
        self.pdf_follow(&link.target, button, modifiers);
        true
    }

    /// Go where a link or an outline item leads.
    pub(super) fn pdf_follow(&mut self, to: &Target, button: MouseButton, modifiers: Modifiers) {
        match to {
            Target::Url(_) => {
                let Some(state) = self.state() else { return };
                let url = state.borrow().pdf.as_deref().and_then(|v| v.web_url(to));
                if let Some(url) = url {
                    let initiator = state.borrow().client().initiator;
                    self.emit(EngineEvent::OpenUrl {
                        url,
                        disposition: crate::input::disposition(button, modifiers)
                            .unwrap_or(Disposition::CurrentTab),
                        post: None,
                        initiator,
                    });
                }
            }
            Target::Page { index, top } if button == MouseButton::Left => {
                self.pdf_go_to_row(*index as usize, *top);
            }
            Target::Page { .. } => {}
        }
    }

    /// Show row `top` (units of [`Char`]) of page `index` below the
    /// toolbar.
    fn pdf_go_to_row(&mut self, index: usize, top: u16) {
        if top == 0 {
            self.pdf_go_to(index);
            return;
        }
        let y = self.state().and_then(|s| {
            let st = s.borrow();
            let v = st.pdf.as_deref()?;
            Some(v.page_box(index, (0, 0, top, top)).y - v.how.top)
        });
        if let Some(y) = y {
            self.pdf_scroll_to(Point::new(self.scroll.x, y));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Characters 10 units wide and 20 high, lines 30 apart.
    fn chars(s: &str) -> Vec<Char> {
        let (mut x, mut y) = (0, 0);
        s.chars()
            .map(|ch| {
                let c = Char {
                    ch,
                    x0: x,
                    x1: if ch == '\n' { x } else { x + 10 },
                    y0: y,
                    y1: y + 20,
                };
                x += 10;
                if ch == '\n' || ch == SOFT_HYPHEN {
                    (x, y) = (0, y + 30);
                }
                c
            })
            .collect()
    }

    #[test]
    fn highlights_are_one_box_per_line() {
        let c = chars("ab cd\nef\u{FFFE}gh");
        let boxes = |a, b| -> Vec<(u16, u16, u16)> {
            line_boxes(&c, a, b)
                .iter()
                .map(|b| (b.x0, b.x1, b.y0))
                .collect()
        };
        assert_eq!(boxes(1, 4), [(10, 40, 0)]);
        // Over a line end, and a word hyphenated at one.
        assert_eq!(
            boxes(3, usize::MAX),
            [(30, 50, 0), (0, 30, 30), (0, 20, 60)]
        );
        assert_eq!(boxes(5, 6), []);
        assert_eq!(boxes(50, 60), []);
    }

    #[test]
    fn words_and_lines_around_a_character() {
        let c = chars("don\u{2019}t (stop)\nre\u{FFFE}start");
        assert_eq!(word(&c, 0), (0, 5));
        assert_eq!(word(&c, 5), (5, 6));
        assert_eq!(word(&c, 6), (6, 7));
        assert_eq!(word(&c, 8), (7, 11));
        assert_eq!(word(&c, 17), (13, 21));
        assert_eq!(line(&c, 8), (0, 12));
        assert_eq!(line(&c, 13), (13, 21));
    }

    #[test]
    fn carets_go_to_the_nearer_side() {
        let c = chars("ab\nc");
        assert!(!past_middle(&c, 0, 4.0, 10.0, 1.0, 1.0));
        assert!(past_middle(&c, 0, 6.0, 10.0, 1.0, 1.0));
        assert!(past_middle(&c, 1, 16.0, 10.0, 1.0, 1.0));
        assert!(past_middle(&c, 3, 6.0, 40.0, 1.0, 1.0));
        // Right to left: past the middle is on its left.
        let mut r = chars("ab");
        r.swap(0, 1);
        assert!(past_middle(&r, 0, 14.0, 10.0, 1.0, 1.0));
        assert!(!past_middle(&r, 0, 16.0, 10.0, 1.0, 1.0));
    }

    #[test]
    fn finding_starts_on_screen_and_goes_around() {
        let m = |y: u16| Match {
            start: 0,
            end: 1,
            x0: 0,
            x1: 10,
            y0: y,
            y1: y + 10,
        };
        let mut f = Find {
            id: 1,
            query: String::new(),
            pages: vec![vec![m(0), m(50)], vec![], vec![m(5)]],
            total: 3,
            finished: true,
            active: None,
            from: (0, 40),
        };
        let reply = |f: &Find| match f.reply() {
            EngineEvent::FindReply { matches, active } => (matches, active),
            _ => unreachable!(),
        };
        f.choose();
        assert_eq!(reply(&f), (3, 2));
        f.step(true);
        assert_eq!(reply(&f), (3, 3));
        f.step(true);
        assert_eq!(reply(&f), (3, 1));
        f.step(false);
        assert_eq!(reply(&f), (3, 3));
        // Nothing further down: from the top, once all is searched.
        f.active = None;
        f.from = (2, 100);
        f.finished = false;
        f.choose();
        assert_eq!(f.active, None);
        f.finished = true;
        f.choose();
        assert_eq!(f.active, Some((0, 0)));
    }
}
