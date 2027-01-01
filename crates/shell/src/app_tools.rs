//! The developer tools in the window ([`crate::tools`]): where they are, their
//! keys and pointer, and drawing them. A child module of `app`, so it sees
//! `App`'s fields.

use std::sync::Arc;
use std::time::Instant;

use lumen_common::display::{DisplayList, FrameBufferMut, RasterParams, Rasterizer};
use lumen_common::inspect::{ToolsCommand, ToolsMessage, ToolsPlace, ToolsRequest};
use lumen_common::msg::{self, EngineEvent, InputEvent, Modifiers, TabId};
use lumen_common::shown::{Changed, changes};
use lumen_common::text::TextSystem;
use lumen_common::{Point, Rect, Size};
use winit::event::{ElementState, MouseButton as Button};
use winit::keyboard::PhysicalKey;
use winit::window::CursorIcon;

use super::{App, MAX_KEYS_DOWN, PageMap, Redraw, engine_redraw};
use crate::caret::PxRect;
use crate::context_menu::{MenuAction, MenuEntry};
use crate::damage::{PageShown, page_regions};
use crate::keys::{self, PendingShortcut, ToolsKey};
use crate::settings::Settings;
use crate::tabs::{Tab, TabManager};
use crate::tools::{self, Panel, Wish};

/// How far from their edge the pointer takes hold of it, CSS px.
const EDGE: f32 = 3.0;

#[derive(Default)]
pub(super) struct ToolsUi {
    /// One for each tab they are open for.
    panels: Vec<Panel>,
    /// The tab whose tools are shown now.
    shown: Option<TabId>,
    /// They have the keys (while they are shown).
    focused: bool,
    /// The pointer went down in them, or is in them.
    pressed: bool,
    inside: bool,
    /// Their edge follows the pointer.
    dragged: bool,
    keys_down: Vec<PhysicalKey>,
    /// Their picture in the window.
    drawn: Option<(Arc<DisplayList>, PageShown)>,
    /// Something was drawn over it.
    covered: bool,
}

impl ToolsUi {
    pub fn is_page(&self, tab: TabId) -> bool {
        self.panels.iter().any(|p| p.page().has_tab(tab))
    }

    pub fn count(&self) -> usize {
        self.panels.len()
    }

    fn panel(&self) -> Option<&Panel> {
        let shown = self.shown?;
        self.panels.iter().find(|p| p.tab() == shown)
    }

    fn panel_mut(&mut self) -> Option<&mut Panel> {
        let shown = self.shown?;
        self.panels.iter_mut().find(|p| p.tab() == shown)
    }

    /// Draw the tools into `dest`: all of them, or (`partly`: the buffer still
    /// holds the last picture) what changed. The parts that did.
    pub fn draw(
        &mut self,
        (rasterizer, text): (&dyn Rasterizer, &dyn TextSystem),
        target: &mut FrameBufferMut<'_>,
        (dest, scale): (PxRect, f32),
        blank: &DisplayList,
        (partly, covered): (bool, bool),
    ) -> Vec<PxRect> {
        // (What was drawn over them has to go, too.)
        let was_covered = std::mem::replace(&mut self.covered, covered);
        let partly = partly && !covered && !was_covered;
        let list = self.panel().and_then(|p| p.page().active()?.frame());
        let list = list.map(|f| Arc::clone(&f.display_list));
        let shown = PageShown {
            scroll: Point::ZERO,
            scale,
            dest,
            overlays: false,
        };
        let regions = match (&self.drawn, &list) {
            (Some((_, was)), _) if !partly || !was.same_place(&shown) => vec![dest],
            (Some((old, _)), Some(new)) if Arc::ptr_eq(old, new) => Vec::new(),
            (Some((old, _)), Some(new)) => {
                page_regions(&changes(old, new, &mut Changed::default()), new, &shown)
            }
            _ => vec![dest],
        };
        let px = |r: &PxRect| Rect::new(r.x as f32, r.y as f32, r.w as f32, r.h as f32);
        let page = RasterParams {
            dest: px(&dest),
            scroll: Point::ZERO,
            scale,
            fixed_offset: Point::ZERO,
        };
        let drawn = list.as_deref().unwrap_or(blank);
        for r in &regions {
            let by = Point::new((r.x - dest.x) as f32 / scale, (r.y - dest.y) as f32 / scale);
            let params = RasterParams {
                dest: px(r),
                scroll: by,
                fixed_offset: by,
                ..page
            };
            rasterizer.rasterize(drawn, text, target, &params);
        }
        self.drawn = list.map(|list| (list, shown));
        regions
    }
}

impl App {
    /// The page's and the tools' part of the window below the chrome, device
    /// px.
    pub(super) fn areas(&self) -> (PxRect, Option<PxRect>) {
        let (w, h) = self.gfx.as_ref().map_or((0, 0), |g| g.size);
        let top = self.chrome_px();
        let area = PxRect {
            x: 0,
            y: top,
            w,
            h: h.saturating_sub(top),
        };
        if self.tools.shown.is_none() {
            return (area, None);
        }
        let s = &self.settings;
        let size = match s.tools_place {
            ToolsPlace::Right => s.tools_width,
            ToolsPlace::Bottom => s.tools_height,
        };
        let (page, tools) = tools::split(area, s.tools_place, f32::from(size), self.scale as f32);
        (page, Some(tools))
    }

    /// The tools' part, window CSS px.
    fn tools_rect(&self) -> Option<Rect> {
        let s = self.scale as f32;
        let r = self.areas().1?;
        Some(Rect::new(
            r.x as f32 / s,
            r.y as f32 / s,
            r.w as f32 / s,
            r.h as f32 / s,
        ))
    }

    /// Whether the tools have the keys.
    pub(super) fn tools_focused(&self) -> bool {
        self.tools.focused
            && self.tools.shown.is_some()
            && !self.omnibox.is_focused()
            && !self.find_focused()
            && !self.bubble_field_focused()
    }

    /// The page that has the keys, the tab's or the tools'.
    pub(super) fn typed_into(&self) -> &TabManager {
        match self.tools.panel() {
            Some(panel) if self.tools_focused() => panel.page(),
            _ => &self.tabs,
        }
    }

    pub(super) fn typed_into_mut(&mut self) -> &mut TabManager {
        if self.tools_focused()
            && let Some(panel) = self.tools.panel_mut()
        {
            return panel.page_mut();
        }
        &mut self.tabs
    }

    /// Where the page that has the keys is: its part of the window, and how
    /// its px lie there.
    pub(super) fn typed_area(&self) -> (PxRect, PageMap, f32) {
        match self.areas() {
            (_, Some(tools)) if self.tools_focused() => {
                (tools, self.tools_map(tools), self.scale as f32)
            }
            (page, _) => (page, self.page_map(), self.page_scale()),
        }
    }

    fn tools_map(&self, area: PxRect) -> PageMap {
        let s = self.scale as f32;
        PageMap {
            left: area.x as f32 / s,
            top: area.y as f32 / s,
            scroll: Point::ZERO,
            zoom: 1.0,
        }
    }

    pub(super) fn tools_key(&mut self, key: ToolsKey) {
        let open = self.tools.shown.is_some();
        if key == ToolsKey::Toggle && open {
            self.close_tools();
            return;
        }
        if !open && !self.open_tools() {
            return;
        }
        let Some(panel) = self.tools.panel_mut() else {
            return;
        };
        match key {
            ToolsKey::Toggle => {}
            ToolsKey::Console => panel.tell(ToolsMessage::Command(ToolsCommand::Console)),
            ToolsKey::Pick => panel.tell(ToolsMessage::Command(ToolsCommand::Pick)),
            ToolsKey::Clicked => panel.inspect_clicked(),
        }
        self.omnibox.blur();
        self.find_focus = false;
        self.tools.focused = true;
        self.request_redraw();
    }

    fn open_tools(&mut self) -> bool {
        // (A page that fills the screen has no room for them.)
        if self.page_full() {
            return false;
        }
        let place = self.settings.tools_place;
        let Some(tab) = self.tabs.active().map(Tab::id) else {
            return false;
        };
        self.tools.shown = Some(tab);
        let size = self.tools_rect().map_or(Size::ZERO, |r| r.size());
        let Some(panel) = Panel::open(&self.tabs, place, size, self.scale as f32) else {
            self.tools.shown = None;
            return false;
        };
        self.tools.panels.push(panel);
        self.viewport_dirty = true;
        true
    }

    fn close_tools(&mut self) {
        if let Some(tab) = self.tools.shown {
            self.tools.panels.retain(|p| p.tab() != tab);
            self.show_tools(None);
        }
    }

    /// `tab`'s tools are the ones shown from now on.
    fn show_tools(&mut self, tab: Option<TabId>) {
        for panel in &mut self.tools.panels {
            let (is, was) = (
                Some(panel.tab()) == tab,
                Some(panel.tab()) == self.tools.shown,
            );
            if is != was {
                panel.page_mut().set_shown(is);
            }
        }
        self.tools.shown = tab;
        self.tools.drawn = None;
        self.tools.focused = false;
        self.tools.pressed = false;
        self.tools.dragged = false;
        self.tools.inside = false;
        self.tools.keys_down.clear();
        self.viewport_dirty = true;
        self.request_redraw();
    }

    /// Once per batch of events: the tools follow their tabs.
    pub(super) fn sync_tools(&mut self) {
        if self.tools.panels.is_empty() {
            return;
        }
        let tabs = &self.tabs;
        self.tools.panels.retain_mut(|p| p.follow(tabs));
        let active = self
            .tabs
            .active()
            .map(Tab::id)
            .filter(|_| !self.page_full());
        let open = active.filter(|tab| self.tools.panels.iter().any(|p| p.tab() == *tab));
        if open != self.tools.shown {
            self.show_tools(open);
        }
        let focused = self.window_focused && self.tools_focused();
        let (size, scale) = (self.tools_rect().map(|r| r.size()), self.scale as f32);
        if let (Some(panel), Some(size)) = (self.tools.panel_mut(), size) {
            panel.page_mut().set_viewport(size, scale);
            panel.page_mut().set_page_focus(focused);
        }
    }

    /// The theme changed: their page comes again in its colours.
    pub(super) fn tools_theme(&mut self) {
        let scheme = self.theme.scheme;
        for panel in &mut self.tools.panels {
            panel.page_mut().set_color_scheme(scheme);
            panel.page_mut().reload_where(|_| true);
        }
    }

    /// An event of a tab: its tools hear of it. Whether it was for them alone.
    pub(super) fn tools_hear(&mut self, tab: TabId, event: &EngineEvent) -> bool {
        if let Some(panel) = self.tools.panels.iter_mut().find(|p| p.tab() == tab) {
            panel.hear(event);
        }
        matches!(event, EngineEvent::Inspect(_) | EngineEvent::Tools(_))
    }

    /// An event of the tools' own page.
    pub(super) fn tools_event(&mut self, tab: TabId, epoch: u64, event: EngineEvent) {
        let now = Instant::now();
        let shown = self.tools.panel().is_some_and(|p| p.page().has_tab(tab));
        let find = |p: &&mut Panel| p.page().is_live(tab, epoch);
        let Some(panel) = self.tools.panels.iter_mut().find(find) else {
            return;
        };
        let redraw = engine_redraw(&event);
        let (cursor, caret) = (
            matches!(event, EngineEvent::CursorChanged(_)),
            matches!(event, EngineEvent::TextInput(_)),
        );
        match event {
            EngineEvent::Tools(wanted) => {
                self.tools_wish(tab, wanted);
                return;
            }
            EngineEvent::KeyUnhandled(key) => {
                self.shortcut_answered(tab, &key);
                return;
            }
            EngineEvent::ContextMenu(asked) => {
                if shown {
                    self.tools_menu(&asked);
                }
                return;
            }
            EngineEvent::FrameReady(_)
            | EngineEvent::ScrollTo(_)
            | EngineEvent::CursorChanged(_)
            | EngineEvent::TextInput(_)
            | EngineEvent::SetClipboard(_)
            | EngineEvent::RequestPaste
            | EngineEvent::LoadStarted { .. }
            | EngineEvent::NavigationCommitted { .. }
            | EngineEvent::DocumentOrigin(_)
            | EngineEvent::InsecureContent
            | EngineEvent::TitleChanged(_)
            | EngineEvent::LoadFinished
            | EngineEvent::LoadFailed { .. }
            | EngineEvent::Console(_)
            | EngineEvent::Exited => {}
            // (It goes nowhere and opens nothing.)
            _ => return,
        }
        let handled = panel.page_mut().handle_event(tab, epoch, event, now);
        if !shown {
            return;
        }
        if handled && caret && self.tools_focused() {
            self.caret.set(self.typed_into().text_input().copied(), now);
            self.update_caret(now);
        } else if handled && redraw != Redraw::None {
            self.request_page_redraw();
        }
        if cursor && self.tools.inside {
            self.tools_cursor();
        }
    }

    fn tools_wish(&mut self, tab: TabId, wanted: ToolsRequest) {
        let panels = &mut self.tools.panels;
        let Some(panel) = panels.iter_mut().find(|p| p.page().has_tab(tab)) else {
            return;
        };
        match panel.request(wanted) {
            None => {}
            Some(Wish::Close) => self.close_tools(),
            Some(Wish::Place(place)) => {
                self.settings.tools_place = place;
                self.save_tools_place();
                for panel in &mut self.tools.panels {
                    panel.tell(ToolsMessage::Place(place));
                }
            }
        }
    }

    fn save_tools_place(&mut self) {
        if let Some(path) = Settings::default_path()
            && let Err(e) = self.settings.save(&path)
        {
            eprintln!("lumen: settings: {e}");
        }
        self.pages.set_settings(self.settings.clone());
        self.viewport_dirty = true;
        self.request_redraw();
    }

    /// The menu of a text field or a selection in the tools (their other menus
    /// are their page's own).
    fn tools_menu(&mut self, asked: &msg::ContextMenuRequest) {
        let selected = asked.selection.as_deref().is_some_and(|s| !s.is_empty());
        let item = |label, key, action| MenuEntry::item(label, Some(key), action);
        let copy = item("Copy", "Ctrl+C", MenuAction::Copy).enabled(selected);
        let entries = match asked.editable {
            true => vec![
                item("Cut", "Ctrl+X", MenuAction::Cut).enabled(selected),
                copy,
                item("Paste", "Ctrl+V", MenuAction::Paste),
                MenuEntry::Separator,
                item("Select all", "Ctrl+A", MenuAction::SelectAll),
            ],
            false if selected => vec![copy],
            false => return,
        };
        if let Some(at) = self.pointer {
            self.open_menu(entries, at);
        }
    }

    // --- pointer and keys ----------------------------------------------------

    /// Whether `p` takes hold of the edge between the page and the tools.
    fn tools_edge(&self, p: Point) -> Option<CursorIcon> {
        let r = self.tools_rect()?;
        match self.settings.tools_place {
            ToolsPlace::Right if (p.x - r.x).abs() <= EDGE && p.y >= r.y => {
                Some(CursorIcon::ColResize)
            }
            ToolsPlace::Bottom if (p.y - r.y).abs() <= EDGE => Some(CursorIcon::RowResize),
            _ => None,
        }
    }

    /// The pointer is at `p`: whether it is the tools'.
    pub(super) fn tools_pointer(&mut self, p: Point) -> bool {
        let Some(rect) = self.tools_rect() else {
            return false;
        };
        if self.tools.dragged {
            let size = match self.settings.tools_place {
                ToolsPlace::Right => rect.max_x() - p.x,
                ToolsPlace::Bottom => rect.max_y() - p.y,
            };
            // (At least one: none is the usual size.)
            let size = size.clamp(1.0, f32::from(u16::MAX)) as u16;
            match self.settings.tools_place {
                ToolsPlace::Right => self.settings.tools_width = size,
                ToolsPlace::Bottom => self.settings.tools_height = size,
            }
            self.viewport_dirty = true;
            self.request_redraw();
            return true;
        }
        let edge = self.tools_edge(p).filter(|_| !self.tools.pressed);
        let inside = self.tools.pressed || (rect.contains(p) && edge.is_none());
        if (!inside && edge.is_none()) || self.page_pressed {
            self.tools_pointer_left();
            return false;
        }
        if self.pointer_in_page {
            self.pointer_in_page = false;
            self.tabs.send_input(InputEvent::MouseLeave);
        }
        if let Some(icon) = edge {
            self.tools_pointer_left();
            self.set_cursor(icon);
            return true;
        }
        self.tools.inside = true;
        let pos = Point::new(p.x - rect.x, p.y - rect.y);
        if let Some(panel) = self.tools.panel_mut() {
            panel.page_mut().send_input(InputEvent::MouseMove { pos });
        }
        self.tools_cursor();
        true
    }

    pub(super) fn tools_pointer_left(&mut self) {
        if std::mem::take(&mut self.tools.inside)
            && let Some(panel) = self.tools.panel_mut()
        {
            panel.page_mut().send_input(InputEvent::MouseLeave);
        }
    }

    fn tools_cursor(&mut self) {
        let cursor = self.tools.panel().and_then(|p| p.page().active());
        self.set_cursor(super::cursor_icon(
            cursor.map_or(Default::default(), Tab::cursor),
        ));
    }

    /// A button of the mouse at `p`: whether it is the tools'.
    pub(super) fn tools_button(&mut self, state: ElementState, button: Button, p: Point) -> bool {
        let Some(rect) = self.tools_rect() else {
            return false;
        };
        let button = match button {
            Button::Left => msg::MouseButton::Left,
            Button::Middle => msg::MouseButton::Middle,
            Button::Right => msg::MouseButton::Right,
            _ => return rect.contains(p),
        };
        let (pos, modifiers) = (Point::new(p.x - rect.x, p.y - rect.y), self.modifiers());
        if state == ElementState::Released {
            if std::mem::take(&mut self.tools.dragged) {
                self.save_tools_place();
                return true;
            }
            if !std::mem::take(&mut self.tools.pressed) {
                return false;
            }
            if let Some(panel) = self.tools.panel_mut() {
                let up = InputEvent::MouseUp {
                    pos,
                    button,
                    modifiers,
                };
                panel.page_mut().send_input(up);
            }
            return true;
        }
        if self.tools_edge(p).is_some() {
            self.tools.dragged = button == msg::MouseButton::Left;
            return true;
        }
        if !rect.contains(p) {
            self.tools.focused = false;
            return false;
        }
        self.omnibox.blur();
        self.find_focus = false;
        self.tools.focused = true;
        self.tools.pressed = true;
        self.sync_tools();
        self.sync_focus();
        if let Some(panel) = self.tools.panel_mut() {
            let down = InputEvent::MouseDown {
                pos,
                button,
                modifiers,
            };
            panel.page_mut().send_input(down);
        }
        self.request_redraw();
        true
    }

    /// The wheel over the tools, window CSS px.
    pub(super) fn tools_wheel(&mut self, dx: f32, dy: f32) -> bool {
        let (Some(rect), Some(p)) = (self.tools_rect(), self.pointer) else {
            return false;
        };
        if !rect.contains(p) {
            return false;
        }
        let pos = Point::new(p.x - rect.x, p.y - rect.y);
        if let Some(panel) = self.tools.panel_mut() {
            panel
                .page_mut()
                .send_input(InputEvent::Wheel { pos, dx, dy });
        }
        true
    }

    /// A key is pressed while the tools have them: their page gets it first,
    /// and the browser does what it is a shortcut for if that has no use for
    /// it.
    pub(super) fn tools_press(
        &mut self,
        key: msg::Key,
        modifiers: Modifiers,
        (text, repeat): (Option<&str>, bool),
        physical: Option<PhysicalKey>,
    ) {
        let action = keys::dom_shortcut(&key, modifiers);
        if let Some(action) = action.filter(|a| keys::reserved(*a, self.fullscreen)) {
            self.run_action(action);
            return;
        }
        self.sync_tools();
        let event = msg::KeyEvent {
            key,
            modifiers,
            repeat,
        };
        let Some(page) = self.tools.panel_mut().map(Panel::page_mut) else {
            return;
        };
        let tab = page.active().map(Tab::id);
        page.send_input(InputEvent::KeyDown(event));
        match (action, tab) {
            (Some(action), Some(tab)) => {
                let now = Instant::now();
                self.pending_shortcuts.retain(|p| p.until >= now);
                self.pending_shortcuts.push(PendingShortcut {
                    tab,
                    key: event,
                    action,
                    until: now + PendingShortcut::WAIT,
                });
            }
            _ => {
                for c in keys::text_chars(text, modifiers) {
                    page.send_input(InputEvent::Text(c));
                }
            }
        }
        match physical {
            None => self.tools_release(event),
            Some(p) if !self.tools.keys_down.contains(&p) => {
                if self.tools.keys_down.len() < MAX_KEYS_DOWN {
                    self.tools.keys_down.push(p);
                }
            }
            Some(_) => {}
        }
    }

    fn tools_release(&mut self, event: msg::KeyEvent) {
        if let Some(panel) = self.tools.panel_mut() {
            panel.page_mut().send_input(InputEvent::KeyUp(event));
        }
    }

    /// A key is released: whether it went down in the tools.
    pub(super) fn tools_key_up(&mut self, physical: PhysicalKey, key: Option<msg::Key>) -> bool {
        let Some(i) = self.tools.keys_down.iter().position(|k| *k == physical) else {
            return false;
        };
        self.tools.keys_down.swap_remove(i);
        if let Some(key) = key {
            let modifiers = self.modifiers();
            self.tools_release(msg::KeyEvent {
                key,
                modifiers,
                repeat: false,
            });
        }
        true
    }
}
