//! The window's tree for assistive technology ([`crate::a11y`]), made while
//! someone asks for it, and what they do with it.

use lumen_common::a11y::{Action, Role, States};
use lumen_common::geom::Point;
use winit::event::{ElementState, MouseButton};

use super::{App, Hit};
use crate::a11y::{PAGE, Part, Parts, Shown};
use crate::sys;

impl App {
    /// Someone asked for the window's tree for the first time.
    pub(super) fn a11y_asked(&mut self) {
        self.a11y = true;
        self.request_redraw();
    }

    /// Tell of what the window shows now.
    pub(super) fn a11y_update(&mut self) {
        if !self.a11y {
            return;
        }
        self.tabs.listen_a11y();
        let page = self.page_rect();
        let map = self.page_map();
        let origin = map.to_window(lumen_common::geom::Rect::ZERO);
        let parts = self.a11y_parts();
        let shown = Shown {
            shell: std::sync::Arc::new(parts.tree),
            page: self.tabs.active().and_then(|t| t.a11y()),
            view: page,
            origin: Point::new(origin.x, origin.y),
            zoom: self.page_zoom,
            scale: self.scale as f32,
            active: self.window_focused,
        };
        if let Some(gfx) = &self.gfx {
            sys::uia::show(sys::window_handle(&gfx.window), shown);
        }
    }

    fn a11y_parts(&mut self) -> Parts {
        let layout = self.layout();
        let window = self.window_rect();
        let mut p = Parts::new(&self.window_title, window);
        if !self.small {
            let strip = p.add(0, (Part::Tabs, 0), Role::TabList, "Tabs", layout.strip);
            let focus = self.strip_focus_hit();
            for (i, (tab, rect)) in self.tabs.tabs().iter().zip(&layout.tabs).enumerate() {
                self.group_part(i, &layout, strip, &mut p);
                // (What is folded away, its group's label tells of.)
                if rect.width == 0.0 {
                    continue;
                }
                let mut name = tab.display_title().to_owned();
                if let Some(group) = tab.group() {
                    name = format!("{name}, in group {}", self.tabs.group_label(group));
                }
                let at = p.add(strip, (Part::Tabs, i + 1), Role::Tab, name, *rect);
                let node = p.node(at);
                node.states.set(States::CLICKABLE, true);
                let active = i == self.tabs.active_index();
                node.states.set(States::SELECTED, active);
                node.place = (i as u32 + 1, layout.tabs.len() as u32);
                if focus == Some(Hit::Tab(i)) {
                    p.focus(at);
                }
            }
            p.button(0, (Part::Tabs, 0xffff), "New tab", layout.new_tab);
            if let Some(rect) = layout.search {
                p.button(0, (Part::Tabs, 0xfffe), "Search tabs", rect);
            }
            let bar = p.add(0, (Part::Toolbar, 0), Role::ToolBar, "Toolbar", {
                let top = layout.back.y;
                lumen_common::geom::Rect::new(0.0, top, layout.width, layout.back.height)
            });
            let active = self.tabs.active();
            let back = p.button(bar, (Part::Toolbar, 1), "Back", layout.back);
            let can = active.is_some_and(|t| t.can_go_back());
            p.node(back).states.set(States::DISABLED, !can);
            let forward = p.button(bar, (Part::Toolbar, 2), "Forward", layout.forward);
            let can = active.is_some_and(|t| t.can_go_forward());
            p.node(forward).states.set(States::DISABLED, !can);
            let name = match active.is_some_and(|t| t.is_loading()) {
                true => "Stop",
                false => "Reload",
            };
            p.button(bar, (Part::Toolbar, 3), name, layout.reload);
            let which = (Part::Toolbar, 4);
            let name = "Address and search bar";
            if self.omnibox.is_focused() {
                p.field(bar, which, name, &self.omnibox, true, layout.omnibox);
            } else {
                p.value_field(bar, which, name, &self.url_text(), layout.omnibox);
            }
            p.button(
                bar,
                (Part::Toolbar, 8),
                "View site information",
                layout.site_icon(),
            );
            if let Some(starred) = self.star_state() {
                let name = match starred {
                    true => "Edit bookmark for this tab",
                    false => "Bookmark this tab",
                };
                p.button(bar, (Part::Toolbar, 5), name, layout.star());
            }
            if let Some(rect) = layout.downloads {
                p.button(bar, (Part::Toolbar, 6), "Downloads", rect);
            }
            p.button(bar, (Part::Toolbar, 7), "Lumen menu", layout.menu);
            if !layout.bookmarks.is_empty() {
                let mut whole = layout.bookmarks[0];
                for r in &layout.bookmarks {
                    whole = whole.union(r);
                }
                let bar = p.add(0, (Part::Bookmarks, 0), Role::ToolBar, "Bookmarks", whole);
                for (i, (item, rect)) in self.bar_items.iter().zip(&layout.bookmarks).enumerate() {
                    p.button(bar, (Part::Bookmarks, i + 1), item.title.clone(), *rect);
                }
            }
        }
        let shares = self.share_lines();
        for (i, (line, bar)) in shares.into_iter().zip(&layout.shares).enumerate() {
            let at = p.add(0, (Part::Sharing, i * 3), Role::Status, line.text, bar.rect);
            p.button(at, (Part::Sharing, i * 3 + 1), "Stop sharing", bar.stop);
            if line.switch {
                let name = "Share this tab instead";
                p.button(at, (Part::Sharing, i * 3 + 2), name, bar.switch);
            }
        }
        if layout.caption.close.width > 0.0 {
            let maximize = if self.maximized {
                "Restore"
            } else {
                "Maximize"
            };
            let caption = [
                ("Minimize", layout.caption.minimize),
                (maximize, layout.caption.maximize),
                ("Close", layout.caption.close),
            ];
            for (i, (name, rect)) in caption.into_iter().enumerate() {
                p.button(0, (Part::Caption, i), name, rect);
            }
        }
        let page = self.page_rect();
        p.add(0, (Part::Page, 0), Role::Document, "", page);
        self.a11y_overlays(&mut p);
        p
    }

    /// The message in the corner.
    fn status_text(&self) -> Option<String> {
        let message = self.message.as_ref().map(|m| m.0.clone());
        message.or_else(|| Some(self.printing.status.as_ref()?.0.text()))
    }

    /// What is above the page, the topmost last.
    fn a11y_overlays(&mut self, p: &mut Parts) {
        if let (Some(layout), Some(bar)) = (self.find_layout(), self.tabs.find()) {
            let at = p.add(
                0,
                (Part::Find, 0),
                Role::ToolBar,
                "Find in page",
                layout.rect,
            );
            let focused = self.find_focused();
            let field = bar.field();
            p.field(at, (Part::Find, 1), "Find", field, focused, layout.field);
            if let Some(count) = bar.label() {
                let at = p.add(at, (Part::Find, 2), Role::Status, count, layout.count);
                p.node(at).states.set(States::LIVE, true);
            }
            for (n, name, rect) in [
                (3, "Previous", layout.previous),
                (4, "Next", layout.next),
                (5, "Close", layout.close),
            ] {
                p.button(at, (Part::Find, n), name, rect);
            }
        }
        self.suggest_parts(p);
        self.autofill_parts(p);
        self.downloads_parts(p);
        if let Some(text) = self.status_text() {
            let at = p.add(0, (Part::Status, 0), Role::Status, text, self.page_rect());
            p.node(at).states.set(States::LIVE, true);
        }
        if let Some(b) = self.tabs.bubble() {
            let rect = self.page_map().to_window(b.message.anchor);
            let text = b.message.text.clone();
            let at = p.add(0, (Part::Status, 1), Role::Alert, text, rect);
            let node = p.node(at);
            node.states = States::LIVE.with(States::ASSERTIVE);
        }
        if let Some(g) = self.popup_geometry()
            && let Some(popup) = self.tabs.popup()
        {
            let at = p.add(0, (Part::List, 0), Role::ListBox, "", g.rect);
            let rows = popup.items().iter().enumerate();
            for (i, item) in rows.skip(popup.top()).take(popup.rows()) {
                let mut rect = g.rect;
                rect.y += 1.0 + (i - popup.top()) as f32 * g.row_h;
                rect.height = g.row_h;
                let row = (Part::List, i + 1);
                let at = p.add(at, row, Role::Option, item.label.clone(), rect);
                let chosen = popup.highlighted() == Some(i);
                let node = p.node(at);
                node.states.set(States::CLICKABLE, true);
                node.states.set(States::DISABLED, !item.enabled);
                node.states.set(States::SELECTED, chosen);
                if chosen {
                    p.focus(at);
                }
            }
        }
        self.prompt_parts(p);
        self.restore_parts(p);
        self.search_parts(p);
        self.card_parts(p);
        self.preview_parts(p);
        if let (Some(dialog), Some(layout)) = (self.tabs.dialog(), self.dialog_layout()) {
            let at = p.dialog(Part::Dialog, dialog.title(), layout.rect);
            let which = (Part::Dialog, 1);
            p.add(at, which, Role::Text, dialog.message(), layout.rect);
            if let (Some(field), Some(rect)) = (dialog.field(), layout.field) {
                let name = dialog.message().to_owned();
                p.field(at, (Part::Dialog, 2), &name, field, true, rect);
            }
            let ok = p.button(at, (Part::Dialog, 3), dialog.accept_label(), layout.ok);
            if layout.field.is_none() {
                p.focus(ok);
            }
            if let Some(rect) = layout.cancel {
                p.button(at, (Part::Dialog, 4), dialog.decline_label(), rect);
            }
        }
        if let Some(menu) = &self.context_menu {
            let rect = menu.rect(self.window_rect());
            let at = p.add(0, (Part::Menu, 0), Role::Menu, "Menu", rect);
            p.focus(at);
            for (i, (entry, rect)) in menu.rows(rect).enumerate() {
                let Some(label) = entry.label() else {
                    let row = (Part::Menu, i + 1);
                    p.add(at, row, Role::Separator, "", rect);
                    continue;
                };
                let item = p.add(at, (Part::Menu, i + 1), Role::MenuItem, label, rect);
                let on = menu.action(i).is_some();
                let node = p.node(item);
                node.states.set(States::CLICKABLE, true);
                node.states.set(States::DISABLED, !on);
                if let Some((value, turned)) = entry.switched() {
                    node.value = Some(value.to_owned());
                    node.states.set(States::TOGGLES, true);
                    node.states.set(States::ON, turned);
                }
                if menu.highlighted() == Some(i) {
                    p.focus(item);
                }
            }
        }
    }

    /// They did `action` with node `target`.
    pub(super) fn a11y_action(&mut self, target: u64, action: Action) {
        let Some(gfx) = &self.gfx else { return };
        let shown = sys::uia::shown(sys::window_handle(&gfx.window));
        if shown.is_page(target) || target == PAGE {
            if matches!(action, Action::Focus | Action::Click) {
                self.omnibox.blur();
                self.find_focus = false;
                self.sync_focus();
            }
            self.tabs.a11y_action(target, action);
            return;
        }
        let Some((_, node)) = shown.find(target) else {
            return;
        };
        let address = node.role == Role::Edit && node.name.starts_with("Address");
        match action {
            Action::Focus | Action::SetValue(_) if address => {
                self.focus_omnibox();
                if let Action::SetValue(text) = action {
                    self.omnibox.select_all();
                    self.paste_text(&text);
                }
            }
            // (Scrolled out of the strip the pointer cannot reach it.)
            Action::Click if node.role == Role::Tab => {
                let tab = (0..self.tabs.tabs().len())
                    .find(|i| crate::a11y::id_of(Part::Tabs, *i as u32 + 1) == target);
                if let Some(i) = tab {
                    self.activate(i);
                }
            }
            // (Buttons of the shell are pressed, never focused.)
            Action::Focus if node.role != Role::Edit => {}
            // (What a press there does; the pointer goes back.)
            Action::Click | Action::Focus => {
                let before = self.pointer;
                let r = node.rect;
                let middle = Point::new(r.x + r.width / 2.0, r.y + r.height / 2.0);
                self.on_pointer_move(middle);
                self.on_mouse_button(ElementState::Pressed, MouseButton::Left);
                self.on_mouse_button(ElementState::Released, MouseButton::Left);
                if let Some(p) = before {
                    self.on_pointer_move(p);
                }
            }
            Action::SetValue(_) | Action::ScrollIntoView | Action::Select(..) => {}
        }
        self.request_redraw();
    }
}
