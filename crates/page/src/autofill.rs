//! Form autofill on the engine side (Chrome's `AutofillAgent` and
//! `PasswordAutofillAgent`): which text fields get suggestions, the
//! datalist filter, login-form detection, what a submission reports, and
//! filling (`keydown`/`input`/`change`/`keyup` as plain events, like
//! `WebFormControlElement::SetAutofillValue`). Saved credentials filled on
//! load stay hidden from script (`value` reads `""`) until the user's first
//! press or key in the document (Chrome's `PasswordValueGatekeeper`). The
//! shell owns the stores and the list: see [`lumen_common::autofill`].

use lumen_common::autofill::{
    AutofillCommand, AutofillEvent, AutofillQuery, DatalistOption, Fill, LoginRole,
    SubmittedCredential, SubmittedForm, Trigger, is_sensitive_number,
};
use lumen_common::dom::{Document, ElementState, NodeId};
use lumen_common::forms::InputType;
use lumen_common::geom::Rect;
use lumen_common::msg::{EngineEvent, Key, KeyEvent, NamedKey};
use lumen_common::script::{DomEvent, EventDetail, EventTarget};

use crate::engine::Engine;
use crate::forms::{self, Kind};
use crate::state::DocState;

/// Longest value remembered as an autocomplete entry (Chrome's
/// `kMaxDataLength`).
const MAX_ENTRY_LEN: usize = 1024;

/// The list the shell may be showing for the focused field.
#[derive(Debug)]
struct Shown {
    element: NodeId,
    /// The last query sent (re-sent with a new datalist on `Refresh`).
    query: AutofillQuery,
    /// The datalist is unfiltered (a press on the already focused field).
    full: bool,
}

/// Page-private autofill state of one document.
#[derive(Debug, Default)]
pub(crate) struct AutofillUi {
    /// The field of the current focus session that asked for suggestions,
    /// and the session's token.
    session: Option<(NodeId, u64)>,
    next_token: u64,
    shown: Option<Shown>,
    /// Fields filled from a saved credential before any user interaction:
    /// script reads `""` until the user presses or types.
    gated: Vec<NodeId>,
    /// The user pressed a button or key in this document.
    interacted: bool,
    /// `LoginForm` was reported for this document.
    login_reported: bool,
}

impl AutofillUi {
    /// Script must not read this field's value yet.
    pub fn is_gated(&self, element: NodeId) -> bool {
        !self.gated.is_empty() && self.gated.contains(&element)
    }

    /// A recycled node loses its state.
    pub fn purge(&mut self, node: NodeId) {
        self.gated.retain(|&g| g != node);
        if self.session.is_some_and(|(e, _)| e == node) {
            self.session = None;
        }
        if self.shown.as_ref().is_some_and(|s| s.element == node) {
            self.shown = None;
        }
    }
}

// --- field classification ------------------------------------------------------------

/// The input type of `el` if it can show suggestions: text-like `<input>`s
/// (Chrome offers none in `<textarea>`), enabled and writable.
fn suggestion_type(doc: &Document, el: NodeId) -> Option<InputType> {
    let Some(Kind::Input(t)) = forms::kind(doc, el) else {
        return None;
    };
    let ok = matches!(
        t,
        InputType::Text
            | InputType::Search
            | InputType::Tel
            | InputType::Url
            | InputType::Email
            | InputType::Number
            | InputType::Password
    );
    (ok && !forms::is_disabled(doc, el) && !doc.element(el)?.has_attr("readonly")).then_some(t)
}

/// The field's name for autocomplete entries: `name`, else `id`.
fn field_name(doc: &Document, el: NodeId) -> String {
    let Some(e) = doc.element(el) else {
        return String::new();
    };
    e.attr("name")
        .filter(|n| !n.is_empty())
        .or_else(|| e.attr("id"))
        .unwrap_or("")
        .to_owned()
}

/// The lowercased tokens of `autocomplete`.
fn autocomplete_tokens(doc: &Document, el: NodeId) -> Vec<String> {
    doc.element(el)
        .and_then(|e| e.attr("autocomplete"))
        .map(|v| {
            v.split_ascii_whitespace()
                .map(str::to_ascii_lowercase)
                .collect()
        })
        .unwrap_or_default()
}

fn has_token(doc: &Document, el: NodeId, token: &str) -> bool {
    autocomplete_tokens(doc, el).iter().any(|t| t == token)
}

/// `autocomplete=off` on the field, or on its form when the field has no
/// `autocomplete` of its own.
fn autocomplete_off(doc: &Document, el: NodeId) -> bool {
    let off = |n: NodeId| {
        doc.element(n)
            .and_then(|e| e.attr("autocomplete"))
            .map(|v| v.trim().eq_ignore_ascii_case("off"))
    };
    match off(el) {
        Some(v) => v,
        None => forms::form_owner(doc, el).and_then(off).unwrap_or(false),
    }
}

/// A datalist option value acceptable for the field's type (Chrome's
/// `IsValidValue`).
fn valid_for_type(t: InputType, value: &str) -> bool {
    match t {
        InputType::Number => forms::parse_number(value).is_some(),
        InputType::Email => value.split(',').all(|v| v.trim().contains('@')),
        InputType::Url => lumen_common::Url::parse(value.trim()).is_ok(),
        _ => true,
    }
}

/// Lowercased with white space removed (the datalist match key).
fn fold(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect()
}

/// The field's datalist options. Unless `full`, only those whose value or
/// label contains the typed text (case and white space ignored; for
/// `<input type=email multiple>` the part after the last comma), as
/// Chrome's `HTMLInputElement::FilteredDataListOptions`.
pub(crate) fn datalist_options(doc: &Document, el: NodeId, full: bool) -> Vec<DatalistOption> {
    let Some(t) = suggestion_type(doc, el) else {
        return Vec::new();
    };
    let Some(e) = doc.element(el) else {
        return Vec::new();
    };
    let Some(list_id) = e.attr("list").filter(|l| !l.is_empty()) else {
        return Vec::new();
    };
    let root = doc.root_node(el);
    let Some(list) = doc
        .descendants(root)
        .find(|&n| doc.element(n).is_some_and(|x| x.id() == Some(list_id)))
        .filter(|&n| doc.element(n).is_some_and(|x| x.is("datalist")))
    else {
        return Vec::new();
    };
    let value = forms::raw_value(doc, el);
    let typed = if t == InputType::Email && e.has_attr("multiple") {
        value.rsplit(',').next().unwrap_or("").trim()
    } else {
        value.as_ref()
    };
    let needle = if full { String::new() } else { fold(typed) };
    doc.descendants(list)
        .filter(|&o| doc.element(o).is_some_and(|x| x.is("option")))
        .filter(|&o| !forms::is_disabled(doc, o))
        .filter_map(|o| {
            let value = forms::option_value(doc, o);
            if value.is_empty() || !valid_for_type(t, &value) {
                return None;
            }
            let label = forms::option_label(doc, o);
            if !needle.is_empty()
                && !fold(&value).contains(&needle)
                && !fold(&label).contains(&needle)
            {
                return None;
            }
            let label = if label == value { String::new() } else { label };
            Some(DatalistOption { value, label })
        })
        .collect()
}

/// The fields of a login form: one form's listed inputs, or every
/// form-less input of the document (Chrome's synthetic form).
fn scope_inputs(doc: &Document, field: NodeId) -> Vec<NodeId> {
    match forms::form_owner(doc, field) {
        Some(form) => forms::form_elements(doc, form)
            .into_iter()
            .filter(|&n| matches!(forms::kind(doc, n), Some(Kind::Input(_))))
            .collect(),
        None => doc
            .elements_by_tag("input")
            .filter(|&n| forms::form_owner(doc, n).is_none())
            .collect(),
    }
}

/// A login (or sign-up / change-password) form.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct LoginForm {
    pub username: Option<NodeId>,
    /// Current-password fields (filled from saved credentials).
    pub current: Vec<NodeId>,
    /// New-password fields (their value is what gets saved).
    pub new: Vec<NodeId>,
}

impl LoginForm {
    fn role(&self, el: NodeId) -> Option<LoginRole> {
        if self.username == Some(el) {
            Some(LoginRole::Username)
        } else if self.current.contains(&el) {
            Some(LoginRole::Password)
        } else if self.new.contains(&el) {
            Some(LoginRole::NewPassword)
        } else {
            None
        }
    }
}

fn is_password(doc: &Document, n: NodeId) -> bool {
    forms::kind(doc, n) == Some(Kind::Input(InputType::Password))
}

/// Chrome's form parsing in short: password fields by `autocomplete`
/// (`current-password`, `new-password`) or position (one: current; two
/// with equal values: new + confirmation; else old, new, confirmation);
/// the username is the `autocomplete=username` field, else the nearest
/// text-like field before the first password field.
pub(crate) fn login_form(doc: &Document, inputs: &[NodeId]) -> Option<LoginForm> {
    let passwords: Vec<NodeId> = inputs
        .iter()
        .copied()
        .filter(|&n| is_password(doc, n))
        .collect();
    let first = *passwords.first()?;
    let mut form = LoginForm::default();
    let marked = |token| {
        passwords
            .iter()
            .copied()
            .filter(|&p| has_token(doc, p, token))
            .collect::<Vec<_>>()
    };
    let (current, new) = (marked("current-password"), marked("new-password"));
    if current.is_empty() && new.is_empty() {
        match passwords.as_slice() {
            [one] => form.current.push(*one),
            [a, b] => {
                let (va, vb) = (forms::raw_value(doc, *a), forms::raw_value(doc, *b));
                if !va.is_empty() && va == vb {
                    form.new = vec![*a, *b];
                } else {
                    form.current.push(*a);
                    form.new.push(*b);
                }
            }
            [a, b, rest @ ..] => {
                form.current.push(*a);
                form.new.push(*b);
                form.new.extend_from_slice(rest);
            }
            [] => {}
        }
    } else {
        form.new = new;
        form.current = if current.is_empty() {
            passwords
                .iter()
                .copied()
                .filter(|p| !form.new.contains(p))
                .take(1)
                .collect()
        } else {
            current
        };
    }
    let text_like = |n: NodeId| {
        matches!(
            forms::kind(doc, n),
            Some(Kind::Input(
                InputType::Text | InputType::Email | InputType::Tel
            ))
        )
    };
    form.username = inputs
        .iter()
        .copied()
        .find(|&n| text_like(n) && has_token(doc, n, "username"))
        .or_else(|| {
            inputs
                .iter()
                .copied()
                .take_while(|&n| n != first)
                .filter(|&n| text_like(n) && !has_token(doc, n, "one-time-code"))
                .last()
        });
    Some(form)
}

/// The serialized origin of the document, `None` when opaque (no
/// credentials for `file:`/`data:` documents).
fn origin(doc: &Document) -> Option<String> {
    let origin = doc.url.origin().ascii_serialization();
    (origin != "null").then_some(origin)
}

/// What a submission of `form` reports (autocomplete entries, a typed
/// credential); `None` when there is nothing worth reporting.
pub(crate) fn submitted(doc: &Document, form: NodeId) -> Option<SubmittedForm> {
    let inputs: Vec<NodeId> = forms::form_elements(doc, form)
        .into_iter()
        .filter(|&n| matches!(forms::kind(doc, n), Some(Kind::Input(_))))
        .collect();
    let mut entries: Vec<(String, String)> = Vec::new();
    for &n in &inputs {
        let Some(t) = suggestion_type(doc, n) else {
            continue;
        };
        if t == InputType::Password || autocomplete_off(doc, n) {
            continue;
        }
        let name = field_name(doc, n);
        let value = forms::raw_value(doc, n).trim().to_owned();
        if name.is_empty()
            || value.is_empty()
            || value.len() > MAX_ENTRY_LEN
            || is_sensitive_number(&value)
            || entries.iter().any(|(k, v)| *k == name && *v == value)
        {
            continue;
        }
        entries.push((name, value));
    }
    let credential = origin(doc).and(login_form(doc, &inputs)).and_then(|login| {
        let value = |n: NodeId| forms::raw_value(doc, n).into_owned();
        let new = login
            .new
            .first()
            .map(|&n| value(n))
            .filter(|v| !v.is_empty());
        let new_password = new.is_some();
        let password = new.or_else(|| login.current.first().map(|&n| value(n)))?;
        if password.is_empty() {
            return None;
        }
        Some(SubmittedCredential {
            username: login.username.map(value).unwrap_or_default(),
            password,
            new_password,
        })
    });
    if entries.is_empty() && credential.is_none() {
        return None;
    }
    Some(SubmittedForm {
        origin: doc.url.origin().ascii_serialization(),
        entries,
        credential,
    })
}

// --- document side ---------------------------------------------------------------------

impl DocState {
    /// Mark `element` as no longer browser-filled: the user edited it or
    /// script set its value (Chrome drops the autofill state and shows the
    /// real value).
    pub(crate) fn autofill_cleared(&mut self, element: NodeId) {
        if self
            .doc
            .element_state(element)
            .contains(ElementState::AUTOFILL)
        {
            self.doc
                .set_element_state(element, ElementState::AUTOFILL, false);
        }
        self.forms.autofill.gated.retain(|&g| g != element);
    }

    /// Focus moved: the list of another field goes away and a new focus
    /// session starts.
    pub(crate) fn autofill_focus_changed(&mut self, focused: Option<NodeId>) {
        let ui = &mut self.forms.autofill;
        if ui.session.is_some_and(|(e, _)| Some(e) != focused) {
            ui.session = None;
        }
        if ui
            .shown
            .as_ref()
            .is_some_and(|s| Some(s.element) != focused)
        {
            ui.shown = None;
            self.out.emit(EngineEvent::Autofill(AutofillEvent::Hide));
        }
    }

    /// After DOM changes: a removed or blurred field hides its list; a
    /// changed datalist updates an open one (`Trigger::Refresh`).
    pub(crate) fn autofill_refresh(&mut self) {
        let Some(shown) = &self.forms.autofill.shown else {
            return;
        };
        let el = shown.element;
        if !self.doc.is_connected(el) || self.doc.focused() != Some(el) {
            self.forms.autofill.shown = None;
            self.out.emit(EngineEvent::Autofill(AutofillEvent::Hide));
            return;
        }
        let datalist = datalist_options(&self.doc, el, shown.full);
        let Some(shown) = self.forms.autofill.shown.as_mut() else {
            return;
        };
        if datalist != shown.query.datalist {
            shown.query.datalist = datalist;
            shown.query.trigger = Trigger::Refresh;
            let query = shown.query.clone();
            self.out
                .emit(EngineEvent::Autofill(AutofillEvent::Query(query)));
        }
    }

    /// The query for the focused field, or `None` when it offers nothing.
    fn autofill_query(&mut self, trigger: Trigger) -> Option<AutofillQuery> {
        let el = self.doc.focused()?;
        let t = suggestion_type(&self.doc, el)?;
        let value = forms::raw_value(&self.doc, el).into_owned();
        let login = origin(&self.doc)
            .and_then(|_| login_form(&self.doc, &scope_inputs(&self.doc, el)))
            .and_then(|f| f.role(el));
        // Typing hides password suggestions and empties hide everything
        // (Chrome's `autofill_on_empty_values` is off for edits).
        if trigger == Trigger::Typing
            && (value.is_empty() || matches!(login, Some(LoginRole::Password)))
        {
            return None;
        }
        let ui = &mut self.forms.autofill;
        let token = match ui.session {
            Some((e, token)) if e == el => token,
            _ => {
                ui.next_token += 1;
                ui.session = Some((el, ui.next_token));
                ui.next_token
            }
        };
        // A press on a field that already had the list shows every option.
        let full = trigger == Trigger::Click && ui.shown.as_ref().is_some_and(|s| s.element == el)
            || ui.shown.as_ref().is_some_and(|s| s.element == el && s.full) && value.is_empty();
        let name = field_name(&self.doc, el);
        let entries = t != InputType::Password
            && !name.is_empty()
            && !autocomplete_off(&self.doc, el)
            && !has_token(&self.doc, el, "one-time-code");
        let datalist = datalist_options(&self.doc, el, full);
        if !entries && datalist.is_empty() && login.is_none() {
            return None;
        }
        let anchor = self.border_box(el).unwrap_or(Rect::ZERO);
        let query = AutofillQuery {
            token,
            anchor,
            origin: self.doc.url.origin().ascii_serialization(),
            name,
            value,
            entries,
            datalist,
            login,
            trigger,
        };
        self.forms.autofill.shown = Some(Shown {
            element: el,
            query: query.clone(),
            full,
        });
        Some(query)
    }

    /// The document's first login form, reported once.
    fn take_login_form(&mut self) -> Option<String> {
        if self.forms.autofill.login_reported {
            return None;
        }
        let origin = origin(&self.doc)?;
        let has_password = self
            .doc
            .elements_by_tag("input")
            .any(|n| is_password(&self.doc, n));
        if !has_password {
            return None;
        }
        self.forms.autofill.login_reported = true;
        Some(origin)
    }

    /// Login forms to fill from a saved credential: `(username field,
    /// password field)` pairs whose fields are empty (a username field
    /// holding this very username counts as empty).
    fn login_targets(&self, username: &str) -> Vec<(Option<NodeId>, NodeId)> {
        let doc = &self.doc;
        let mut seen: Vec<NodeId> = Vec::new();
        let mut out = Vec::new();
        for p in doc.elements_by_tag("input") {
            if !is_password(doc, p) || seen.contains(&p) {
                continue;
            }
            let inputs = scope_inputs(doc, p);
            seen.extend(inputs.iter().copied().filter(|&n| is_password(doc, n)));
            let Some(form) = login_form(doc, &inputs) else {
                continue;
            };
            let Some(&password) = form.current.first() else {
                continue;
            };
            let writable = |n: NodeId| suggestion_type(doc, n).is_some();
            if !writable(password) || !forms::raw_value(doc, password).is_empty() {
                continue;
            }
            let user = form.username.filter(|&u| {
                writable(u) && {
                    let v = forms::raw_value(doc, u);
                    v.is_empty() || v == username
                }
            });
            if form.username.is_some() && user.is_none() {
                continue;
            }
            out.push((user, password));
        }
        out
    }

    /// Store a browser-filled value without events (the caret goes to the
    /// end; the focused field's "value at focus" follows, so no `change`
    /// is owed on blur).
    fn autofill_store(&mut self, element: NodeId, value: &str, highlight: bool) {
        self.sync_forms_pending();
        forms::set_value(&mut self.doc, element, value);
        if let Some(session) = self.forms.session.as_mut().filter(|s| s.element == element) {
            session.value_at_focus = forms::raw_value(&self.doc, element).into_owned();
            session.edited = false;
        }
        self.forms.autofill.gated.retain(|&g| g != element);
        self.doc
            .set_element_state(element, ElementState::AUTOFILL, highlight);
        self.sync_control(element);
    }
}

// --- engine side ------------------------------------------------------------------------

impl Engine {
    /// Ask the shell for suggestions for the focused field (or hide them
    /// when it offers none).
    pub(crate) fn autofill_query(&mut self, trigger: Trigger) {
        let Some(state) = self.state() else { return };
        let (query, login) = {
            let mut st = state.borrow_mut();
            let query = st.autofill_query(trigger);
            // A login form that appeared after load (single-page apps)
            // is reported when its field is used.
            let login = query
                .as_ref()
                .filter(|q| q.login.is_some())
                .and_then(|_| st.take_login_form());
            if query.is_none() && st.forms.autofill.shown.take().is_some() {
                self.emit(EngineEvent::Autofill(AutofillEvent::Hide));
            }
            (query, login)
        };
        if let Some(origin) = login {
            self.emit(EngineEvent::Autofill(AutofillEvent::LoginForm { origin }));
        }
        if let Some(query) = query {
            self.emit(EngineEvent::Autofill(AutofillEvent::Query(query)));
        }
    }

    /// Keys for a focused text field before its editing: Alt+↓ opens the
    /// list (consumed); plain ↓/↑ also ask for it after their caret move.
    /// Returns `Some(consumed)` when the key is fully handled here.
    pub(crate) fn autofill_key(&mut self, key: KeyEvent) -> Option<bool> {
        let m = key.modifiers;
        let arrow = matches!(key.key, Key::Named(NamedKey::ArrowDown | NamedKey::ArrowUp));
        if !arrow || m.ctrl || m.shift || m.meta {
            return None;
        }
        if m.alt {
            if key.key != Key::Named(NamedKey::ArrowDown) {
                return None;
            }
            self.autofill_query(Trigger::Key);
            return Some(true);
        }
        None
    }

    /// After the arrow key moved the caret of a single-line field.
    pub(crate) fn autofill_after_key(&mut self, key: KeyEvent) {
        let m = key.modifiers;
        if matches!(key.key, Key::Named(NamedKey::ArrowDown | NamedKey::ArrowUp))
            && !(m.ctrl || m.shift || m.meta || m.alt)
        {
            self.autofill_query(Trigger::Key);
        }
    }

    /// `DOMContentLoaded` and `load`: report the document's login form.
    pub(crate) fn autofill_login_check(&mut self) {
        let Some(state) = self.state() else { return };
        let origin = state.borrow_mut().take_login_form();
        if let Some(origin) = origin {
            self.emit(EngineEvent::Autofill(AutofillEvent::LoginForm { origin }));
        }
    }

    /// A trusted press or key: the user interacted with the document, so
    /// credentials filled on load become readable, with the events of a
    /// fill (Chrome's `PasswordValueGatekeeper::ShowValue`).
    pub(crate) fn autofill_gesture(&mut self) {
        let Some(state) = self.state() else { return };
        let gated = {
            let mut st = state.borrow_mut();
            let ui = &mut st.forms.autofill;
            ui.interacted = true;
            if ui.gated.is_empty() {
                return;
            }
            std::mem::take(&mut ui.gated)
        };
        for el in gated {
            let connected = state.borrow().doc.is_connected(el);
            if connected {
                self.fill_events(el, |_| {});
            }
        }
    }

    pub(crate) fn autofill_command(&mut self, cmd: AutofillCommand) {
        match cmd {
            AutofillCommand::Accept { token, value, fill } => {
                self.autofill_accept(token, value, fill)
            }
            AutofillCommand::FillLogin {
                origin,
                username,
                password,
            } => self.fill_login(&origin, &username, &password),
        }
    }

    /// A chosen suggestion for the field of query `token`.
    fn autofill_accept(&mut self, token: u64, value: String, fill: Fill) {
        let Some(state) = self.state() else { return };
        let targets: Vec<(NodeId, String, bool)> = {
            let mut st = state.borrow_mut();
            let Some((el, t)) = st.forms.autofill.session else {
                return;
            };
            if t != token || st.doc.focused() != Some(el) || suggestion_type(&st.doc, el).is_none()
            {
                return;
            }
            st.forms.autofill.shown = None;
            match fill {
                Fill::Datalist | Fill::Entry => {
                    let doc = &st.doc;
                    // `<input type=email multiple>`: the choice replaces the
                    // address being typed (after the last comma).
                    let multiple = forms::kind(doc, el) == Some(Kind::Input(InputType::Email))
                        && doc.element(el).is_some_and(|e| e.has_attr("multiple"));
                    let current = forms::raw_value(doc, el);
                    let value = match current.rfind(',') {
                        Some(i) if multiple => format!("{},{value}", &current[..i]),
                        _ => value,
                    };
                    vec![(el, value, fill == Fill::Entry)]
                }
                Fill::Credential { password } => {
                    let doc = &st.doc;
                    let Some(form) = login_form(doc, &scope_inputs(doc, el)) else {
                        return;
                    };
                    let mut out = Vec::new();
                    if let Some(u) = form.username.filter(|&u| suggestion_type(doc, u).is_some()) {
                        out.push((u, value, true));
                    }
                    if let Some(&p) = form.current.first() {
                        out.push((p, password, true));
                    }
                    out
                }
            }
        };
        for (el, value, highlight) in targets {
            self.fill_events(el, |st| st.autofill_store(el, &value, highlight));
        }
    }

    /// Chrome's fill on load with the one saved credential: before any user
    /// interaction the values stay hidden from script (no events); after
    /// it, a normal fill.
    fn fill_login(&mut self, origin_str: &str, username: &str, password: &str) {
        let Some(state) = self.state() else { return };
        let (targets, interacted) = {
            let st = state.borrow();
            if origin(&st.doc).as_deref() != Some(origin_str) {
                return;
            }
            (st.login_targets(username), st.forms.autofill.interacted)
        };
        for (user, pass) in targets {
            let fields = user
                .map(|u| (u, username))
                .into_iter()
                .chain(std::iter::once((pass, password)));
            for (el, value) in fields {
                if interacted {
                    self.fill_events(el, |st| st.autofill_store(el, value, true));
                } else {
                    let mut st = state.borrow_mut();
                    st.autofill_store(el, value, true);
                    st.forms.autofill.gated.push(el);
                }
            }
        }
    }

    /// `SetAutofillValue`'s event sequence around `store`: a `focus` (and
    /// `blur`) when the field is not focused, `keydown`, the value change
    /// with `input` and `change`, `keyup` — all plain events.
    fn fill_events(&mut self, el: NodeId, store: impl FnOnce(&mut DocState)) {
        let Some(state) = self.state() else { return };
        let focused = state.borrow().doc.focused() == Some(el);
        let focus = |event_type| DomEvent {
            event_type,
            bubbles: false,
            cancelable: false,
            detail: EventDetail::Focus { related: None },
        };
        let target = EventTarget::Node(el);
        if !focused {
            self.dispatch(target, focus("focus"));
        }
        self.dispatch(target, DomEvent::simple("keydown", true, false));
        store(&mut state.borrow_mut());
        self.dispatch(target, DomEvent::simple("input", true, false));
        self.dispatch(target, DomEvent::simple("change", true, false));
        self.dispatch(target, DomEvent::simple("keyup", true, false));
        if !focused {
            self.dispatch(target, focus("blur"));
        }
    }
}
