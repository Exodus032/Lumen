//! The omnibox's list ([`crate::suggest`]) in the window: when it opens,
//! its keys, the pointer; and the site icons it and the tabs show.

use crate::a11y::{Part as A11yPart, Parts};
use lumen_common::a11y::{Role, States};
use std::time::Instant;

use lumen_common::display::DisplayList;
use lumen_common::image::ImageRef;
use lumen_common::msg::{self, EngineCommand, EngineEvent, Modifiers, SiteIconEvent, TabId};
use lumen_common::{Point, Rect, Url};
use winit::event::MouseButton;

use super::App;
use super::app_windows::WindowRequest;
use crate::autofill::now_secs;
use crate::chrome::{self, BarItem, ChromeLayout};
use crate::icons::Known;
use crate::internal::Pages;
use crate::omnibox::{self, NEW_TAB_URL, Omnibox};
use crate::suggest::{List, OpenTab, Part, Query, Source, rows};
use crate::tabs::{OpenMode, TabManager};

/// See [`crate::suggest`].
#[derive(Default)]
pub(super) struct SuggestUi {
    list: Option<List>,
    /// The omnibox as it was typed, while a row's text is in it.
    typed: Option<Omnibox>,
    pressed: Option<Part>,
}

impl App {
    /// The omnibox was edited: the list for what is in it now.
    pub(super) fn update_suggestions(&mut self) {
        self.suggest.typed = None;
        self.suggest.pressed = None;
        let hover = self.suggest.list.take().and_then(|l| l.hover);
        if !self.omnibox.is_focused() || self.omnibox.typed().trim().is_empty() {
            return;
        }
        let Some(target) = self.omnibox.target() else {
            return;
        };
        let typed = self.omnibox.typed().to_owned();
        let query = typed.trim().trim_start_matches('?').trim();
        let bookmarks = self.pages.bookmark_items();
        let active = self.tabs.active_index();
        let tabs: Vec<OpenTab<'_>> = self
            .tabs
            .tabs()
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != active)
            .map(|(_, t)| (t.id(), t.display_title(), t.url()))
            .chain(
                self.elsewhere
                    .iter()
                    .map(|t| (t.id, t.title.as_str(), &t.url)),
            )
            // (Of the browser's own pages those whose address is typed.)
            .filter(|(.., url)| {
                url.scheme() != "about" || (**url == target && url.as_str() != NEW_TAB_URL)
            })
            .map(|(id, title, url)| OpenTab { id, title, url })
            .collect();
        let mut found = {
            let history = self.tabs.history();
            rows(&Query {
                typed: &typed,
                target,
                completed: self.omnibox.has_completion(),
                search: (!query.is_empty())
                    .then(|| omnibox::search_url(query, self.settings.search_template())),
                history: history.entries(),
                bookmarks: &bookmarks,
                tabs: &tabs,
                now: now_secs(),
            })
        };
        let mut icons = self.pages.icons();
        for row in &mut found {
            if row.source != Source::Search {
                row.icon = icons.of_page(&row.url);
            }
        }
        drop(icons);
        self.suggest.list = List::new(found).map(|mut l| {
            l.hover = hover.filter(|h| match *h {
                Part::Row(i) | Part::Remove(i) => i < l.rows.len(),
            });
            l
        });
    }

    fn suggest_rect(&self) -> Option<Rect> {
        let list = self.suggest.list.as_ref()?;
        Some(list.rect(self.layout().omnibox))
    }

    /// Whether the list was open.
    pub(super) fn close_list(&mut self) -> bool {
        self.suggest.typed = None;
        self.suggest.pressed = None;
        let open = self.suggest.list.take().is_some();
        if open {
            self.request_redraw();
        }
        open
    }

    /// A key of the focused omnibox the list takes.
    pub(super) fn suggest_key(&mut self, key: &msg::Key, m: Modifiers) -> bool {
        use msg::NamedKey as K;
        let msg::Key::Named(key) = key else {
            return false;
        };
        if self.suggest.list.is_none() && *key == K::ArrowDown {
            self.update_suggestions();
            return true;
        }
        let Some(list) = &mut self.suggest.list else {
            return false;
        };
        match key {
            K::ArrowDown | K::ArrowUp | K::Tab if !m.ctrl && !m.alt => {
                list.step(match key {
                    K::Tab => !m.shift,
                    key => *key == K::ArrowDown,
                });
                let (chosen, text) = (list.chosen, list.rows[list.chosen].text().to_owned());
                if chosen == 0 {
                    if let Some(typed) = self.suggest.typed.take() {
                        self.omnibox = typed;
                    }
                } else {
                    if self.suggest.typed.is_none() {
                        self.suggest.typed = Some(self.omnibox.clone());
                    }
                    self.omnibox.show(&text);
                }
                true
            }
            K::Escape => {
                if let Some(typed) = self.suggest.typed.take() {
                    self.omnibox = typed;
                }
                self.omnibox.drop_completion();
                self.close_list();
                true
            }
            K::Enter if !m.ctrl && list.chosen > 0 => {
                let chosen = list.chosen;
                self.take_suggestion(chosen, m.alt);
                true
            }
            K::Delete if m.shift && !m.ctrl && list.chosen > 0 => {
                let chosen = list.chosen;
                self.forget_suggestion(chosen);
                true
            }
            _ => false,
        }
    }

    fn take_suggestion(&mut self, i: usize, new_tab: bool) {
        let Some(row) = self
            .suggest
            .list
            .as_ref()
            .and_then(|l| l.rows.get(i))
            .cloned()
        else {
            return;
        };
        self.close_list();
        self.omnibox.blur();
        match row.source {
            Source::Tab(id) if !new_tab => {
                match self.tabs.tabs().iter().position(|t| t.id() == id) {
                    Some(i) => self.activate(i),
                    None => self.requests.push(WindowRequest::FocusTab(id)),
                }
            }
            _ if new_tab => {
                self.tabs
                    .open_tab(row.url, OpenMode::Foreground, None, Instant::now());
            }
            _ => self.tabs.navigate(row.url),
        }
        self.request_redraw();
    }

    /// Forgets the visited page of row `i`; the list stays.
    fn forget_suggestion(&mut self, i: usize) {
        let Some(row) = self.suggest.list.as_ref().and_then(|l| l.rows.get(i)) else {
            return;
        };
        if !row.removable() {
            return;
        }
        let url = row.url.clone();
        let chosen = self.suggest.list.as_ref().map_or(0, |l| l.chosen);
        self.forget_page(url.as_str());
        let typed = match self.suggest.typed.take() {
            Some(typed) => typed,
            None => self.omnibox.clone(),
        };
        self.omnibox = typed;
        if i == 0 {
            // (It was the completion of what is typed.)
            self.omnibox.remove_completion();
        }
        self.update_suggestions();
        // The row that took its place is chosen as this one was.
        if let Some(list) = &mut self.suggest.list
            && chosen > 0
        {
            list.chosen = chosen.min(list.rows.len() - 1);
            if list.chosen > 0 {
                let text = list.rows[list.chosen].text().to_owned();
                self.suggest.typed = Some(self.omnibox.clone());
                self.omnibox.show(&text);
            }
        }
        self.request_redraw();
    }

    /// Forgets a visited page, and its site's icon with the last one of it.
    pub(super) fn forget_page(&mut self, url: &str) {
        self.tabs.history_mut().remove(url);
        self.sweep_icons();
    }

    /// Icons live as long as their sites are in the history, bookmarked or
    /// open.
    pub(super) fn sweep_icons(&mut self) {
        let mut sites: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut add = |url: &Url| sites.insert(url.origin().ascii_serialization());
        for e in self.tabs.history().entries() {
            if let Ok(url) = Url::parse(&e.url) {
                add(&url);
            }
        }
        for b in self.pages.bookmark_items() {
            if let Ok(url) = Url::parse(&b.url) {
                add(&url);
            }
        }
        for t in self.tabs.tabs() {
            add(t.url());
        }
        self.pages.icons().retain(|site| sites.contains(site));
    }

    pub(super) fn suggest_overlay(&mut self, out: &mut Vec<(DisplayList, Rect)>) {
        if !self.omnibox.is_focused() {
            self.suggest = SuggestUi::default();
            return;
        }
        if let (Some(rect), Some(list)) = (self.suggest_rect(), &self.suggest.list) {
            let engine = self.settings.search_name();
            out.push((
                chrome::build_omnibox_list(
                    list,
                    rect,
                    engine,
                    &*self.text,
                    &self.theme,
                    &self.fonts,
                ),
                rect,
            ));
        }
    }

    /// Whether the pointer is on the list.
    pub(super) fn suggest_pointer(&mut self, p: Point) -> bool {
        let rect = self.suggest_rect().filter(|_| self.omnibox.is_focused());
        let Some((rect, list)) = rect.zip(self.suggest.list.as_mut()) else {
            return false;
        };
        let hover = list.part_at(rect, p);
        if hover != list.hover {
            list.hover = hover;
            self.request_redraw();
        }
        rect.contains(p)
    }

    /// A press; `true`: it is the list's.
    pub(super) fn suggest_press(&mut self, button: MouseButton) -> bool {
        let Some(p) = self.pointer else { return false };
        if !self.suggest_pointer(p) {
            return false;
        }
        self.suggest.pressed = self
            .suggest
            .list
            .as_ref()
            .and_then(|l| l.hover)
            .filter(|_| button != MouseButton::Right);
        true
    }

    /// A release; `true`: it ends a press on the list.
    pub(super) fn suggest_release(&mut self, button: MouseButton) -> bool {
        let Some(pressed) = self.suggest.pressed.take() else {
            return false;
        };
        let over = self
            .pointer
            .is_some_and(|p| self.suggest_pointer(p))
            .then(|| self.suggest.list.as_ref().and_then(|l| l.hover))
            .flatten();
        if over == Some(pressed) {
            let new_tab = button == MouseButton::Middle || self.modifiers().ctrl;
            match pressed {
                Part::Row(i) => self.take_suggestion(i, new_tab),
                Part::Remove(i) => self.forget_suggestion(i),
            }
        }
        true
    }

    /// For automation: the rows, the chosen one marked.
    pub(super) fn describe_suggestions(&self) -> String {
        let Some(list) = &self.suggest.list else {
            return "none".to_owned();
        };
        let mut out = String::new();
        for (i, row) in list.rows.iter().enumerate() {
            let mark = if i == list.chosen { '*' } else { ' ' };
            let icon = if row.icon.is_some() { " icon" } else { "" };
            let kind = match row.source {
                Source::Address => "address",
                Source::Search => "search",
                Source::History => "history",
                Source::Bookmark => "bookmark",
                Source::Tab(_) => "tab",
            };
            out.push_str(&format!(
                "\n{mark}{kind}{icon} | {} | {}",
                row.title,
                row.address()
            ));
        }
        out
    }

    // --- site icons ---------------------------------------------------------

    /// The icon of a tab's page (`true`: the event is only about that).
    pub(super) fn icon_event(&mut self, tab: TabId, epoch: u64, event: &EngineEvent) -> bool {
        let EngineEvent::SiteIcon(event) = event else {
            return false;
        };
        let Some((page, wanted)) = self.tabs.icon_state(tab, epoch) else {
            return true;
        };
        let (icon, wanted, fetch) = {
            let mut icons = self.pages.icons();
            match event {
                SiteIconEvent::Wanted(url) => match icons.known(&page, url) {
                    Known::Fresh(icon) => (Some(icon), None, false),
                    Known::Old(icon) => (Some(icon), Some(url.clone()), true),
                    Known::Broken => (None, None, false),
                    Known::Unknown => (None, Some(url.clone()), true),
                },
                SiteIconEvent::Found(Some(icon)) => {
                    (Some(icons.store(&page, wanted.as_ref(), icon)), None, false)
                }
                SiteIconEvent::Found(None) => {
                    let mut old = None;
                    if let Some(url) = &wanted {
                        icons.failed(&page, url);
                        if let Known::Fresh(icon) = icons.known(&page, url) {
                            old = Some(icon);
                        }
                    }
                    (old, None, false)
                }
            }
        };
        if self.tabs.set_icon(tab, icon, wanted) {
            self.request_redraw();
        }
        if fetch {
            self.tabs.send_to(tab, EngineCommand::FetchIcon);
        }
        true
    }

    /// The list for assistive technology.
    pub(super) fn suggest_parts(&self, p: &mut Parts) {
        let (Some(list), Some(rect)) = (&self.suggest.list, self.suggest_rect()) else {
            return;
        };
        let at = p.add(0, (A11yPart::List, 0), Role::ListBox, "Suggestions", rect);
        for (i, row) in list.rows.iter().enumerate() {
            let name = match row.title == row.text() {
                true => row.title.clone(),
                false => format!("{}, {}", row.title, row.text()),
            };
            let row = List::row_rect(rect, i);
            let at = p.add(at, (A11yPart::List, i + 1), Role::Option, name, row);
            let states = &mut p.node(at).states;
            states.set(States::CLICKABLE, true);
            states.set(States::SELECTED, list.chosen == i);
        }
    }
}

/// What each tab that is in sight shows in front of its title.
pub(super) fn tab_icons(
    tabs: &TabManager,
    pages: &Pages,
    layout: &ChromeLayout,
) -> Vec<Option<ImageRef>> {
    let mut icons = pages.icons();
    let strip = layout.strip;
    let shown = |r: &Rect| r.width > 0.0 && r.max_x() > strip.x && r.x < strip.max_x();
    tabs.tabs()
        .iter()
        .zip(&layout.tabs)
        .map(|(t, rect)| match t.icon() {
            _ if !shown(rect) => None,
            Some(icon) => icon.clone(),
            None => icons.of_page(t.url()),
        })
        .collect()
}

pub(super) fn bookmark_icons(items: &[BarItem], pages: &Pages) -> Vec<Option<ImageRef>> {
    let mut icons = pages.icons();
    items.iter().map(|b| icons.of_page(&b.url)).collect()
}
