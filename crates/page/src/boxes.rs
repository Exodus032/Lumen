//! Pseudo-elements that are nodes of their own ([`Document::generate`]) and
//! come and go with the styles of their elements: `::details-content`,
//! `::scroll-button()`, `::scroll-marker`, `::scroll-marker-group`, and the
//! parts of a `<select>` with `appearance: base-select`.

use lumen_common::dom::{Document, ElementState, NodeId};
use lumen_common::geom::Point;
use lumen_common::msg::{EngineEvent, Key, KeyEvent, NamedKey};
use lumen_common::script::ScrollAlignment;
use lumen_common::style::BoxKinds;

use crate::engine::Engine;
use crate::forms;
use crate::state::DocState;

const DETAILS: &str = "::details-content";
const BUTTON: &str = "::scroll-button";
const MARKER: &str = "::scroll-marker";
const GROUP: &str = "::scroll-marker-group";
const PICKER: &str = "::picker";
const ICON: &str = "::picker-icon";
const CHECK: &str = "::checkmark";
/// The text of the chosen option, where the page has no `<button>`.
const LABEL: &str = "::-select-label";
const GROUP_LABEL: &str = "::-optgroup-label";

/// Every kind in the order of its boxes: the node's name and its argument.
const KINDS: [(BoxKinds, &str, Option<&str>); 13] = [
    (BoxKinds::GROUP_BEFORE, GROUP, None),
    (BoxKinds::BUTTON_UP, BUTTON, Some("up")),
    (BoxKinds::BUTTON_LEFT, BUTTON, Some("left")),
    (BoxKinds::BUTTON_RIGHT, BUTTON, Some("right")),
    (BoxKinds::BUTTON_DOWN, BUTTON, Some("down")),
    (BoxKinds::GROUP_AFTER, GROUP, None),
    (BoxKinds::MARKER, MARKER, None),
    (BoxKinds::DETAILS, DETAILS, None),
    (BoxKinds::LABEL, LABEL, None),
    (BoxKinds::ICON, ICON, None),
    (BoxKinds::PICKER, PICKER, Some("select")),
    (BoxKinds::CHECK, CHECK, None),
    (BoxKinds::GROUP_LABEL, GROUP_LABEL, None),
];

/// A `<select>` drawn by the page.
pub(crate) fn is_base_select(doc: &Document, select: NodeId) -> bool {
    doc.element(select)
        .is_some_and(|e| e.is("select") && e.state.contains(ElementState::WRAPPED))
}

/// `node` is `::picker(select)` of an open select, or in it: that select.
fn picker_around(doc: &Document, node: NodeId) -> Option<NodeId> {
    let select = std::iter::successors(Some(node), |&n| doc.node(n).parent())
        .find(|&n| doc.element(n).is_some_and(|e| e.is("select")))?;
    let inside = std::iter::successors(Some(node), |&n| doc.flat_parent(n))
        .take_while(|&n| n != select)
        .any(|n| doc.element(n).is_some_and(|e| e.name == PICKER));
    inside.then_some(select)
}

impl DocState {
    /// Create and remove the boxes the styles just computed ask for;
    /// whether anything changed.
    pub(crate) fn fit_boxes(&mut self) -> bool {
        let wanted = self.styles.take_boxes();
        let mut changed = false;
        for (node, mut kinds) in wanted {
            if !self.doc.is_connected(node) {
                continue;
            }
            if kinds.contains(BoxKinds::LABEL) && self.doc.wrapped_lead(node).is_some() {
                kinds.remove(BoxKinds::LABEL);
            }
            let before: Vec<NodeId> = self.doc.generated(node).to_vec();
            let is = |doc: &Document, n: NodeId, name: &str, arg: Option<&str>| {
                doc.element(n)
                    .is_some_and(|e| e.name == name && (name == GROUP || e.attr("name") == arg))
            };
            let known = |doc: &Document, n: NodeId| {
                let e = doc.element(n);
                e.is_some_and(|e| KINDS.iter().any(|k| k.1 == e.name))
            };
            let mut keep = Vec::new();
            for (kind, name, arg) in KINDS {
                if !kinds.contains(kind) {
                    continue;
                }
                let old = before
                    .iter()
                    .copied()
                    .find(|&n| is(&self.doc, n, name, arg));
                let new = old.unwrap_or_else(|| {
                    changed = true;
                    let id = self.doc.generate(node, name);
                    if let Some(arg) = arg {
                        self.doc.set_attribute(id, "name", arg);
                    }
                    id
                });
                if name == GROUP {
                    let place = if kind == BoxKinds::GROUP_BEFORE {
                        "before"
                    } else {
                        "after"
                    };
                    if self.doc.element(new).and_then(|e| e.attr("place")) != Some(place) {
                        self.doc.set_attribute(new, "place", place);
                        changed = true;
                    }
                }
                keep.push(new);
            }
            for n in before {
                if known(&self.doc, n) && !keep.contains(&n) {
                    self.doc.remove_generated(n);
                    changed = true;
                }
            }
            let wraps = kinds.contains(BoxKinds::DETAILS) || kinds.contains(BoxKinds::PICKER);
            if self.doc.element_state(node).contains(ElementState::WRAPPED) != wraps {
                self.doc
                    .set_element_state(node, ElementState::WRAPPED, wraps);
                changed = true;
            }
            if kinds.contains(BoxKinds::PICKER) {
                self.fit_select(node);
            }
            if kinds.contains(BoxKinds::GROUP_LABEL) {
                let text = self.doc.element(node).and_then(|e| e.attr("label"));
                let text = text.unwrap_or_default().trim().to_owned();
                self.set_box_text(node, GROUP_LABEL, text);
            }
            let scrolls = keep.iter().any(|&n| {
                let e = self.doc.element(n);
                e.is_some_and(|e| matches!(e.name.as_str(), BUTTON | GROUP))
            });
            self.scroll_boxes.retain(|&n| n != node);
            if scrolls {
                self.scroll_boxes.push(node);
            }
        }
        if changed {
            self.invalidate_layout();
        }
        changed
    }

    fn set_box_text(&mut self, owner: NodeId, name: &str, text: String) {
        let node = self.doc.find_generated(owner, name);
        let Some(node) = node else { return };
        if self.doc.element(node).and_then(|e| e.attr("text")) != Some(&text) {
            self.doc.set_attribute(node, "text", text);
            self.invalidate_layout();
        }
    }

    /// The chosen option as the base select `select` shows it: its text, or
    /// a copy of its content in `<selectedcontent>`.
    pub(crate) fn fit_select(&mut self, select: NodeId) {
        let option = forms::options(&self.doc, select)
            .into_iter()
            .find(|&o| forms::is_selected(&self.doc, o));
        let label = option.map(|o| forms::option_label(&self.doc, o));
        self.set_box_text(select, LABEL, label.unwrap_or_default());
        let Some(button) = self.doc.wrapped_lead(select) else {
            return;
        };
        let shown: Vec<NodeId> = self
            .doc
            .descendants(button)
            .filter(|&n| self.doc.element(n).is_some_and(|e| e.is("selectedcontent")))
            .collect();
        for content in shown {
            let from: Vec<NodeId> = option.map_or(Vec::new(), |o| self.doc.children(o).collect());
            let old: Vec<NodeId> = self.doc.children(content).collect();
            let same = from.len() == old.len()
                && (from.iter().zip(&old)).all(|(&a, &b)| self.doc.same_tree(a, b));
            if same {
                continue;
            }
            self.doc.remove_children(content);
            for n in from {
                let copy = self.doc.clone_node(n, true);
                self.doc.append_child(content, copy);
            }
        }
    }

    /// Show or hide the picker of the base select `select`.
    pub(crate) fn set_base_picker(&mut self, select: NodeId, open: bool) {
        let Some(picker) = self.doc.find_generated(select, "::picker(select)") else {
            return;
        };
        self.doc
            .set_element_state(select, ElementState::PICKER_OPEN, open);
        self.doc
            .set_top_layer(picker, ElementState::NONE, open, Some(select));
        self.forms.base_picker = open.then_some(select);
        self.invalidate_layout();
    }

    /// Which scroll buttons have somewhere to go, and the marker of the
    /// area each scroller shows. Whether something changed.
    pub(crate) fn update_scroll_boxes(&mut self) -> bool {
        let mut changed = false;
        for owner in self.scroll_boxes.clone() {
            if !self.doc.is_connected(owner) {
                self.scroll_boxes.retain(|&n| n != owner);
                continue;
            }
            let scroller = (self.doc.document_element() != Some(owner)).then_some(owner);
            let Some((_, now, range)) = self.scrollport(scroller) else {
                continue;
            };
            for n in self.doc.generated(owner).to_vec() {
                let Some(e) = self.doc.element(n).filter(|e| e.name == BUTTON) else {
                    continue;
                };
                let off = match e.attr("name") {
                    Some("up") => now.y <= 0.5,
                    Some("down") => now.y >= range.y - 0.5,
                    Some("left") => now.x <= 0.5,
                    _ => now.x >= range.x - 0.5,
                };
                if e.state.contains(ElementState::DISABLED) != off {
                    self.doc.set_element_state(n, ElementState::DISABLED, off);
                    changed = true;
                }
            }
            let markers = self.doc.scroll_markers(owner);
            if markers.is_empty() {
                continue;
            }
            let current = self.current_marker(scroller, &markers, now, range);
            for m in markers {
                let on = Some(m) == current;
                if self
                    .doc
                    .element_state(m)
                    .contains(ElementState::TARGET_CURRENT)
                    != on
                {
                    self.doc
                        .set_element_state(m, ElementState::TARGET_CURRENT, on);
                    changed = true;
                }
            }
        }
        changed
    }

    /// The marker of the last area whose start was scrolled to (css-overflow
    /// 5, "calculate the active scroll marker"); at the end of the range, the
    /// areas that cannot come to the start share what is left of it.
    fn current_marker(
        &self,
        scroller: Option<NodeId>,
        markers: &[NodeId],
        now: Point,
        range: Point,
    ) -> Option<NodeId> {
        let vertical = range.y >= range.x;
        let along = |p: Point| if vertical { p.y } else { p.x };
        let (at, end) = (along(now), along(range));
        let (port, ..) = self.scrollport(scroller)?;
        let view = if vertical { port.height } else { port.width };
        let places: Vec<(NodeId, f32)> = markers
            .iter()
            .filter_map(|&m| {
                let target = self.doc.node(m).parent()?;
                let f = self
                    .layout
                    .fragments
                    .iter()
                    .find(|f| f.node == Some(target))?;
                Some((m, along(Point::new(f.rect.x - port.x, f.rect.y - port.y))))
            })
            .collect();
        // Where areas start that the scroller cannot align.
        let last = places.iter().map(|p| p.1).fold(0.0, f32::max);
        let from = (end - view / 2.0).max(0.0);
        let place = |v: f32| {
            if last > end && v > from {
                from + (v - from) * (end - from) / (last - from)
            } else {
                v
            }
        };
        let mut best: Option<(NodeId, f32)> = None;
        for (m, v) in places {
            let v = place(v);
            let passed = v <= at + 1.0;
            if passed && best.is_none_or(|b| v >= b.1) || best.is_none() {
                best = Some((m, v));
            }
        }
        best.map(|b| b.0)
    }
}

impl Engine {
    /// A click on pseudo-element node `target` of the page's.
    pub(crate) fn box_click(&mut self, target: NodeId) {
        let Some(state) = self.state() else { return };
        let (name, argument, owner) = {
            let st = state.borrow();
            let hit = std::iter::successors(Some(target), |&n| st.doc.flat_parent(n))
                .find(|&n| st.doc.is_generated(n));
            let Some(n) = hit else { return };
            let Some(e) = st.doc.element(n) else { return };
            if e.state.contains(ElementState::DISABLED) {
                return;
            }
            (
                e.name.clone(),
                e.attr("name").unwrap_or_default().to_owned(),
                st.doc.originating_element(n),
            )
        };
        match name.as_str() {
            BUTTON => {
                let root = state.borrow().doc.document_element() == Some(owner);
                let scroller = (!root).then_some(owner);
                let to = {
                    let mut st = state.borrow_mut();
                    let Some((port, now, _)) = st.scrollport(scroller) else {
                        return;
                    };
                    // As a page of the keyboard's.
                    let page = |v: f32| (v * 0.875).floor().max(1.0);
                    let by = match argument.as_str() {
                        "up" => Point::new(0.0, -page(port.height)),
                        "down" => Point::new(0.0, page(port.height)),
                        "left" => Point::new(-page(port.width), 0.0),
                        _ => Point::new(page(port.width), 0.0),
                    };
                    let to = Point::new(now.x + by.x, now.y + by.y);
                    st.snap_target(scroller, to).unwrap_or(to)
                };
                match scroller {
                    Some(n) => {
                        state.borrow_mut().set_scroll_offset(n, to);
                    }
                    None => self.emit(EngineEvent::ScrollTo(to)),
                }
            }
            MARKER => {
                let to = state.borrow_mut().scroll_into_view_all(
                    owner,
                    ScrollAlignment::Start,
                    ScrollAlignment::Start,
                );
                if let Some(to) = to
                    && to != self.scroll
                {
                    self.emit(EngineEvent::ScrollTo(to));
                }
            }
            _ => {}
        }
    }

    /// Open the page-drawn picker of `select`; the chosen option has the
    /// focus.
    pub(crate) fn open_base_picker(&mut self, select: NodeId) {
        let Some(state) = self.state() else { return };
        let option = {
            let mut st = state.borrow_mut();
            st.set_base_picker(select, true);
            st.update_style();
            let options = forms::options(&st.doc, select);
            let chosen = options
                .iter()
                .copied()
                .find(|&o| forms::is_selected(&st.doc, o));
            chosen.or_else(|| {
                let on = |&o: &NodeId| !forms::is_disabled(&st.doc, o);
                options.iter().copied().find(on)
            })
        };
        if option.is_some() {
            self.move_focus(option, true);
        }
    }

    pub(crate) fn close_base_picker(&mut self, refocus: bool) {
        let Some(state) = self.state() else { return };
        let Some(select) = state.borrow().forms.base_picker else {
            return;
        };
        state.borrow_mut().set_base_picker(select, false);
        if refocus {
            self.move_focus(Some(select), true);
        }
    }

    /// A press at `target`: an open picker it is not in closes. `true`: it
    /// was on the select itself and is done with.
    pub(crate) fn base_picker_press(&mut self, target: NodeId) -> bool {
        let Some(state) = self.state() else {
            return false;
        };
        let Some(select) = state.borrow().forms.base_picker else {
            return false;
        };
        if picker_around(&state.borrow().doc, target) == Some(select) {
            return false;
        }
        let on_it = {
            let st = state.borrow();
            std::iter::successors(Some(target), |&n| st.doc.node(n).parent()).any(|n| n == select)
        };
        self.close_base_picker(on_it);
        on_it
    }

    /// A click in the open picker chooses the option under it.
    pub(crate) fn base_picker_click(&mut self, target: NodeId) {
        let Some(state) = self.state() else { return };
        let found = {
            let st = state.borrow();
            let Some(select) = st.forms.base_picker else {
                return;
            };
            std::iter::successors(Some(target), |&n| st.doc.node(n).parent())
                .take_while(|&n| n != select)
                .find(|&n| st.doc.element(n).is_some_and(|e| e.is("option")))
                .filter(|&o| !forms::is_disabled(&st.doc, o))
                .map(|o| (select, o))
        };
        if let Some((select, option)) = found {
            self.close_base_picker(true);
            self.choose_option(select, option);
            state.borrow_mut().fit_select(select);
        }
    }

    /// Keys while a page-drawn picker is open.
    pub(crate) fn base_picker_key(&mut self, key: KeyEvent) -> bool {
        let Some(state) = self.state() else {
            return false;
        };
        let Some(select) = state.borrow().forms.base_picker else {
            return false;
        };
        let focused = state.borrow().doc.focused();
        let step = match key.key {
            Key::Named(NamedKey::Escape) => {
                self.close_base_picker(true);
                return true;
            }
            Key::Named(NamedKey::Tab) => {
                self.close_base_picker(true);
                return false;
            }
            Key::Named(NamedKey::Enter) | Key::Character(' ') => {
                if let Some(option) = focused {
                    self.base_picker_click(option);
                }
                return true;
            }
            Key::Named(NamedKey::ArrowDown) => 1,
            Key::Named(NamedKey::ArrowUp) => -1,
            Key::Named(NamedKey::Home) => isize::MIN,
            Key::Named(NamedKey::End) => isize::MAX,
            _ => return false,
        };
        let next = {
            let st = state.borrow();
            let on = |&o: &NodeId| !forms::is_disabled(&st.doc, o);
            let options: Vec<NodeId> = forms::options(&st.doc, select)
                .into_iter()
                .filter(on)
                .collect();
            let last = options.len() as isize - 1;
            let at = options.iter().position(|&o| Some(o) == focused);
            let at = match step {
                isize::MIN => 0,
                isize::MAX => last,
                by => (at.map_or(0, |a| a as isize) + by).clamp(0, last.max(0)),
            };
            options.get(at.max(0) as usize).copied()
        };
        if let Some(option) = next {
            self.move_focus(Some(option), true);
            self.scroll_into_view(option);
        }
        true
    }
}
