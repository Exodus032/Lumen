//! Form controls on the engine side (PLAN.md §9.2): keyboard editing and
//! its event sequence (`keypress` → `beforeinput` → edit → `input`),
//! pointer selection, activation behaviours (checkbox/radio
//! pre-activation, buttons, labels, selects, ranges), implicit
//! submission, interactive validation, submission and reset events,
//! clipboard and select-popup round trips, autofocus.
//!
//! The document state is never borrowed across a dispatch.

use std::ops::Range;
use std::time::{Duration, Instant};

use lumen_common::dom::NodeId;
use lumen_common::forms::{InputType, TextSelection};
use lumen_common::geom::Point;
use lumen_common::msg::{EngineEvent, Key, KeyEvent, Modifiers, MouseButton, NamedKey};
use lumen_common::script::{
    DomEvent, EventDetail, EventTarget, InputKind, MediaControl, MouseDetail,
};

use crate::editing;
use crate::engine::{Content, Engine};
use crate::fields::{self, Drag};
use crate::forms::{self, ButtonType, Kind};
use crate::input::{browser_chord, is_focusable, key_event};
use crate::state::DocState;

/// Type-ahead in a select restarts after this pause.
const TYPEAHEAD_RESET: Duration = Duration::from_secs(1);

/// Computes the replaced range and the inserted text from the current
/// value and selection (`None`: nothing to do).
type EditOp<'a> = dyn Fn(&str, TextSelection) -> Option<(Range<usize>, String)> + 'a;

/// What pre-activation did, to undo it when `click` is canceled.
enum Pre {
    None,
    Checkbox { checked: bool, indeterminate: bool },
    Radio { previous: Option<NodeId>, was: bool },
}

/// A synthetic click (keyboard, label forwarding, implicit submission).
fn synthetic_detail(modifiers: Modifiers) -> MouseDetail {
    MouseDetail {
        pos: Point::ZERO,
        button: MouseButton::Left,
        buttons: 0,
        modifiers,
        related: None,
        click_count: 0,
    }
}

/// The selected part of `value`.
fn selected(value: &str, sel: TextSelection) -> &str {
    &value[sel.start as usize..sel.end as usize]
}

/// Line breaks and number filtering for text arriving in a control.
pub(crate) fn prepare_insert(st: &DocState, el: NodeId, text: &str) -> String {
    match forms::kind(&st.doc, el) {
        Some(Kind::Textarea) => editing::normalize_lf(text),
        Some(Kind::Input(InputType::Number)) => text
            .chars()
            .filter(|&c| editing::is_number_char(c))
            .collect(),
        _ => editing::line_breaks_to_spaces(text),
    }
}

/// `maxlength` in UTF-16 code units, when it applies.
pub(crate) fn max_length(st: &DocState, el: NodeId) -> Option<usize> {
    if matches!(
        forms::kind(&st.doc, el),
        Some(Kind::Input(InputType::Number))
    ) {
        return None;
    }
    st.doc
        .element(el)?
        .attr("maxlength")?
        .trim()
        .parse::<usize>()
        .ok()
}

/// Replace the selection by `text`, truncated to what `maxlength` allows.
pub(crate) fn insertion(
    max: Option<usize>,
    text: String,
) -> impl Fn(&str, TextSelection) -> Option<(Range<usize>, String)> {
    move |value: &str, sel: TextSelection| {
        let mut text = text.clone();
        if let Some(max) = max {
            let kept = editing::utf16_len(value) - editing::utf16_len(selected(value, sel));
            text = editing::truncate_utf16(&text, max.saturating_sub(kept)).to_owned();
        }
        if text.is_empty() && sel.is_collapsed() {
            return None;
        }
        Some((sel.start as usize..sel.end as usize, text))
    }
}

/// The nearest caret stop at/after (`forward`) or at/before `target`.
fn snap(
    g: Option<&lumen_common::layout::TextControlGeometry>,
    target: usize,
    forward: bool,
) -> usize {
    let Some(g) = g else { return target };
    let stops = g
        .lines
        .iter()
        .flat_map(|l| l.stops.iter().map(|s| s.0 as usize));
    let found = if forward {
        stops.filter(|&o| o >= target).min()
    } else {
        stops.filter(|&o| o <= target).max()
    };
    found.unwrap_or(target)
}
/// The `<details>` whose summary `n` is (its first `<summary>` child).
fn details_of_summary(st: &DocState, n: NodeId) -> Option<NodeId> {
    let doc = &st.doc;
    if !doc.element(n)?.is("summary") {
        return None;
    }
    let details = doc.node(n).parent()?;
    let first = doc
        .children(details)
        .find(|&c| doc.element(c).is_some_and(|e| e.is("summary")));
    (doc.element(details)?.is("details") && first == Some(n)).then_some(details)
}

fn has_activation(st: &DocState, n: NodeId) -> bool {
    let doc = &st.doc;
    let Some(el) = doc.element(n) else {
        return false;
    };
    if (el.is("a") || el.is("area")) && el.has_attr("href") {
        return true;
    }
    match forms::kind_of(el) {
        Some(Kind::Input(t)) => {
            t.is_checkable()
                || matches!(
                    t,
                    InputType::Submit
                        | InputType::Image
                        | InputType::Reset
                        | InputType::File
                        | InputType::Color
                )
        }
        Some(Kind::Button) => true,
        _ => el.is("label") || details_of_summary(st, n).is_some(),
    }
}

impl Engine {
    // --- event helpers -----------------------------------------------------------------

    pub(crate) fn fire(
        &mut self,
        node: NodeId,
        event_type: &'static str,
        bubbles: bool,
        cancelable: bool,
        detail: EventDetail,
    ) -> bool {
        self.dispatch(
            EventTarget::Node(node),
            DomEvent {
                event_type,
                bubbles,
                cancelable,
                detail,
            },
        )
    }

    /// `beforeinput` (cancelable; returns whether canceled) or `input`.
    fn fire_input(
        &mut self,
        node: NodeId,
        before: bool,
        kind: InputKind,
        data: Option<char>,
    ) -> bool {
        let event_type = if before { "beforeinput" } else { "input" };
        self.fire(
            node,
            event_type,
            true,
            before,
            EventDetail::Input { kind, data },
        )
    }

    /// `input` (plain `Event`) then `change` — checkboxes, radios, selects, ranges.
    pub(crate) fn fire_input_change(&mut self, node: NodeId) {
        self.fire(node, "input", true, false, EventDetail::None);
        self.fire(node, "change", true, false, EventDetail::None);
    }

    fn fire_change(&mut self, node: NodeId) {
        self.fire(node, "change", true, false, EventDetail::None);
    }

    /// The focused element if it is a form control.
    pub(crate) fn focused_control(&self) -> Option<(NodeId, Kind)> {
        let state = self.state()?;
        let st = state.borrow();
        let f = st.doc.focused()?;
        Some((f, forms::kind(&st.doc, f)?))
    }

    /// Fire the `change` owed after focus moved without the page (script
    /// `focus()`/`blur()`, node removal) and sync page-private state.
    pub(crate) fn reconcile_focus_events(&mut self) {
        self.check_composition_focus();
        self.date_focus_reconciled();
        let Some(state) = self.state() else { return };
        let owed = state.borrow_mut().reconcile_focus();
        if let Some(el) = owed {
            self.fire_change(el);
        }
    }

    /// Scroll `element` into view: every scroll-container ancestor (nearest
    /// first) and then the document viewport.
    pub(crate) fn scroll_into_view(&mut self, element: NodeId) {
        let Some(state) = self.state() else { return };
        let point = state.borrow_mut().scroll_into_view_all(
            element,
            lumen_common::script::ScrollAlignment::Nearest,
            lumen_common::script::ScrollAlignment::Nearest,
        );
        if let Some(point) = point
            && point != self.scroll
        {
            self.emit(EngineEvent::ScrollTo(point));
        }
    }

    /// Run pending `pattern` checks through the script context (never
    /// creating one); returns whether flags were re-synced.
    pub(crate) fn refresh_patterns(&mut self) -> bool {
        let Content::Page(page) = &mut self.content else {
            return false;
        };
        let misses = std::mem::take(&mut page.state.borrow_mut().forms.pattern_misses);
        if misses.is_empty() {
            return false;
        }
        let results: Vec<Option<bool>> = match page.script.as_ref() {
            Some(script) => {
                let mut ctx = script.borrow_mut();
                misses
                    .iter()
                    .map(|(_, pattern, value)| ctx.pattern_matches(pattern, value))
                    .collect()
            }
            None => vec![None; misses.len()],
        };
        let mut st = page.state.borrow_mut();
        for ((id, pattern, value), result) in misses.into_iter().zip(results) {
            st.forms.patterns.store(id, pattern, value, result);
        }
        st.sync_forms_flags();
        true
    }

    // --- keyboard --------------------------------------------------------------------------

    /// Keys for a focused form control after an uncanceled `keydown`:
    /// `Some(consumed)`, or `None` when the control does not handle the key.
    pub(crate) fn control_key(&mut self, key: KeyEvent) -> Option<bool> {
        let (el, kind) = self.focused_control()?;
        if kind.is_date_time() || kind == Kind::Input(InputType::Color) {
            return self.date_key(el, key);
        }
        if kind.is_text() {
            if kind == Kind::Textarea {
                return self.text_key(el, kind, key);
            }
            if let Some(consumed) = self.autofill_key(key) {
                return Some(consumed);
            }
            let handled = self.text_key(el, kind, key);
            if kind != Kind::Input(InputType::Number) {
                self.autofill_after_key(key);
            }
            return handled;
        }
        match kind {
            Kind::Select => self.select_key(el, key),
            Kind::Input(InputType::Range) => self.range_key(el, key),
            Kind::Input(InputType::Checkbox | InputType::Radio) => {
                self.checkable_key(el, kind, key)
            }
            k if forms::is_button(k) || k == Kind::Input(InputType::File) => match key.key {
                Key::Character(' ') | Key::Named(NamedKey::Enter) => {
                    if key.key == Key::Named(NamedKey::Enter)
                        && self.dispatch(EventTarget::Node(el), key_event("keypress", key))
                    {
                        return Some(true);
                    }
                    self.synthetic_click(el, key.modifiers);
                    Some(true)
                }
                _ => None,
            },
            _ => None,
        }
    }

    fn text_key(&mut self, el: NodeId, kind: Kind, key: KeyEvent) -> Option<bool> {
        let m = key.modifiers;
        let ctrl = m.ctrl || m.meta;
        let shift = m.shift;
        let textarea = kind == Kind::Textarea;
        // Browser shortcuts stay unhandled (the shell runs them, as Chrome's
        // editor leaves them to the browser): Alt chords (Alt+Left = Back,
        // Alt+D), function keys and Ctrl chords that are no editing command.
        if browser_chord(key) {
            return None;
        }
        match key.key {
            Key::Named(NamedKey::Tab) => return None,
            Key::Named(NamedKey::ArrowLeft) => self.move_horizontal(el, false, ctrl, shift),
            Key::Named(NamedKey::ArrowRight) => self.move_horizontal(el, true, ctrl, shift),
            Key::Named(k @ (NamedKey::ArrowUp | NamedKey::ArrowDown)) => {
                let dir = if k == NamedKey::ArrowUp { -1 } else { 1 };
                if textarea {
                    self.move_vertical(el, dir, false, shift);
                } else if kind == Kind::Input(InputType::Number) {
                    self.step_number(el, f64::from(dir));
                } else {
                    self.move_to_end(el, dir > 0, shift);
                }
            }
            Key::Named(k @ (NamedKey::PageUp | NamedKey::PageDown)) if textarea => {
                self.move_vertical(el, if k == NamedKey::PageUp { -1 } else { 1 }, true, shift);
            }
            Key::Named(k @ (NamedKey::Home | NamedKey::End)) => {
                if ctrl || !textarea {
                    self.move_to_end(el, k == NamedKey::End, shift);
                } else {
                    self.move_line_edge(el, k == NamedKey::End, shift);
                }
            }
            Key::Named(NamedKey::Backspace) => self.delete(el, true, ctrl),
            Key::Named(NamedKey::Delete) if shift && !ctrl => self.copy(el, true),
            Key::Named(NamedKey::Delete) => self.delete(el, false, ctrl),
            Key::Named(NamedKey::Insert) if ctrl => self.copy(el, false),
            Key::Named(NamedKey::Insert) if shift => self.request_paste(el),
            Key::Named(NamedKey::Enter) => {
                if !textarea {
                    self.autofill_provisional(el);
                }
                if self.dispatch(EventTarget::Node(el), key_event("keypress", key)) {
                    return Some(true);
                }
                if textarea {
                    let Some(state) = self.state() else {
                        return Some(true);
                    };
                    let max = max_length(&state.borrow(), el);
                    self.edit(
                        el,
                        InputKind::InsertLineBreak,
                        None,
                        &insertion(max, "\n".to_owned()),
                        false,
                    );
                } else {
                    self.implicit_submission(el);
                }
            }
            Key::Character(c) if ctrl => match c.to_ascii_lowercase() {
                'a' => {
                    let Some(state) = self.state() else {
                        return Some(true);
                    };
                    let len = state.borrow().text_state(el).0.len();
                    self.user_select(el, editing::selection(0, len));
                }
                'c' => self.copy(el, false),
                'x' => self.copy(el, true),
                'v' => self.request_paste(el),
                'z' => self.history(el, shift),
                'y' => self.history(el, true),
                _ if !m.alt => return None,
                // AltGr (Ctrl+Alt) characters type; their keydown is used.
                _ => {}
            },
            _ => {}
        }
        Some(true)
    }

    /// Committed character input: `keypress`, then insertion into a
    /// focused text control or type-ahead in a select.
    pub(crate) fn text_input(&mut self, ch: char) {
        if ch.is_control() || std::mem::take(&mut self.text_suppressed) {
            return;
        }
        let Some(target) = self.key_target() else {
            return;
        };
        let key = KeyEvent {
            key: Key::Character(ch),
            modifiers: Modifiers::default(),
            repeat: false,
        };
        if self.dispatch(target, key_event("keypress", key)) {
            return;
        }
        if self.rich_text_input(ch) {
            return;
        }
        let Some((el, kind)) = self.focused_control() else {
            return;
        };
        if kind.is_date_time() {
            self.date_char(el, ch);
            return;
        }
        if kind.is_text() {
            if kind == Kind::Input(InputType::Number) && !editing::is_number_char(ch) {
                return;
            }
            let Some(state) = self.state() else { return };
            let max = max_length(&state.borrow(), el);
            self.edit(
                el,
                InputKind::InsertText,
                Some(ch),
                &insertion(max, ch.to_string()),
                true,
            );
        } else if kind == Kind::Select {
            self.typeahead(el, ch);
        }
    }

    // --- editing ----------------------------------------------------------------------------

    /// One user edit with its `beforeinput`/`input` events. `op` runs on
    /// the value as it is before and after `beforeinput` (listeners may
    /// have changed it).
    pub(crate) fn edit(
        &mut self,
        el: NodeId,
        kind: InputKind,
        data: Option<char>,
        op: &EditOp<'_>,
        typing: bool,
    ) -> bool {
        let Some(state) = self.state() else {
            return false;
        };
        {
            let st = state.borrow();
            if !st.is_editable_text(el) {
                return false;
            }
            let (value, sel) = st.text_state(el);
            if op(&value, sel).is_none() {
                return false;
            }
        }
        if self.fire_input(el, true, kind, data) {
            return false;
        }
        {
            let mut st = state.borrow_mut();
            if !st.is_editable_text(el) {
                return false;
            }
            let (value, sel) = st.text_state(el);
            let Some((range, text)) = op(&value, sel) else {
                return false;
            };
            st.apply_edit(el, range, &text, typing);
        }
        self.fire_input(el, false, kind, data);
        self.autofill_query(lumen_common::autofill::Trigger::Typing);
        true
    }

    fn delete(&mut self, el: NodeId, backward: bool, word: bool) {
        let kind = match (backward, word) {
            (true, false) => InputKind::DeleteContentBackward,
            (true, true) => InputKind::DeleteWordBackward,
            (false, false) => InputKind::DeleteContentForward,
            (false, true) => InputKind::DeleteWordForward,
        };
        let op = move |value: &str, sel: TextSelection| {
            if !sel.is_collapsed() {
                return Some((sel.start as usize..sel.end as usize, String::new()));
            }
            let at = sel.start as usize;
            let range = match (backward, word) {
                (true, false) => editing::prev_char(value, at)..at,
                (true, true) => editing::prev_word(value, at)..at,
                (false, false) => at..editing::next_grapheme(value, at),
                (false, true) => at..editing::next_word(value, at),
            };
            (!range.is_empty()).then_some((range, String::new()))
        };
        self.edit(el, kind, None, &op, false);
    }

    fn history(&mut self, el: NodeId, redo: bool) {
        let Some(state) = self.state() else { return };
        {
            let st = state.borrow();
            if !st.is_editable_text(el) || !st.can_step_history(el, redo) {
                return;
            }
        }
        let kind = if redo {
            InputKind::HistoryRedo
        } else {
            InputKind::HistoryUndo
        };
        if self.fire_input(el, true, kind, None) {
            return;
        }
        if state.borrow_mut().step_history(el, redo) {
            self.fire_input(el, false, kind, None);
        }
    }

    /// ↑/↓ in a number field: step, clamp, `input` (`change` on blur).
    fn step_number(&mut self, el: NodeId, dir: f64) {
        let Some(state) = self.state() else { return };
        {
            let mut st = state.borrow_mut();
            if !st.is_editable_text(el) {
                return;
            }
            let Some(element) = st.doc.element(el) else {
                return;
            };
            let range = forms::number_range(element);
            let (value, _) = st.text_state(el);
            let current = forms::parse_number(&value).unwrap_or(range.base);
            let step = range.step.unwrap_or(1.0);
            let next = forms::format_number(forms::clamp_to_range(&range, current + dir * step));
            if next == value {
                return;
            }
            st.apply_edit(el, 0..value.len(), &next, false);
        }
        self.fire(el, "input", true, false, EventDetail::None);
    }

    // --- selection ---------------------------------------------------------------------------

    /// A user selection change; `select` fires when it ends non-collapsed.
    fn user_select(&mut self, el: NodeId, sel: TextSelection) {
        let Some(state) = self.state() else { return };
        let changed = {
            let mut st = state.borrow_mut();
            let changed = st.select_text(el, sel);
            // A key that leaves the selection where it was (End at the line
            // end) keeps the column ↑/↓ aim for, as in Chrome.
            if changed && let Some(s) = st.forms.session.as_mut() {
                s.goal_x = None;
            }
            changed
        };
        if changed && !sel.is_collapsed() {
            self.fire(el, "select", true, false, EventDetail::None);
        }
    }

    fn move_horizontal(&mut self, el: NodeId, right: bool, word: bool, extend: bool) {
        let Some(state) = self.state() else { return };
        let new = {
            let st = state.borrow();
            let (value, sel) = st.text_state(el);
            let focus = sel.focus() as usize;
            let target = if !extend && !word && !sel.is_collapsed() {
                if right {
                    sel.end as usize
                } else {
                    sel.start as usize
                }
            } else if word {
                if right {
                    editing::next_word(&value, focus)
                } else {
                    editing::prev_word(&value, focus)
                }
            } else if right {
                snap(st.geometry(el), editing::next_grapheme(&value, focus), true)
            } else {
                snap(
                    st.geometry(el),
                    editing::prev_grapheme(&value, focus),
                    false,
                )
            };
            if extend {
                editing::selection(sel.anchor() as usize, target)
            } else {
                TextSelection::caret(editing::to_u32(target))
            }
        };
        self.user_select(el, new);
    }

    fn move_to_end(&mut self, el: NodeId, end: bool, extend: bool) {
        let Some(state) = self.state() else { return };
        let new = {
            let st = state.borrow();
            let (value, sel) = st.text_state(el);
            let target = if end { value.len() } else { 0 };
            if extend {
                editing::selection(sel.anchor() as usize, target)
            } else {
                TextSelection::caret(editing::to_u32(target))
            }
        };
        self.user_select(el, new);
    }

    /// Home/End in a textarea: the visual line's edges.
    fn move_line_edge(&mut self, el: NodeId, end: bool, extend: bool) {
        let Some(state) = self.state() else { return };
        let new = {
            let mut st = state.borrow_mut();
            st.update_style();
            st.flush_layout();
            let (value, sel) = st.text_state(el);
            let focus = sel.focus();
            let target = match st.geometry(el) {
                Some(g) => fields::caret_line(g, focus)
                    .and_then(|i| {
                        let stops = &g.lines[i].stops;
                        if end { stops.last() } else { stops.first() }
                    })
                    .map_or(focus as usize, |s| s.0 as usize),
                None => {
                    let (s, e) = editing::paragraph_at(&value, focus as usize);
                    if end { e } else { s }
                }
            };
            if extend {
                editing::selection(sel.anchor() as usize, target)
            } else {
                TextSelection::caret(editing::to_u32(target))
            }
        };
        self.user_select(el, new);
    }

    /// ↑/↓ (or a page of lines) in a textarea, keeping the goal x.
    fn move_vertical(&mut self, el: NodeId, dir: i32, page: bool, extend: bool) {
        let Some(state) = self.state() else { return };
        let (new, goal) = {
            let mut st = state.borrow_mut();
            st.update_style();
            st.flush_layout();
            let (value, sel) = st.text_state(el);
            let focus = sel.focus();
            let goal = st.forms.session.as_ref().and_then(|s| s.goal_x);
            let (target, goal) = match st.geometry(el) {
                Some(g) if !g.lines.is_empty() => {
                    let idx = fields::caret_line(g, focus).unwrap_or(0);
                    let x = goal.unwrap_or_else(|| fields::caret_x(&g.lines[idx], focus));
                    let step = if page {
                        let h = g.lines[idx].height.max(1.0);
                        ((g.clip.height / h).floor() as i32).max(1)
                    } else {
                        1
                    };
                    let to = idx as i32 + dir * step;
                    let target = if to < 0 {
                        0
                    } else if to as usize >= g.lines.len() {
                        value.len()
                    } else {
                        fields::nearest_stop(&g.lines[to as usize], x)
                            .map_or(focus as usize, |o| o as usize)
                    };
                    (target, Some(x))
                }
                _ => {
                    // No geometry (not rendered): move by paragraphs.
                    let (start, end) = editing::paragraph_at(&value, focus as usize);
                    let column = focus as usize - start;
                    let target = if dir < 0 {
                        if start == 0 {
                            0
                        } else {
                            let (ps, pe) = editing::paragraph_at(&value, start - 1);
                            editing::floor_char(&value, (ps + column).min(pe))
                        }
                    } else if end >= value.len() {
                        value.len()
                    } else {
                        let (ns, ne) = editing::paragraph_at(&value, end + 1);
                        editing::floor_char(&value, (ns + column).min(ne))
                    };
                    (target, None)
                }
            };
            let new = if extend {
                editing::selection(sel.anchor() as usize, target)
            } else {
                TextSelection::caret(editing::to_u32(target))
            };
            (new, goal)
        };
        self.user_select(el, new);
        if let Some(s) = state.borrow_mut().forms.session.as_mut() {
            s.goal_x = goal;
        }
    }

    // --- clipboard -----------------------------------------------------------------------------

    /// Copy (or cut) the selection: `copy`/`cut` event → `SetClipboard`
    /// (+ `deleteByCut`). Password fields refuse both.
    fn copy(&mut self, el: NodeId, cut: bool) {
        let Some(state) = self.state() else { return };
        let (text, refused) = {
            let st = state.borrow();
            let (value, sel) = st.text_state(el);
            let password = matches!(
                forms::kind(&st.doc, el),
                Some(Kind::Input(InputType::Password))
            );
            (
                selected(&value, sel).to_owned(),
                password || (cut && !st.is_editable_text(el)),
            )
        };
        if refused {
            return;
        }
        let event = if cut { "cut" } else { "copy" };
        if self.fire(el, event, true, true, EventDetail::Clipboard) || text.is_empty() {
            return;
        }
        self.emit(EngineEvent::SetClipboard(text));
        if cut {
            let op = |_: &str, sel: TextSelection| {
                (!sel.is_collapsed()).then(|| (sel.start as usize..sel.end as usize, String::new()))
            };
            self.edit(el, InputKind::DeleteByCut, None, &op, false);
        }
    }

    fn request_paste(&mut self, el: NodeId) {
        let Some(state) = self.state() else { return };
        {
            let mut st = state.borrow_mut();
            if !st.is_editable_text(el) {
                return;
            }
            st.forms.paste = Some(el);
        }
        self.emit(EngineEvent::RequestPaste);
    }

    /// `EngineCommand::Paste`: `paste` event, then `insertFromPaste`. A
    /// paste arriving after focus moved away is dropped.
    pub(crate) fn paste(&mut self, text: String) {
        if self.focus_frame.is_some() && self.paste_frame(&text) {
            return;
        }
        if self.rich_paste(&text) {
            return;
        }
        let Some(state) = self.state() else { return };
        let el = {
            let mut st = state.borrow_mut();
            let target = st.forms.paste.take();
            match target {
                Some(el) if st.doc.focused() == Some(el) => el,
                _ => return,
            }
        };
        state.borrow_mut().forms.clipboard = Some(text.clone());
        if !self.fire(el, "paste", true, true, EventDetail::Clipboard) {
            let (prepared, max) = {
                let st = state.borrow();
                (prepare_insert(&st, el, &text), max_length(&st, el))
            };
            self.edit(
                el,
                InputKind::InsertFromPaste,
                None,
                &insertion(max, prepared),
                false,
            );
        }
        state.borrow_mut().forms.clipboard = None;
    }

    // --- pointer -------------------------------------------------------------------------------

    /// Primary-button press on a control (after `mousedown` and focus):
    /// caret placement/selection, popup, list box, range.
    pub(crate) fn control_mouse_down(&mut self, element: NodeId, pos: Point, modifiers: Modifiers) {
        let Some(state) = self.state() else { return };
        let (control, kind) = {
            let st = state.borrow();
            let doc = &st.doc;
            let found = std::iter::once(element)
                .chain(doc.ancestors(element))
                .find_map(|n| match forms::kind(doc, n)? {
                    k @ (Kind::Input(_) | Kind::Textarea | Kind::Select) => Some((n, k)),
                    _ => None,
                });
            let Some(found) = found else { return };
            if doc.focused() != Some(found.0) {
                return;
            }
            found
        };
        if kind.is_text() {
            self.text_press(control, kind, pos, modifiers.shift);
            if self.pointer.count <= 1 {
                self.autofill_press(control, pos);
            }
        } else if kind.is_date_time() {
            self.date_mouse_down(control, pos);
        } else if kind == Kind::Select {
            let dropdown = forms::is_dropdown(&state.borrow().doc, control);
            if dropdown {
                self.open_popup(control);
            } else {
                let option = {
                    let st = state.borrow();
                    std::iter::once(element)
                        .chain(st.doc.ancestors(element))
                        .take_while(|&n| n != control)
                        .find(|&n| st.doc.element(n).is_some_and(|e| e.is("option")))
                };
                if let Some(option) = option {
                    self.listbox_click(control, option, modifiers);
                }
            }
        } else if kind == Kind::Input(InputType::Range) {
            let start = forms::value(&state.borrow().doc, control).unwrap_or_default();
            state.borrow_mut().forms.drag = Some(Drag::Range {
                element: control,
                start,
            });
            self.range_from_pos(control, pos);
        }
    }

    fn text_press(&mut self, el: NodeId, kind: Kind, pos: Point, shift: bool) {
        let Some(state) = self.state() else { return };
        let count = self.pointer.count;
        let mut st = state.borrow_mut();
        st.update_style();
        st.flush_layout();
        let (value, sel) = st.text_state(el);
        let pos = st.to_layout_space(el, pos);
        let offset = st
            .geometry(el)
            .and_then(|g| fields::hit_offset(g, pos))
            .map_or(value.len(), |o| o as usize);
        let new = match count {
            0 | 1 if shift => editing::selection(sel.anchor() as usize, offset),
            0 | 1 => TextSelection::caret(editing::to_u32(offset)),
            2 => {
                let (s, e) = editing::word_at(&value, offset);
                editing::selection(s, e)
            }
            _ if kind == Kind::Textarea => {
                let (s, e) = editing::paragraph_at(&value, offset);
                editing::selection(s, e)
            }
            _ => editing::selection(0, value.len()),
        };
        st.forms.drag = Some(Drag::Text {
            element: el,
            anchor: new.anchor(),
            start: sel,
        });
        if let Some(s) = st.forms.session.as_mut() {
            s.goal_x = None;
        }
        st.select_text(el, new);
    }

    /// Pointer moved with the primary button held: extend a text selection
    /// (layout keeps the focus end in view) or drag a range thumb.
    pub(crate) fn control_mouse_move(&mut self, pos: Point) {
        let Some(state) = self.state() else { return };
        let range = {
            let mut st = state.borrow_mut();
            match &st.forms.drag {
                Some(Drag::Text {
                    element, anchor, ..
                }) => {
                    let (el, anchor) = (*element, *anchor);
                    st.update_style();
                    st.flush_layout();
                    let pos = st.to_layout_space(el, pos);
                    let offset = st.geometry(el).and_then(|g| fields::hit_offset(g, pos));
                    if let Some(offset) = offset {
                        st.select_text(el, editing::selection(anchor as usize, offset as usize));
                    }
                    None
                }
                Some(Drag::Range { element, .. }) => Some(*element),
                None => None,
            }
        };
        if let Some(el) = range {
            self.range_from_pos(el, pos);
        }
    }

    /// Primary button released: `select` after a selecting drag, `change`
    /// after a range drag.
    pub(crate) fn control_mouse_up(&mut self) {
        let Some(state) = self.state() else { return };
        let drag = state.borrow_mut().forms.drag.take();
        match drag {
            Some(Drag::Text { element, start, .. }) => {
                let sel = state.borrow().text_selection(element);
                if let Some(sel) = sel
                    && sel != start
                    && !sel.is_collapsed()
                {
                    self.fire(element, "select", true, false, EventDetail::None);
                }
            }
            Some(Drag::Range { element, start }) => {
                let now = forms::value(&state.borrow().doc, element);
                if now.is_some_and(|v| v != start) {
                    self.fire_change(element);
                }
            }
            None => {}
        }
    }

    // --- ranges ------------------------------------------------------------------------------

    fn set_range(&mut self, el: NodeId, value: f64) -> bool {
        let Some(state) = self.state() else {
            return false;
        };
        let mut st = state.borrow_mut();
        let before = forms::value(&st.doc, el);
        forms::set_value(&mut st.doc, el, &forms::format_number(value));
        let after = forms::value(&st.doc, el);
        st.sync_control(el);
        before != after
    }

    fn range_from_pos(&mut self, el: NodeId, pos: Point) {
        let Some(state) = self.state() else { return };
        let value = {
            let mut st = state.borrow_mut();
            st.update_style();
            st.flush_layout();
            let pos = st.to_layout_space(el, pos);
            let Some(fragment) = st.layout.first_fragment_for(el) else {
                return;
            };
            let content = fragment.content_box();
            let Some(element) = st.doc.element(el) else {
                return;
            };
            let r = forms::number_range(element);
            let (min, max) = (r.min.unwrap_or(0.0), r.max.unwrap_or(100.0));
            let fraction = if content.width > 0.0 {
                ((pos.x - content.x) / content.width).clamp(0.0, 1.0)
            } else {
                0.0
            };
            min + f64::from(fraction) * (max - min)
        };
        if self.set_range(el, value) {
            self.fire(el, "input", true, false, EventDetail::None);
        }
    }

    fn range_key(&mut self, el: NodeId, key: KeyEvent) -> Option<bool> {
        let state = self.state()?;
        let target = {
            let st = state.borrow();
            let r = forms::number_range(st.doc.element(el)?);
            let (min, max) = (r.min.unwrap_or(0.0), r.max.unwrap_or(100.0));
            let step = r.step.unwrap_or(1.0);
            let current = forms::value(&st.doc, el)
                .and_then(|v| forms::parse_number(&v))
                .unwrap_or(min);
            let big = step.max((max - min) / 10.0);
            match key.key {
                Key::Named(NamedKey::ArrowLeft | NamedKey::ArrowDown) => current - step,
                Key::Named(NamedKey::ArrowRight | NamedKey::ArrowUp) => current + step,
                Key::Named(NamedKey::Home) => min,
                Key::Named(NamedKey::End) => max,
                Key::Named(NamedKey::PageUp) => current + big,
                Key::Named(NamedKey::PageDown) => current - big,
                _ => return None,
            }
        };
        if self.set_range(el, target) {
            self.fire_input_change(el);
        }
        Some(true)
    }

    // --- selects ------------------------------------------------------------------------------

    /// Make exactly `chosen` selected (dirty); `true` if selectedness changed.
    fn choose_options(&mut self, select: NodeId, chosen: &[NodeId]) -> bool {
        let Some(state) = self.state() else {
            return false;
        };
        let mut st = state.borrow_mut();
        let opts = forms::options(&st.doc, select);
        let before: Vec<bool> = opts
            .iter()
            .map(|&o| forms::is_selected(&st.doc, o))
            .collect();
        st.doc.control_mut(select).dirty_checked = true;
        for &o in &opts {
            st.doc.set_element_state(
                o,
                lumen_common::dom::ElementState::CHECKED,
                chosen.contains(&o),
            );
        }
        st.sync_control(select);
        let after: Vec<bool> = opts
            .iter()
            .map(|&o| forms::is_selected(&st.doc, o))
            .collect();
        before != after
    }

    fn open_popup(&mut self, select: NodeId) {
        let Some(state) = self.state() else { return };
        let popup = state.borrow_mut().open_popup(select);
        if let Some(popup) = popup {
            self.emit(EngineEvent::SelectPopup(Some(popup)));
        }
    }

    /// `EngineCommand::SelectPopupReply`: stale replies (select gone,
    /// options changed) are ignored.
    pub(crate) fn popup_reply(&mut self, index: Option<usize>) {
        let Some(state) = self.state() else { return };
        let chosen = {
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
        if self.choose_options(chosen.0, &[chosen.1]) {
            self.fire_input_change(chosen.0);
        }
    }

    fn select_key(&mut self, el: NodeId, key: KeyEvent) -> Option<bool> {
        let state = self.state()?;
        let dropdown = forms::is_dropdown(&state.borrow().doc, el);
        let open = match key.key {
            Key::Named(NamedKey::ArrowDown | NamedKey::ArrowUp) => dropdown && key.modifiers.alt,
            Key::Named(NamedKey::F(4)) | Key::Character(' ') => dropdown,
            _ => false,
        };
        if open {
            if key.key == Key::Character(' ') {
                self.text_suppressed = true;
            }
            self.open_popup(el);
            return Some(true);
        }
        let target = {
            let st = state.borrow();
            let enabled: Vec<NodeId> = forms::options(&st.doc, el)
                .into_iter()
                .filter(|&o| !forms::is_disabled(&st.doc, o))
                .collect();
            if enabled.is_empty() {
                return match key.key {
                    Key::Named(NamedKey::Tab) => None,
                    _ => Some(false),
                };
            }
            let current = enabled
                .iter()
                .rposition(|&o| forms::is_selected(&st.doc, o));
            let size = forms::display_size(&st.doc, el).max(1) as usize;
            let last = enabled.len() - 1;
            let index = match key.key {
                Key::Named(NamedKey::ArrowDown) => current.map_or(0, |c| (c + 1).min(last)),
                Key::Named(NamedKey::ArrowUp) => current.map_or(0, |c| c.saturating_sub(1)),
                Key::Named(NamedKey::Home) => 0,
                Key::Named(NamedKey::End) => last,
                Key::Named(NamedKey::PageDown) => current.map_or(0, |c| (c + size).min(last)),
                Key::Named(NamedKey::PageUp) => current.map_or(0, |c| c.saturating_sub(size)),
                Key::Named(NamedKey::Tab) => return None,
                _ => return Some(false),
            };
            enabled[index]
        };
        state.borrow_mut().forms.listbox_anchor = Some(target);
        if self.choose_options(el, &[target]) {
            self.fire_input_change(el);
        }
        Some(true)
    }

    /// Type-ahead on a focused select: select the next option whose label
    /// starts with the typed prefix.
    fn typeahead(&mut self, el: NodeId, ch: char) {
        let Some(state) = self.state() else { return };
        let target = {
            let mut st = state.borrow_mut();
            let now = Instant::now();
            let mut buffer = match st.forms.typeahead.take() {
                Some((b, at)) if now.duration_since(at) < TYPEAHEAD_RESET => b,
                _ => String::new(),
            };
            buffer.extend(ch.to_lowercase());
            st.forms.typeahead = Some((buffer.clone(), now));
            let opts: Vec<NodeId> = forms::options(&st.doc, el)
                .into_iter()
                .filter(|&o| !forms::is_disabled(&st.doc, o))
                .collect();
            if opts.is_empty() {
                return;
            }
            let current = opts.iter().position(|&o| forms::is_selected(&st.doc, o));
            let start = match current {
                Some(c) if buffer.chars().count() == 1 => c + 1,
                Some(c) => c,
                None => 0,
            };
            (0..opts.len())
                .map(|i| opts[(start + i) % opts.len()])
                .find(|&o| {
                    forms::option_label(&st.doc, o)
                        .to_lowercase()
                        .starts_with(&buffer)
                })
        };
        if let Some(option) = target
            && self.choose_options(el, &[option])
        {
            self.fire_input_change(el);
        }
    }

    fn listbox_click(&mut self, select: NodeId, option: NodeId, modifiers: Modifiers) {
        let Some(state) = self.state() else { return };
        let chosen = {
            let mut st = state.borrow_mut();
            if forms::is_disabled(&st.doc, option) {
                return;
            }
            let opts = forms::options(&st.doc, select);
            let multiple = forms::is_multiple(&st.doc, select);
            let ctrl = modifiers.ctrl || modifiers.meta;
            let chosen: Vec<NodeId> = if multiple && ctrl {
                opts.iter()
                    .copied()
                    .filter(|&o| forms::is_selected(&st.doc, o) != (o == option))
                    .collect()
            } else if multiple && modifiers.shift && st.forms.listbox_anchor.is_some() {
                let anchor = st
                    .forms
                    .listbox_anchor
                    .and_then(|a| opts.iter().position(|&o| o == a));
                let at = opts.iter().position(|&o| o == option);
                match (anchor, at) {
                    (Some(a), Some(b)) => opts[a.min(b)..=a.max(b)]
                        .iter()
                        .copied()
                        .filter(|&o| !forms::is_disabled(&st.doc, o))
                        .collect(),
                    _ => vec![option],
                }
            } else {
                vec![option]
            };
            if !modifiers.shift {
                st.forms.listbox_anchor = Some(option);
            }
            chosen
        };
        if self.choose_options(select, &chosen) {
            self.fire_input_change(select);
        }
    }

    // --- checkboxes, radios, buttons ------------------------------------------------------

    fn checkable_key(&mut self, el: NodeId, kind: Kind, key: KeyEvent) -> Option<bool> {
        match key.key {
            Key::Character(' ') => {
                self.synthetic_click(el, key.modifiers);
                Some(true)
            }
            Key::Named(NamedKey::Enter) => {
                if !self.dispatch(EventTarget::Node(el), key_event("keypress", key)) {
                    self.implicit_submission(el);
                }
                Some(true)
            }
            Key::Named(
                k @ (NamedKey::ArrowDown
                | NamedKey::ArrowRight
                | NamedKey::ArrowUp
                | NamedKey::ArrowLeft),
            ) if kind == Kind::Input(InputType::Radio) => {
                let next = {
                    let state = self.state()?;
                    let st = state.borrow();
                    let group: Vec<NodeId> = forms::radio_group(&st.doc, el)
                        .into_iter()
                        .filter(|&r| r == el || !forms::is_disabled(&st.doc, r))
                        .collect();
                    let i = group.iter().position(|&r| r == el)?;
                    let forward = matches!(k, NamedKey::ArrowDown | NamedKey::ArrowRight);
                    let n = group.len();
                    group[if forward {
                        (i + 1) % n
                    } else {
                        (i + n - 1) % n
                    }]
                };
                if next != el {
                    self.move_focus(Some(next), true);
                    self.synthetic_click(next, Modifiers::default());
                }
                Some(true)
            }
            _ => None,
        }
    }

    /// A click fired by the page itself (keyboard, label, implicit
    /// submission), with activation behaviour.
    pub(crate) fn synthetic_click(&mut self, el: NodeId, modifiers: Modifiers) -> bool {
        self.activation_click(el, synthetic_detail(modifiers), None, false)
    }

    /// Dispatch `click` at `target` with the activation behaviour of the
    /// nearest activatable inclusive ancestor: checkbox/radio
    /// pre-activation (reverted when canceled, else `input` + `change`),
    /// submit/image/reset buttons, label forwarding, links. Clicks on
    /// disabled controls are not dispatched. Returns whether the click was
    /// canceled (or suppressed).
    pub(crate) fn activation_click(
        &mut self,
        target: NodeId,
        detail: MouseDetail,
        pos: Option<Point>,
        from_label: bool,
    ) -> bool {
        let Some(state) = self.state() else {
            return false;
        };
        let (act, kind, blocked) = {
            let st = state.borrow();
            let doc = &st.doc;
            let chain: Vec<NodeId> = crate::input::event_path(doc, target)
                .filter(|&n| doc.node(n).is_element())
                .collect();
            let blocked = chain.iter().any(|&n| {
                matches!(
                    forms::kind(doc, n),
                    Some(Kind::Input(_) | Kind::Button | Kind::Select | Kind::Textarea)
                ) && forms::is_disabled(doc, n)
            });
            let act = chain.iter().copied().find(|&n| has_activation(&st, n));
            (act, act.and_then(|a| forms::kind(doc, a)), blocked)
        };
        if blocked {
            return true;
        }
        let pre = match (act, kind) {
            (Some(el), Some(Kind::Input(InputType::Checkbox))) => {
                let mut st = state.borrow_mut();
                let state_now = st.doc.element_state(el);
                let checked = state_now.contains(lumen_common::dom::ElementState::CHECKED);
                let indeterminate =
                    state_now.contains(lumen_common::dom::ElementState::INDETERMINATE);
                forms::set_checked(&mut st.doc, el, !checked);
                st.doc
                    .set_element_state(el, lumen_common::dom::ElementState::INDETERMINATE, false);
                st.sync_forms_flags();
                Pre::Checkbox {
                    checked,
                    indeterminate,
                }
            }
            (Some(el), Some(Kind::Input(InputType::Radio))) => {
                let mut st = state.borrow_mut();
                let previous = forms::radio_group(&st.doc, el)
                    .into_iter()
                    .find(|&r| forms::is_checked(&st.doc, r));
                let was = previous == Some(el);
                forms::set_checked(&mut st.doc, el, true);
                st.sync_forms_flags();
                Pre::Radio { previous, was }
            }
            _ => Pre::None,
        };
        let prevented = self.dispatch_mouse(target, "click", true, detail);
        if let Some((element, action)) = self.media_control_click(target, pos) {
            self.with_script(|ctx| ctx.media_control(element, action));
        }
        let Some(act) = act else {
            return prevented;
        };
        if prevented {
            let mut st = state.borrow_mut();
            match pre {
                Pre::Checkbox {
                    checked,
                    indeterminate,
                } => {
                    forms::set_checked(&mut st.doc, act, checked);
                    st.doc.set_element_state(
                        act,
                        lumen_common::dom::ElementState::INDETERMINATE,
                        indeterminate,
                    );
                    st.sync_forms_flags();
                }
                Pre::Radio { previous, .. } => {
                    match previous {
                        Some(p) => forms::set_checked(&mut st.doc, p, true),
                        None => forms::set_checked(&mut st.doc, act, false),
                    }
                    st.sync_forms_flags();
                }
                Pre::None => {}
            }
            return true;
        }
        match (pre, kind) {
            (Pre::Checkbox { .. }, _) | (Pre::Radio { was: false, .. }, _) => {
                self.fire_input_change(act);
            }
            (Pre::Radio { was: true, .. }, _) => {}
            (Pre::None, Some(Kind::Input(InputType::Submit | InputType::Image) | Kind::Button)) => {
                let (form, kind_ok, coords) = {
                    let mut st = state.borrow_mut();
                    let form = forms::form_owner(&st.doc, act);
                    let button_type = st.doc.element(act).map(forms::button_type);
                    let kind_ok = match kind {
                        Some(Kind::Button) => button_type,
                        Some(Kind::Input(InputType::Submit | InputType::Image)) => {
                            Some(ButtonType::Submit)
                        }
                        _ => None,
                    };
                    let coords = match (pos, kind) {
                        (Some(p), Some(Kind::Input(InputType::Image))) => st
                            .border_box(act)
                            .map_or((0, 0), |r| ((p.x - r.x) as i32, (p.y - r.y) as i32)),
                        _ => (0, 0),
                    };
                    (form, kind_ok, coords)
                };
                match (form, kind_ok) {
                    (Some(form), Some(ButtonType::Submit)) => {
                        self.submit_user(form, Some(act), coords);
                    }
                    (Some(form), Some(ButtonType::Reset)) => self.reset_user(form),
                    _ => {}
                }
            }
            (Pre::None, Some(Kind::Input(InputType::Reset))) => {
                let form = forms::form_owner(&state.borrow().doc, act);
                if let Some(form) = form {
                    self.reset_user(form);
                }
            }
            // A user click or key press: the shell opens its file chooser.
            (Pre::None, Some(Kind::Input(InputType::File))) => {
                state.borrow_mut().request_files(act);
            }
            // … or the color chooser.
            (Pre::None, Some(Kind::Input(InputType::Color))) => {
                state.borrow_mut().open_picker(act);
            }
            (Pre::None, None) => {
                let (is_label, details) = {
                    let st = state.borrow();
                    let is_label = st.doc.element(act).is_some_and(|e| e.is("label"));
                    (is_label, details_of_summary(&st, act))
                };
                if is_label {
                    if !from_label {
                        self.label_activation(act, target, detail);
                    }
                } else if let Some(details) = details {
                    // `<summary>`: toggle its `<details>` (JS on or off).
                    let mut st = state.borrow_mut();
                    // The attribute change queues the `toggle` event.
                    if st.doc.element(details).is_some_and(|e| e.has_attr("open")) {
                        st.doc.remove_attribute(details, "open");
                    } else {
                        st.doc.set_attribute(details, "open", "");
                    }
                } else {
                    self.activate_link(act, detail.button, detail.modifiers);
                }
            }
            _ => {}
        }
        false
    }

    /// Native-controls action for a click inside a `<video controls>` or
    /// `<audio controls>` (play/pause, mute, seek); `None` elsewhere.
    fn media_control_click(
        &mut self,
        target: NodeId,
        pos: Option<Point>,
    ) -> Option<(NodeId, MediaControl)> {
        let pos = pos?;
        let state = self.state()?;
        let (element, content) = {
            let mut st = state.borrow_mut();
            st.update_style();
            st.flush_layout();
            let element = crate::input::event_path(&st.doc, target).find(|&n| {
                st.doc
                    .element(n)
                    .is_some_and(|e| (e.is("video") || e.is("audio")) && e.has_attr("controls"))
            })?;
            let content = st.layout.first_fragment_for(element)?.content_box();
            (element, content)
        };
        let layout = lumen_common::media::controls_layout(content);
        let action = if layout.play.contains(pos) {
            MediaControl::TogglePlay
        } else if layout.mute.contains(pos) {
            MediaControl::ToggleMute
        } else if layout.track.contains(pos) {
            let width = layout.track.width.max(1.0);
            MediaControl::Seek(f64::from(
                (pos.x - layout.track.x).clamp(0.0, width) / width,
            ))
        } else if content.contains(pos) {
            MediaControl::TogglePlay
        } else {
            return None;
        };
        Some((element, action))
    }

    /// A click on a `<label>` (not on interactive content inside it, nor on
    /// its control): focus a text control/select, click the control.
    fn label_activation(&mut self, label: NodeId, target: NodeId, detail: MouseDetail) {
        let Some(state) = self.state() else { return };
        let (control, focus) = {
            let st = state.borrow();
            let doc = &st.doc;
            let Some(control) = forms::labeled_control(doc, label) else {
                return;
            };
            let path: Vec<NodeId> = crate::input::event_path(doc, target)
                .take_while(|&n| n != label)
                .collect();
            if path.contains(&control) || path.iter().any(|&n| forms::is_interactive(doc, n)) {
                return;
            }
            // Chrome focuses any focusable labeled control (checkboxes and
            // radios too), before the synthetic click.
            let focus = doc.element(control).is_some_and(is_focusable);
            (control, focus)
        };
        if focus {
            self.move_focus(Some(control), false);
        }
        let synthetic = MouseDetail {
            click_count: 0,
            ..detail
        };
        self.activation_click(control, synthetic, None, true);
    }

    // --- submission ------------------------------------------------------------------------

    /// Enter in a field: `change` if the value moved, then a click on the
    /// default button, or a direct submission when no submit button exists
    /// and at most one field blocks implicit submission.
    pub(crate) fn implicit_submission(&mut self, el: NodeId) {
        let Some(state) = self.state() else { return };
        let changed = state.borrow_mut().commit_value(el);
        if changed {
            self.fire_change(el);
        }
        let (form, button, blockers) = {
            let st = state.borrow();
            let Some(form) = forms::form_owner(&st.doc, el) else {
                return;
            };
            (
                form,
                forms::default_button(&st.doc, form).map(|b| (b, forms::is_disabled(&st.doc, b))),
                forms::implicit_submission_blockers(&st.doc, form),
            )
        };
        match button {
            Some((button, false)) => {
                self.synthetic_click(button, Modifiers::default());
            }
            Some((_, true)) => {}
            None if blockers <= 1 => self.submit_user(form, None, (0, 0)),
            None => {}
        }
    }

    /// User-initiated submission: interactive validation (`invalid`
    /// events, focus + bubble on the first unhandled one), then `submit`
    /// (cancelable), then the navigation.
    pub(crate) fn submit_user(
        &mut self,
        form: NodeId,
        submitter: Option<NodeId>,
        coords: (i32, i32),
    ) {
        let Some(state) = self.state() else { return };
        let novalidate = {
            let mut st = state.borrow_mut();
            if st.forms.submitting == Some(form) || !st.doc.is_connected(form) {
                return;
            }
            if st.submission_blocked(form, submitter) {
                return;
            }
            st.doc
                .element(form)
                .is_some_and(|e| e.has_attr("novalidate"))
                || submitter
                    .and_then(|s| st.doc.element(s))
                    .is_some_and(|e| e.has_attr("formnovalidate"))
        };
        if !novalidate {
            state.borrow_mut().sync_forms_pending();
            self.refresh_patterns();
            let invalid = forms::invalid_controls(&state.borrow().doc, form);
            if !invalid.is_empty() {
                let mut shown = false;
                for el in invalid {
                    let canceled = self.fire(el, "invalid", false, true, EventDetail::None);
                    if !canceled && !shown {
                        shown = true;
                        self.move_focus(Some(el), true);
                        self.scroll_into_view(el);
                        state.borrow_mut().show_bubble(el);
                    }
                }
                return;
            }
        }
        {
            let mut st = state.borrow_mut();
            st.forms.submitting = Some(form);
            st.forms.deferred_submit = false;
        }
        let canceled = self.fire(
            form,
            "submit",
            true,
            true,
            EventDetail::Submit { submitter },
        );
        let mut st = state.borrow_mut();
        st.forms.submitting = None;
        let deferred = std::mem::take(&mut st.forms.deferred_submit);
        if canceled && !deferred {
            return;
        }
        let submitter = if canceled { None } else { submitter };
        st.sync_forms_pending();
        st.submit_now(form, submitter, coords);
    }

    /// Reset button: `reset` event (cancelable), then the reset algorithm.
    fn reset_user(&mut self, form: NodeId) {
        if self.fire(form, "reset", true, true, EventDetail::None) {
            return;
        }
        if let Some(state) = self.state() {
            state.borrow_mut().reset_now(form);
        }
    }

    // --- autofocus -----------------------------------------------------------------------

    /// After `DOMContentLoaded`: focus the first connected focusable
    /// `[autofocus]` element unless something has focus or the URL targets
    /// a fragment.
    pub(crate) fn autofocus(&mut self) {
        let Some(state) = self.state() else { return };
        let candidate = {
            let mut st = state.borrow_mut();
            st.sync_forms_pending();
            let doc = &st.doc;
            if doc.focused().is_some() || doc.target().is_some() {
                return;
            }
            forms::autofocus_candidates(doc)
                .into_iter()
                .find(|&n| doc.element(n).is_some_and(is_focusable))
        };
        if let Some(el) = candidate {
            self.move_focus(Some(el), true);
            self.scroll_into_view(el);
        }
    }
}
