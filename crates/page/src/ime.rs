//! IME composition in the focused text control or editing host, in
//! Chrome's event order (checked against `Input.imeSetComposition` /
//! `Input.insertText`):
//!
//! * first update: `compositionstart` (data: the selected text it replaces);
//! * every update: the composition range is selected, `compositionupdate`
//!   (data: the new text), `beforeinput` (`insertCompositionText`, not
//!   cancelable, `isComposing`), the text replaces the range, the caret goes
//!   to the IME cursor, `input` (`data` `null` when the text is empty);
//! * commit/cancel: one last update with the committed text (`""` for a
//!   cancel), then `compositionend` (data: the committed text);
//! * focus leaving the field ends it with `compositionend` (data: the text
//!   as it stands), before `change`/`blur`.
//!
//! The composition text is underlined through the highlight spans. A text
//! control's value changes are recorded as one undo step when the
//! composition ends. Editing hosts apply the text through the realm's
//! editing commands (`insertCompositionText`), which fire `beforeinput`/
//! `input` themselves.

use std::collections::HashMap;
use std::ops::Range;

use lumen_common::dom::NodeId;
use lumen_common::forms::TextSelection;
use lumen_common::layout::HighlightSpan;
use lumen_common::script::{EventDetail, InputKind};
use lumen_common::style::Color;

use crate::controls::{insertion, max_length, prepare_insert};
use crate::editing;
use crate::engine::Engine;
use crate::forms;
use crate::selection::{Boundary, PageSelection};
use crate::state::DocState;

/// An IME composition in progress: `compositionstart` fired, no
/// `compositionend` yet.
#[derive(Clone, Debug)]
pub(crate) struct Composition {
    /// The text control or editing host composing.
    element: NodeId,
    /// The composition text now in the field.
    text: String,
    /// Where the text is; `None` before the first update in an editing
    /// host (the selection is then the range to replace).
    place: Option<Place>,
    /// Text control: the text the composition replaced and the selection
    /// before it (for the undo step at the end).
    replaced: String,
    before: TextSelection,
}

/// Where a composition's text is.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Place {
    /// Byte range of a text control's value.
    Value { start: usize, end: usize },
    /// UTF-16 range of a text node in an editing host.
    Text { node: NodeId, start: u32, end: u32 },
}

impl DocState {
    /// The element an IME composes in: the focused editable text control
    /// (`true`) or editing host (`false`).
    fn ime_target(&self) -> Option<(NodeId, bool)> {
        let f = self.doc.focused()?;
        if forms::is_text_control(&self.doc, f) {
            return self.is_editable_text(f).then_some((f, true));
        }
        self.editing_host().map(|h| (h, false))
    }

    /// Replace `range` of a text control's value by composition text (no
    /// undo step: the composition records one when it ends), caret at byte
    /// `caret` of the new value.
    fn compose_value(&mut self, element: NodeId, range: Range<usize>, text: &str, caret: usize) {
        let (mut value, _) = self.text_state(element);
        value.replace_range(range, text);
        if let Some(session) = self.forms.session.as_mut().filter(|s| s.element == element) {
            session.edited = true;
            session.goal_x = None;
        }
        let state = self.doc.control_mut(element);
        state.value = Some(value);
        state.dirty_value = true;
        state.selection = TextSelection::caret(editing::to_u32(caret));
        self.sync_control(element);
    }

    /// The underline spans of the composition text (layout up to date).
    pub(crate) fn composition_spans(
        &self,
        frags: &HashMap<NodeId, Vec<usize>>,
        out: &mut Vec<HighlightSpan>,
    ) {
        let Some(c) = &self.ime else { return };
        let (node, bytes) = match c.place {
            Some(Place::Value { start, end }) => (c.element, start..end),
            Some(Place::Text { node, start, end }) => {
                let Some(text) = self.doc.text(node) else {
                    return;
                };
                let b = |u| crate::selection::byte_offset(text, u);
                (node, b(start)..b(end))
            }
            None => return,
        };
        if bytes.is_empty() {
            return;
        }
        for &i in frags.get(&node).into_iter().flatten() {
            out.extend(self.fragment_span(i, bytes.clone(), Color::TRANSPARENT, None));
        }
    }
}

impl Engine {
    /// `InputEvent::Composition`: start or update the composition; an
    /// empty `text` cancels it.
    pub(crate) fn ime_composition(&mut self, text: &str, cursor: Option<usize>) {
        if text.is_empty() {
            if self.state().is_some_and(|s| s.borrow().ime.is_some()) {
                self.end_composition("");
            }
            return;
        }
        if self.begin_composition() {
            self.update_composition(text, cursor);
        }
    }

    /// `InputEvent::CompositionEnd`: commit the composition, or insert the
    /// text as one `insertText` edit when none is in progress.
    pub(crate) fn ime_commit(&mut self, committed: &str) {
        let Some(state) = self.state() else { return };
        if state.borrow().ime.is_some() {
            self.end_composition(committed);
            return;
        }
        if committed.is_empty() {
            return;
        }
        let target = state.borrow().ime_target();
        match target {
            Some((el, true)) => {
                let text = {
                    let st = state.borrow();
                    insertion(max_length(&st, el), prepare_insert(&st, el, committed))
                };
                state.borrow_mut().ime_text = Some(committed.to_owned());
                self.edit(el, InputKind::InsertText, None, &text, true);
                state.borrow_mut().ime_text = None;
            }
            Some((host, false)) => {
                self.rich_edit(host, "insertText", Some(committed));
            }
            // Not a text field (a select's type-ahead, page key handlers):
            // character by character as typed text.
            None => {
                for c in committed.chars() {
                    self.text_input(c);
                }
            }
        }
    }

    /// End a composition whose field lost focus (or went away): the text
    /// stays, `compositionend` carries it. Called before `change`/`blur`.
    pub(crate) fn finish_composition(&mut self) {
        let Some(state) = self.state() else { return };
        let Some(c) = state.borrow_mut().ime.take() else {
            return;
        };
        self.close_composition(c, None);
    }

    /// Script moved focus away from the composing field.
    pub(crate) fn check_composition_focus(&mut self) {
        let lost = self.state().is_some_and(|s| {
            let st = s.borrow();
            st.ime
                .as_ref()
                .is_some_and(|c| st.ime_target().map(|t| t.0) != Some(c.element))
        });
        if lost {
            self.finish_composition();
        }
    }

    /// Make sure a composition is in progress in the IME target, firing
    /// `compositionstart` for a new one. `false` when nothing can compose.
    fn begin_composition(&mut self) -> bool {
        self.check_composition_focus();
        let Some(state) = self.state() else {
            return false;
        };
        let start = {
            let st = state.borrow();
            if st.ime.is_some() {
                return true;
            }
            let Some((element, control)) = st.ime_target() else {
                return false;
            };
            if control {
                let (value, sel) = st.text_state(element);
                let (start, end) = (sel.start as usize, sel.end as usize);
                Composition {
                    element,
                    text: String::new(),
                    place: Some(Place::Value { start, end }),
                    replaced: value[start..end].to_owned(),
                    before: sel,
                }
            } else {
                Composition {
                    element,
                    text: String::new(),
                    place: None,
                    replaced: st.selection_text(),
                    before: TextSelection::default(),
                }
            }
        };
        let (element, data) = (start.element, start.replaced.clone());
        state.borrow_mut().ime = Some(start);
        self.fire_composition(element, "compositionstart", data);
        // A listener may have moved focus.
        self.check_composition_focus();
        state.borrow().ime.is_some()
    }

    /// One composition update: select the composition, `compositionupdate`,
    /// replace it by `text` (`beforeinput`/`input`), caret at `cursor`.
    /// `false` when the composition ended meanwhile (focus moved).
    fn update_composition(&mut self, text: &str, cursor: Option<usize>) -> bool {
        let Some(state) = self.state() else {
            return false;
        };
        let cursor = cursor
            .filter(|&c| c <= text.len() && text.is_char_boundary(c))
            .unwrap_or(text.len());
        let Some((element, place)) = state.borrow().ime.as_ref().map(|c| (c.element, c.place))
        else {
            return false;
        };
        // The composition range is selected while `compositionupdate` runs.
        match place {
            Some(Place::Value { start, end }) => {
                state.borrow_mut().select_text(
                    element,
                    TextSelection {
                        start: editing::to_u32(start),
                        end: editing::to_u32(end),
                        backward: false,
                    },
                );
            }
            Some(Place::Text { node, start, end }) => {
                let valid = {
                    let st = state.borrow();
                    st.doc.is_connected(node)
                        && st
                            .doc
                            .text(node)
                            .is_some_and(|t| editing::utf16_len(t) >= end as usize)
                };
                if valid {
                    self.apply_user_selection(Some(PageSelection {
                        anchor: Boundary {
                            node,
                            offset: start,
                        },
                        focus: Boundary { node, offset: end },
                    }));
                }
            }
            None => {}
        }
        self.fire_composition(element, "compositionupdate", text.to_owned());
        self.check_composition_focus();
        let control = match state.borrow().ime_target() {
            Some((el, control)) if el == element => control,
            _ => return false,
        };
        let place = if control {
            self.compose_control(element, text, cursor)
        } else {
            self.compose_rich(element, text, cursor)
        };
        let mut st = state.borrow_mut();
        let Some(c) = st.ime.as_mut().filter(|c| c.element == element) else {
            return false;
        };
        c.text = text.to_owned();
        c.place = place;
        st.highlights_changed();
        true
    }

    /// Replace a text control's selection (the composition) by `text`
    /// with the `insertCompositionText` events; returns the new place.
    fn compose_control(&mut self, el: NodeId, text: &str, cursor: usize) -> Option<Place> {
        let state = self.state()?;
        let input = EventDetail::Input {
            kind: InputKind::InsertCompositionText,
            data: None,
        };
        self.note_entry();
        state.borrow_mut().ime_text = Some(text.to_owned());
        self.fire(el, "beforeinput", true, false, input);
        let start = {
            let mut st = state.borrow_mut();
            if !st.is_editable_text(el) {
                st.ime_text = None;
                return None;
            }
            let (_, sel) = st.text_state(el);
            let (start, end) = (sel.start as usize, sel.end as usize);
            st.compose_value(el, start..end, text, start + cursor);
            // `input` of an emptied composition has `data: null`.
            st.ime_text = (!text.is_empty()).then(|| text.to_owned());
            start
        };
        self.fire(el, "input", true, false, input);
        state.borrow_mut().ime_text = None;
        Some(Place::Value {
            start,
            end: start + text.len(),
        })
    }

    /// Replace an editing host's selection (the composition) by `text`
    /// through the realm's `insertCompositionText` command (caret at
    /// `cursor` before its `input`); returns the text node range it landed
    /// in.
    fn compose_rich(&mut self, host: NodeId, text: &str, cursor: usize) -> Option<Place> {
        let caret = editing::to_u32(editing::utf16_len(&text[..cursor]));
        self.rich_run(host, |ctx| ctx.edit_composition(text, caret));
        let state = self.state()?;
        let st = state.borrow();
        let focus = st.selection?.focus;
        st.doc.text(focus.node)?;
        let start = focus.offset.checked_sub(caret)?;
        Some(Place::Text {
            node: focus.node,
            start,
            end: start + editing::to_u32(editing::utf16_len(text)),
        })
    }

    /// Commit (`committed` non-empty) or cancel the composition: a last
    /// update, then `compositionend`.
    fn end_composition(&mut self, committed: &str) {
        let Some(state) = self.state() else { return };
        let committed = {
            let st = state.borrow();
            let Some(c) = st.ime.as_ref() else { return };
            match (c.place, st.ime_target()) {
                // `maxlength` applies to the committed text only (Chrome),
                // as do a control's line-break rules.
                (Some(Place::Value { start, end }), Some((el, true))) if el == c.element => {
                    let text = prepare_insert(&st, el, committed);
                    match max_length(&st, el) {
                        Some(max) => {
                            let (value, _) = st.text_state(el);
                            let kept = editing::utf16_len(&value)
                                - editing::utf16_len(value.get(start..end).unwrap_or(""));
                            editing::truncate_utf16(&text, max.saturating_sub(kept)).to_owned()
                        }
                        None => text,
                    }
                }
                _ => committed.to_owned(),
            }
        };
        let updated = self.update_composition(&committed, None);
        let Some(c) = state.borrow_mut().ime.take() else {
            return;
        };
        self.close_composition(c, updated.then_some(committed));
    }

    /// Fire `compositionend` for the taken composition `c` (data: `data`,
    /// else its text) after recording a control's undo step.
    fn close_composition(&mut self, c: Composition, data: Option<String>) {
        let Some(state) = self.state() else { return };
        {
            let mut st = state.borrow_mut();
            // Only while the value still holds the text where it went
            // (script may have rewritten it, clearing the history).
            if let Some(Place::Value { start, end }) = c.place
                && c.replaced != c.text
                && st.doc.is_connected(c.element)
                && st.text_state(c.element).0.get(start..end) == Some(c.text.as_str())
            {
                let after = st
                    .text_selection(c.element)
                    .unwrap_or(TextSelection::caret(editing::to_u32(end)));
                if let Some(session) = st.forms.session.as_mut().filter(|s| s.element == c.element)
                {
                    session
                        .history
                        .record(start, &c.replaced, &c.text, c.before, after, false);
                }
            }
            st.highlights_changed();
        }
        let data = data.unwrap_or(c.text);
        self.fire_composition(c.element, "compositionend", data);
    }

    /// Dispatch a composition event (bubbling, cancelable like Chrome's)
    /// with `data`.
    fn fire_composition(&mut self, el: NodeId, event_type: &'static str, data: String) {
        let Some(state) = self.state() else { return };
        state.borrow_mut().ime_text = Some(data);
        self.fire(el, event_type, true, true, EventDetail::Composition);
        state.borrow_mut().ime_text = None;
    }
}
