//! Tab search ([`crate::tab_search`]) in the window: what opens and closes
//! it, its keys and the pointer. The browser tells it what other windows have
//! open. A child module of `app`.

use std::time::Instant;

use lumen_common::a11y::{Role, States};
use lumen_common::display::DisplayList;
use lumen_common::msg::{self, Modifiers, NamedKey, TabId};
use lumen_common::{Point, Rect};
use winit::event::{ElementState, MouseButton, MouseScrollDelta};
use winit::window::CursorIcon;

use super::app_windows::WindowRequest;
use super::{App, LINE_SCROLL, automation_enabled};
use crate::a11y::{Part as A11yPart, Parts};
use crate::autofill::now_secs;
use crate::chrome;
use crate::context_menu::MenuAction;
use crate::omnibox::{Edit, NEW_TAB_URL, offset_at_x};
use crate::sys::local_utc_offset;
use crate::tab_search::{Entry, Known, Layout, Part, Row, Search, Target, close_rect};

const PAGE: isize = 8;

impl App {
    /// Ctrl+Shift+A and the button in the tab strip: open it, or close it.
    pub(super) fn toggle_search(&mut self) {
        if self.close_search() {
            return;
        }
        self.omnibox.blur();
        self.find_focus = false;
        self.tabs.close_popup();
        self.close_downloads();
        self.close_suggestions();
        self.close_picker();
        let sessions = match self.incognito {
            true => Vec::new(),
            false => self.sessions.borrow().list(),
        };
        self.search = Some(Box::new(Search::new(sessions)));
        self.hover = super::Hit::None;
        self.sync_focus();
        self.request_redraw();
    }

    /// Whether it was open.
    pub(super) fn close_search(&mut self) -> bool {
        let open = self.search.take().is_some();
        if open {
            self.sync_focus();
            self.request_redraw();
        }
        open
    }

    /// The tabs of this window, as the search of one (`asks`) shows them.
    pub(super) fn searchable(&self, asks: bool, out: &mut Vec<Entry>) {
        let active = self.tabs.active_index();
        let mut icons = self.pages.icons();
        for (i, t) in self.tabs.tabs().iter().enumerate() {
            let mut entry = Entry::page(Target::Tab(t.id()), t.display_title(), t.url());
            if t.url().as_str() == NEW_TAB_URL {
                entry.detail = String::new();
            }
            entry.icon = match t.icon() {
                Some(icon) => icon.clone(),
                None => icons.of_page(t.url()),
            };
            entry.audible = t.audible();
            entry.muted = t.muted();
            entry.at = t.last_used();
            entry.current = asks && i == active;
            if let Some(group) = t.group().and_then(|id| self.tabs.group(id)) {
                group.name.trim().clone_into(&mut entry.group);
            }
            out.push(entry);
        }
    }

    /// What can be found now, with the tabs `open` in every window.
    pub(super) fn feed_search(&mut self, open: Vec<Entry>) {
        let mut closed: Vec<Entry> = Vec::new();
        for (i, t) in self.tabs.closed_tabs().enumerate() {
            closed.push(Entry {
                at: Some(t.at),
                ..Entry::page(Target::Closed(i), t.title(), t.url())
            });
        }
        if !self.incognito {
            let windows = self.closed_windows.borrow();
            for (i, w) in windows.iter().rev().enumerate() {
                let Some(t) = w.active() else { continue };
                let mut entry = Entry::page(Target::ClosedWindow(i), t.title(), t.url());
                entry.detail = crate::listing::count(w.tabs().len(), "tab");
                entry.at = Some(w.at);
                closed.push(entry);
            }
        }
        let mut icons = self.pages.icons();
        for e in &mut closed {
            e.icon = e.url.as_ref().and_then(|u| icons.of_page(u));
        }
        drop(icons);
        let Some(search) = &mut self.search else {
            return;
        };
        if search.feed(Known { open, closed }, now_secs(), local_utc_offset()) {
            if automation_enabled() {
                eprintln!("lumen-search: {}", describe(search));
            }
            self.search_scrolled(0.0);
            self.request_redraw();
        }
    }

    fn search_layout(&self) -> Option<Layout> {
        let layout = self.layout();
        let anchor = layout.search.unwrap_or(layout.new_tab);
        Some(self.search.as_ref()?.layout(anchor, self.window_rect()))
    }

    fn search_scrolled(&mut self, by: f32) {
        if let Some(layout) = self.search_layout()
            && let Some(search) = &mut self.search
            && search.scroll_by(by, &layout)
        {
            self.request_redraw();
        }
    }

    /// The field was edited.
    fn search_again(&mut self) {
        if let Some(search) = &mut self.search {
            search.find(now_secs(), local_utc_offset());
            if automation_enabled() {
                eprintln!("lumen-search: {}", describe(search));
            }
        }
        self.request_redraw();
    }

    /// Text for its field; `true`: it took it.
    pub(super) fn search_text(&mut self, text: &str) -> bool {
        let Some(search) = &mut self.search else {
            return false;
        };
        search.field.insert(text, None);
        self.search_again();
        true
    }

    /// A key; `true`: it took it.
    pub(super) fn search_key(&mut self, key: msg::Key, m: Modifiers, text: Option<&str>) -> bool {
        let Some(layout) = self.search_layout() else {
            return false;
        };
        let Some(search) = &mut self.search else {
            return false;
        };
        let at_end = search.field.selection().is_empty()
            && search.field.caret() == search.field.text().len();
        let step = match key {
            msg::Key::Named(NamedKey::ArrowDown) => 1,
            msg::Key::Named(NamedKey::ArrowUp) => -1,
            msg::Key::Named(NamedKey::Tab) => 1 - 2 * isize::from(m.shift),
            msg::Key::Named(NamedKey::PageDown) => PAGE,
            msg::Key::Named(NamedKey::PageUp) => -PAGE,
            _ => 0,
        };
        if step != 0 {
            search.step(step, &layout);
            self.request_redraw();
            return true;
        }
        match key {
            msg::Key::Named(NamedKey::Escape) => {
                self.close_search();
                return true;
            }
            msg::Key::Named(NamedKey::Enter) => {
                if let Some(i) = search.chosen {
                    self.take_found(i);
                }
                return true;
            }
            // (There is nothing behind the caret to delete.)
            msg::Key::Named(NamedKey::Delete) if m.shift || at_end => {
                if let Some(i) = search.chosen {
                    self.close_found(i);
                }
                return true;
            }
            _ => {}
        }
        let before = search.field.text().to_owned();
        let edit = search.field.edit_key(key, m, text, None);
        let changed = search.field.text() != before;
        search.stepped = false;
        match edit {
            Edit::Copy(s) => crate::clipboard::copy(&s),
            Edit::Paste => self.paste(),
            Edit::Handled | Edit::Unhandled => {}
        }
        if changed {
            self.search_again();
        }
        self.request_redraw();
        true
    }

    /// Go to what row `i` is.
    fn take_found(&mut self, i: usize) {
        let target = self.search.as_ref().and_then(|s| s.entry(i));
        let Some(target) = target.map(|e| e.target.clone()) else {
            return;
        };
        self.close_search();
        let now = Instant::now();
        match target {
            Target::Tab(id) => match self.tabs.tabs().iter().position(|t| t.id() == id) {
                Some(i) => self.activate(i),
                None => self.requests.push(WindowRequest::FocusTab(id)),
            },
            Target::Closed(n) => self.run_menu_action(MenuAction::ReopenTab(n)),
            Target::ClosedWindow(n) => self.run_menu_action(MenuAction::ReopenWindow(n)),
            Target::Session(id) => self.restore_backup(&id, None),
            Target::SessionTab(tab) => self.tabs.open_saved(*tab, now),
        }
        self.request_redraw();
    }

    /// Close a tab somebody chose in another window.
    pub(super) fn close_other(&mut self, tab: TabId) {
        if let Some(i) = self.tabs.tabs().iter().position(|t| t.id() == tab) {
            self.close_tab(i);
        }
    }

    /// Close the tab of row `i`; the list stays.
    fn close_found(&mut self, i: usize) {
        let Some(id) = self.search.as_ref().and_then(|s| s.closes(i)) else {
            return;
        };
        match self.tabs.tabs().iter().position(|t| t.id() == id) {
            Some(i) => self.close_tab(i),
            None => self.requests.push(WindowRequest::CloseTab(id)),
        }
        // (The new tab page of a window's last tab wants the keys.)
        self.omnibox.blur();
        self.request_redraw();
    }

    pub(super) fn search_overlay(&self) -> Option<(DisplayList, Rect)> {
        let (search, layout) = self.search.as_ref().zip(self.search_layout())?;
        let (text, theme) = (&*self.text, &self.theme);
        let list = chrome::build_tab_search(search, &layout, text, theme, &self.fonts);
        Some((list, layout.rect))
    }

    /// The pointer moved; `true`: it is on it.
    pub(super) fn search_pointer(&mut self, p: Point) -> bool {
        let Some(layout) = self.search_layout() else {
            return false;
        };
        let Some(search) = &mut self.search else {
            return false;
        };
        if search.pressed == Some(Part::Field) {
            self.search_caret(p, true);
            return true;
        }
        let hover = search.part_at(&layout, p);
        if hover != search.hover {
            search.hover = hover;
            self.request_redraw();
        }
        if hover.is_some() {
            self.set_cursor(match hover {
                Some(Part::Field) => CursorIcon::Text,
                _ => CursorIcon::Default,
            });
        }
        hover.is_some()
    }

    /// Put the caret of the field at `p`.
    fn search_caret(&mut self, p: Point, extend: bool) {
        let Some(layout) = self.search_layout() else {
            return;
        };
        let Some(search) = &mut self.search else {
            return;
        };
        let shaped = self.text.shape(search.field.text(), &self.fonts.omnibox);
        let shift = chrome::omnibox_shift(&shaped, search.field.caret(), layout.field.width);
        let offset = offset_at_x(&shaped, search.field.text(), p.x - layout.field.x + shift);
        search.field.move_to(offset, extend);
        self.request_redraw();
    }

    /// A mouse button; `true`: it took it.
    pub(super) fn search_button(&mut self, state: ElementState, button: MouseButton) -> bool {
        let (Some(layout), Some(p)) = (self.search_layout(), self.pointer) else {
            return false;
        };
        let shift = self.modifiers().shift;
        let on_button = self.layout().search.is_some_and(|r| r.contains(p));
        let Some(search) = &mut self.search else {
            return false;
        };
        let over = search.part_at(&layout, p);
        if state == ElementState::Pressed {
            let Some(part) = over else {
                // (Its own button closes it on release.)
                if !on_button {
                    self.close_search();
                }
                return false;
            };
            search.pressed = Some(part);
            if part == Part::Field && button == MouseButton::Left {
                self.search_caret(p, shift);
            }
            return true;
        }
        let Some(pressed) = search.pressed.take() else {
            return false;
        };
        if over == Some(pressed) {
            match (button, pressed) {
                (MouseButton::Left, Part::Row(i)) => self.take_found(i),
                (MouseButton::Left, Part::Close(i))
                | (MouseButton::Middle, Part::Row(i) | Part::Close(i)) => self.close_found(i),
                _ => {}
            }
        }
        true
    }

    pub(super) fn search_wheel(&mut self, delta: MouseScrollDelta) -> bool {
        let over = self
            .search_layout()
            .zip(self.pointer)
            .is_some_and(|(l, p)| l.rect.contains(p));
        if over {
            self.search_scrolled(match delta {
                MouseScrollDelta::LineDelta(_, y) => -y * LINE_SCROLL,
                MouseScrollDelta::PixelDelta(d) => (-d.y / self.scale) as f32,
            });
            if let Some(p) = self.pointer {
                self.search_pointer(p);
            }
        }
        over
    }

    /// The search for assistive technology.
    pub(super) fn search_parts(&self, p: &mut Parts) {
        let (Some(search), Some(layout)) = (&self.search, self.search_layout()) else {
            return;
        };
        let at = p.dialog(A11yPart::Search, "Search tabs", layout.rect);
        let field = Rect::new(layout.rect.x, layout.rect.y, layout.rect.width, 44.0);
        let which = (A11yPart::Search, 1);
        p.field(
            at,
            which,
            "Search tabs",
            &search.field,
            !search.stepped,
            field,
        );
        if search.rows.is_empty() {
            let which = (A11yPart::Search, 2);
            let none = p.add(at, which, Role::Status, chrome::NO_TABS_FOUND, layout.list);
            p.node(none).states.set(States::LIVE, true);
            return;
        }
        let which = (A11yPart::Search, 3);
        let list = p.add(at, which, Role::ListBox, "Tabs", layout.list);
        for (i, row, rect) in search.shown(&layout) {
            let Row::Entry(e) = row else {
                continue;
            };
            let mut name = e.title.clone();
            for more in [e.below().as_str(), sound(e)] {
                if !more.is_empty() {
                    name = format!("{name}, {more}");
                }
            }
            let option = p.add(
                list,
                (A11yPart::Search, 2 * i + 4),
                Role::Option,
                name,
                rect,
            );
            let states = &mut p.node(option).states;
            states.set(States::CLICKABLE, true);
            states.set(States::SELECTED, search.chosen == Some(i));
            if search.closes(i).is_some() {
                let which = (A11yPart::Search, 2 * i + 5);
                p.button(option, which, "Close tab", close_rect(rect));
            }
            if search.stepped && search.chosen == Some(i) {
                p.focus(option);
            }
        }
    }
}

fn sound(e: &Entry) -> &'static str {
    match (e.muted, e.audible) {
        (true, _) => "muted",
        (_, true) => "playing audio",
        _ => "",
    }
}

/// For automation: the rows, the chosen one marked.
fn describe(search: &Search) -> String {
    let mut out = String::new();
    for (i, row) in search.rows.iter().enumerate() {
        out.push_str(&match row {
            Row::Heading(h) => format!("\n# {h}"),
            Row::Entry(e) => {
                let mark = if search.chosen == Some(i) { '*' } else { ' ' };
                let sound = sound(e);
                format!("\n{mark}{} | {} | {sound}", e.title, e.below())
            }
        });
    }
    out
}

/// A tab of another window the omnibox may lead to.
#[derive(Clone, Debug)]
pub(super) struct Elsewhere {
    pub id: TabId,
    pub title: String,
    pub url: lumen_common::Url,
}

impl App {
    /// The omnibox is being edited: it wants to know of other windows' tabs.
    pub(super) fn wants_elsewhere(&self) -> bool {
        self.omnibox.is_focused()
    }

    pub(super) fn tell_elsewhere(&self, out: &mut Vec<Elsewhere>) {
        out.extend(self.tabs.tabs().iter().map(|t| Elsewhere {
            id: t.id(),
            title: t.display_title().to_owned(),
            url: t.url().clone(),
        }));
    }
}
