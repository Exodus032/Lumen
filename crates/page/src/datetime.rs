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
use lumen_common::style::{Display, Position, PseudoElement, StyleMap, Visibility};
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
    /// Characters typed into the focused field since it got focus.
    typed: String,
    typed_at: Option<Instant>,
    /// The control whose picker is open, with its value when it opened.
    pub picker: Option<(NodeId, String)>,
    /// The focused element when focus was last reconciled.
    focus: Option<NodeId>,
}

impl DateUi {
    fn reset_typing(&mut self) {
        self.typed.clear();
        self.typed_at = None;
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
        [e.attr("min"), e.attr("max"), e.attr("step"), e.attr("value")],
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

/// Digits needed for `n`.
fn digits(n: i32) -> usize {
    n.max(1).to_string().len()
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
            || self.doc.element_state(element).contains(ElementState::DISABLED)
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
        self.forms.date.picker = Some((element, value.clone()));
        self.out.emit(EngineEvent::Picker(Some(PickerRequest {
            input: t,
            anchor,
            value,
            min,
            max,
            step,
            step_base,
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
        }
        self.forms.date.focus = focused;
    }

    /// Field boxes `(field, x0, x1)` and the indicator's hit rect of
    /// date/time input `el`, in its layout space (after a layout).
    fn editor_geometry(&mut self, el: NodeId, ed: &EditorState) -> Option<(Vec<(usize, f32, f32)>, Option<Rect>)> {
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
                    let w = w + 2.0 * datetime::FIELD_PADDING;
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

    /// Store the editor's fields; when they change the value, store it
    /// (dirty) and fire `input` + `change`.
    fn commit_fields(&mut self, el: NodeId, ed: &EditorState, edit: DateEdit) {
        let Some(state) = self.state() else { return };
        let changed = {
            let mut st = state.borrow_mut();
            let before = forms::value(&st.doc, el).unwrap_or_default();
            let after = datetime::compose(ed.kind, &ed.tokens, &edit.values)
                .map_or_else(String::new, |m| datetime::serialize(ed.kind, &m));
            let changed = after != before;
            let c = st.doc.control_mut(el);
            c.date_edit = Some(Box::new(edit));
            if changed {
                c.value = Some(after);
                c.dirty_value = true;
            }
            st.sync_control(el);
            changed
        };
        if changed {
            self.fire_input_change(el);
        }
    }

    /// Move the editor's focus to segment `focus` (a field index, or the
    /// field count for the indicator).
    fn focus_segment(&mut self, el: NodeId, ed: &EditorState, focus: usize) {
        if let Some(state) = self.state() {
            state.borrow_mut().forms.date.reset_typing();
        }
        let mut edit = ed.edit.clone();
        edit.focus = focus as u8;
        self.commit_fields(el, ed, edit);
    }

    /// Focus arrived by sequential navigation: the first field going
    /// forward, the indicator (else the last field) going backward.
    pub(crate) fn date_focus_entered(&mut self, el: Option<NodeId>, forward: bool) {
        let Some(el) = el else { return };
        let Some(ed) = self.date_editor(el) else {
            return;
        };
        let count = ed.ranges.len();
        let usable = self
            .state()
            .is_some_and(|s| {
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
        let color = forms::kind(&state.borrow().doc, el) == Some(forms::Kind::Input(InputType::Color));
        if color {
            return match key.key {
                Key::Character(' ') | Key::Named(NamedKey::Enter) if !m.ctrl && !m.alt => {
                    if key.key == Key::Named(NamedKey::Enter)
                        && self.dispatch(lumen_common::script::EventTarget::Node(el), key_event("keypress", key))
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
                if self.dispatch(lumen_common::script::EventTarget::Node(el), key_event("keypress", key)) {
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
    /// takes the range's first (last) value — the current year for years —
    /// and values wrap around the field's range.
    fn step_field(&mut self, el: NodeId, ed: &EditorState, i: usize, up: bool) {
        let r = ed.ranges[i];
        let field = datetime::fields(&ed.tokens).nth(i);
        let start = match ed.edit.values[i] {
            Some(v) => v + if up { r.step } else { -r.step },
            None if field == Some(Field::Year) => datetime::today_utc().year.clamp(r.min, r.max),
            None if up => r.min,
            None => r.max,
        };
        let mut v = round(start, r.step, r.base, up);
        if !(r.min..=r.max).contains(&v) {
            v = round(if up { r.min } else { r.max }, r.step, r.base, up);
        }
        if let Some(state) = self.state() {
            state.borrow_mut().forms.date.reset_typing();
        }
        let mut edit = ed.edit.clone();
        edit.values[i] = Some(v);
        self.commit_fields(el, ed, edit);
    }

    /// A typed character in a focused date/time input: digits fill numeric
    /// fields (advancing when no further digit fits), letters and digits
    /// pick names in symbolic fields, a separator moves to the next field.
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
        let loc = datetime::locale();
        let r = ed.ranges[i];
        if field.is_symbolic() {
            let now = Instant::now();
            let typed = {
                let mut st = state.borrow_mut();
                let ui = &mut st.forms.date;
                if ui.typed_at.is_some_and(|t| now - t > TYPEAHEAD_RESET) {
                    ui.typed.clear();
                }
                ui.typed_at = Some(now);
                ui.typed.extend(ch.to_lowercase());
                ui.typed.clone()
            };
            let names: Vec<(i32, String)> = match field {
                Field::AmPm => vec![(0, loc.am_pm[0].clone()), (1, loc.am_pm[1].clone())],
                _ => (1..=12)
                    .map(|m| (m, loc.month_name(field, m as u8).to_owned()))
                    .collect(),
            };
            let pick = if typed.chars().all(|c| c.is_ascii_digit()) {
                typed
                    .parse::<usize>()
                    .ok()
                    .and_then(|n| n.checked_sub(1))
                    .and_then(|n| names.get(n))
                    .map(|n| n.0)
            } else {
                let prefix = names
                    .iter()
                    .find(|(_, n)| n.to_lowercase().starts_with(&typed))
                    .map(|n| n.0);
                // Repeating one letter cycles through the names starting with it.
                let first = typed.chars().next().unwrap_or(ch);
                prefix.or_else(|| {
                    if !typed.chars().all(|c| c == first) {
                        return None;
                    }
                    let matching: Vec<i32> = names
                        .iter()
                        .filter(|(_, n)| n.to_lowercase().starts_with(first))
                        .map(|n| n.0)
                        .collect();
                    let cur = ed.edit.values[i];
                    let pos = matching.iter().position(|&v| Some(v) == cur);
                    matching
                        .get(pos.map_or(0, |p| (p + 1) % matching.len()))
                        .copied()
                })
            };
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
            // A separator typed after a field moves to the next field.
            let next_lit = ed
                .tokens
                .iter()
                .enumerate()
                .filter(|(_, t)| matches!(t, datetime::Token::Field(_)))
                .nth(i)
                .and_then(|(p, _)| match ed.tokens.get(p + 1) {
                    Some(datetime::Token::Lit(l)) => {
                        l.trim().chars().next().or_else(|| l.chars().next())
                    }
                    _ => None,
                });
            if next_lit == Some(ch) && i + 1 < count {
                self.focus_segment(el, &ed, i + 1);
            }
            return;
        };
        let max_len = digits(r.max);
        let typed = {
            let mut st = state.borrow_mut();
            let ui = &mut st.forms.date;
            if ui.typed.chars().count() >= max_len {
                let keep: String = ui.typed.chars().skip(ui.typed.len() + 1 - max_len).collect();
                ui.typed = keep;
            }
            ui.typed.push(char::from_digit(d, 10).unwrap_or('0'));
            ui.typed.clone()
        };
        let n: i32 = typed.parse().unwrap_or(0);
        let (hard_min, hard_max) = field.limits();
        let mut edit = ed.edit.clone();
        edit.values[i] = (n >= hard_min).then(|| n.min(hard_max));
        let advance = typed.len() >= max_len || n.saturating_mul(10) > r.max;
        if advance && i + 1 < count {
            edit.focus = (i + 1) as u8;
            state.borrow_mut().forms.date.reset_typing();
        }
        self.commit_fields(el, &ed, edit);
    }

    /// Primary press on a focused date/time input: the indicator opens the
    /// picker, elsewhere the nearest field takes focus.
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
            .min_by(|a, b| {
                let d = |&(_, x0, x1): &(usize, f32, f32)| {
                    if pos.x < x0 {
                        x0 - pos.x
                    } else if pos.x > x1 {
                        pos.x - x1
                    } else {
                        0.0
                    }
                };
                d(a).total_cmp(&d(b))
            })
            .map(|f| f.0);
        if let Some(i) = hit {
            self.focus_segment(el, &ed, i);
        }
    }

    /// `EngineCommand::PickerReply`.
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
            let color =
                forms::kind(&st.doc, el) == Some(forms::Kind::Input(InputType::Color));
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
                self.fire(el, "input", true, false, lumen_common::script::EventDetail::None);
            }
            let now = forms::value(&state.borrow().doc, el).unwrap_or_default();
            if close && now != opened {
                self.fire(el, "change", true, false, lumen_common::script::EventDetail::None);
            }
        } else if changed {
            self.fire_input_change(el);
        }
    }
}
