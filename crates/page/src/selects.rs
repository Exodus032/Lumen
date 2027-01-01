//! Keyboard and pointer input of `<select>`, following Blink's
//! `SelectType`: arrow keys, paging, type-ahead and the drop-down's popup;
//! list boxes with an anchor and an active end, whose `input`/`change` come
//! when the button is released.

use std::time::{Duration, Instant};

use lumen_common::dom::{ElementState, NodeId};
use lumen_common::geom::Point;
use lumen_common::msg::{EngineEvent, Key, KeyEvent, Modifiers, MouseButton, NamedKey};
use lumen_common::script::{EventTarget, MouseDetail};

use crate::engine::Engine;
use crate::fields::Drag;
use crate::forms;
use crate::input::key_event;
use crate::state::DocState;

/// Type-ahead keys further apart than this start a new search.
const TYPEAHEAD_RESET: Duration = Duration::from_secs(1);
/// Rows PageUp/PageDown skip in a closed drop-down.
const DROPDOWN_PAGE: isize = 3;

/// What input at the selects of a document left behind.
#[derive(Debug, Default)]
pub(crate) struct SelectUi {
    /// Type-ahead: the text so far, and when its last key came.
    typed: Option<(String, Instant)>,
    /// The list box the rest is about.
    select: Option<NodeId>,
    /// Where a range selection starts, and the option it goes to.
    anchor: Option<NodeId>,
    active: Option<NodeId>,
    /// The options selected apart from the range.
    base: Vec<NodeId>,
    /// The range selects (`false`: a Ctrl press on a selected option).
    selecting: bool,
}

impl SelectUi {
    pub fn purge(&mut self, node: NodeId) {
        self.base.retain(|&n| n != node);
        for slot in [&mut self.select, &mut self.anchor, &mut self.active] {
            if *slot == Some(node) {
                *slot = None;
            }
        }
    }

    fn typing(&self) -> bool {
        self.typed
            .as_ref()
            .is_some_and(|(_, at)| at.elapsed() < TYPEAHEAD_RESET)
    }
}

/// The rows of a select (`None`: a group's label), and which can be chosen.
struct Rows {
    options: Vec<Option<NodeId>>,
    enabled: Vec<bool>,
}

impl Rows {
    fn of(st: &DocState, select: NodeId) -> Rows {
        let (items, options) = st.popup_items(select);
        Rows {
            options,
            enabled: items.iter().map(|i| i.enabled).collect(),
        }
    }

    fn len(&self) -> isize {
        self.options.len() as isize
    }

    fn index(&self, option: NodeId) -> Option<isize> {
        self.options
            .iter()
            .position(|&o| o == Some(option))
            .map(|i| i as isize)
    }

    /// The first selectable row at least `skip` rows from `from` going by
    /// `dir`, else the last one on the way (Blink's `NextValidOption`).
    fn next(&self, from: isize, dir: isize, mut skip: isize) -> Option<NodeId> {
        let mut found = None;
        let mut i = from + dir;
        while (0..self.len()).contains(&i) {
            skip -= 1;
            if self.enabled[i as usize] {
                found = self.options[i as usize];
                if skip <= 0 {
                    break;
                }
            }
            i += dir;
        }
        found
    }

    /// A page from `from` in a list box showing `size` rows.
    fn page(&self, from: isize, dir: isize, size: isize) -> Option<NodeId> {
        let edge = if dir > 0 { 0 } else { self.len() - 1 };
        self.next(edge, dir, (size - 1).max(1) + (from - edge).abs())
    }
}

impl DocState {
    fn selected_options(&self, select: NodeId) -> Vec<NodeId> {
        let mut options = forms::options(&self.doc, select);
        options.retain(|&o| forms::is_selected(&self.doc, o));
        options
    }

    /// Make exactly `chosen` selected (dirty); `true` if that changed
    /// something.
    pub(crate) fn select_options(&mut self, select: NodeId, chosen: &[NodeId]) -> bool {
        let before = self.selected_options(select);
        self.doc.control_mut(select).dirty_checked = true;
        for o in forms::options(&self.doc, select) {
            self.doc
                .set_element_state(o, ElementState::CHECKED, chosen.contains(&o));
        }
        self.sync_control(select);
        before != self.selected_options(select)
    }

    /// Select the range from anchor to active end of a list box; options
    /// outside keep their state unless `alone`.
    fn select_range(&mut self, select: NodeId, alone: bool) {
        let rows = Rows::of(self, select);
        let ui = &self.forms.select;
        let at = |n: Option<NodeId>| n.and_then(|n| rows.index(n));
        let (Some(a), Some(b)) = (at(ui.anchor), at(ui.active)) else {
            return;
        };
        let range = a.min(b)..=a.max(b);
        let chosen: Vec<NodeId> = (0..rows.len())
            .filter_map(|i| {
                let option = rows.options[i as usize]?;
                let on = if range.contains(&i) && rows.enabled[i as usize] {
                    ui.selecting
                } else {
                    !alone && ui.base.contains(&option)
                };
                on.then_some(option)
            })
            .collect();
        self.select_options(select, &chosen);
    }

    /// Start a range at `option` of a list box.
    fn anchor_at(&mut self, select: NodeId, option: NodeId, base: Vec<NodeId>, selecting: bool) {
        let ui = &mut self.forms.select;
        ui.select = Some(select);
        ui.anchor = Some(option);
        ui.active = Some(option);
        ui.base = base;
        ui.selecting = selecting;
    }

    /// Row height, visible height and rows of a list box, from its layout.
    fn listbox_rows(&self, select: NodeId) -> Option<(f32, f32, Vec<NodeId>)> {
        let shown = |n: NodeId, name: &str| {
            self.doc
                .element(n)
                .is_some_and(|e| e.is(name) && !e.has_attr("hidden"))
        };
        let list = self.layout.first_fragment_for(select)?;
        let row = list
            .children
            .iter()
            .map(|c| &self.layout.fragments[c.index()])
            .find(|f| {
                f.node
                    .is_some_and(|n| shown(n, "option") || shown(n, "optgroup"))
            })?;
        let mut rows = Vec::new();
        for c in self.doc.children(select) {
            if shown(c, "option") {
                rows.push(c);
            } else if shown(c, "optgroup") {
                rows.push(c);
                rows.extend(self.doc.children(c).filter(|&o| shown(o, "option")));
            }
        }
        Some((row.rect.height, list.content_box().height, rows))
    }

    /// Scroll the list box `select` to `y` (clamped); returns by how much.
    fn set_listbox_scroll(&mut self, select: NodeId, y: f32, range: f32) -> f32 {
        let old = self.doc.control(select).map_or(0.0, |c| c.scroll.y);
        let new = y.clamp(0.0, range.max(0.0));
        if new != old {
            self.doc.control_mut(select).scroll.y = new;
            self.invalidate_control(select);
        }
        new - old
    }

    /// Scroll the list box around `node` by `dy`; returns the rest.
    pub(crate) fn scroll_listbox(&mut self, node: NodeId, dy: f32) -> f32 {
        let select = std::iter::once(node)
            .chain(self.doc.ancestors(node))
            .find(|&n| self.doc.element(n).is_some_and(|e| e.is("select")))
            .filter(|&n| !forms::is_dropdown(&self.doc, n));
        let Some((select, (row, view, rows))) =
            select.and_then(|s| Some((s, self.listbox_rows(s)?)))
        else {
            return dy;
        };
        let y = self.doc.control(select).map_or(0.0, |c| c.scroll.y);
        dy - self.set_listbox_scroll(select, y + dy, rows.len() as f32 * row - view)
    }

    /// Scroll `option`'s list box as little as needed to show it.
    fn reveal_option(&mut self, option: NodeId) {
        let Some(select) = forms::option_select(&self.doc, option) else {
            return;
        };
        if forms::is_dropdown(&self.doc, select) {
            return;
        }
        self.update_style();
        self.flush_layout();
        let Some((row, view, rows)) = self.listbox_rows(select) else {
            return;
        };
        let Some(i) = rows.iter().position(|&r| r == option) else {
            return;
        };
        let top = i as f32 * row;
        let y = self.doc.control(select).map_or(0.0, |c| c.scroll.y);
        let to = if top < y {
            top
        } else if top + row > y + view {
            top + row - view
        } else {
            return;
        };
        self.set_listbox_scroll(select, to, rows.len() as f32 * row - view);
    }

    /// The option of `select` at `pos`.
    fn option_at(&mut self, select: NodeId, pos: Point, scroll: Point) -> Option<NodeId> {
        self.update_style();
        self.flush_layout();
        let node = self.hit_node(pos, scroll)?;
        std::iter::once(node)
            .chain(self.doc.ancestors(node))
            .take_while(|&n| n != select)
            .find(|&n| {
                self.doc.element(n).is_some_and(|e| e.is("option"))
                    && forms::option_select(&self.doc, n) == Some(select)
            })
            .filter(|&n| !forms::is_disabled(&self.doc, n))
    }
}

impl Engine {
    /// Change the selection of a drop-down (or single list box) to `option`.
    pub(crate) fn choose_option(&mut self, select: NodeId, option: NodeId) {
        let Some(state) = self.state() else { return };
        let changed = state.borrow_mut().select_options(select, &[option]);
        if changed {
            self.fire_input_change(select);
        }
    }

    pub(crate) fn open_popup(&mut self, select: NodeId) {
        let Some(state) = self.state() else { return };
        if crate::boxes::is_base_select(&state.borrow().doc, select) {
            return self.open_base_picker(select);
        }
        let popup = state.borrow_mut().open_popup(select);
        if let Some(popup) = popup {
            self.emit(EngineEvent::SelectPopup(Some(popup)));
        }
    }

    /// `EngineCommand::SelectPopupReply`: stale replies (select gone,
    /// options changed) are ignored. `click`: the user picked the item, for
    /// which Chrome fires a `click` without a pointer at the select.
    pub(crate) fn popup_reply(&mut self, index: Option<usize>, click: bool) {
        let Some(state) = self.state() else { return };
        let (select, option) = {
            let mut st = state.borrow_mut();
            let Some(popup) = st.forms.popup.take() else {
                return;
            };
            let Some(index) = index else { return };
            if !st.doc.is_connected(popup.select) || st.popup_items(popup.select).1 != popup.items {
                return;
            }
            match popup.items.get(index) {
                Some(Some(option)) if !forms::is_disabled(&st.doc, *option) => {
                    (popup.select, *option)
                }
                _ => return,
            }
        };
        self.choose_option(select, option);
        if click {
            let corner = state.borrow_mut().border_box(select);
            let detail = MouseDetail {
                pos: corner.map_or(Point::ZERO, |r| Point::new(r.x, r.y)),
                button: MouseButton::Left,
                buttons: 0,
                modifiers: Modifiers::default(),
                related: None,
                click_count: 0,
                movement: Point::default(),
            };
            self.dispatch_mouse(select, "click", true, detail);
        }
    }

    /// Default action of an uncanceled `keydown` at a select.
    pub(crate) fn select_key(&mut self, el: NodeId, key: KeyEvent) -> Option<bool> {
        let state = self.state()?;
        let m = key.modifiers;
        if key.key == Key::Named(NamedKey::Tab) {
            return None;
        }
        let dropdown = forms::is_dropdown(&state.borrow().doc, el);
        if key.key == Key::Named(NamedKey::Enter) {
            if !self.dispatch(EventTarget::Node(el), key_event("keypress", key)) {
                if dropdown {
                    self.open_popup(el);
                } else {
                    self.implicit_submission(el);
                }
            }
            return Some(true);
        }
        if !dropdown {
            return Some(self.listbox_key(el, key));
        }
        if key.key == Key::Named(NamedKey::F(4))
            || (m.alt && matches!(key.key, Key::Named(NamedKey::ArrowDown | NamedKey::ArrowUp)))
        {
            self.open_popup(el);
            return Some(true);
        }
        if m.shift || m.ctrl || m.alt || m.meta {
            return Some(false);
        }
        let target = {
            let st = state.borrow();
            let rows = Rows::of(&st, el);
            let at = st.selected_options(el).first().and_then(|&o| rows.index(o));
            let (after, before) = (at.unwrap_or(-1), at.unwrap_or(rows.len()));
            match key.key {
                Key::Named(NamedKey::ArrowDown | NamedKey::ArrowRight) => rows.next(after, 1, 1),
                Key::Named(NamedKey::ArrowUp | NamedKey::ArrowLeft) => rows.next(before, -1, 1),
                Key::Named(NamedKey::PageDown) => rows.next(after, 1, DROPDOWN_PAGE),
                Key::Named(NamedKey::PageUp) => rows.next(before, -1, DROPDOWN_PAGE),
                Key::Named(NamedKey::Home) => rows.next(-1, 1, 1),
                Key::Named(NamedKey::End) => rows.next(rows.len(), -1, 1),
                // (Characters come with their `keypress`.)
                _ => return Some(false),
            }
        };
        if let Some(target) = target {
            self.choose_option(el, target);
        }
        Some(true)
    }

    fn listbox_key(&mut self, el: NodeId, key: KeyEvent) -> bool {
        let Some(state) = self.state() else {
            return false;
        };
        let m = key.modifiers;
        if m.alt || m.meta {
            return false;
        }
        let changed = {
            let mut st = state.borrow_mut();
            let st = &mut *st;
            let multiple = forms::is_multiple(&st.doc, el);
            let rows = Rows::of(st, el);
            let before = st.selected_options(el);
            let ui = &mut st.forms.select;
            if ui.select != Some(el) {
                (ui.select, ui.anchor, ui.active) = (Some(el), None, None);
            }
            // Script may have changed what a single list box selects.
            let active = ui
                .active
                .filter(|&a| multiple && rows.index(a).is_some())
                .and_then(|a| rows.index(a));
            let after = active
                .or(before.last().and_then(|&o| rows.index(o)))
                .unwrap_or(-1);
            let ahead = active
                .or(before.first().and_then(|&o| rows.index(o)))
                .unwrap_or(rows.len());
            let size = forms::display_size(&st.doc, el) as isize;
            let target = match key.key {
                Key::Character('a' | 'A') if m.ctrl && !m.shift && multiple => {
                    let first = rows.next(-1, 1, 1);
                    if let Some(first) = first {
                        st.anchor_at(el, first, Vec::new(), true);
                        let last = rows.next(rows.len(), -1, 1);
                        st.forms.select.active = last;
                        st.select_range(el, false);
                        if let Some(last) = last {
                            st.reveal_option(last);
                        }
                    }
                    None
                }
                Key::Character(' ') if m.ctrl && multiple => {
                    if let Some(option) = active.and_then(|a| rows.options[a as usize]) {
                        let mut base = before.clone();
                        base.retain(|&o| o != option);
                        let on = !before.contains(&option);
                        st.anchor_at(el, option, base, on);
                        st.select_range(el, false);
                    }
                    None
                }
                Key::Named(NamedKey::ArrowDown) => rows.next(after, 1, 1),
                Key::Named(NamedKey::ArrowUp) => rows.next(ahead, -1, 1),
                Key::Named(NamedKey::PageDown) => rows.page(after.max(0), 1, size),
                Key::Named(NamedKey::PageUp) => rows.page(ahead.min(rows.len() - 1), -1, size),
                Key::Named(NamedKey::Home) => rows.next(-1, 1, 1),
                Key::Named(NamedKey::End) => rows.next(rows.len(), -1, 1),
                _ => return false,
            };
            if let Some(target) = target {
                let extend = multiple && m.shift && st.forms.select.anchor.is_some();
                if multiple && m.ctrl && !m.shift {
                    // The place moves, the selection stays.
                    st.forms.select.active = Some(target);
                } else {
                    if extend {
                        st.forms.select.active = Some(target);
                        st.forms.select.selecting = true;
                    } else {
                        st.anchor_at(el, target, Vec::new(), true);
                    }
                    st.select_range(el, !extend);
                }
                st.reveal_option(target);
            }
            before != st.selected_options(el)
        };
        if changed {
            self.fire_input_change(el);
        }
        true
    }

    /// A typed character at a select, after its `keypress`: Space opens a
    /// drop-down, others look for the option starting with what was typed
    /// (one letter again and again goes through the options it starts).
    pub(crate) fn select_char(&mut self, el: NodeId, ch: char) {
        let Some(state) = self.state() else { return };
        let target = {
            let mut st = state.borrow_mut();
            let typing = st.forms.select.typing();
            if ch == ' ' && !typing {
                let dropdown = forms::is_dropdown(&st.doc, el);
                drop(st);
                if dropdown {
                    self.open_popup(el);
                }
                return;
            }
            let mut typed = match st.forms.select.typed.take() {
                Some((typed, _)) if typing => typed,
                _ => String::new(),
            };
            typed.extend(ch.to_lowercase());
            let first = typed.chars().next().unwrap_or(ch);
            let cycling = typed.chars().all(|c| c == first);
            let needle = if cycling {
                first.to_string()
            } else {
                typed.clone()
            };
            st.forms.select.typed = Some((typed, Instant::now()));
            let options = forms::options(&st.doc, el);
            let selected = options.iter().position(|&o| forms::is_selected(&st.doc, o));
            let start = selected.unwrap_or(0) + usize::from(cycling);
            (0..options.len())
                .map(|i| options[(start + i) % options.len()])
                .find(|&o| {
                    !forms::is_disabled(&st.doc, o)
                        && forms::option_label(&st.doc, o)
                            .trim_start()
                            .to_lowercase()
                            .starts_with(&needle)
                })
        };
        if let Some(option) = target {
            let mut st = state.borrow_mut();
            st.anchor_at(el, option, Vec::new(), true);
            st.reveal_option(option);
            drop(st);
            self.choose_option(el, option);
        }
    }

    /// A press on `option` of the list box `select`. Its events wait for
    /// the release.
    pub(crate) fn listbox_press(&mut self, select: NodeId, option: NodeId, modifiers: Modifiers) {
        let Some(state) = self.state() else { return };
        let mut st = state.borrow_mut();
        if forms::is_disabled(&st.doc, option) {
            return;
        }
        let before = st.selected_options(select);
        let multiple = forms::is_multiple(&st.doc, select);
        let ui = &mut st.forms.select;
        if ui.select != Some(select) {
            (ui.anchor, ui.active) = (None, None);
        }
        if multiple && modifiers.shift {
            ui.select = Some(select);
            ui.anchor = ui.anchor.or(before.first().copied()).or(Some(option));
            ui.active = Some(option);
            ui.selecting = true;
            st.select_range(select, true);
        } else if multiple && (modifiers.ctrl || modifiers.meta) {
            let mut base = before.clone();
            base.retain(|&o| o != option);
            let on = !before.contains(&option);
            st.anchor_at(select, option, base, on);
            st.select_range(select, false);
        } else {
            st.anchor_at(select, option, Vec::new(), true);
            st.select_range(select, true);
        }
        st.forms.drag = Some(Drag::ListBox { select, before });
    }

    /// The pointer moved with a press on the list box `select` held.
    pub(crate) fn listbox_drag(&mut self, select: NodeId, pos: Point) {
        let Some(state) = self.state() else { return };
        let mut st = state.borrow_mut();
        let Some(option) = st.option_at(select, pos, self.scroll) else {
            return;
        };
        if st.forms.select.active == Some(option) {
            return;
        }
        st.forms.select.active = Some(option);
        let multiple = forms::is_multiple(&st.doc, select);
        if !multiple {
            st.forms.select.anchor = Some(option);
        }
        st.select_range(select, !multiple);
    }

    /// The press on the list box `select` was released.
    pub(crate) fn listbox_release(&mut self, select: NodeId, before: &[NodeId]) {
        let Some(state) = self.state() else { return };
        let changed = state.borrow().selected_options(select) != before;
        if changed {
            self.fire_input_change(select);
        }
    }
}
