//! The document side of form controls (PLAN.md §9.2): flag sync driven by
//! the change log (also mid-task for `ScriptHost::form_sync`), the
//! page-private state of the focused control (undo history, "value at
//! focus"), selections, edits, used-scroll write-back, the caret protocol
//! (`TextInput`) and the `ScriptHost` form operations that need more than
//! one call into [`crate::forms`]. Nothing here dispatches events: that is
//! the engine's job (`controls.rs`), so host methods never re-enter script.

use std::ops::Range;

use lumen_common::csp::{Directive, FetchCheck};
use lumen_common::dom::{ChangeLog, Document, DomChange, ElementState, NodeId};
use lumen_common::forms::{EntryValue, InputType, TextSelection};
use lumen_common::geom::{Point, Rect};
use lumen_common::layout::{CaretLine, FragmentId, TextControlGeometry};
use lumen_common::msg::{
    ConsoleLevel, ConsoleMessage, EngineEvent, SelectPopup, SelectPopupItem, TextInputState,
    ValidationMessage,
};
use lumen_common::net::Initiator;
use lumen_common::script::{DomEvent, EventDetail, EventTarget, ScriptHost};
use lumen_common::security::Sandbox;
use lumen_common::style::Color;

use crate::editing::{self, History};
use crate::forms::{self, Kind, PatternMiss, Patterns, Plan};
use crate::state::{DocState, Task};
use crate::targets::{Opening, opens_alone, own_referrer_policy};

/// Attributes whose change can alter form-derived flags or values.
const FORM_ATTRS: [&str; 19] = [
    "checked",
    "selected",
    "value",
    "disabled",
    "readonly",
    "required",
    "placeholder",
    "type",
    "multiple",
    "min",
    "max",
    "step",
    "pattern",
    "minlength",
    "maxlength",
    "form",
    "name",
    "size",
    "id",
];

/// Page-private state of the focused text control; dropped on blur.
#[derive(Debug)]
pub(crate) struct EditSession {
    pub element: NodeId,
    /// For `change` on blur.
    pub value_at_focus: String,
    /// The user edited since focus (script writes do not count).
    pub edited: bool,
    pub history: History,
    /// Horizontal position kept across ↑/↓ moves.
    pub goal_x: Option<f32>,
}

/// An open drop-down list: items map back to options (`None` = group heading).
#[derive(Debug)]
pub(crate) struct Popup {
    pub select: NodeId,
    pub items: Vec<Option<NodeId>>,
}

/// A held primary button on a control.
#[derive(Debug)]
pub(crate) enum Drag {
    /// Extending a text selection from `anchor`.
    Text {
        element: NodeId,
        anchor: u32,
        /// Selection when the press began (`select` fires if it changed).
        start: TextSelection,
    },
    /// Dragging a range thumb; `change` fires on release if the value moved.
    Range { element: NodeId, start: String },
    /// Selecting in a list box; `input` and `change` fire on release if the
    /// selection differs from `before`.
    ListBox { select: NodeId, before: Vec<NodeId> },
}

/// Page-private form state of one document (never in `Document`).
#[derive(Debug, Default)]
pub(crate) struct FormUi {
    pub session: Option<EditSession>,
    pub popup: Option<Popup>,
    /// The select whose page-drawn picker is open.
    pub base_picker: Option<NodeId>,
    pub drag: Option<Drag>,
    /// The control a `RequestPaste` was sent for.
    pub paste: Option<NodeId>,
    /// The number of the `FileChooser` sent and the file input it is for (one
    /// at a time).
    pub file_chooser: Option<(u64, NodeId)>,
    /// The text of the paste being dispatched (`clipboard_text`).
    pub clipboard: Option<String>,
    /// Last `TextInput` sent.
    pub text_input: Option<TextInputState>,
    pub patterns: Patterns,
    /// Pattern checks the engine still has to run.
    pub pattern_misses: Vec<PatternMiss>,
    /// Entries of the pending change log already checked by the form sync.
    log_seen: usize,
    overflow_seen: bool,
    /// The form whose `submit` event is being dispatched.
    pub submitting: Option<NodeId>,
    /// `form.submit()` was called during that event.
    pub deferred_submit: bool,
    /// What the next submission of a form sends instead of its controls'
    /// entries (a `formdata` listener changed them).
    pub entries: Option<(NodeId, Vec<(String, EntryValue)>)>,
    pub select: crate::selects::SelectUi,
    /// The native control with the keyboard focus inside the focused media
    /// element.
    pub media: Option<(NodeId, lumen_common::media::MediaPart)>,
    /// Suggestions, browser-filled fields, login forms.
    pub autofill: crate::autofill::AutofillUi,
    /// Date/time editor typing and the open picker.
    pub date: crate::datetime::DateUi,
}

impl FormUi {
    /// The change log was drained: nothing of it is pending any more.
    pub fn log_drained(&mut self) {
        self.log_seen = 0;
        self.overflow_seen = false;
    }

    /// A recycled node loses its page-private state.
    pub fn purge(&mut self, node: NodeId) {
        if self.session.as_ref().is_some_and(|s| s.element == node) {
            self.session = None;
        }
        let dragged = match &self.drag {
            Some(Drag::Text { element, .. } | Drag::Range { element, .. }) => *element == node,
            Some(Drag::ListBox { select, .. }) => *select == node,
            None => false,
        };
        if dragged {
            self.drag = None;
        }
        if self.paste == Some(node) {
            self.paste = None;
        }
        if self.file_chooser.is_some_and(|c| c.1 == node) {
            self.file_chooser = None;
        }
        self.select.purge(node);
        self.media.take_if(|m| m.0 == node);
        self.autofill.purge(node);
        self.patterns.remove(node);
        self.date.purge(node);
    }
}

/// `node` or an ancestor (in its tree) whose children feed form state:
/// forms (owned controls, validity), fieldsets (disabled descendants),
/// option lists, datalists, `<textarea>` text and outputs.
fn form_context(doc: &Document, node: NodeId) -> bool {
    std::iter::once(node).chain(doc.ancestors(node)).any(|a| {
        doc.element(a).is_some_and(|e| {
            matches!(
                e.name.as_str(),
                "form"
                    | "fieldset"
                    | "select"
                    | "datalist"
                    | "optgroup"
                    | "option"
                    | "textarea"
                    | "output"
                    | "label"
            )
        })
    })
}

/// Whether logged change `changes[i]` can alter form flags. Child-list
/// changes count inside a form context, or when a subtree inserted by
/// them holds a control: pages that interleave unrelated DOM churn with
/// geometry reads must not rescan every control on each read.
fn form_relevant(doc: &Document, changes: &[DomChange], i: usize) -> bool {
    match &changes[i] {
        DomChange::Children { parent } | DomChange::Texts { parent, .. } => {
            form_context(doc, *parent)
                || changes[i + 1..]
                    .iter()
                    .map_while(|c| match c {
                        DomChange::Inserted { node } => Some(*node),
                        _ => None,
                    })
                    .any(|n| {
                        std::iter::once(n)
                            .chain(doc.shadow_including_descendants(n))
                            .any(|d| forms::kind(doc, d).is_some())
                    })
        }
        DomChange::Text { node, .. } => doc.node(*node).parent().is_some_and(|p| {
            std::iter::once(p).chain(doc.ancestors(p)).any(|a| {
                doc.element(a)
                    .is_some_and(|e| e.is("textarea") || e.is("option"))
            })
        }),
        DomChange::Attribute { element, name, .. } => {
            &**name == "contenteditable"
                || (FORM_ATTRS.contains(&&**name) && forms::kind(doc, *element).is_some())
        }
        DomChange::State { .. }
        | DomChange::Recycled { .. }
        | DomChange::Inserted { .. }
        | DomChange::Removed { .. } => false,
    }
}

/// The line of `g` the caret at `offset` is drawn on (a soft-wrapped
/// line's end belongs to the next line).
pub(crate) fn caret_line(g: &TextControlGeometry, offset: u32) -> Option<usize> {
    let n = g.lines.len();
    (0..n)
        .find(|&i| {
            let line = &g.lines[i];
            let end = line.stops.last().map_or(0, |s| s.0);
            let next_start = g
                .lines
                .get(i + 1)
                .and_then(|l| l.stops.first())
                .map(|s| s.0);
            offset <= end && !(offset == end && next_start == Some(end))
        })
        .or(n.checked_sub(1))
}

/// The x of the caret at `offset` on `line` (nearest stop at or before it).
pub(crate) fn caret_x(line: &CaretLine, offset: u32) -> f32 {
    line.stops
        .iter()
        .take_while(|s| s.0 <= offset)
        .last()
        .or(line.stops.first())
        .map_or(0.0, |s| s.1)
}

/// The caret stop nearest to `x` on `line`.
pub(crate) fn nearest_stop(line: &CaretLine, x: f32) -> Option<u32> {
    line.stops
        .iter()
        .min_by(|a, b| (a.1 - x).abs().total_cmp(&(b.1 - x).abs()))
        .map(|s| s.0)
}

/// The caret offset nearest to a document point.
pub(crate) fn hit_offset(g: &TextControlGeometry, pos: Point) -> Option<u32> {
    let line = g
        .lines
        .iter()
        .find(|l| pos.y < l.top + l.height)
        .or(g.lines.last())?;
    nearest_stop(line, pos.x)
}

impl DocState {
    // --- flag sync ------------------------------------------------------------------

    /// Full form sync now, after the values of several controls changed.
    pub fn sync_forms(&mut self) {
        self.sync_forms_flags();
        self.invalidate_layout();
    }

    /// [`Self::sync_forms`] after a change to `element`'s value or
    /// selection only (relaid out alone when it is a text control).
    pub fn sync_control(&mut self, element: NodeId) {
        self.sync_forms_flags();
        self.invalidate_control(element);
    }

    /// Form sync after a change that shows only through the flags of the
    /// controls (`:checked`, `:invalid`, …), which log themselves.
    pub(crate) fn sync_forms_flags(&mut self) {
        let misses = forms::sync(&mut self.doc, &self.forms.patterns);
        self.forms.pattern_misses.extend(misses);
        self.mark_log_seen();
    }

    fn mark_log_seen(&mut self) {
        if let Some(log) = self.doc.pending_changes() {
            self.forms.log_seen = log.changes.len();
            self.forms.overflow_seen = log.overflowed;
        }
    }

    /// Sync the form flags if DOM changes logged since the last check can
    /// affect them (`ScriptHost::form_sync`, every rendering update).
    pub fn sync_forms_pending(&mut self) {
        let Some(log) = self.doc.pending_changes() else {
            return;
        };
        if !self.needs_form_sync(log) {
            self.mark_log_seen();
            return;
        }
        let misses = forms::sync(&mut self.doc, &self.forms.patterns);
        self.forms.pattern_misses.extend(misses);
        self.mark_log_seen();
    }

    /// [`Self::sync_forms_pending`], and the tree `element` is in when script
    /// has not inserted it yet (its changes are not logged).
    pub fn sync_forms_around(&mut self, element: NodeId) {
        self.sync_forms_pending();
        if !self.doc.is_connected(element) {
            let root = forms::tree_root(&self.doc, element);
            let misses = forms::sync_tree(&mut self.doc, root, &self.forms.patterns);
            self.forms.pattern_misses.extend(misses);
        }
    }

    fn needs_form_sync(&self, log: &ChangeLog) -> bool {
        if log.overflowed {
            return !self.forms.overflow_seen;
        }
        let changes = log.changes.get(self.forms.log_seen..).unwrap_or(&[]);
        (0..changes.len()).any(|i| form_relevant(&self.doc, changes, i))
    }

    /// After a layout: keep the used scroll of the focused text control.
    pub(crate) fn store_used_scroll(&mut self) {
        if let Some(g) = &self.layout.text_control {
            let (element, scroll) = (g.element, g.scroll);
            if self
                .doc
                .control(element)
                .is_some_and(|c| c.scroll != scroll)
            {
                self.doc.control_mut(element).scroll = scroll;
            }
        }
    }

    /// Close the popup of a select that left the document.
    pub(crate) fn check_popup(&mut self) {
        if let Some(popup) = &self.forms.popup
            && !self.doc.is_connected(popup.select)
        {
            self.forms.popup = None;
            self.out.emit(EngineEvent::SelectPopup(None));
        }
    }

    // --- values and selections ----------------------------------------------------

    /// The selection of a text control, clamped to its value.
    pub fn text_selection(&self, element: NodeId) -> Option<TextSelection> {
        if !forms::is_text_control(&self.doc, element) {
            return None;
        }
        let value = forms::raw_value(&self.doc, element);
        let sel = self
            .doc
            .control(element)
            .map_or(TextSelection::default(), |c| c.selection);
        Some(editing::clamp_selection(&value, sel))
    }

    /// The displayed value and selection of a text control.
    pub fn text_state(&self, element: NodeId) -> (String, TextSelection) {
        let value = forms::raw_value(&self.doc, element).into_owned();
        let sel = self.text_selection(element).unwrap_or_default();
        (value, sel)
    }

    /// Whether the user may edit `element`'s value now.
    pub fn is_editable_text(&self, element: NodeId) -> bool {
        forms::is_text_control(&self.doc, element)
            && self
                .doc
                .element_state(element)
                .contains(ElementState::READ_WRITE)
    }

    /// The focused text control's layout geometry, when current.
    pub fn geometry(&self, element: NodeId) -> Option<&TextControlGeometry> {
        if self.layout_dirty {
            return None;
        }
        self.layout
            .text_control
            .as_deref()
            .filter(|g| g.element == element)
    }

    /// Set a text control's selection (script or user). A caret move that
    /// stays visible in the current layout only updates the caret
    /// (`TextInput`); anything else relayouts. Returns whether it changed.
    pub fn select_text(&mut self, element: NodeId, sel: TextSelection) -> bool {
        let value = forms::raw_value(&self.doc, element);
        let sel = editing::clamp_selection(&value, sel);
        let old = self.text_selection(element).unwrap_or_default();
        if old == sel && self.doc.control(element).is_some() {
            return false;
        }
        self.doc.control_mut(element).selection = sel;
        if self.doc.focused() != Some(element) {
            return old != sel;
        }
        let visible = old.is_collapsed()
            && sel.is_collapsed()
            && self.geometry(element).is_some_and(|g| {
                caret_line(g, sel.focus()).is_some_and(|i| {
                    let line = &g.lines[i];
                    let x = caret_x(line, sel.focus());
                    x >= g.clip.x
                        && x <= g.clip.max_x()
                        && line.top >= g.clip.y
                        && line.top + line.height <= g.clip.max_y()
                })
            });
        if visible {
            self.sync_text_input();
        } else {
            self.invalidate_control(element);
        }
        old != sel
    }

    /// Replace `range` of the value by `text` (a user edit): caret after
    /// the insertion, value dirty, undo step recorded.
    pub fn apply_edit(&mut self, element: NodeId, range: Range<usize>, text: &str, typing: bool) {
        let (mut value, before) = self.text_state(element);
        let removed = value[range.clone()].to_owned();
        value.replace_range(range.clone(), text);
        let after = TextSelection::caret(editing::to_u32(range.start + text.len()));
        if let Some(session) = self.forms.session.as_mut().filter(|s| s.element == element) {
            session
                .history
                .record(range.start, &removed, text, before, after, typing);
            session.edited = true;
            session.goal_x = None;
        }
        let state = self.doc.control_mut(element);
        state.value = Some(value);
        state.dirty_value = true;
        state.selection = after;
        self.autofill_cleared(element);
        self.sync_control(element);
    }

    /// Whether the focused control's history can undo (`redo`: redo).
    pub fn can_step_history(&self, element: NodeId, redo: bool) -> bool {
        self.forms
            .session
            .as_ref()
            .filter(|s| s.element == element)
            .is_some_and(|s| {
                if redo {
                    s.history.can_redo()
                } else {
                    s.history.can_undo()
                }
            })
    }

    /// Undo/redo one step; returns whether the value changed.
    pub fn step_history(&mut self, element: NodeId, redo: bool) -> bool {
        let mut value = forms::raw_value(&self.doc, element).into_owned();
        let Some(session) = self.forms.session.as_mut().filter(|s| s.element == element) else {
            return false;
        };
        let sel = if redo {
            session.history.redo(&mut value)
        } else {
            session.history.undo(&mut value)
        };
        let Some(sel) = sel else { return false };
        session.edited = true;
        session.goal_x = None;
        let state = self.doc.control_mut(element);
        state.value = Some(value);
        state.dirty_value = true;
        state.selection = sel;
        self.sync_control(element);
        true
    }

    /// `value =` from script: sanitized, dirty, caret at the end; clears
    /// the undo history and becomes the new "value at focus".
    pub fn script_set_value(&mut self, element: NodeId, value: &str) -> bool {
        self.sync_forms_pending();
        let ok = forms::set_value(&mut self.doc, element, value);
        if let Some(session) = self.forms.session.as_mut().filter(|s| s.element == element) {
            session.history.clear();
            session.value_at_focus = forms::raw_value(&self.doc, element).into_owned();
        }
        self.autofill_cleared(element);
        self.sync_control(element);
        ok
    }

    /// Ask the shell for files for file input `element` (activation with a
    /// user gesture; detached inputs too, as script-created ones are often
    /// clicked without being inserted). `false` when `element` is no
    /// enabled file input or a chooser is already open.
    pub fn request_files(&mut self, element: NodeId) -> bool {
        if self.forms.file_chooser.is_some()
            || forms::kind(&self.doc, element) != Some(Kind::Input(InputType::File))
            || forms::is_disabled(&self.doc, element)
        {
            return false;
        }
        let Some(request) = self.doc.element(element).map(forms::chooser_request) else {
            return false;
        };
        self.forms.file_chooser = Some((request.id, element));
        self.emit(EngineEvent::FileChooser(request));
        true
    }

    pub fn custom_validity(&mut self, element: NodeId, message: &str) {
        let message = (!message.is_empty()).then(|| Box::<str>::from(message));
        if message.is_none() && self.doc.control(element).is_none() {
            return;
        }
        self.doc.control_mut(element).custom_validity = message;
        if self.doc.control(element).is_some_and(|c| c.is_default()) {
            self.doc.remove_control(element);
        }
        self.sync_forms_flags();
    }

    // --- submission and reset ------------------------------------------------------

    /// This document navigates itself to a `javascript:` URL: it runs here
    /// as a task.
    pub(crate) fn queue_script_url(&mut self, url: lumen_common::Url) {
        self.tasks.push_back(Task::JavascriptUrl {
            url,
            activation: self.activation(),
        });
    }

    /// Whether the frame's sandbox forbids submitting `form` (without
    /// `allow-forms`); the console says so.
    pub(crate) fn submission_blocked(&mut self, form: NodeId, submitter: Option<NodeId>) -> bool {
        if !self.doc.is_sandboxed(Sandbox::FORMS) {
            return false;
        }
        let action = forms::action(&self.doc, form, submitter);
        self.out.emit(EngineEvent::Console(ConsoleMessage {
            level: ConsoleLevel::Error,
            text: format!(
                "Blocked form submission to '{}' because the form's frame is sandboxed and the 'allow-forms' permission is not set.",
                action.map(String::from).unwrap_or_default()
            ),
            source: None,
        }));
        true
    }

    /// Submit without events or validation: `OpenUrl` (popup policy of
    /// `ScriptHost::emit` applies) or a queued `javascript:` task.
    pub fn submit_now(&mut self, form: NodeId, submitter: Option<NodeId>, coords: (i32, i32)) {
        if !self.doc.is_connected(form) || self.submission_blocked(form, submitter) {
            return;
        }
        let boundary = forms::new_boundary();
        let changed = self.forms.entries.take().filter(|(f, _)| *f == form);
        let changed = changed.map(|(_, entries)| entries);
        match forms::plan_submission(&self.doc, form, submitter, coords, &boundary, changed) {
            Some(Plan::Open { url, target, post }) => {
                let mut url = url;
                if let Some(csp) = self.doc.csp.clone() {
                    let mut check = FetchCheck::new(csp.clone(), Directive::FormAction);
                    check.source.0 = self.doc.url.to_string();
                    if !check.allows(&url, None) {
                        return;
                    }
                    url = csp.upgraded(&url).unwrap_or(url);
                }
                let gesture = self.forms.autofill.submitted();
                if let Some(submitted) = crate::autofill::submitted(&self.doc, form, gesture) {
                    self.out.emit(EngineEvent::Autofill(
                        lumen_common::autofill::AutofillEvent::Submitted(submitted),
                    ));
                }
                let mut initiator = self.client().initiator;
                if let Initiator::Origin(source) = &mut initiator {
                    source.form = Some(self.doc.url.as_str().into());
                }
                let element = self.doc.element(form);
                if let Some(policy) = element.and_then(own_referrer_policy) {
                    initiator.refer_with(policy);
                }
                let noopener = opens_alone(element.and_then(|e| e.attr("rel")), &target);
                self.open(Opening {
                    url,
                    post,
                    target,
                    noopener,
                    initiator,
                });
            }
            Some(Plan::JavaScript(url)) => {
                let allowed = self
                    .doc
                    .csp
                    .as_ref()
                    .is_none_or(|csp| csp.allows_script_action(&url, self.doc.url.as_str()));
                if allowed {
                    self.queue_script_url(url);
                }
            }
            None => {}
        }
    }

    /// The reset algorithm without the event.
    pub fn reset_now(&mut self, form: NodeId) {
        self.sync_forms_pending();
        forms::reset(&mut self.doc, form);
        if let Some(session) = &mut self.forms.session {
            session.history.clear();
        }
        self.sync_forms();
    }

    // --- focus -------------------------------------------------------------------------

    /// End the editing session; returns the control owed a `change` event
    /// (the user changed its value since focus).
    pub fn end_session(&mut self) -> Option<NodeId> {
        let session = self.forms.session.take()?;
        let el = session.element;
        (session.edited
            && self.doc.is_connected(el)
            && forms::raw_value(&self.doc, el) != session.value_at_focus.as_str())
        .then_some(el)
    }

    /// The user committed the value (Enter): `change` is owed if it moved
    /// since focus; the new value becomes the reference.
    pub fn commit_value(&mut self, element: NodeId) -> bool {
        let value = forms::raw_value(&self.doc, element).into_owned();
        let Some(session) = self.forms.session.as_mut().filter(|s| s.element == element) else {
            return false;
        };
        let changed = session.edited && value != session.value_at_focus;
        session.value_at_focus = value;
        session.edited = false;
        changed
    }

    /// Bring page-private state in line with `Document::focused` (which
    /// script may move too): close a popup or drop a pending paste whose
    /// control lost focus, end/begin the text editing session. Returns the
    /// control owed a `change` event.
    pub fn reconcile_focus(&mut self) -> Option<NodeId> {
        let focused = self.doc.focused();
        if let Some(popup) = &self.forms.popup
            && Some(popup.select) != focused
        {
            self.forms.popup = None;
            self.out.emit(EngineEvent::SelectPopup(None));
        }
        if self.forms.paste.is_some() && self.forms.paste != focused {
            self.forms.paste = None;
        }
        self.media_focus_changed(focused);
        self.autofill_focus_changed(focused);
        self.picker_focus_changed(focused);
        let text_focus = focused.filter(|&f| forms::is_text_control(&self.doc, f));
        if self.forms.session.as_ref().map(|s| s.element) == text_focus {
            return None;
        }
        self.forms.drag = None;
        let owed = self.end_session();
        if let Some(el) = text_focus {
            let value = forms::raw_value(&self.doc, el).into_owned();
            let state = self.doc.control_mut(el);
            if state.selection == TextSelection::default() {
                state.selection = TextSelection::caret(editing::to_u32(value.len()));
            }
            self.forms.session = Some(EditSession {
                element: el,
                value_at_focus: value,
                edited: false,
                history: History::default(),
                goal_x: None,
            });
            self.invalidate_control(el);
        }
        owed
    }

    /// Where to scroll so `element` is in view (`None`: already visible or
    /// not rendered).
    pub fn scroll_target(&mut self, element: NodeId) -> Option<Point> {
        self.update_style();
        self.flush_layout();
        let rect = self.layout.visual_rect(element)?;
        let (top, height) = (self.viewport.scroll.y, self.viewport.size.height);
        if rect.y >= top && rect.max_y() <= top + height {
            return None;
        }
        let y = (rect.y - (height - rect.height) / 2.0).max(0.0);
        Some(Point::new(self.viewport.scroll.x, y))
    }

    /// The border box of `element`'s first fragment.
    pub fn border_box(&mut self, element: NodeId) -> Option<Rect> {
        self.update_style();
        self.flush_layout();
        self.layout.visual_rect(element)
    }

    /// Show the validation bubble for an invalid control (+ a console line).
    pub fn show_bubble(&mut self, element: NodeId) {
        let mut misses = Vec::new();
        let text = forms::validity(&self.doc, element, &self.forms.patterns, &mut misses).message;
        let at = self
            .doc
            .control(element)
            .and_then(|c| c.internals.as_ref()?.anchor)
            .unwrap_or(element);
        let Some(anchor) = self.border_box(at) else {
            return;
        };
        self.out.emit(EngineEvent::Console(ConsoleMessage {
            level: ConsoleLevel::Info,
            text: format!("Form submission blocked: {text}"),
            source: None,
        }));
        self.out
            .emit(EngineEvent::ValidationMessage(Some(ValidationMessage {
                anchor,
                text,
            })));
    }

    /// `reportValidity()` from script: focus (events queued as tasks; the
    /// host may not re-enter script), scroll into view, bubble.
    pub fn host_show_validation(&mut self, element: NodeId) {
        let old = self.doc.focused();
        if old != Some(element) {
            let focus = |event_type, bubbles, related| DomEvent {
                event_type,
                bubbles,
                cancelable: false,
                detail: EventDetail::Focus { related },
            };
            if let Some(o) = old {
                let target = EventTarget::Node(o);
                self.tasks
                    .push_back(Task::Event(target, focus("blur", false, Some(element))));
                self.tasks
                    .push_back(Task::Event(target, focus("focusout", true, Some(element))));
            }
            self.doc.set_focus(Some(element));
            self.doc
                .set_element_state(element, ElementState::FOCUS_VISIBLE, true);
            let target = EventTarget::Node(element);
            self.tasks
                .push_back(Task::Event(target, focus("focus", false, old)));
            self.tasks
                .push_back(Task::Event(target, focus("focusin", true, old)));
        }
        if let Some(point) = self.scroll_target(element) {
            self.out.emit(EngineEvent::ScrollTo(point));
        }
        self.show_bubble(element);
    }

    // --- popups -------------------------------------------------------------------------

    /// The drop-down list of `select` (rows and their options).
    pub fn popup_items(&self, select: NodeId) -> (Vec<SelectPopupItem>, Vec<Option<NodeId>>) {
        let doc = &self.doc;
        let mut items = Vec::new();
        let mut map = Vec::new();
        for c in doc.children(select) {
            let Some(el) = doc.element(c) else { continue };
            if el.is("option") {
                items.push(SelectPopupItem {
                    label: forms::option_label(doc, c),
                    group: false,
                    indented: false,
                    enabled: !forms::is_disabled(doc, c),
                });
                map.push(Some(c));
            } else if el.is("optgroup") {
                let disabled = el.has_attr("disabled");
                items.push(SelectPopupItem {
                    label: el
                        .attr("label")
                        .unwrap_or("")
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" "),
                    group: true,
                    indented: false,
                    enabled: false,
                });
                map.push(None);
                for o in doc
                    .children(c)
                    .filter(|&o| doc.element(o).is_some_and(|e| e.is("option")))
                {
                    items.push(SelectPopupItem {
                        label: forms::option_label(doc, o),
                        group: false,
                        indented: true,
                        enabled: !disabled && !forms::is_disabled(doc, o),
                    });
                    map.push(Some(o));
                }
            }
        }
        (items, map)
    }

    /// Build the popup for `select` and remember its item map.
    pub fn open_popup(&mut self, select: NodeId) -> Option<SelectPopup> {
        let anchor = self.border_box(select)?;
        let (items, map) = self.popup_items(select);
        let selected = map
            .iter()
            .position(|o| o.is_some_and(|o| forms::is_selected(&self.doc, o)));
        let font_size = self.styles.get(select).map_or(16.0, |s| s.font_size);
        self.forms.popup = Some(Popup { select, items: map });
        Some(SelectPopup {
            anchor,
            items,
            selected,
            font_size,
        })
    }

    // --- caret protocol ---------------------------------------------------------------

    fn text_input_state(&self) -> Option<TextInputState> {
        let el = self.doc.focused()?;
        if !forms::is_text_control(&self.doc, el) {
            return None;
        }
        let g = self.geometry(el)?;
        let sel = self.text_selection(el)?;
        let line = &g.lines[caret_line(g, sel.focus())?];
        let x = caret_x(line, sel.focus());
        let color = self
            .styles
            .get(el)
            .map_or(Color::BLACK, |s| s.caret_color.unwrap_or(s.color));
        let color = self.shown_color(el, color).0;
        let password = matches!(
            forms::kind(&self.doc, el),
            Some(Kind::Input(InputType::Password))
        );
        let mut caret = Rect::new(x, line.top, 1.0, line.height);
        let mut clip = g.clip;
        // Editing geometry is untransformed; the shell draws in page space.
        if let Some(t) = self.layout.transform_of(el) {
            caret = t.apply_bounds(&caret);
            caret.width = 1.0;
            clip = t.apply_bounds(&clip);
        }
        Some(TextInputState {
            caret,
            color,
            clip,
            show_caret: sel.is_collapsed(),
            password,
        })
    }

    /// The color a thing colored `color` in `element` is shown in, and
    /// whether the page was turned dark there.
    pub(crate) fn shown_color(&self, element: NodeId, color: Color) -> (Color, bool) {
        let tree = &self.layout;
        let at = tree
            .dark
            .then(|| tree.own_fragment(element, None, &self.geometry));
        at.flatten().map_or((color, false), |i| {
            lumen_common::dark::shown(tree, FragmentId(i as u32), color)
        })
    }

    /// A pointer position (page space) in `element`'s untransformed layout
    /// space, where its editing geometry lives.
    pub fn to_layout_space(&self, element: NodeId, pos: Point) -> Point {
        self.layout
            .transform_of(element)
            .and_then(|t| t.source(pos))
            .unwrap_or(pos)
    }

    /// Emit `TextInput` when the caret state changed (waits while layout
    /// is dirty: the caret follows the next layout).
    pub fn sync_text_input(&mut self) {
        let focus_in_text = self
            .doc
            .focused()
            .is_some_and(|f| forms::is_text_control(&self.doc, f));
        let host = self.editing_host();
        if self.layout_dirty && (focus_in_text || host.is_some()) {
            return;
        }
        let state = if focus_in_text {
            self.text_input_state()
        } else if host.is_some() {
            self.editing_caret_state()
        } else {
            None
        };
        if state != self.forms.text_input {
            self.forms.text_input = state;
            self.out.emit(EngineEvent::TextInput(state));
        }
    }
}
