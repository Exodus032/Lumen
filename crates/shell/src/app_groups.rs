//! Groups of tabs in the window: dragging tabs and groups along the strip,
//! the strip under the keyboard (Alt+Shift+T), a group's menu, and the card
//! with its name and color. (`tabs` keeps the groups, `chrome` draws them.) A
//! child module of `app`.

use std::time::Instant;

use lumen_common::a11y::{Role, States};
use lumen_common::display::DisplayList;
use lumen_common::msg::{self, Modifiers, NamedKey, TabId};
use lumen_common::{Point, Rect};
use winit::event::{ElementState, MouseButton};
use winit::window::CursorIcon;

use super::app_windows::WindowRequest;
use super::{App, Hit, automation_enabled};
use crate::a11y::{Part as A11yPart, Parts};
use crate::chrome::{self, ChromeLayout, GroupPlace, GroupView, group_text};
use crate::context_menu::GroupAction;
use crate::group_card::{Card, CardLayout, CardPart};
use crate::menus;
use crate::omnibox::{Edit, offset_at_x};
use crate::tabs::{GroupColor, GroupId};

/// What of the tab strip has the keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StripItem {
    Tab(TabId),
    Group(GroupId),
}

impl App {
    /// The groups as the strip is laid out.
    pub(super) fn group_places(&self) -> Vec<GroupPlace> {
        let groups = self.tabs.groups();
        let place = |(g, range): &(&crate::tabs::Group, std::ops::Range<usize>)| {
            let text = group_text(&g.name, g.folded.then_some(range.len()));
            GroupPlace {
                first: range.start,
                count: range.len(),
                label_w: self.text.shape(&text, &self.fonts.tab).width,
                folded: g.folded,
            }
        };
        groups.iter().map(place).collect()
    }

    pub(super) fn group_views(&self) -> Vec<GroupView> {
        let groups = self.tabs.groups();
        let view = |(g, range): &(&crate::tabs::Group, std::ops::Range<usize>)| GroupView {
            text: group_text(&g.name, g.folded.then_some(range.len())),
            color: g.color as usize,
            folded: g.folded,
        };
        groups.iter().map(view).collect()
    }

    /// The `i`th group of the strip.
    pub(super) fn group_at(&self, i: usize) -> Option<GroupId> {
        self.tabs.groups().get(i).map(|(g, _)| g.id)
    }

    fn group_label_rect(&self, layout: &ChromeLayout, id: GroupId) -> Option<Rect> {
        let i = self.tabs.groups().iter().position(|(g, _)| g.id == id)?;
        Some(layout.groups.get(i)?.label)
    }

    pub(super) fn toggle_fold(&mut self, id: GroupId) {
        let Some(folded) = self.tabs.group(id).map(|g| g.folded) else {
            return;
        };
        let front = self.tabs.active().map(|t| t.id());
        self.tabs.fold(id, !folded, Instant::now());
        if self.tabs.active().map(|t| t.id()) != front {
            self.omnibox.blur();
            self.find_focus = false;
        }
        self.request_redraw();
    }

    /// A new group with tab `idx`, and the card to name it.
    pub(super) fn group_tab(&mut self, idx: usize) {
        if let Some(id) = self.tabs.new_group(idx) {
            self.open_card(id);
        }
    }

    /// Alt+Shift+C and the menu: a new tab in `group`, or in that of the tab in
    /// front.
    pub(super) fn new_tab_in_group(&mut self, group: Option<GroupId>) {
        let own = || self.tabs.active().and_then(|t| t.group());
        match group.or_else(own) {
            Some(id) => {
                self.find_focus = false;
                self.tabs.open_in_group(id, Instant::now());
                self.omnibox.focus("");
                self.request_redraw();
            }
            None => self.new_tab(),
        }
    }

    pub(super) fn close_group(&mut self, id: GroupId) {
        let range = self.tabs.group_range(id);
        let gone: Vec<TabId> = self.tabs.tabs()[range].iter().map(|t| t.id()).collect();
        // (Its tabs would take turns being shown.)
        if gone.len() < self.tabs.tabs().len() {
            self.tabs.fold(id, true, Instant::now());
        }
        self.close_tabs(&gone);
    }

    pub(super) fn open_group_menu(&mut self, id: GroupId, at: Point) {
        let Some(group) = self.tabs.group(id) else {
            return;
        };
        let all = self.tabs.group_range(id).len() == self.tabs.tabs().len();
        let entries = menus::group(group, all);
        self.open_menu(entries, at);
    }

    /// "Add to group…" of tab `idx`: the groups there are, and a new one.
    pub(super) fn open_groups_menu(&mut self, idx: usize) {
        let Some(tab) = self.tabs.tabs().get(idx) else {
            return;
        };
        let (id, own) = (tab.id(), tab.group());
        let groups = self.tabs.groups();
        let groups: Vec<(GroupId, String, usize)> = groups
            .iter()
            .filter(|(g, _)| Some(g.id) != own)
            .map(|(g, range)| (g.id, self.tabs.group_label(g.id), range.len()))
            .collect();
        let at = self.layout().tabs[idx];
        let entries = menus::groups(id, &groups);
        self.open_menu(entries, Point::new(at.x.max(0.0), at.max_y()));
    }

    pub(super) fn group_action(&mut self, id: GroupId, action: GroupAction) {
        match action {
            GroupAction::NewTab => self.new_tab_in_group(Some(id)),
            GroupAction::Edit => self.open_card(id),
            GroupAction::Fold => self.toggle_fold(id),
            GroupAction::NewWindow => self.requests.push(WindowRequest::DropGroup {
                group: id,
                stays: false,
                on: None,
                at: None,
            }),
            GroupAction::Ungroup => self.tabs.ungroup(id),
            GroupAction::Close => self.close_group(id),
        }
        self.request_redraw();
    }

    /// The tab search, a group's card or the strip itself has the keys.
    pub(super) fn strip_has_keys(&self) -> bool {
        self.search.is_some() || self.group_card.is_some() || self.strip_focus.is_some()
    }

    /// A key for whichever of them has it; `true`: it took it.
    pub(super) fn strip_takes(&mut self, key: msg::Key, m: Modifiers, text: Option<&str>) -> bool {
        self.search_key(key, m, text) || self.card_key(key, m, text) || self.strip_key(key, m)
    }

    // --- dragging -----------------------------------------------------------

    /// Tab `index` is dragged to `p` of the strip; where it is now.
    pub(super) fn drag_tab_along(&mut self, index: usize, p: Point) -> usize {
        let layout = self.layout();
        let groups = self.tabs.groups();
        let middle = |r: Rect| r.x + r.width / 2.0;
        let own = self.tabs.tabs().get(index).and_then(|t| t.group());
        // Over the label of a group: in front of the group or its first tab. (A
        // folded one is passed.)
        let label = layout.groups.iter().position(|g| g.slot.contains(p));
        let (to, group) = if let Some(i) = label {
            let (g, range) = &groups[i];
            let inside = p.x >= middle(layout.groups[i].slot);
            let first = range.start;
            let after = |place: usize| if index < place { place - 1 } else { place };
            match (inside, g.folded) {
                (false, _) => (after(first), None),
                (true, true) => (after(range.end), None),
                // (Its first tab stays so.)
                (true, false) if index == first && own == Some(g.id) => return index,
                (true, false) => (after(first), Some(g.id)),
            }
        } else {
            let shown = |(_, r): &(usize, &Rect)| r.width > 0.0;
            let mut tabs = layout.tabs.iter().enumerate().filter(shown);
            match tabs.find(|(_, r)| p.x < r.max_x()) {
                Some((i, _)) if i == index => return index,
                Some((i, _)) => (i, self.tabs.tabs()[i].group()),
                // Beyond the last one is outside of every group.
                None => (layout.tabs.len().saturating_sub(1), None),
            }
        };
        let Some(id) = self.tabs.tabs().get(index).map(|t| t.id()) else {
            return index;
        };
        if self.tabs.move_tab(index, to, group) {
            self.request_redraw();
        }
        let now = self.tabs.tabs().iter().position(|t| t.id() == id);
        now.unwrap_or(index)
    }

    /// Group `id` is dragged so that its label starts at `x`: it goes where
    /// that is among the others.
    pub(super) fn drag_group_along(&mut self, id: GroupId, x: f32) {
        let layout = self.layout();
        let tabs = self.tabs.tabs();
        let groups = self.tabs.groups();
        // The others as if it were not there.
        let mut at = layout.strip.x - layout.tab_scroll;
        let (mut i, mut place) = (0, 0);
        while i < tabs.len() {
            let here = groups.iter().position(|(_, r)| r.start == i);
            let (n, w) = match here {
                Some(g) => {
                    let (rects, range) = (&layout.groups[g], &groups[g].1);
                    (range.len(), rects.end - rects.slot.x)
                }
                None => (1, layout.tabs[i].width),
            };
            if tabs[i].group() != Some(id) {
                if x < at + w / 2.0 {
                    break;
                }
                at += w;
                place += n;
            }
            i += n;
        }
        if self.tabs.move_group(id, place) {
            self.request_redraw();
        }
    }

    // --- the strip under the keyboard ---------------------------------------

    /// Alt+Shift+T: the keys go to the tab strip, or back.
    pub(super) fn focus_strip(&mut self) {
        if self.leave_strip() {
            return;
        }
        self.omnibox.blur();
        self.find_focus = false;
        self.strip_focus = self.tabs.active().map(|t| StripItem::Tab(t.id()));
        self.sync_focus();
        self.request_redraw();
    }

    /// Whether the strip had the keys.
    pub(super) fn leave_strip(&mut self) -> bool {
        let had = self.strip_focus.take().is_some();
        if had {
            self.sync_focus();
            self.request_redraw();
        }
        had
    }

    /// Tabs and labels in order, without what is folded away.
    fn strip_items(&self) -> Vec<StripItem> {
        let mut items = Vec::new();
        let groups = self.tabs.groups();
        let mut groups = groups.iter().peekable();
        for (i, t) in self.tabs.tabs().iter().enumerate() {
            if let Some((g, _)) = groups.next_if(|(_, r)| r.start == i) {
                items.push(StripItem::Group(g.id));
            }
            if !self.tabs.is_folded(i) {
                items.push(StripItem::Tab(t.id()));
            }
        }
        items
    }

    /// The part of the strip with the keys.
    pub(super) fn strip_focus_hit(&self) -> Option<Hit> {
        Some(match self.strip_focus? {
            StripItem::Tab(id) => Hit::Tab(self.tabs.tabs().iter().position(|t| t.id() == id)?),
            StripItem::Group(id) => {
                Hit::Group(self.tabs.groups().iter().position(|(g, _)| g.id == id)?)
            }
        })
    }

    /// What has the keys may be gone; what has them is in view.
    fn strip_moved(&mut self) {
        let layout = self.layout();
        let rect = match self.strip_focus_hit() {
            Some(Hit::Tab(i)) => layout.tabs.get(i).copied(),
            Some(Hit::Group(i)) => layout.groups.get(i).map(|g| g.slot),
            _ => None,
        };
        if let Some(rect) = rect {
            self.tab_scroll = layout.scroll_to(rect);
        }
        self.request_redraw();
    }

    /// A key while the strip has them; `true`: it took it.
    pub(super) fn strip_key(&mut self, key: msg::Key, m: Modifiers) -> bool {
        if self.strip_focus.is_none() {
            return false;
        }
        let items = self.strip_items();
        let focus = self.strip_focus.filter(|f| items.contains(f));
        // (Closed or folded away meanwhile.)
        let front = || self.tabs.active().map(|t| StripItem::Tab(t.id()));
        let Some(focus) = focus.or_else(front) else {
            return false;
        };
        let at = items.iter().position(|i| *i == focus).unwrap_or(0);
        let tab = |id: TabId| self.tabs.tabs().iter().position(|t| t.id() == id);
        let mut next = Some(focus);
        match key {
            msg::Key::Named(k @ (NamedKey::ArrowLeft | NamedKey::ArrowRight)) if m.ctrl => {
                let right = k == NamedKey::ArrowRight;
                match focus {
                    StripItem::Tab(id) => {
                        if let Some(i) = tab(id) {
                            self.tabs.step_tab(i, right);
                        }
                    }
                    StripItem::Group(id) => {
                        self.tabs.step_group(id, right);
                    }
                }
            }
            msg::Key::Named(NamedKey::ArrowLeft) => {
                next = Some(items[(at + items.len() - 1) % items.len()]);
            }
            msg::Key::Named(NamedKey::ArrowRight) => next = Some(items[(at + 1) % items.len()]),
            msg::Key::Named(NamedKey::Home) => next = items.first().copied(),
            msg::Key::Named(NamedKey::End) => next = items.last().copied(),
            msg::Key::Named(NamedKey::Enter) | msg::Key::Character(' ') => match focus {
                StripItem::Tab(id) => {
                    if let Some(i) = tab(id) {
                        self.activate(i);
                    }
                    next = None;
                }
                StripItem::Group(id) => self.toggle_fold(id),
            },
            msg::Key::Named(NamedKey::Delete) => match focus {
                StripItem::Tab(id) => {
                    next = items
                        .get(at + 1)
                        .or(at.checked_sub(1).map(|i| &items[i]))
                        .copied();
                    if let Some(i) = tab(id) {
                        self.close_tab(i);
                        self.omnibox.blur();
                    }
                }
                StripItem::Group(id) => {
                    self.close_group(id);
                    self.omnibox.blur();
                    next = self.tabs.active().map(|t| StripItem::Tab(t.id()));
                }
            },
            msg::Key::Named(NamedKey::ContextMenu) => self.strip_menu(focus),
            msg::Key::Named(NamedKey::F(10)) if m.shift => self.strip_menu(focus),
            msg::Key::Named(NamedKey::Escape | NamedKey::Tab) => next = None,
            _ => {}
        }
        self.strip_focus = next;
        if next.is_none() {
            self.sync_focus();
        }
        self.strip_moved();
        true
    }

    fn strip_menu(&mut self, item: StripItem) {
        self.strip_focus = Some(item);
        self.strip_moved();
        let layout = self.layout();
        match self.strip_focus_hit() {
            Some(hit @ Hit::Tab(i)) => {
                let r = layout.tabs[i];
                self.chrome_menu(hit, Point::new(r.x.max(0.0), r.max_y()));
            }
            Some(hit @ Hit::Group(i)) => {
                let r = layout.groups[i].label;
                self.chrome_menu(hit, Point::new(r.x.max(0.0), r.max_y() + 4.0));
            }
            _ => return,
        }
        // (The first item, as the keyboard opened it.)
        if let Some(menu) = &mut self.context_menu {
            menu.step(true);
        }
    }

    // --- the card -----------------------------------------------------------

    pub(super) fn open_card(&mut self, id: GroupId) {
        let Some(group) = self.tabs.group(id) else {
            return;
        };
        let card = Card::new(id, &group.name, group.color);
        self.group_card = Some(Box::new(card));
        self.omnibox.blur();
        self.find_focus = false;
        // (Its label has to be in sight.)
        let layout = self.layout();
        if let Some(label) = self.group_label_rect(&layout, id) {
            self.tab_scroll = layout.scroll_to(label);
        }
        if automation_enabled() {
            eprintln!("lumen-group: edit");
        }
        self.sync_focus();
        self.request_redraw();
    }

    /// Whether it was open. What was chosen stays, unless the user takes it
    /// `back`.
    pub(super) fn close_card(&mut self, back: bool) -> bool {
        let Some(card) = self.group_card.take() else {
            return false;
        };
        if back {
            let (name, color) = &card.before;
            self.tabs.set_group(card.group, name, *color);
        }
        self.sync_focus();
        self.request_redraw();
        true
    }

    fn card_layout(&self) -> Option<CardLayout> {
        let card = self.group_card.as_ref()?;
        let layout = self.layout();
        let label = self.group_label_rect(&layout, card.group)?;
        Some(CardLayout::new(label, layout.width))
    }

    /// What is in the card goes to the group.
    fn card_changed(&mut self) {
        if let Some(card) = &self.group_card {
            self.tabs
                .set_group(card.group, card.name.text(), card.color);
        }
        self.request_redraw();
    }

    /// Text for its field; `true`: it took it.
    pub(super) fn card_text(&mut self, text: &str) -> bool {
        let Some(card) = &mut self.group_card else {
            return false;
        };
        card.on_colors = false;
        card.name.insert(text, None);
        self.card_changed();
        true
    }

    /// A key; `true`: it took it.
    pub(super) fn card_key(&mut self, key: msg::Key, m: Modifiers, text: Option<&str>) -> bool {
        let Some(card) = &mut self.group_card else {
            return false;
        };
        let at = GroupColor::ALL.iter().position(|c| *c == card.color);
        let (at, n) = (at.unwrap_or(0), GroupColor::ALL.len());
        match key {
            msg::Key::Named(NamedKey::Enter) => {
                self.close_card(false);
                return true;
            }
            msg::Key::Named(NamedKey::Escape) => {
                self.close_card(true);
                return true;
            }
            msg::Key::Named(NamedKey::Tab) => card.on_colors = !card.on_colors,
            msg::Key::Named(k) if card.on_colors => {
                let to = match k {
                    NamedKey::ArrowRight | NamedKey::ArrowDown => (at + 1) % n,
                    NamedKey::ArrowLeft | NamedKey::ArrowUp => (at + n - 1) % n,
                    NamedKey::Home => 0,
                    NamedKey::End => n - 1,
                    _ => at,
                };
                card.color = GroupColor::ALL[to];
            }
            _ if card.on_colors => {}
            key => match card.name.edit_key(key, m, text, None) {
                Edit::Copy(s) => crate::clipboard::copy(&s),
                Edit::Paste => self.paste(),
                Edit::Handled | Edit::Unhandled => {}
            },
        }
        self.card_changed();
        true
    }

    pub(super) fn card_overlay(&mut self) -> Option<(DisplayList, Rect)> {
        let layout = self.card_layout();
        if layout.is_none() && self.group_card.take().is_some() {
            // (Its group is gone.)
            self.sync_focus();
        }
        let (card, layout) = self.group_card.as_ref().zip(layout)?;
        let (text, theme) = (&*self.text, &self.theme);
        let list = chrome::build_group_card(card, &layout, text, theme, &self.fonts);
        Some((list, layout.rect))
    }

    pub(super) fn card_pointer(&mut self, p: Point) -> bool {
        let hover = self.card_layout().and_then(|l| l.hit(p));
        let Some(card) = &mut self.group_card else {
            return false;
        };
        if card.pressed == Some(CardPart::Name) {
            self.card_caret(p, true);
            return true;
        }
        if hover != card.hover {
            card.hover = hover;
            self.request_redraw();
        }
        if hover.is_some() {
            self.set_cursor(match hover {
                Some(CardPart::Name) => CursorIcon::Text,
                _ => CursorIcon::Default,
            });
        }
        hover.is_some()
    }

    fn card_caret(&mut self, p: Point, extend: bool) {
        let Some((layout, card)) = self.card_layout().zip(self.group_card.as_mut()) else {
            return;
        };
        let area = layout.text();
        let shaped = self.text.shape(card.name.text(), &self.fonts.omnibox);
        let shift = chrome::omnibox_shift(&shaped, card.name.caret(), area.width);
        let offset = offset_at_x(&shaped, card.name.text(), p.x - area.x + shift);
        card.name.move_to(offset, extend);
        self.request_redraw();
    }

    /// A mouse button; `true`: it took it. A press elsewhere closes the card.
    pub(super) fn card_button(&mut self, state: ElementState, button: MouseButton) -> bool {
        let Some(p) = self.pointer else { return false };
        let over = self.card_layout().and_then(|l| l.hit(p));
        let shift = self.modifiers().shift;
        let Some(card) = &mut self.group_card else {
            return false;
        };
        if state == ElementState::Pressed {
            let Some(part) = over else {
                self.close_card(false);
                return false;
            };
            card.pressed = Some(part);
            if part == CardPart::Name && button == MouseButton::Left {
                card.on_colors = false;
                self.card_caret(p, shift);
            }
            return true;
        }
        let Some(pressed) = card.pressed.take() else {
            return false;
        };
        if let CardPart::Color(i) = pressed
            && over == Some(pressed)
            && button == MouseButton::Left
        {
            card.color = GroupColor::ALL[i];
            self.card_changed();
        }
        true
    }

    /// The card for assistive technology.
    pub(super) fn card_parts(&self, p: &mut Parts) {
        let Some((layout, card)) = self.card_layout().zip(self.group_card.as_ref()) else {
            return;
        };
        let at = p.dialog(A11yPart::Group, "Name and color of the group", layout.rect);
        let which = (A11yPart::Group, 1);
        p.field(at, which, "Name", &card.name, !card.on_colors, layout.field);
        for (i, (color, rect)) in GroupColor::ALL.iter().zip(&layout.dots).enumerate() {
            let which = (A11yPart::Group, i + 2);
            let dot = p.add(at, which, Role::RadioButton, color.label(), *rect);
            let chosen = *color == card.color;
            let states = &mut p.node(dot).states;
            states.set(States::CLICKABLE, true);
            states.set(States::TOGGLES, true);
            states.set(States::ON, chosen);
            if chosen && card.on_colors {
                p.focus(dot);
            }
        }
    }

    /// The label in front of tab `idx`, for assistive technology.
    pub(super) fn group_part(&self, idx: usize, layout: &ChromeLayout, strip: u32, p: &mut Parts) {
        let groups = self.tabs.groups();
        let Some(i) = groups.iter().position(|(_, r)| r.start == idx) else {
            return;
        };
        let ((g, range), Some(at)) = (&groups[i], layout.groups.get(i)) else {
            return;
        };
        let tabs = crate::listing::count(range.len(), "tab");
        let name = match g.name.trim() {
            "" => format!("Group of {tabs}: {}", self.tabs.group_label(g.id)),
            name => format!("{name}, group of {tabs}"),
        };
        let node = p.button(strip, (A11yPart::Tabs, GROUPS + i), name, at.label);
        let states = &mut p.node(node).states;
        states.set(States::EXPANDS, true);
        states.set(States::EXPANDED, !g.folded);
        if self.strip_focus == Some(StripItem::Group(g.id)) {
            p.focus(node);
        }
    }
}

/// From here on the numbers of the groups among `Part::Tabs`.
const GROUPS: usize = 0x8000;
