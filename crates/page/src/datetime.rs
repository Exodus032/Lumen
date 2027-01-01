//! Date/time and color inputs on the engine side (PLAN.md §9.2): Chrome's
//! segmented editor (field focus by click/Tab/arrows, digit entry with
//! auto-advance, symbolic type-ahead, Up/Down stepping with wrap-around,
//! Backspace/Delete clearing), its `input` + `change` events (plain
//! `Event`s, fired together whenever the value string changes, as Chrome
//! does), and the pickers ([`EngineEvent::Picker`]: indicator click,
//! Alt+↓/↑, F4, Enter/Space on the indicator, `showPicker()`, a click on a
//! color input).
//!
//! The fields live in [`ControlState::date_edit`](lumen_common::forms::ControlState)
//! once the user touches the editor; [`datetime::editor_state`] rebuilds
//! them from the value whenever they no longer describe it.

use std::time::{Duration, Instant};

use lumen_common::datetime::{self, DateEdit, DateKind, EditorState, Field};
use lumen_common::dom::{Document, ElementState, NodeId};
use lumen_common::forms::InputType;
use lumen_common::geom::{Point, Rect};
use lumen_common::msg::{EngineEvent, Key, KeyEvent, NamedKey, PickerRequest};
use lumen_common::style::{
    Color, ColorScheme, Display, Position, PseudoElement, StyleMap, Visibility,
};
use lumen_common::text::FontDescriptor;

use crate::engine::Engine;
use crate::forms;
use crate::input::key_event;
use crate::state::DocState;

/// Symbolic type-ahead restarts after this pause (Chrome's `TypeAhead`).
const TYPEAHEAD_RESET: Duration = Duration::from_secs(1);

/// Page-private editor and picker state (in `FormUi`).
#[derive(Debug, Default)]
pub(crate) struct DateUi {
    /// Digits typed into the focused numeric field since it got focus.
    typed: String,
    /// Characters typed into the control's symbolic field.
    names: NameSearch,
    /// The control whose picker is open, with its value when it opened.
    pub picker: Option<(NodeId, String)>,
    /// The focused element when focus was last reconciled.
    focus: Option<NodeId>,
}

/// Chrome's `TypeAhead` over a symbolic field's names: a prefix, one letter
/// repeated to cycle through the names starting with it, or a 1-based
/// number.
#[derive(Debug, Default)]
struct NameSearch {
    typed: String,
    repeating: Option<char>,
    at: Option<Instant>,
}

impl NameSearch {
    /// The index in `names` that typing `ch` into the field (showing
    /// `selected`) picks.
    fn pick(
        &mut self,
        ch: char,
        names: &[&str],
        selected: Option<usize>,
        now: Instant,
    ) -> Option<usize> {
        if self.at.is_some_and(|t| now - t > TYPEAHEAD_RESET) {
            *self = NameSearch::default();
        }
        self.at = Some(now);
        self.typed.extend(ch.to_lowercase());
        // One letter looks past the current name, more start at it.
        let (prefix, offset) = if self.repeating == Some(ch) {
            (ch.to_lowercase().collect(), 1)
        } else if self.typed.chars().count() > 1 {
            self.repeating = None;
            (self.typed.clone(), 0)
        } else {
            self.repeating = Some(ch);
            (self.typed.clone(), 1)
        };
        let start = selected.unwrap_or(0) + offset;
        (0..names.len())
            .map(|i| (start + i) % names.len())
            .find(|&i| names[i].to_lowercase().starts_with(&prefix))
            .or_else(|| {
                // Leading digits count ("3x" is still 3).
                let digits = self.typed.split(|c: char| !c.is_ascii_digit()).next()?;
                let n = digits.parse::<usize>().ok()?.checked_sub(1)?;
                (n < names.len()).then_some(n)
            })
    }
}

impl DateUi {
    fn reset_typing(&mut self) {
        self.typed.clear();
        self.names = NameSearch::default();
    }

    /// A recycled node loses its picker.
    pub fn purge(&mut self, node: NodeId) {
        if self.picker.as_ref().is_some_and(|p| p.0 == node) {
            self.picker = None;
        }
    }
}

/// The editor of date/time input `el` (`None` for other elements).
pub(crate) fn editor(doc: &Document, el: NodeId) -> Option<EditorState> {
    let e = doc.element(el)?;
    let kind = DateKind::of(InputType::of(e)?)?;
    let raw = forms::raw_value(doc, el);
    let stored = doc.control(el).and_then(|c| c.date_edit.as_deref());
    Some(datetime::editor_state(
        kind,
        &raw,
        [
            e.attr("min"),
            e.attr("max"),
            e.attr("step"),
            e.attr("value"),
        ],
        stored,
        &datetime::locale(),
    ))
}

/// How `::-webkit-calendar-picker-indicator` renders for `el`: `None`
/// with `display: none`; `Some(whole)` otherwise, `whole` when it is
/// absolutely positioned (sites stretch it over the control so any click
/// opens the picker).
pub(crate) fn indicator_style(styles: &StyleMap, el: NodeId) -> Option<bool> {
    match styles.pseudo(el, PseudoElement::CalendarPickerIndicator) {
        Some(s) if s.display == Display::None => None,
        Some(s) => Some(matches!(s.position, Position::Absolute | Position::Fixed)),
        None => Some(false),
    }
}

/// Whether the indicator takes focus and opens the picker: shown, and the
/// control is neither disabled nor read-only (Chrome hides it then).
fn indicator_usable(doc: &Document, styles: &StyleMap, el: NodeId) -> bool {
    let Some(e) = doc.element(el) else {
        return false;
    };
    let hidden = styles
        .pseudo(el, PseudoElement::CalendarPickerIndicator)
        .is_some_and(|s| s.visibility != Visibility::Visible);
    indicator_style(styles, el).is_some()
        && !hidden
        && !e.has_attr("readonly")
        && !doc.element_state(el).contains(ElementState::DISABLED)
}

/// Field boxes `(field, x0, x1)` and the picker indicator's hit rect.
type EditorGeometry = (Vec<(usize, f32, f32)>, Option<Rect>);

/// Whether script set the empty value since the user last edited `el`.
fn emptied(doc: &Document, el: NodeId, ed: &EditorState) -> bool {
    let edit = doc.control(el).and_then(|c| c.date_edit.as_ref());
    ed.value.is_none() && edit.is_none_or(|e| e.values.is_empty())
}

/// Digits a numeric field with maximum `max` takes before the oldest is
/// dropped: the padded length of its maximum.
fn max_digits(field: Field, max: i32) -> usize {
    let padded = match field {
        Field::Year => 4,
        Field::Millis => 3,
        _ => 2,
    };
    max.max(1).to_string().len().max(padded)
}

/// Chrome's `RoundUp`/`RoundDown` onto a field's step grid.
fn round(n: i32, step: i32, base: i32, up: bool) -> i32 {
    let n = n - base;
    let r = if up {
        if n >= 0 {
            (n + step - 1) / step * step
        } else {
            -(-n / step * step)
        }
    } else if n >= 0 {
        n / step * step
    } else {
        -((-n + step - 1) / step * step)
    };
    r + base
}

impl DocState {
    /// Open the picker of date/time/color input `element` (`showPicker()`,
    /// user gestures): `false` when it is no such control, disabled,
    /// read-only or gone.
    pub fn open_picker(&mut self, element: NodeId) -> bool {
        let Some(e) = self.doc.element(element) else {
            return false;
        };
        let Some(t) = InputType::of(e) else {
            return false;
        };
        let dk = DateKind::of(t);
        if (dk.is_none() && t != InputType::Color)
            || !self.doc.is_connected(element)
            || self
                .doc
                .element_state(element)
                .contains(ElementState::DISABLED)
            || (dk.is_some() && e.has_attr("readonly"))
        {
            return false;
        }
        let sanitized = |v: Option<&str>| match dk {
            Some(k) => datetime::sanitize(k, v.unwrap_or("")).into_owned(),
            None => String::new(),
        };
        let (min, max) = (sanitized(e.attr("min")), sanitized(e.attr("max")));
        let (step, step_base) = match dk {
            Some(k) => {
                let r = forms::date_range(e, k);
                (r.step, r.base)
            }
            None => (None, 0.0),
        };
        let value = forms::value(&self.doc, element).unwrap_or_default();
        let Some(anchor) = self.border_box(element) else {
            return false;
        };
        let color_scheme = self
            .styles
            .get(element)
            .map_or(ColorScheme::Light, |s| s.color_scheme);
        let color_scheme = match self.shown_color(element, Color::BLACK) {
            (_, true) => ColorScheme::Dark,
            _ => color_scheme,
        };
        // On the indicator no field has focus: the first list takes the keys.
        let focus = editor(&self.doc, element)
            .filter(|ed| usize::from(ed.edit.focus) < ed.ranges.len())
            .map_or(0, |ed| ed.edit.focus);
        self.forms.date.picker = Some((element, value.clone()));
        self.out.emit(EngineEvent::Picker(Some(PickerRequest {
            input: t,
            anchor,
            value,
            min,
            max,
            step,
            step_base,
            color_scheme,
            focus,
        })));
        true
    }

    /// Close an open picker whose control lost focus or left the document.
    pub fn picker_focus_changed(&mut self, focused: Option<NodeId>) {
        if let Some((el, _)) = &self.forms.date.picker
            && (Some(*el) != focused || !self.doc.is_connected(*el))
        {
            self.forms.date.picker = None;
            self.out.emit(EngineEvent::Picker(None));
        }
        if self.forms.date.focus != focused {
            self.forms.date.reset_typing();
            // The next focus starts at the first field again.
            if let Some(old) = self.forms.date.focus
                && self.doc.element(old).is_some()
                && self
                    .doc
                    .control(old)
                    .is_some_and(|c| c.date_edit.as_ref().is_some_and(|e| e.focus != 0))
                && let Some(edit) = &mut self.doc.control_mut(old).date_edit
            {
                edit.focus = 0;
            }
        }
        self.forms.date.focus = focused;
    }

    /// Field boxes `(field, x0, x1)` and the indicator's hit rect of
    /// date/time input `el`, in its layout space (after a layout).
    fn editor_geometry(&mut self, el: NodeId, ed: &EditorState) -> Option<EditorGeometry> {
        self.update_style();
        self.flush_layout();
        let frag = self.layout.first_fragment_for(el)?;
        let content = frag.content_box();
        let border = frag.rect;
        let style = self.styles.get(el)?.clone();
        let font = FontDescriptor::from_style(&style);
        let loc = datetime::locale();
        let mut x = content.x;
        let mut fields = Vec::new();
        for seg in datetime::segments(ed.kind, &ed.tokens, &ed.edit.values, &loc) {
            let w = self.services.text.shape(&seg.text, &font).width;
            match seg.field {
                Some(i) => {
                    let w = w + 2.0 * datetime::FIELD_PADDING * style.zoom();
                    fields.push((i, x, x + w));
                    x += w;
                }
                None => x += w,
            }
        }
        let indicator = indicator_style(&self.styles, el).map(|whole| {
            if whole {
                return border;
            }
            let (g, pad, _) = datetime::indicator_metrics(ed.kind, style.font_size);
            let side = g + 2.0 * pad;
            Rect::new(
                content.max_x() - side,
                content.y + (content.height - side) / 2.0,
                side,
                side,
            )
        });
        Some((fields, indicator))
    }
}

impl Engine {
    /// The editor of the focused date/time input `el`, if it still is one.
    fn date_editor(&self, el: NodeId) -> Option<EditorState> {
        let state = self.state()?;
        let st = state.borrow();
        editor(&st.doc, el)
    }

    /// Store the editor's fields; when changed fields change the value,
    /// store it (dirty) and fire `input` + `change`.
    fn commit_fields(&mut self, el: NodeId, ed: &EditorState, edit: DateEdit) {
        let Some(state) = self.state() else { return };
        let changed = {
            let mut st = state.borrow_mut();
            let after = (edit.values != ed.edit.values)
                .then(|| datetime::edited_value(ed.kind, &ed.tokens, &edit.values))
                .filter(|after| *after != forms::value(&st.doc, el).unwrap_or_default());
            let changed = after.is_some();
            let c = st.doc.control_mut(el);
            c.date_edit = Some(Box::new(edit));
            if changed {
                c.value = after;
                c.dirty_value = true;
            }
            st.sync_control(el);
            changed
        };
        if changed {
            self.fire_input_change(el);
        }
    }

    /// The editor's fields once the focused one loses focus: digits typed
    /// into it count as its value, raised to the field's minimum (Chrome: a
    /// lone `0` becomes `01`), unless script emptied the control since. Ends
    /// the typing.
    fn blurred_fields(&mut self, el: NodeId, ed: &EditorState) -> DateEdit {
        let mut edit = ed.edit.clone();
        let Some(state) = self.state() else {
            return edit;
        };
        let mut st = state.borrow_mut();
        let emptied = emptied(&st.doc, el, ed);
        let i = usize::from(edit.focus);
        if let Some(field) = datetime::fields(&ed.tokens).nth(i)
            && !emptied
            && let Ok(n) = st.forms.date.typed.parse::<i32>()
        {
            let (min, max) = field.limits();
            edit.values[i] = Some(n.clamp(min, max));
        }
        st.forms.date.reset_typing();
        edit
    }

    /// Move the editor's focus to segment `focus` (a field index, or the
    /// field count for the indicator).
    fn focus_segment(&mut self, el: NodeId, ed: &EditorState, focus: usize) {
        let mut edit = self.blurred_fields(el, ed);
        edit.focus = focus as u8;
        self.commit_fields(el, ed, edit);
    }

    /// Focus is leaving `el`: digits typed into its focused field take
    /// effect (`input` + `change` before `blur`).
    pub(crate) fn date_blur(&mut self, el: NodeId) {
        let typing = self
            .state()
            .is_some_and(|s| !s.borrow().forms.date.typed.is_empty());
        if typing && let Some(ed) = self.date_editor(el) {
            let edit = self.blurred_fields(el, &ed);
            self.commit_fields(el, &ed, edit);
        }
    }

    /// [`Self::date_blur`] after script moved the focus.
    pub(crate) fn date_focus_reconciled(&mut self) {
        let Some(state) = self.state() else { return };
        let left = {
            let st = state.borrow();
            st.forms
                .date
                .focus
                .filter(|&f| st.doc.focused() != Some(f) && st.doc.is_connected(f))
        };
        if let Some(el) = left {
            self.date_blur(el);
        }
    }

    /// Focus arrived by sequential navigation: the first field going
    /// forward, the indicator (else the last field) going backward.
    pub(crate) fn date_focus_entered(&mut self, el: Option<NodeId>, forward: bool) {
        let Some(el) = el else { return };
        let Some(ed) = self.date_editor(el) else {
            return;
        };
        let count = ed.ranges.len();
        let usable = self.state().is_some_and(|s| {
            let st = s.borrow();
            indicator_usable(&st.doc, &st.styles, el)
        });
        let focus = match (forward, usable) {
            (true, _) => 0,
            (false, true) => count,
            (false, false) => count.saturating_sub(1),
        };
        self.focus_segment(el, &ed, focus);
    }

    /// Keys for a focused date/time or color input after an uncanceled
    /// `keydown`: `Some(consumed)`, `None` when the key is not the editor's.
    pub(crate) fn date_key(&mut self, el: NodeId, key: KeyEvent) -> Option<bool> {
        let m = key.modifiers;
        let picker_key = match key.key {
            Key::Named(NamedKey::ArrowDown | NamedKey::ArrowUp) => m.alt && !m.ctrl,
            Key::Named(NamedKey::F(4)) => !m.alt && !m.ctrl,
            _ => false,
        };
        let state = self.state()?;
        let color =
            forms::kind(&state.borrow().doc, el) == Some(forms::Kind::Input(InputType::Color));
        if color {
            return match key.key {
                Key::Character(' ') | Key::Named(NamedKey::Enter) if !m.ctrl && !m.alt => {
                    if key.key == Key::Named(NamedKey::Enter)
                        && self.dispatch(
                            lumen_common::script::EventTarget::Node(el),
                            key_event("keypress", key),
                        )
                    {
                        return Some(true);
                    }
                    if key.key == Key::Character(' ') {
                        self.text_suppressed = true;
                    }
                    self.synthetic_click(el, m);
                    Some(true)
                }
                _ if picker_key => {
                    state.borrow_mut().open_picker(el);
                    Some(true)
                }
                _ => None,
            };
        }
        if picker_key {
            state.borrow_mut().open_picker(el);
            return Some(true);
        }
        let ed = self.date_editor(el)?;
        let count = ed.ranges.len();
        let focus = usize::from(ed.edit.focus).min(count);
        let (readonly, usable) = {
            let st = state.borrow();
            (
                st.doc.element(el).is_some_and(|e| e.has_attr("readonly")),
                indicator_usable(&st.doc, &st.styles, el),
            )
        };
        if m.ctrl || m.meta || (m.alt && !matches!(key.key, Key::Character(_))) {
            return None;
        }
        match key.key {
            Key::Named(NamedKey::Tab) => {
                let next = if m.shift {
                    focus.checked_sub(1)
                } else if focus + 1 < count || (focus + 1 == count && usable) {
                    Some(focus + 1)
                } else {
                    None
                };
                let next = next?;
                self.focus_segment(el, &ed, next);
            }
            // On the indicator: Enter/Space open the picker.
            Key::Named(NamedKey::Enter) | Key::Character(' ') if focus == count => {
                if key.key == Key::Character(' ') {
                    self.text_suppressed = true;
                }
                state.borrow_mut().open_picker(el);
            }
            Key::Named(NamedKey::ArrowLeft) if focus > 0 && focus < count => {
                self.focus_segment(el, &ed, focus - 1);
            }
            Key::Named(NamedKey::ArrowRight) if focus + 1 < count => {
                self.focus_segment(el, &ed, focus + 1);
            }
            Key::Named(k @ (NamedKey::ArrowUp | NamedKey::ArrowDown)) if focus < count => {
                if !readonly {
                    self.step_field(el, &ed, focus, k == NamedKey::ArrowUp);
                }
            }
            Key::Named(NamedKey::Backspace | NamedKey::Delete) if focus < count => {
                if !readonly {
                    state.borrow_mut().forms.date.reset_typing();
                    let mut edit = ed.edit.clone();
                    edit.values[focus] = None;
                    self.commit_fields(el, &ed, edit);
                }
            }
            Key::Named(NamedKey::Enter) => {
                if self.dispatch(
                    lumen_common::script::EventTarget::Node(el),
                    key_event("keypress", key),
                ) {
                    return Some(true);
                }
                self.implicit_submission(el);
            }
            Key::Character(_) => {}
            Key::Named(
                NamedKey::ArrowLeft
                | NamedKey::ArrowRight
                | NamedKey::ArrowUp
                | NamedKey::ArrowDown
                | NamedKey::Backspace
                | NamedKey::Delete,
            ) => {}
            _ => return None,
        }
        Some(true)
    }

    /// Up/Down on field `i` (Chrome's `StepUp`/`StepDown`): an empty field
    /// takes the range's first (last) value — the current year for years
    /// without `min` (`max`) — and values wrap around the field's range.
    fn step_field(&mut self, el: NodeId, ed: &EditorState, i: usize, up: bool) {
        let r = ed.ranges[i];
        let field = datetime::fields(&ed.tokens).nth(i);
        let start = match ed.edit.values[i] {
            Some(v) => v + if up { 1 } else { -1 },
            None if field == Some(Field::Year)
                && (if up { ed.range.min } else { ed.range.max }).is_none() =>
            {
                datetime::today_utc().year.clamp(r.min, r.max)
            }
            None if up => r.min,
            None => r.max,
        };
        let mut v = round(start, r.step, r.base, up);
        if !(r.min..=r.max).contains(&v) {
            v = round(if up { r.min } else { r.max }, r.step, r.base, up);
        }
        // Digits typed before are done; a name search goes on (Chrome).
        if let Some(state) = self.state() {
            state.borrow_mut().forms.date.typed.clear();
        }
        let mut edit = ed.edit.clone();
        edit.values[i] = Some(v);
        self.commit_fields(el, ed, edit);
    }

    /// A typed character in a focused date/time input: digits fill numeric
    /// fields (advancing when no further digit fits), letters and digits
    /// pick names in symbolic fields; anything else does nothing (Chrome:
    /// separators too).
    pub(crate) fn date_char(&mut self, el: NodeId, ch: char) {
        let Some(ed) = self.date_editor(el) else {
            return;
        };
        let Some(state) = self.state() else { return };
        if state
            .borrow()
            .doc
            .element(el)
            .is_some_and(|e| e.has_attr("readonly"))
        {
            return;
        }
        let count = ed.ranges.len();
        let i = usize::from(ed.edit.focus);
        if i >= count {
            return;
        }
        let Some(field) = datetime::fields(&ed.tokens).nth(i) else {
            return;
        };
        // An emptied control forgets what was typed.
        let forget = emptied(&state.borrow().doc, el, &ed);
        if forget {
            state.borrow_mut().forms.date.reset_typing();
            self.commit_fields(el, &ed, ed.edit.clone());
        }
        let loc = datetime::locale();
        if field.is_symbolic() {
            let names: Vec<&str> = match field {
                Field::AmPm => loc.am_pm.iter().map(String::as_str).collect(),
                _ => (1..=12).map(|m| loc.month_name(field, m)).collect(),
            };
            // Months count from 1, AM/PM from 0.
            let first = field.limits().0;
            let selected = ed.edit.values[i].map(|v| (v - first) as usize);
            let pick = state
                .borrow_mut()
                .forms
                .date
                .names
                .pick(ch, &names, selected, Instant::now())
                .map(|n| n as i32 + first);
            if let Some(v) = pick
                && ed.edit.values[i] != Some(v)
            {
                let mut edit = ed.edit.clone();
                edit.values[i] = Some(v);
                self.commit_fields(el, &ed, edit);
            }
            return;
        }
        let Some(d) = ch.to_digit(10) else {
            return;
        };
        let max_len = max_digits(field, ed.ranges[i].max);
        let typed = {
            let mut st = state.borrow_mut();
            let ui = &mut st.forms.date;
            if ui.typed.chars().count() >= max_len {
                let keep: String = ui
                    .typed
                    .chars()
                    .skip(ui.typed.len() + 1 - max_len)
                    .collect();
                ui.typed = keep;
            }
            ui.typed.push(char::from_digit(d, 10).unwrap_or('0'));
            ui.typed.clone()
        };
        let n: i32 = typed.parse().unwrap_or(0);
        let (hard_min, hard_max) = field.limits();
        let mut edit = ed.edit.clone();
        edit.values[i] = (n >= hard_min).then(|| n.min(hard_max));
        let advance = typed.len() >= max_len || n.saturating_mul(10) > hard_max;
        if advance && i + 1 < count {
            // Leaving the field raises a typed zero to its minimum.
            edit.values[i] = Some(n.clamp(hard_min, hard_max));
            edit.focus = (i + 1) as u8;
            state.borrow_mut().forms.date.reset_typing();
        }
        self.commit_fields(el, &ed, edit);
    }

    /// Primary press on a focused date/time input: the indicator opens the
    /// picker, a field takes focus; elsewhere the focused field keeps it
    /// (the first one gets it when none has it).
    pub(crate) fn date_mouse_down(&mut self, el: NodeId, pos: Point) {
        let Some(ed) = self.date_editor(el) else {
            return;
        };
        let Some(state) = self.state() else { return };
        let geometry = {
            let mut st = state.borrow_mut();
            let pos = st.to_layout_space(el, pos);
            let usable = indicator_usable(&st.doc, &st.styles, el);
            st.editor_geometry(el, &ed).map(|g| (g, pos, usable))
        };
        let Some(((fields, indicator), pos, usable)) = geometry else {
            return;
        };
        if usable && indicator.is_some_and(|r| r.contains(pos)) {
            state.borrow_mut().open_picker(el);
            return;
        }
        let hit = fields
            .iter()
            .find(|&&(_, x0, x1)| (x0..x1).contains(&pos.x))
            .map(|f| f.0);
        let focused = usize::from(ed.edit.focus);
        let kept = if focused < ed.ranges.len() {
            focused
        } else {
            0
        };
        self.focus_segment(el, &ed, hit.unwrap_or(kept));
    }

    /// `EngineCommand::PickerReply` (stale replies — no picker open — are
    /// ignored).
    pub(crate) fn picker_reply(&mut self, value: Option<String>, close: bool) {
        let Some(state) = self.state() else { return };
        let Some((el, opened)) = state.borrow().forms.date.picker.clone() else {
            return;
        };
        let (color, changed) = {
            let mut st = state.borrow_mut();
            if close {
                st.forms.date.picker = None;
            }
            let color = forms::kind(&st.doc, el) == Some(forms::Kind::Input(InputType::Color));
            let before = forms::value(&st.doc, el).unwrap_or_default();
            if let Some(v) = &value {
                forms::set_value(&mut st.doc, el, v);
                st.sync_control(el);
            }
            let after = forms::value(&st.doc, el).unwrap_or_default();
            (color, after != before)
        };
        if color {
            if changed {
                self.fire(
                    el,
                    "input",
                    true,
                    false,
                    lumen_common::script::EventDetail::None,
                );
            }
            let now = forms::value(&state.borrow().doc, el).unwrap_or_default();
            if close && now != opened {
                self.fire(
                    el,
                    "change",
                    true,
                    false,
                    lumen_common::script::EventDetail::None,
                );
            }
        } else if changed {
            self.fire_input_change(el);
        }
    }
}

#[cfg(test)]
mod tests {
    use lumen_common::datetime::DateLocale;
    use lumen_common::fakes::DocBuilder;
    use lumen_common::forms::ValidityFlags;

    use super::*;
    use crate::forms::Patterns;

    fn doc_with(attrs: &[(&str, &str)]) -> (Document, NodeId) {
        let doc = DocBuilder::new("https://a.test/")
            .open("html", &[])
            .open("body", &[])
            .open("input", attrs)
            .close()
            .close()
            .close()
            .finish();
        let id = doc.element_by_id("x").unwrap();
        (doc, id)
    }

    fn validity(doc: &mut Document, id: NodeId) -> (ValidityFlags, String) {
        forms::sync(doc, &Patterns::default());
        let v = forms::validity(doc, id, &Patterns::default(), &mut Vec::new());
        (v.flags, v.message)
    }

    /// Values sanitize per type (Chrome: invalid → `""`, datetime-local
    /// normalized, colors lowercase hex with `#000000` as the default).
    #[test]
    fn values_sanitize_like_chrome() {
        let cases = [
            ("date", "2026-02-30", ""),
            ("date", "20261-01-01", "20261-01-01"),
            ("month", "2026-13", ""),
            ("week", "2020-W53", "2020-W53"),
            ("week", "2026-W00", ""),
            ("time", "13:45:30.2", "13:45:30.2"),
            ("time", "1:45", ""),
            ("datetime-local", "2026-12-20 13:45:00", "2026-12-20T13:45"),
            ("color", "#FF8800", "#ff8800"),
            ("color", "red", "#ff0000"),
            ("color", "nonsense", "#000000"),
        ];
        for (t, raw, want) in cases {
            let (mut doc, x) = doc_with(&[("id", "x"), ("type", t)]);
            assert!(forms::set_value(&mut doc, x, raw));
            assert_eq!(forms::value(&doc, x).as_deref(), Some(want), "{t} {raw}");
        }
        let (doc, x) = doc_with(&[("id", "x"), ("type", "color")]);
        assert_eq!(forms::value(&doc, x).as_deref(), Some("#000000"));
    }

    /// Range, step and partial-entry validity with Chrome's messages.
    #[test]
    fn range_step_and_bad_input_messages() {
        datetime::set_locale(DateLocale::en_gb());
        let (mut doc, x) = doc_with(&[
            ("id", "x"),
            ("type", "date"),
            ("min", "2026-01-01"),
            ("max", "2026-06-30"),
            ("value", "2027-01-01"),
        ]);
        let (flags, msg) = validity(&mut doc, x);
        assert!(flags.contains(ValidityFlags::RANGE_OVERFLOW));
        assert_eq!(msg, "Value must be 30/06/2026 or earlier.");
        // The `value` attribute would be the step base: set the value.
        let (mut doc, x) = doc_with(&[("id", "x"), ("type", "time"), ("step", "900")]);
        forms::set_value(&mut doc, x, "09:10");
        let (flags, msg) = validity(&mut doc, x);
        assert!(flags.contains(ValidityFlags::STEP_MISMATCH));
        assert_eq!(
            msg,
            "Please enter a valid value. The two nearest valid values are 09:00 and 09:15."
        );
        // Some fields typed, no complete value: bad input, not missing.
        let (mut doc, x) = doc_with(&[("id", "x"), ("type", "date"), ("required", "")]);
        assert!(
            validity(&mut doc, x)
                .0
                .contains(ValidityFlags::VALUE_MISSING)
        );
        doc.control_mut(x).date_edit = Some(Box::new(DateEdit {
            values: vec![Some(20), None, None],
            ..DateEdit::default()
        }));
        let (flags, msg) = validity(&mut doc, x);
        assert!(flags.contains(ValidityFlags::BAD_INPUT));
        assert!(!flags.contains(ValidityFlags::VALUE_MISSING));
        assert_eq!(
            msg,
            "Please enter a valid value. The field is incomplete or has an invalid date."
        );
    }

    /// Script value changes drop typed fields; the editor follows the value.
    #[test]
    fn editor_follows_script_values() {
        datetime::set_locale(DateLocale::en_gb());
        let (mut doc, x) = doc_with(&[("id", "x"), ("type", "date")]);
        doc.control_mut(x).date_edit = Some(Box::new(DateEdit {
            values: vec![Some(3), None, None],
            focus: 1,
            ..DateEdit::default()
        }));
        assert_eq!(editor(&doc, x).unwrap().edit.values, [Some(3), None, None]);
        forms::set_value(&mut doc, x, "2026-12-20");
        let ed = editor(&doc, x).unwrap();
        assert_eq!(ed.edit.values, [Some(20), Some(12), Some(2026)]);
        assert_eq!(ed.edit.focus, 1, "the focused segment stays");
    }

    #[test]
    fn field_rounding_matches_chrome() {
        assert_eq!(round(7, 15, 0, true), 15);
        assert_eq!(round(7, 15, 0, false), 0);
        assert_eq!(round(-7, 15, 0, true), 0);
        assert_eq!(round(30, 15, 0, true), 30);
    }
}
