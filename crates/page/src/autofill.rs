//! Form autofill on the engine side (Chrome's `AutofillAgent` and
//! `PasswordAutofillAgent`): which text fields get suggestions, the
//! datalist filter, login-form detection, what a submission reports, and
//! filling (`keydown`/`input`/`change`/`keyup` as plain events, like
//! `WebFormControlElement::SetAutofillValue`). Saved credentials filled on
//! load stay hidden from script (`value` reads `""`) until the user's first
//! press or key in the document (Chrome's `PasswordValueGatekeeper`). The
//! shell owns the stores and the list: see [`lumen_common::autofill`].

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lumen_common::address::Address;
use lumen_common::autofill::{
    AutofillCommand, AutofillEvent, AutofillQuery, DatalistOption, Fill, LoginRole,
    SubmittedCredential, SubmittedForm, Trigger, is_sensitive_number,
};
use lumen_common::dom::{Document, ElementState, NodeId};
use lumen_common::forms::InputType;
use lumen_common::geom::Rect;
use lumen_common::msg::{EngineEvent, Key, KeyEvent, NamedKey};
use lumen_common::net::{
    Client, Destination, EventSourceConn, EventSourceRequest, FetchStream, Fetcher, Request,
    Response, ResponseHead, Tainting, WebSocketConn, WebSocketRequest,
};
use lumen_common::script::{DomEvent, EventDetail, EventTarget, ResourceTiming};
use lumen_common::{Point, Url};

use crate::address::{self, Put};
use crate::engine::Engine;
use crate::forms::{self, Kind};
use crate::state::DocState;

/// Longest value remembered as an autocomplete entry (Chrome's
/// `kMaxDataLength`).
const MAX_ENTRY_LEN: usize = 1024;

/// How long a sign-in handled by script may take to show its result.
const SCRIPT_LOGIN_WAIT: Duration = Duration::from_secs(30);

/// A credential the user submitted to a form that script handles (no
/// navigation yet): offered once a request finished and the password field
/// went away, or the URL changed (`pushState`). In memory only, dropped with
/// the document; its `Debug` never shows the password.
struct ScriptLogin {
    /// The password field it came from (`None`: removed and recycled).
    password: Option<NodeId>,
    origin: String,
    /// The document URL at the submission.
    url: Url,
    credential: SubmittedCredential,
    /// Script requests finished at the submission ([`CountingFetcher`]).
    requests: u64,
    at: Instant,
}

impl std::fmt::Debug for ScriptLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScriptLogin")
            .field("origin", &self.origin)
            .finish_non_exhaustive()
    }
}

/// The script realm's fetcher, counting finished requests (fetch, XHR,
/// streams): the "a request finished" signal of script sign-ins. They also
/// become `PerformanceResourceTiming` rows.
pub(crate) struct CountingFetcher {
    pub inner: Arc<dyn Fetcher>,
    pub done: Arc<AtomicU64>,
    pub timings: Arc<Mutex<Vec<ResourceTiming>>>,
}

impl CountingFetcher {
    fn finished(
        &self,
        request: &Request,
        initiator: &str,
        start: Instant,
        done: Option<(Tainting, usize)>,
    ) {
        if let Some((tainting, size)) = done
            && matches!(request.url.scheme(), "http" | "https")
        {
            let initiator = match request.destination {
                Destination::Script => "script",
                _ => initiator,
            };
            crate::loader::record(
                &self.timings,
                &*self.inner,
                request,
                tainting,
                initiator,
                (start, Instant::now()),
                size,
            );
        }
        self.done.fetch_add(1, Ordering::AcqRel);
    }
}

/// Counts a body on its way to script.
struct Measured<'a>(&'a mut dyn FetchStream, Tainting, usize);

impl FetchStream for Measured<'_> {
    fn head(&mut self, head: ResponseHead) -> bool {
        self.1 = head.tainting;
        self.0.head(head)
    }

    fn chunk(&mut self, chunk: &[u8]) -> bool {
        self.2 += chunk.len();
        self.0.chunk(chunk)
    }
}

impl Fetcher for CountingFetcher {
    fn fetch(&self, request: &Request) -> lumen_common::Result<Response> {
        let start = Instant::now();
        let result = self.inner.fetch(request);
        let done = result.as_ref().ok().map(|r| (r.tainting, r.body.len()));
        self.finished(request, "xmlhttprequest", start, done);
        result
    }

    fn fetch_stream(
        &self,
        request: &Request,
        out: &mut dyn FetchStream,
    ) -> lumen_common::Result<()> {
        let start = Instant::now();
        let mut out = Measured(out, Tainting::Opaque, 0);
        let result = self.inner.fetch_stream(request, &mut out);
        let done = result.is_ok().then_some((out.1, out.2));
        self.finished(request, "fetch", start, done);
        result
    }

    fn timing(&self, request: &Request) -> Option<lumen_common::net::FetchTiming> {
        self.inner.timing(request)
    }

    fn register_blob(&self, url: &Url, content_type: &str, bytes: Vec<u8>) {
        self.inner.register_blob(url, content_type, bytes);
    }

    fn revoke_blob(&self, url: &Url) {
        self.inner.revoke_blob(url);
    }

    fn document_cookies(&self, client: &Client) -> String {
        self.inner.document_cookies(client)
    }

    fn hidden(&self, page: &Url, top: &Url) -> Option<lumen_common::blocking::Hidden> {
        self.inner.hidden(page, top)
    }

    fn hidden_by_name(&self, page: &Url, top: &Url, names: &[u32]) -> String {
        self.inner.hidden_by_name(page, top, names)
    }

    fn set_document_cookie(&self, client: &Client, cookie: &str) {
        self.inner.set_document_cookie(client, cookie);
    }

    fn websocket(&self, request: WebSocketRequest) -> lumen_common::Result<WebSocketConn> {
        self.inner.websocket(request)
    }

    fn event_source(
        self: Arc<Self>,
        request: EventSourceRequest,
    ) -> lumen_common::Result<EventSourceConn> {
        Arc::clone(&self.inner).event_source(request)
    }

    fn rtc(&self) -> Option<&dyn lumen_common::rtc::RtcService> {
        self.inner.rtc()
    }
}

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
    /// Fields holding a suggested credential (filled on load before any
    /// user interaction) and the input type they had then.
    gated: Vec<(NodeId, InputType)>,
    /// A submitted sign-in script is handling.
    script_login: Option<ScriptLogin>,
    /// The user pressed a button or key in this document.
    interacted: bool,
    /// `LoginForm` was reported for this document.
    login_reported: bool,
    /// Fields drawing the preview of a suggestion, and whether they were
    /// marked autofilled before it.
    previewed: Vec<(NodeId, bool)>,
}

impl AutofillUi {
    /// A form submission navigates: the shell's save flow takes over.
    /// Whether the user interacted with the document so far (a credential
    /// is only reported then).
    pub fn submitted(&mut self) -> bool {
        self.script_login = None;
        self.interacted
    }

    /// When a pending script sign-in expires (a wake-up of the engine loop:
    /// the credential does not outlive it).
    pub fn script_login_expiry(&self) -> Option<Instant> {
        self.script_login.as_ref().map(|l| l.at + SCRIPT_LOGIN_WAIT)
    }

    /// A recycled node loses its state.
    pub fn purge(&mut self, node: NodeId) {
        self.gated.retain(|&(g, _)| g != node);
        self.previewed.retain(|&(p, _)| p != node);
        if let Some(l) = self.script_login.as_mut()
            && l.password == Some(node)
        {
            l.password = None;
        }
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

/// An `<input>` with a `list` attribute (its datalist indicator follows
/// hover and focus).
pub(crate) fn has_list(doc: &Document, el: NodeId) -> bool {
    doc.element(el)
        .is_some_and(|e| e.is("input") && e.attr("list").is_some_and(|l| !l.is_empty()))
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
pub(crate) fn autocomplete_tokens(doc: &Document, el: NodeId) -> Vec<String> {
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
pub(crate) fn autocomplete_off(doc: &Document, el: NodeId) -> bool {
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

/// The fields of the login form around `anchor` (a field, or a button that
/// may be a plain `role=button` element inside the form): one form's listed
/// inputs, or every form-less input of the document (Chrome's synthetic
/// form).
fn scope_inputs(doc: &Document, anchor: NodeId) -> Vec<NodeId> {
    let owner = forms::form_owner(doc, anchor).or_else(|| {
        doc.ancestors(anchor)
            .find(|&n| doc.element(n).is_some_and(|e| e.is("form")))
    });
    match owner {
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
    let origin = doc.origin().ascii_serialization();
    (origin != "null").then_some(origin)
}

/// What a submission of `form` reports (autocomplete entries and, if the
/// user interacted with the document (`gesture`), its credential); `None`
/// when there is nothing worth reporting.
pub(crate) fn submitted(doc: &Document, form: NodeId, gesture: bool) -> Option<SubmittedForm> {
    let inputs: Vec<NodeId> = forms::form_elements(doc, form)
        .into_iter()
        .filter(|&n| matches!(forms::kind(doc, n), Some(Kind::Input(_))))
        .collect();
    let mut entries: Vec<(String, String)> = Vec::new();
    for &n in &inputs {
        let Some(t) = suggestion_type(doc, n) else {
            continue;
        };
        if t == InputType::Password || autocomplete_off(doc, n) || address::is_payment(doc, n) {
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
    let login = origin(doc)
        .filter(|_| gesture)
        .and_then(|_| login_form(doc, &inputs));
    let credential = login.and_then(|login| {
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
    let address = if gesture {
        address::submitted(doc, form)
    } else {
        Address::default()
    };
    if entries.is_empty() && credential.is_none() && address.is_empty() {
        return None;
    }
    Some(SubmittedForm {
        origin: doc.origin().ascii_serialization(),
        entries,
        credential,
        address,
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
        self.drop_suggestion(element);
    }

    /// Show `value` in `element` as a suggested value: rendered and
    /// highlighted, but the value stays `""` for script, submission,
    /// validation and selectors until [`Engine::autofill_gesture`].
    fn suggest_value(&mut self, element: NodeId, value: &str, t: InputType) {
        self.doc.control_mut(element).suggested = Some(value.into());
        self.doc
            .set_element_state(element, ElementState::AUTOFILL, true);
        self.forms.autofill.gated.retain(|&(g, _)| g != element);
        self.forms.autofill.gated.push((element, t));
        self.invalidate_control(element);
    }

    /// Forget `element`'s suggested value (no events).
    fn drop_suggestion(&mut self, element: NodeId) {
        let gated = &mut self.forms.autofill.gated;
        let count = gated.len();
        gated.retain(|&(g, _)| g != element);
        let had = self
            .doc
            .control(element)
            .is_some_and(|c| c.suggested.is_some());
        if had {
            self.doc.control_mut(element).suggested = None;
        }
        // A form reset drops the suggested value but not the highlight.
        if had || self.forms.autofill.gated.len() != count {
            self.doc
                .set_element_state(element, ElementState::AUTOFILL, false);
            self.invalidate_control(element);
        }
    }

    /// Draw `value` in `element` until [`Self::end_preview`]; its real value
    /// stays. (Fields holding a suggested credential show that already.)
    fn preview_value(&mut self, element: NodeId, value: &str) {
        if self
            .doc
            .control(element)
            .is_some_and(|c| c.suggested.is_some())
        {
            return;
        }
        let had = self
            .doc
            .element_state(element)
            .contains(ElementState::AUTOFILL);
        self.doc.control_mut(element).suggested = Some(value.into());
        self.doc
            .set_element_state(element, ElementState::AUTOFILL, true);
        self.forms.autofill.previewed.push((element, had));
        self.invalidate_control(element);
    }

    /// Show the real values again.
    pub(crate) fn end_preview(&mut self) {
        for (element, had) in std::mem::take(&mut self.forms.autofill.previewed) {
            self.doc.control_mut(element).suggested = None;
            self.doc
                .set_element_state(element, ElementState::AUTOFILL, had);
            self.invalidate_control(element);
        }
    }

    /// Whether `element` is rendered and visible (the last layout gave it
    /// a non-empty box; it and its ancestors are shown).
    fn field_visible(&self, element: NodeId) -> bool {
        if !self.doc.is_connected(element) {
            return false;
        }
        let shown = std::iter::once(element)
            .chain(self.doc.ancestors(element))
            .filter(|&n| self.doc.element(n).is_some())
            .all(|n| {
                self.styles
                    .get(n)
                    .is_some_and(|s| s.is_displayed() && s.opacity > 0.0)
            });
        shown
            && self
                .styles
                .get(element)
                .is_some_and(|s| s.visibility == lumen_common::style::Visibility::Visible)
            && self
                .layout
                .visual_rect(element)
                .is_some_and(|r| r.width > 0.0 && r.height > 0.0)
    }

    /// The credential of the login form around `anchor` (a field or a
    /// button of it) as the user submitted it.
    fn capture_login(&self, anchor: NodeId) -> Option<(NodeId, SubmittedCredential)> {
        // A PDF's password is never offered for saving.
        origin(&self.doc).filter(|_| self.pdf.is_none())?;
        let doc = &self.doc;
        let form = login_form(doc, &scope_inputs(doc, anchor))?;
        let value = |n: NodeId| forms::raw_value(doc, n).into_owned();
        let (field, new_password) = match form.new.first() {
            Some(&n) if !value(n).is_empty() => (n, true),
            _ => (*form.current.first()?, false),
        };
        let password = value(field);
        if password.is_empty() {
            return None;
        }
        Some((
            field,
            SubmittedCredential {
                username: form.username.map(value).unwrap_or_default(),
                password,
                new_password,
            },
        ))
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
            self.end_preview();
            self.out.emit(EngineEvent::Autofill(AutofillEvent::Hide));
        }
    }

    /// After DOM changes: a removed or blurred field hides its list; a
    /// changed datalist updates an open one (`Trigger::Refresh`).
    pub(crate) fn autofill_refresh(&mut self) {
        // A suggested value goes away once its field changed type, got a
        // value of its own or was reset.
        if !self.forms.autofill.gated.is_empty() {
            let stale: Vec<NodeId> = self
                .forms
                .autofill
                .gated
                .iter()
                .filter(|&&(el, t)| {
                    !self.doc.is_connected(el)
                        || forms::kind(&self.doc, el) != Some(Kind::Input(t))
                        || !forms::raw_value(&self.doc, el).is_empty()
                        || self.doc.control(el).is_none_or(|c| c.suggested.is_none())
                })
                .map(|&(el, _)| el)
                .collect();
            for el in stale {
                self.drop_suggestion(el);
            }
        }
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
    /// `all`: a press on the datalist indicator (every option, whatever is
    /// typed).
    fn autofill_query(&mut self, trigger: Trigger, all: bool) -> Option<AutofillQuery> {
        let el = self.doc.focused().filter(|_| self.pdf.is_none())?;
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
        let full = all
            || (trigger == Trigger::Click && ui.shown.as_ref().is_some_and(|s| s.element == el))
            || (ui.shown.as_ref().is_some_and(|s| s.element == el && s.full) && value.is_empty());
        let name = field_name(&self.doc, el);
        let entries = t != InputType::Password
            && !name.is_empty()
            && !autocomplete_off(&self.doc, el)
            && !has_token(&self.doc, el, "one-time-code");
        let datalist = datalist_options(&self.doc, el, full);
        let address = if t == InputType::Password {
            None
        } else {
            address::fields(&self.doc, el)
                .into_iter()
                .find(|&(n, _)| n == el)
                .map(|(_, f)| f)
        };
        if !entries && datalist.is_empty() && login.is_none() && address.is_none() {
            return None;
        }
        let anchor = self.border_box(el).unwrap_or(Rect::ZERO);
        let query = AutofillQuery {
            token,
            anchor,
            origin: self.doc.origin().ascii_serialization(),
            name,
            value: if t == InputType::Password {
                String::new()
            } else {
                value
            },
            entries,
            datalist,
            login,
            address,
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
        if self.forms.autofill.login_reported || self.pdf.is_some() {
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
        self.forms.autofill.gated.retain(|&(g, _)| g != element);
        if self
            .doc
            .control(element)
            .is_some_and(|c| c.suggested.is_some())
        {
            self.doc.control_mut(element).suggested = None;
        }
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
        self.autofill_query_with(trigger, false);
    }

    /// A primary press on the focused text field at `pos` (document px):
    /// on its datalist indicator (the inline-end strip it reserves, plus
    /// the frame) every option is listed, as Chrome.
    pub(crate) fn autofill_press(&mut self, el: NodeId, pos: Point) {
        let on_indicator = self.state().is_some_and(|state| {
            let mut st = state.borrow_mut();
            if !has_list(&st.doc, el) || datalist_options(&st.doc, el, true).is_empty() {
                return false;
            }
            let font = st.styles.get(el).map_or(13.333, |s| s.font_size);
            let rtl = st
                .styles
                .get(el)
                .is_some_and(|s| s.direction == lumen_common::style::Direction::Rtl);
            let pos = st.to_layout_space(el, pos);
            // 0.66em glyph + 2 × 0.17em padding, 2 px border + 2 px padding.
            let strip = font + 4.0;
            st.border_box(el).is_some_and(|b| {
                if rtl {
                    pos.x < b.x + strip
                } else {
                    pos.x >= b.max_x() - strip
                }
            })
        });
        self.autofill_query_with(Trigger::Click, on_indicator);
    }

    fn autofill_query_with(&mut self, trigger: Trigger, all: bool) {
        let Some(state) = self.state() else { return };
        let (query, login) = {
            let mut st = state.borrow_mut();
            let query = st.autofill_query(trigger, all);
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
            ui.gated.clone()
        };
        for (el, t) in gated {
            // Still the field it was filled into, still empty: reveal.
            let value = {
                let mut st = state.borrow_mut();
                let doc = &st.doc;
                let intact = doc.is_connected(el)
                    && forms::kind(doc, el) == Some(Kind::Input(t))
                    && forms::raw_value(doc, el).is_empty();
                let value = doc
                    .control(el)
                    .and_then(|c| c.suggested.as_deref())
                    .filter(|_| intact)
                    .map(str::to_owned);
                if value.is_none() {
                    st.drop_suggestion(el);
                }
                value
            };
            if let Some(value) = value {
                self.fill_events(el, |st| st.autofill_store(el, &value, true));
            }
        }
    }

    /// A trusted click: a button of a login form (also `type=button`, for
    /// script-driven sign-ins) remembers the typed credential.
    pub(crate) fn autofill_click(&mut self, target: NodeId) {
        let Some(state) = self.state() else { return };
        let button = {
            let st = state.borrow();
            let doc = &st.doc;
            std::iter::once(target)
                .chain(doc.ancestors(target))
                .find(|&n| {
                    forms::kind(doc, n).is_some_and(forms::is_button)
                        || doc.element(n).is_some_and(|e| {
                            e.attr("role")
                                .is_some_and(|r| r.trim().eq_ignore_ascii_case("button"))
                        })
                })
        };
        if let Some(button) = button {
            self.autofill_provisional(button);
        }
    }

    /// The user submitted the login form around `anchor` (Enter in a
    /// field, a click on its button): remember the credential until the
    /// outcome shows (see [`ScriptLogin`]).
    pub(crate) fn autofill_provisional(&mut self, anchor: NodeId) {
        let Some(state) = self.state() else { return };
        let requests = self.net_done.load(Ordering::Acquire);
        let mut st = state.borrow_mut();
        let Some((field, credential)) = st.capture_login(anchor) else {
            return;
        };
        let origin = st.doc.origin().ascii_serialization();
        let url = st.doc.url.clone();
        st.forms.autofill.script_login = Some(ScriptLogin {
            password: Some(field),
            origin,
            url,
            credential,
            requests,
            at: Instant::now(),
        });
    }

    /// Once per turn: the outcome of a sign-in script handles. Success: a
    /// request finished and the password field is gone or hidden, or the
    /// URL changed (`pushState`/`replaceState`). Failure: the field still
    /// shows with another value (cleared or refilled with an error), or
    /// nothing happened for [`SCRIPT_LOGIN_WAIT`].
    pub(crate) fn autofill_script_login_check(&mut self) {
        let Some(state) = self.state() else { return };
        let net = self.net_done.load(Ordering::Acquire);
        let success = {
            let mut st = state.borrow_mut();
            let Some(login) = &st.forms.autofill.script_login else {
                return;
            };
            let visible = login.password.is_some_and(|p| st.field_visible(p));
            let outcome = if login.at.elapsed() >= SCRIPT_LOGIN_WAIT {
                Some(false)
            } else if net > login.requests && (st.doc.url != login.url || !visible) {
                Some(true)
            } else if visible
                && login
                    .password
                    .is_some_and(|p| forms::raw_value(&st.doc, p) != login.credential.password)
            {
                Some(false)
            } else {
                None
            };
            match outcome {
                None => return,
                Some(ok) => st.forms.autofill.script_login.take().filter(|_| ok),
            }
        };
        if let Some(login) = success {
            self.emit(EngineEvent::Autofill(AutofillEvent::ScriptLogin {
                origin: login.origin,
                credential: login.credential,
            }));
        }
    }

    /// The document is being replaced by a navigation to `url`: a pending
    /// script sign-in that moved on with `location` on the same origin goes
    /// the way of a submitted form (offered once the new document loaded
    /// without a login form); any other is dropped.
    pub(crate) fn autofill_navigated(&mut self, url: &Url) {
        let Some(state) = self.state() else { return };
        let net = self.net_done.load(Ordering::Acquire);
        let login = state.borrow_mut().forms.autofill.script_login.take();
        if let Some(login) = login
            && net > login.requests
            && login.at.elapsed() < SCRIPT_LOGIN_WAIT
            && url.origin().ascii_serialization() == login.origin
        {
            // The shell sees no navigation of a frame: offer at once there.
            let event = if self.frame_top.is_some() {
                AutofillEvent::ScriptLogin {
                    origin: login.origin,
                    credential: login.credential,
                }
            } else {
                AutofillEvent::Submitted(SubmittedForm {
                    origin: login.origin,
                    entries: Vec::new(),
                    credential: Some(login.credential),
                    address: Address::default(),
                })
            };
            self.emit(EngineEvent::Autofill(event));
        }
    }

    pub(crate) fn autofill_command(&mut self, cmd: AutofillCommand) {
        match cmd {
            AutofillCommand::Accept {
                origin,
                token,
                value,
                fill,
            } => self.autofill_accept(&origin, token, value, fill),
            AutofillCommand::Preview {
                origin,
                token,
                fill,
            } => self.autofill_preview(&origin, token, fill),
            AutofillCommand::FillLogin {
                origin,
                username,
                password,
            } => self.fill_login(&origin, &username, &password),
        }
    }

    /// A chosen suggestion for the field of query `token` of a document of
    /// `origin`.
    fn autofill_accept(&mut self, origin: &str, token: u64, value: String, fill: Fill) {
        let Some(state) = self.state() else { return };
        let highlight = fill != Fill::Datalist;
        let targets = {
            let mut st = state.borrow_mut();
            st.end_preview();
            let Some(targets) = st.fill_targets(origin, token, value, fill) else {
                return;
            };
            st.forms.autofill.shown = None;
            targets
        };
        for (el, put) in targets {
            // An earlier field's handlers may have removed this one.
            if !state.borrow().doc.is_connected(el) {
                continue;
            }
            self.fill_events(el, |st| match put {
                Put::Text(value) => st.autofill_store(el, &value, highlight),
                Put::Option(option) => {
                    st.select_options(el, &[option]);
                    st.doc
                        .set_element_state(el, ElementState::AUTOFILL, highlight);
                }
            });
        }
    }

    /// Preview of a suggestion (`None`: end it): nothing a page can read
    /// changes but the `:autofill` state, as in Chrome.
    fn autofill_preview(&mut self, origin: &str, token: u64, fill: Option<(String, Fill)>) {
        let Some(state) = self.state() else { return };
        let mut st = state.borrow_mut();
        st.end_preview();
        let Some((value, fill)) = fill else { return };
        for (el, put) in st
            .fill_targets(origin, token, value, fill)
            .unwrap_or_default()
        {
            if let Put::Text(value) = put {
                st.preview_value(el, &value);
            }
        }
    }
}

impl DocState {
    /// The fields a suggestion for the field of query `token` of a document
    /// of `origin` fills, with what each gets.
    fn fill_targets(
        &self,
        origin: &str,
        token: u64,
        value: String,
        fill: Fill,
    ) -> Option<Vec<(NodeId, Put)>> {
        let doc = &self.doc;
        if doc.origin().ascii_serialization() != origin {
            return None;
        }
        let (el, t) = self.forms.autofill.session?;
        if t != token || doc.focused() != Some(el) || suggestion_type(doc, el).is_none() {
            return None;
        }
        Some(match fill {
            Fill::Datalist | Fill::Entry => {
                // `<input type=email multiple>`: the choice replaces the
                // address being typed (after the last comma).
                let multiple = forms::kind(doc, el) == Some(Kind::Input(InputType::Email))
                    && doc.element(el).is_some_and(|e| e.has_attr("multiple"));
                let current = forms::raw_value(doc, el);
                let value = match current.rfind(',') {
                    Some(i) if multiple => format!("{},{value}", &current[..i]),
                    _ => value,
                };
                vec![(el, Put::Text(value))]
            }
            // Only what the user can see is filled (a page cannot have
            // hidden fields collect the rest of the address), and
            // nothing they typed is replaced but the chosen field.
            Fill::Address(address) => address::fields(doc, el)
                .into_iter()
                .filter(|&(n, _)| {
                    n == el
                        || (self.field_visible(n)
                            && (forms::kind(doc, n) == Some(Kind::Select)
                                || forms::raw_value(doc, n).is_empty()))
                })
                .filter_map(|(n, f)| Some((n, address::put(doc, n, f, &address)?)))
                .collect(),
            Fill::NewPassword => {
                let form = login_form(doc, &scope_inputs(doc, el))?;
                let new = form.new.into_iter();
                new.map(|p| (p, Put::Text(value.clone()))).collect()
            }
            Fill::Credential { password } => {
                let form = login_form(doc, &scope_inputs(doc, el))?;
                let mut out = Vec::new();
                if let Some(u) = form.username.filter(|&u| suggestion_type(doc, u).is_some()) {
                    out.push((u, Put::Text(value)));
                }
                if let Some(&p) = form.current.first() {
                    out.push((p, Put::Text(password)));
                }
                out
            }
        })
    }
}

impl Engine {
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
                    let Some(Kind::Input(t)) = forms::kind(&st.doc, el) else {
                        continue;
                    };
                    st.suggest_value(el, value, t);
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
