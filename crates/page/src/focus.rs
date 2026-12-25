//! Sequential focus navigation (Tab) as Chrome does it: positive `tabindex`
//! first, then flat-tree order with
//! - scroll containers without a focusable descendant as stops of their own,
//! - one stop per radio group,
//! - an open popover's content right after the button that opened it,
//! - nothing outside an open modal dialog,
//! - child frames entered and left at their edges.

use std::ops::Range;

use lumen_common::dom::{Document, ElementState, NodeId};
use lumen_common::forms::InputType;
use lumen_common::msg::{EngineCommand, EngineEvent, Key, KeyEvent, NamedKey};
use lumen_common::script::{DomEvent, EventTarget};
use lumen_common::style::{Display, FlexDirection, Overflow, Visibility};

use crate::engine::Engine;
use crate::forms::{self, Kind};
use crate::input::{flat_children, is_focusable, tab_index};
use crate::state::DocState;

impl DocState {
    /// The user can scroll `node` (and it has somewhere to scroll to).
    /// Layout must be up to date.
    pub(crate) fn is_scroller(&self, node: NodeId) -> bool {
        if !self.layout.scroll_overflow.contains_key(&node) {
            return false;
        }
        let user = |o| matches!(o, Overflow::Auto | Overflow::Scroll);
        self.styles.get(node).is_some_and(|s| {
            self.layout.scroll_range(node).is_some_and(|range| {
                (user(s.overflow_x) && range.x > 0.0) || (user(s.overflow_y) && range.y > 0.0)
            })
        })
    }
}

/// The children of `node` in the order `reading-flow` and `reading-order`
/// give them.
fn reading_flow(st: &DocState, node: NodeId, mut children: Vec<NodeId>) -> Vec<NodeId> {
    let Some(style) = st.styles.get(node) else {
        return children;
    };
    let Some(flow) = style.property_text("reading-flow") else {
        return children;
    };
    let of = |n: NodeId| st.styles.get(n);
    let order = |n: NodeId| of(n).map_or(0, |s| s.order);
    let place = |n: NodeId| {
        let at = st.layout.fragments.iter().find(|f| f.node == Some(n));
        // (Whole pixels: rows of one line up to rounding.)
        at.map_or((0, 0), |f| {
            (f.rect.y.round() as i64, f.rect.x.round() as i64)
        })
    };
    let flex = matches!(style.display, Display::Flex | Display::InlineFlex);
    let grid = matches!(style.display, Display::Grid | Display::InlineGrid);
    match &**flow {
        "normal" => return children,
        "flex-visual" if flex => {
            children.sort_by_key(|&n| order(n));
            if matches!(
                style.flex_direction,
                FlexDirection::RowReverse | FlexDirection::ColumnReverse
            ) {
                children.reverse();
            }
        }
        "flex-flow" if flex => children.sort_by_key(|&n| order(n)),
        "grid-order" if grid => children.sort_by_key(|&n| order(n)),
        "grid-rows" if grid => children.sort_by_cached_key(|&n| place(n)),
        "grid-columns" if grid => children.sort_by_cached_key(|&n| {
            let (y, x) = place(n);
            (x, y)
        }),
        _ => {}
    }
    children.sort_by_key(|&n| {
        let text = of(n).and_then(|s| s.property_text("reading-order"));
        text.and_then(|t| t.parse::<i32>().ok()).unwrap_or(0)
    });
    children
}

/// Outside the open modal dialog, so inert.
pub(crate) fn behind_modal(doc: &Document, node: NodeId) -> bool {
    doc.modal().is_some_and(|dialog| {
        !std::iter::successors(Some(node), |&n| doc.flat_parent(n)).any(|n| n == dialog)
    })
}

/// Which radio buttons are stops: the checked one of a group, or all of one
/// without; none in the group focus is in already.
struct Radios {
    focused: Option<NodeId>,
    /// Groups seen, and whether one of their buttons is checked.
    groups: Vec<(Vec<NodeId>, bool)>,
}

impl Radios {
    fn is_stop(&mut self, doc: &Document, node: NodeId) -> bool {
        if self.focused == Some(node)
            || forms::kind(doc, node) != Some(Kind::Input(InputType::Radio))
        {
            return true;
        }
        let i = match self.groups.iter().position(|(g, _)| g.contains(&node)) {
            Some(i) => i,
            None => {
                let group = forms::radio_group(doc, node);
                let checked = group.iter().any(|&r| forms::is_checked(doc, r));
                self.groups.push((group, checked));
                self.groups.len() - 1
            }
        };
        let (group, checked) = &self.groups[i];
        if self.focused.is_some_and(|f| group.contains(&f)) {
            return false;
        }
        !checked || forms::is_checked(doc, node)
    }
}

/// A step of the walk over the flat tree.
enum Step {
    /// `true`: a popover's content after its invoker.
    Visit(NodeId, bool),
    /// The end of a scroll container visited when the order was this long;
    /// `true`: the starting point came before it.
    Leave(NodeId, usize, bool),
}

/// The stops of Tab in order, and `start`'s place among them (its index as
/// a range; empty where it would be among the elements without a positive
/// `tabindex` when it is no stop itself). Style and layout must be up to
/// date.
pub(crate) fn tab_order(
    st: &DocState,
    start: Option<NodeId>,
) -> (Vec<NodeId>, Option<Range<usize>>) {
    let doc = &st.doc;
    // Open popovers that a button opened.
    let hosted: Vec<(NodeId, NodeId)> = doc
        .top_layer()
        .iter()
        .filter(|e| {
            doc.element_state(e.node)
                .contains(ElementState::POPOVER_OPEN)
        })
        .filter_map(|e| Some((e.node, e.invoker.filter(|&i| doc.is_connected(i))?)))
        .collect();
    let mut radios = Radios {
        focused: doc.focused(),
        groups: Vec::new(),
    };
    let mut order: Vec<(i32, NodeId)> = Vec::new();
    let mut before = None;
    let visit = |nodes: Vec<NodeId>| nodes.into_iter().rev().map(|n| Step::Visit(n, false));
    // (Not recursive: the depth of the tree is the page's choice.)
    let mut stack: Vec<Step> = match doc.modal() {
        Some(dialog) => vec![Step::Visit(dialog, false)],
        None => visit(flat_children(doc, NodeId::ROOT)).collect(),
    };
    while let Some(step) = stack.pop() {
        let node = match step {
            Step::Visit(node, true) => node,
            Step::Visit(node, false) if hosted.iter().any(|h| h.0 == node) => continue,
            Step::Visit(node, false) => node,
            Step::Leave(scroller, at, before_it) => {
                if order.len() == at {
                    order.push((i32::MAX, scroller));
                    if !before_it && let Some(b) = &mut before {
                        *b += 1;
                    }
                }
                continue;
            }
        };
        if Some(node) == start {
            before = Some(order.len());
        }
        if let Some(el) = doc.element(node)
            && let Some(style) = st.styles.get(node)
            && !style.inert
            && style.is_displayed()
            && style.visibility == Visibility::Visible
        {
            if is_focusable(el) || el.is_frame() {
                let index = el.attr("tabindex").and_then(tab_index).unwrap_or(0);
                if index >= 0 && radios.is_stop(doc, node) {
                    order.push((if index > 0 { index } else { i32::MAX }, node));
                }
            } else if forms::kind(doc, node).is_none() && st.is_scroller(node) {
                stack.push(Step::Leave(node, order.len(), before.is_some()));
            }
        }
        stack.extend(
            hosted
                .iter()
                .filter(|h| h.1 == node)
                .map(|h| Step::Visit(h.0, true)),
        );
        stack.extend(visit(reading_flow(st, node, flat_children(doc, node))));
    }
    let gap = before.map(|n| {
        // Those with a positive index all come first.
        let positive = order[n..].iter().filter(|(i, _)| *i != i32::MAX).count();
        n + positive
    });
    order.sort_by_key(|&(index, _)| index);
    let order: Vec<NodeId> = order.into_iter().map(|(_, id)| id).collect();
    let at = match order.iter().position(|&n| Some(n) == start) {
        Some(i) => Some(i..i + 1),
        None => gap.map(|i| i..i),
    };
    (order, at)
}

impl Engine {
    /// Sequential focus navigation from the focused element, or from where
    /// focus last was ([`Document::focus_start`]). Returns `false` when it
    /// ran off either end (focus is cleared; the shell may move focus to
    /// its chrome).
    pub(crate) fn focus_step(&mut self, forward: bool) -> bool {
        if self.media_focus_step(forward) {
            return true;
        }
        let Some(state) = self.state() else {
            return false;
        };
        let next = {
            let mut st = state.borrow_mut();
            st.update_style();
            st.flush_layout();
            let start = st.doc.focused().or(st.doc.focus_start);
            let (order, at) = tab_order(&st, start);
            // (A frame without a document of its own is no stop.)
            let stop = |n: &NodeId| {
                !st.doc.element(*n).is_some_and(|e| e.is_frame()) || self.has_child_engine(*n)
            };
            let (before, after) = match at {
                Some(at) => (&order[..at.start], &order[at.end..]),
                None => (&order[..], &order[..]),
            };
            if forward {
                after.iter().copied().find(stop)
            } else {
                before.iter().rev().copied().find(stop)
            }
        };
        if let Some(frame) = next.filter(|&n| self.has_child_engine(n)) {
            self.scroll_to_focus(frame);
            self.enter_frame(frame);
            self.send_to_frame(frame, EngineCommand::FocusEdge { forward });
            return true;
        }
        self.move_focus(next, true);
        self.date_focus_entered(next, forward);
        match next {
            Some(next) => {
                self.media_focus_entered(next, forward);
                self.scroll_to_focus(next);
            }
            // Coming back from the shell starts at the page's edge.
            None => state.borrow_mut().doc.focus_start = None,
        }
        next.is_some()
    }

    /// `EngineCommand::FocusEdge`: Tab came into this frame. A document
    /// without a stop keeps the focus until the next Tab.
    pub(crate) fn focus_edge(&mut self, forward: bool) {
        let Some(state) = self.state() else { return };
        state.borrow_mut().doc.focus_start = None;
        self.move_focus(None, true);
        self.focus_step(forward);
    }

    /// The keyboard focus goes into the frame `element`, which becomes this
    /// document's focused element. As in Chrome, neither sees `focus`: this
    /// window gets `blur`, the frame's `focus`.
    pub(crate) fn enter_frame(&mut self, element: NodeId) {
        if self.focus_frame == Some(element) {
            return;
        }
        self.leave_frame();
        self.move_focus(Some(element), false);
        self.focus_frame = Some(element);
        if self.focused {
            self.dispatch(EventTarget::Window, DomEvent::simple("blur", false, false));
            self.send_to_frame(element, EngineCommand::SetFocus(true));
        }
    }

    /// The keyboard focus comes back from a child frame.
    pub(crate) fn leave_frame(&mut self) {
        let Some(element) = self.focus_frame.take() else {
            return;
        };
        if self.focused {
            self.send_to_frame(element, EngineCommand::SetFocus(false));
            self.run_frame(element);
            self.dispatch(EventTarget::Window, DomEvent::simple("focus", false, false));
        }
    }

    /// A key the focused frame did not use: Tab continues after the frame,
    /// others go to the shell.
    pub(crate) fn frame_key_unhandled(&mut self, key: KeyEvent) {
        let m = key.modifiers;
        if key.key == Key::Named(NamedKey::Tab) && !(m.ctrl || m.alt || m.meta) {
            self.leave_frame();
            if self.focus_step(!m.shift) {
                return;
            }
        }
        self.emit(EngineEvent::KeyUnhandled(key));
    }
}
