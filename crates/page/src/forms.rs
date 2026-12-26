//! HTML form semantics over a [`Document`] (PLAN.md §9.2 "Who owns form
//! semantics"): element kinds, form owners, disabledness (fieldsets),
//! value modes and sanitization, checkedness/radio groups, option
//! selectedness, constraint validation, the form-derived `ElementState`
//! flags ([`sync`]), reset, and the entry list with its encodings.
//!
//! Dirtiness model: a checkbox's or radio's checkedness is its `CHECKED`
//! flag once `ControlState::dirty_checked` is set (radio groups become
//! dirty as a whole when any member is set), else the `checked` attribute;
//! option selectedness is the option's `CHECKED` flag once its `<select>`
//! has `dirty_checked`, else the `selected` attribute (options outside a
//! select keep their own dirty flag). Untouched controls have no
//! `ControlState`.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use lumen_common::Url;
use lumen_common::charset::{self, Encoding, UTF_8};
use lumen_common::datetime::{self, DateKind};
use lumen_common::dom::{Document, ElementData, ElementState, Namespace, NodeData, NodeId};
use lumen_common::forms::{
    ControlState, EntryValue, InputType, SelectedFile, TextSelection, Validity, ValidityFlags,
};
use lumen_common::msg::{FileChooserRequest, PostData};
use lumen_common::style::Direction;

use crate::editing;

/// Flags written by [`sync`] (`INDETERMINATE` is handled separately: a
/// checkbox's is script-owned).
const SYNCED: ElementState = ElementState::CHECKED
    .union(ElementState::DISABLED)
    .union(ElementState::READ_WRITE)
    .union(ElementState::PLACEHOLDER_SHOWN)
    .union(ElementState::DEFAULT)
    .union(ElementState::VALID)
    .union(ElementState::INVALID)
    .union(ElementState::IN_RANGE)
    .union(ElementState::OUT_OF_RANGE)
    .union(ElementState::USER_VALID)
    .union(ElementState::USER_INVALID);

/// Form-relevant HTML elements.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Input(InputType),
    Textarea,
    Select,
    Button,
    Fieldset,
    Output,
    Object,
    OptionEl,
    Optgroup,
    Form,
    Progress,
    /// An editing host (`contenteditable`).
    Editable,
    /// A form-associated custom element.
    Custom,
}

impl Kind {
    /// Listed elements (`form.elements` candidates, form-associated).
    pub fn is_listed(self) -> bool {
        matches!(
            self,
            Kind::Input(_)
                | Kind::Textarea
                | Kind::Select
                | Kind::Button
                | Kind::Fieldset
                | Kind::Output
                | Kind::Object
                | Kind::Custom
        )
    }

    /// Text-entry `<input>` or `<textarea>` (caret, selection, typing).
    pub fn is_text(self) -> bool {
        matches!(self, Kind::Textarea) || matches!(self, Kind::Input(t) if t.is_text_entry())
    }

    /// A date/time `<input>` (segmented editor).
    pub fn is_date_time(self) -> bool {
        matches!(self, Kind::Input(t) if t.is_date_time())
    }

    fn readonly_applies(self) -> bool {
        self.is_text() || self.is_date_time()
    }

    fn placeholder_applies(self) -> bool {
        matches!(self, Kind::Textarea)
            || matches!(
                self,
                Kind::Input(
                    InputType::Text
                        | InputType::Search
                        | InputType::Url
                        | InputType::Tel
                        | InputType::Email
                        | InputType::Password
                        | InputType::Number
                )
            )
    }

    fn required_applies(self) -> bool {
        match self {
            Kind::Textarea | Kind::Select => true,
            Kind::Input(t) => {
                t.is_text_entry()
                    || t.is_date_time()
                    || matches!(t, InputType::Checkbox | InputType::Radio | InputType::File)
            }
            _ => false,
        }
    }

    fn pattern_applies(self) -> bool {
        matches!(
            self,
            Kind::Input(
                InputType::Text
                    | InputType::Search
                    | InputType::Url
                    | InputType::Tel
                    | InputType::Email
                    | InputType::Password
            )
        )
    }

    fn length_applies(self) -> bool {
        self.pattern_applies() || self == Kind::Textarea
    }
}

pub(crate) fn kind(doc: &Document, id: NodeId) -> Option<Kind> {
    kind_of(doc.element(id)?)
}

pub(crate) fn kind_of(el: &ElementData) -> Option<Kind> {
    if el.namespace != Namespace::Html {
        return None;
    }
    Some(match el.name.as_str() {
        "input" => Kind::Input(InputType::parse(el.attr("type"))),
        "textarea" => Kind::Textarea,
        "select" => Kind::Select,
        "button" => Kind::Button,
        "fieldset" => Kind::Fieldset,
        "output" => Kind::Output,
        "object" => Kind::Object,
        "option" => Kind::OptionEl,
        "optgroup" => Kind::Optgroup,
        "form" => Kind::Form,
        "progress" => Kind::Progress,
        _ if el.state.contains(ElementState::FORM_ASSOCIATED) => Kind::Custom,
        _ if el
            .attr("contenteditable")
            .is_some_and(|v| !v.trim().eq_ignore_ascii_case("false")) =>
        {
            Kind::Editable
        }
        _ => return None,
    })
}

pub(crate) fn is_text_control(doc: &Document, id: NodeId) -> bool {
    kind(doc, id).is_some_and(Kind::is_text)
}

fn attr<'a>(doc: &'a Document, id: NodeId, name: &str) -> Option<&'a str> {
    doc.element(id)?.attr(name)
}

fn has(doc: &Document, id: NodeId, name: &str) -> bool {
    doc.element(id).is_some_and(|e| e.has_attr(name))
}

fn is_el(doc: &Document, id: NodeId, name: &str) -> bool {
    doc.element(id).is_some_and(|e| e.is(name))
}

/// `submit`, `reset` or `button` (the `<button type>` state).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ButtonType {
    Submit,
    Reset,
    Button,
}

pub(crate) fn button_type(el: &ElementData) -> ButtonType {
    match el.attr("type").map(str::trim) {
        Some(t) if t.eq_ignore_ascii_case("reset") => ButtonType::Reset,
        Some(t) if t.eq_ignore_ascii_case("button") => ButtonType::Button,
        _ => ButtonType::Submit,
    }
}

/// A submit button: `<input type=submit|image>` or `<button type=submit>`.
pub(crate) fn is_submit_button(doc: &Document, id: NodeId) -> bool {
    match kind(doc, id) {
        Some(Kind::Input(t)) => matches!(t, InputType::Submit | InputType::Image),
        Some(Kind::Button) => doc
            .element(id)
            .is_some_and(|e| button_type(e) == ButtonType::Submit),
        _ => false,
    }
}

/// Push buttons of either element kind.
pub(crate) fn is_button(kind: Kind) -> bool {
    matches!(kind, Kind::Button) || matches!(kind, Kind::Input(t) if t.is_button())
}

// --- disabledness -----------------------------------------------------------------

/// Inside a `<fieldset disabled>` and not inside that fieldset's first
/// `<legend>` child.
fn in_disabled_fieldset(doc: &Document, id: NodeId) -> bool {
    let root = tree_root(doc, id);
    let mut child = id;
    for a in doc.ancestors(id).take_while(|&a| a != root) {
        if is_el(doc, a, "fieldset") && has(doc, a, "disabled") {
            let legend = doc.children(a).find(|&c| is_el(doc, c, "legend"));
            if legend != Some(child) {
                return true;
            }
        }
        child = a;
    }
    false
}

/// Whether `id` is a disabled form control / option / optgroup / fieldset.
pub(crate) fn is_disabled(doc: &Document, id: NodeId) -> bool {
    let Some(k) = kind(doc, id) else { return false };
    match k {
        Kind::OptionEl => {
            has(doc, id, "disabled")
                || doc
                    .node(id)
                    .parent()
                    .is_some_and(|p| is_el(doc, p, "optgroup") && has(doc, p, "disabled"))
        }
        Kind::Optgroup => has(doc, id, "disabled"),
        Kind::Input(_)
        | Kind::Textarea
        | Kind::Select
        | Kind::Button
        | Kind::Fieldset
        | Kind::Custom => has(doc, id, "disabled") || in_disabled_fieldset(doc, id),
        _ => false,
    }
}

fn in_datalist(doc: &Document, id: NodeId) -> bool {
    let root = tree_root(doc, id);
    doc.ancestors(id)
        .take_while(|&a| a != root)
        .any(|a| is_el(doc, a, "datalist"))
}

// --- form owner ---------------------------------------------------------------------

pub(crate) fn tree_root(doc: &Document, id: NodeId) -> NodeId {
    doc.root_node(id)
}

fn form_by_id(doc: &Document, id: NodeId, value: &str) -> Option<NodeId> {
    let root = tree_root(doc, id);
    let found = std::iter::once(root)
        .chain(doc.descendants(root))
        .find(|&n| doc.element(n).is_some_and(|e| e.id() == Some(value)))?;
    is_el(doc, found, "form").then_some(found)
}

/// The form owner of a listed element (`form` attribute, parser
/// association, nearest ancestor `<form>`); a `<label>`'s is its control's.
pub(crate) fn form_owner(doc: &Document, id: NodeId) -> Option<NodeId> {
    let el = doc.element(id)?;
    if el.is("label") {
        return labeled_control(doc, id).and_then(|c| form_owner(doc, c));
    }
    if !kind_of(el).is_some_and(Kind::is_listed) {
        return None;
    }
    if let Some(value) = el.attr("form") {
        return form_by_id(doc, id, value);
    }
    let root = tree_root(doc, id);
    if let Some(form) = doc.control(id).and_then(|c| c.parser_form)
        && tree_root(doc, form) == root
        && doc.is_connected(id)
        && doc.is_connected(form)
        && is_el(doc, form, "form")
    {
        return Some(form);
    }
    // (A form outside the document is its tree's root itself.)
    let within = doc.ancestors(id).take_while(|&a| a != root);
    within
        .chain(std::iter::once(root))
        .find(|&a| a != id && is_el(doc, a, "form"))
}

/// The form's listed elements in tree order (`form.elements`, which leaves
/// out image buttons; `with_images` keeps them for submission).
pub(crate) fn listed_of(doc: &Document, form: NodeId, with_images: bool) -> Vec<NodeId> {
    let root = tree_root(doc, form);
    doc.descendants(root)
        .filter(|&n| {
            kind(doc, n).is_some_and(|k| {
                k.is_listed() && (with_images || k != Kind::Input(InputType::Image))
            })
        })
        .filter(|&n| form_owner(doc, n) == Some(form))
        .collect()
}

pub(crate) fn form_elements(doc: &Document, form: NodeId) -> Vec<NodeId> {
    if !is_el(doc, form, "form") {
        return Vec::new();
    }
    listed_of(doc, form, false)
}

/// The radio button group of `radio` (itself when unnamed).
pub(crate) fn radio_group(doc: &Document, radio: NodeId) -> Vec<NodeId> {
    let name = attr(doc, radio, "name").unwrap_or("");
    if name.is_empty() {
        return vec![radio];
    }
    radios_named(doc, radio, name)
}

/// What the arrow keys go through from `radio`: its group, or the unnamed
/// radio buttons of its form (as in Chrome).
pub(crate) fn radios_beside(doc: &Document, radio: NodeId) -> Vec<NodeId> {
    radios_named(doc, radio, attr(doc, radio, "name").unwrap_or(""))
}

fn radios_named(doc: &Document, radio: NodeId, name: &str) -> Vec<NodeId> {
    let owner = form_owner(doc, radio);
    let root = tree_root(doc, radio);
    // Inclusive: a detached radio is its own tree root (`checked = true`
    // before insertion was lost: Wikipedia's appearance menu).
    std::iter::once(root)
        .chain(doc.descendants(root))
        .filter(|&n| {
            kind(doc, n) == Some(Kind::Input(InputType::Radio))
                && attr(doc, n, "name").unwrap_or("") == name
                && form_owner(doc, n) == owner
        })
        .collect()
}

/// The form's default button: its first submit button in tree order.
pub(crate) fn default_button(doc: &Document, form: NodeId) -> Option<NodeId> {
    listed_of(doc, form, true)
        .into_iter()
        .find(|&n| is_submit_button(doc, n))
}

/// Fields that block implicit submission (text-like inputs) owned by `form`.
pub(crate) fn implicit_submission_blockers(doc: &Document, form: NodeId) -> usize {
    listed_of(doc, form, true)
        .into_iter()
        .filter(|&n| {
            matches!(kind(doc, n), Some(Kind::Input(t)) if t.is_text_entry() || t.is_date_time())
        })
        .count()
}

// --- labels ---------------------------------------------------------------------------

fn is_labelable(doc: &Document, id: NodeId) -> bool {
    let Some(el) = doc.element(id) else {
        return false;
    };
    if el.namespace != Namespace::Html {
        return false;
    }
    match el.name.as_str() {
        "button" | "meter" | "output" | "progress" | "select" | "textarea" => true,
        "input" => InputType::of(el) != Some(InputType::Hidden),
        _ => el.state.contains(ElementState::FORM_ASSOCIATED),
    }
}

/// A `<label>`'s labeled control: `for` → that element if labelable, else
/// the first labelable descendant.
pub(crate) fn labeled_control(doc: &Document, label: NodeId) -> Option<NodeId> {
    match attr(doc, label, "for") {
        Some(target) => doc.element_by_id(target).filter(|&c| is_labelable(doc, c)),
        None => doc.descendants(label).find(|&c| is_labelable(doc, c)),
    }
}

/// Interactive content (a click on it inside a `<label>` is not forwarded).
pub(crate) fn is_interactive(doc: &Document, id: NodeId) -> bool {
    let Some(el) = doc.element(id) else {
        return false;
    };
    if el.namespace != Namespace::Html {
        return false;
    }
    match el.name.as_str() {
        "a" => el.has_attr("href"),
        "button" | "select" | "textarea" | "label" | "details" | "embed" | "iframe" | "frame" => {
            true
        }
        "input" => InputType::of(el) != Some(InputType::Hidden),
        _ => false,
    }
}

// --- options ----------------------------------------------------------------------------

/// The select's list of options: option children and option children of
/// optgroup children, in tree order.
pub(crate) fn options(doc: &Document, select: NodeId) -> Vec<NodeId> {
    let mut out = Vec::new();
    for c in doc.children(select) {
        if is_el(doc, c, "option") {
            out.push(c);
        } else if is_el(doc, c, "optgroup") {
            out.extend(doc.children(c).filter(|&o| is_el(doc, o, "option")));
        }
    }
    out
}

/// The `<select>` whose list of options contains `option`.
pub(crate) fn option_select(doc: &Document, option: NodeId) -> Option<NodeId> {
    let parent = doc.node(option).parent()?;
    if is_el(doc, parent, "select") {
        return Some(parent);
    }
    if is_el(doc, parent, "optgroup") {
        let grand = doc.node(parent).parent()?;
        return is_el(doc, grand, "select").then_some(grand);
    }
    None
}

fn collapse_whitespace(s: &str) -> String {
    s.split_ascii_whitespace().collect::<Vec<_>>().join(" ")
}

/// `option.text`: descendant text, whitespace stripped and collapsed.
pub(crate) fn option_text(doc: &Document, option: NodeId) -> String {
    collapse_whitespace(&doc.text_content(option))
}

pub(crate) fn option_value(doc: &Document, option: NodeId) -> String {
    match attr(doc, option, "value") {
        Some(v) => v.to_owned(),
        None => option_text(doc, option),
    }
}

/// The label shown for an option (`label` attribute, else its text).
pub(crate) fn option_label(doc: &Document, option: NodeId) -> String {
    match attr(doc, option, "label").filter(|l| !l.is_empty()) {
        Some(l) => collapse_whitespace(l),
        None => option_text(doc, option),
    }
}

pub(crate) fn is_multiple(doc: &Document, select: NodeId) -> bool {
    has(doc, select, "multiple")
}

/// The select's display size (`size`, else 4 with `multiple`, else 1).
pub(crate) fn display_size(doc: &Document, select: NodeId) -> u32 {
    attr(doc, select, "size")
        .and_then(|s| s.trim().parse::<u32>().ok())
        .filter(|&s| s > 0)
        .unwrap_or(if is_multiple(doc, select) { 4 } else { 1 })
}

/// A drop-down select (single, display size 1), as opposed to a list box.
pub(crate) fn is_dropdown(doc: &Document, select: NodeId) -> bool {
    !is_multiple(doc, select) && display_size(doc, select) == 1
}

pub(crate) fn is_selected(doc: &Document, option: NodeId) -> bool {
    doc.element_state(option).contains(ElementState::CHECKED)
}

pub(crate) fn is_checked(doc: &Document, id: NodeId) -> bool {
    doc.element_state(id).contains(ElementState::CHECKED)
}

/// The placeholder label option of a required single drop-down select.
fn placeholder_option(doc: &Document, select: NodeId) -> Option<NodeId> {
    if !has(doc, select, "required") || !is_dropdown(doc, select) {
        return None;
    }
    let first = *options(doc, select).first()?;
    (doc.node(first).parent() == Some(select) && option_value(doc, first).is_empty())
        .then_some(first)
}

// --- values -------------------------------------------------------------------------------

/// How the `value` IDL attribute behaves for an input type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Value,
    Default,
    DefaultOn,
    Filename,
}

pub(crate) fn mode(t: InputType) -> Mode {
    match t {
        InputType::Hidden
        | InputType::Submit
        | InputType::Image
        | InputType::Reset
        | InputType::Button => Mode::Default,
        InputType::Checkbox | InputType::Radio => Mode::DefaultOn,
        InputType::File => Mode::Filename,
        _ => Mode::Value,
    }
}

/// A textarea's child text content (LF-normalized).
fn textarea_text(doc: &Document, id: NodeId) -> String {
    let mut out = String::new();
    for c in doc.children(id) {
        if let Some(t) = doc.text(c) {
            out.push_str(t);
        }
    }
    editing::normalize_lf(&out)
}

/// The edited/displayed value of a value-mode input or textarea: the
/// `ControlState` value or the raw default.
pub(crate) fn raw_value(doc: &Document, id: NodeId) -> Cow<'_, str> {
    if let Some(v) = doc.control(id).and_then(|c| c.value.as_deref()) {
        return Cow::Borrowed(v);
    }
    match kind(doc, id) {
        Some(Kind::Textarea) => Cow::Owned(textarea_text(doc, id)),
        _ => Cow::Borrowed(attr(doc, id, "value").unwrap_or("")),
    }
}

fn strip_newlines(v: &str) -> Cow<'_, str> {
    if v.contains(['\r', '\n']) {
        Cow::Owned(v.replace(['\r', '\n'], ""))
    } else {
        Cow::Borrowed(v)
    }
}

/// The value sanitization algorithm of `t`.
pub(crate) fn sanitize<'a>(el: &ElementData, t: InputType, v: &'a str) -> Cow<'a, str> {
    let ws = |c: char| c.is_ascii_whitespace();
    if let Some(k) = DateKind::of(t) {
        return datetime::sanitize(k, v);
    }
    match t {
        InputType::Color => {
            let c = datetime::sanitize_color(v);
            if c == v {
                Cow::Borrowed(v)
            } else {
                Cow::Owned(c)
            }
        }
        InputType::Url => {
            let s = strip_newlines(v);
            match s {
                Cow::Borrowed(b) => Cow::Borrowed(b.trim_matches(ws)),
                Cow::Owned(o) => Cow::Owned(o.trim_matches(ws).to_owned()),
            }
        }
        InputType::Email => {
            let s = strip_newlines(v);
            if el.has_attr("multiple") {
                Cow::Owned(
                    s.split(',')
                        .map(|p| p.trim_matches(ws))
                        .collect::<Vec<_>>()
                        .join(","),
                )
            } else {
                match s {
                    Cow::Borrowed(b) => Cow::Borrowed(b.trim_matches(ws)),
                    Cow::Owned(o) => Cow::Owned(o.trim_matches(ws).to_owned()),
                }
            }
        }
        InputType::Number => {
            if parse_number(v).is_some() {
                Cow::Borrowed(v)
            } else {
                Cow::Borrowed("")
            }
        }
        InputType::Range => Cow::Owned(sanitize_range(el, v)),
        _ if mode(t) == Mode::Value => strip_newlines(v),
        _ => Cow::Borrowed(v),
    }
}

/// The `value` IDL attribute of an input/textarea/select (`None` for
/// other elements).
pub(crate) fn value(doc: &Document, id: NodeId) -> Option<String> {
    let el = doc.element(id)?;
    Some(match kind_of(el)? {
        Kind::Input(t) => match mode(t) {
            Mode::Value => sanitize(el, t, &raw_value(doc, id)).into_owned(),
            Mode::Default => el.attr("value").unwrap_or("").to_owned(),
            Mode::DefaultOn => el.attr("value").unwrap_or("on").to_owned(),
            // Chrome's fake path of the first selected file.
            Mode::Filename => files(doc, id)
                .first()
                .map_or_else(String::new, |f| format!("C:\\fakepath\\{}", f.name)),
        },
        Kind::Textarea => raw_value(doc, id).into_owned(),
        Kind::Select => options(doc, id)
            .into_iter()
            .find(|&o| is_selected(doc, o))
            .map(|o| option_value(doc, o))
            .unwrap_or_default(),
        _ => return None,
    })
}

/// Store a dirty value and put the caret at its end (a date/time editor
/// follows the new value again).
fn store_value(doc: &mut Document, id: NodeId, value: String) {
    // (The caret stays where the value does.)
    let same = raw_value(doc, id) == value;
    let state = doc.control_mut(id);
    if !same {
        state.selection = TextSelection::caret(editing::to_u32(value.len()));
    }
    state.value = Some(value);
    state.dirty_value = true;
    if let Some(e) = &mut state.date_edit {
        e.values.clear();
    }
    // (Its direction is that of its value.)
    if doc.element(id).is_some_and(|e| {
        e.attr("dir")
            .is_some_and(|d| d.eq_ignore_ascii_case("auto"))
    }) {
        doc.touch_attribute(id, "dir");
    }
}

/// The `value` IDL setter; `false` = `InvalidStateError` (file input).
pub(crate) fn set_value(doc: &mut Document, id: NodeId, v: &str) -> bool {
    let Some(el) = doc.element(id) else {
        return false;
    };
    match kind_of(el) {
        Some(Kind::Input(t)) => match mode(t) {
            Mode::Value => {
                let s = sanitize(el, t, v).into_owned();
                store_value(doc, id, s);
            }
            Mode::Default | Mode::DefaultOn => doc.set_attribute(id, "value", v),
            Mode::Filename => {
                // Only `''` is allowed: it empties the selection.
                if !v.is_empty() {
                    return false;
                }
                set_files(doc, id, Vec::new());
            }
        },
        Some(Kind::Textarea) => store_value(doc, id, editing::normalize_lf(v)),
        Some(Kind::Select) => {
            let opts = options(doc, id);
            let pick = opts.iter().copied().find(|&o| option_value(doc, o) == v);
            doc.control_mut(id).dirty_checked = true;
            for o in opts {
                doc.set_element_state(o, ElementState::CHECKED, Some(o) == pick);
            }
        }
        _ => {}
    }
    true
}

/// The selected files of a file input (empty for anything else).
pub(crate) fn files(doc: &Document, id: NodeId) -> &[SelectedFile] {
    doc.control(id).map_or(&[], |c| &c.files)
}

/// Replace a file input's selection (no events); the control state goes
/// away when nothing else is left in it.
pub(crate) fn set_files(doc: &mut Document, id: NodeId, files: Vec<SelectedFile>) {
    if files.is_empty() && doc.control(id).is_none_or(|c| c.files.is_empty()) {
        return;
    }
    doc.control_mut(id).files = files;
    if doc.control(id).is_some_and(ControlState::is_default) {
        doc.remove_control(id);
    }
}

/// What the file chooser of file input `id` offers (`multiple`,
/// `webkitdirectory`, the `accept` tokens).
pub(crate) fn chooser_request(el: &ElementData) -> FileChooserRequest {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    FileChooserRequest {
        id: NEXT.fetch_add(1, Ordering::Relaxed),
        multiple: el.has_attr("multiple"),
        directory: el.has_attr("webkitdirectory"),
        accept: el
            .attr("accept")
            .unwrap_or("")
            .split(',')
            .map(|t| t.trim().to_ascii_lowercase())
            .filter(|t| !t.is_empty())
            .collect(),
    }
}

/// Set checkedness (checkbox/radio) or selectedness (option), dirty.
pub(crate) fn set_checked(doc: &mut Document, id: NodeId, checked: bool) {
    match kind(doc, id) {
        Some(Kind::Input(InputType::Checkbox)) => {
            doc.control_mut(id).dirty_checked = true;
            doc.set_element_state(id, ElementState::CHECKED, checked);
        }
        Some(Kind::Input(InputType::Radio)) => {
            for r in radio_group(doc, id) {
                doc.control_mut(r).dirty_checked = true;
                if r == id {
                    doc.set_element_state(r, ElementState::CHECKED, checked);
                } else if checked {
                    doc.set_element_state(r, ElementState::CHECKED, false);
                }
            }
        }
        Some(Kind::OptionEl) => match option_select(doc, id) {
            Some(select) => {
                doc.control_mut(select).dirty_checked = true;
                if checked && !is_multiple(doc, select) {
                    for o in options(doc, select) {
                        doc.set_element_state(o, ElementState::CHECKED, o == id);
                    }
                } else {
                    doc.set_element_state(id, ElementState::CHECKED, checked);
                }
            }
            None => {
                doc.control_mut(id).dirty_checked = true;
                doc.set_element_state(id, ElementState::CHECKED, checked);
            }
        },
        _ => {}
    }
}

/// Drop the user/script state of `id` (keeping `parser_form` and the
/// custom validity message); the entry goes away when nothing is left.
fn reset_control(doc: &mut Document, id: NodeId) {
    let Some(state) = doc.control(id) else { return };
    let kept = ControlState {
        parser_form: state.parser_form,
        custom_validity: state.custom_validity.clone(),
        internals: state.internals.clone(),
        ..ControlState::default()
    };
    if kept.is_default() {
        doc.remove_control(id);
    } else {
        *doc.control_mut(id) = kept;
    }
}

/// The reset algorithm (no event): every resettable element of `form`
/// returns to its defaults. Callers run [`sync`] afterwards.
pub(crate) fn reset(doc: &mut Document, form: NodeId) {
    for el in listed_of(doc, form, true) {
        if let Some(Kind::Input(_) | Kind::Textarea | Kind::Select) = kind(doc, el) {
            reset_control(doc, el);
        }
    }
}

// --- numbers ------------------------------------------------------------------------------

/// HTML "valid floating-point number" → value.
pub(crate) fn parse_number(s: &str) -> Option<f64> {
    let b = s.as_bytes();
    let mut i = 0;
    if b.first() == Some(&b'-') {
        i += 1;
    }
    let digits = |i: &mut usize| {
        let start = *i;
        while *i < b.len() && b[*i].is_ascii_digit() {
            *i += 1;
        }
        *i - start
    };
    let int = digits(&mut i);
    let mut frac = 0;
    if i < b.len() && b[i] == b'.' {
        i += 1;
        frac = digits(&mut i);
        if frac == 0 {
            return None;
        }
    }
    if int == 0 && frac == 0 {
        return None;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
            i += 1;
        }
        if digits(&mut i) == 0 {
            return None;
        }
    }
    if i != b.len() {
        return None;
    }
    s.parse::<f64>().ok().filter(|v| v.is_finite())
}

/// Shortest serialization ("50", "0.3").
pub(crate) fn format_number(v: f64) -> String {
    let v = (v * 1e10).round() / 1e10;
    if v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

/// `min`/`max`/`step`/step base of a number or range input.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct NumberRange {
    pub min: Option<f64>,
    pub max: Option<f64>,
    /// `None` = `step=any`.
    pub step: Option<f64>,
    pub base: f64,
}

pub(crate) fn number_range(el: &ElementData) -> NumberRange {
    let num = |name: &str| el.attr(name).and_then(|v| parse_number(v.trim()));
    let range = InputType::of(el) == Some(InputType::Range);
    let step = match el.attr("step").map(str::trim) {
        Some(s) if s.eq_ignore_ascii_case("any") => None,
        other => Some(
            other
                .and_then(parse_number)
                .filter(|&s| s > 0.0)
                .unwrap_or(1.0),
        ),
    };
    if range {
        let min = num("min").unwrap_or(0.0);
        let max = num("max").unwrap_or(100.0).max(min);
        NumberRange {
            min: Some(min),
            max: Some(max),
            step,
            base: min,
        }
    } else {
        let min = num("min");
        NumberRange {
            min,
            max: num("max"),
            step,
            base: min.or_else(|| num("value")).unwrap_or(0.0),
        }
    }
}

/// The step range of a date/time input.
pub(crate) fn date_range(el: &ElementData, k: DateKind) -> datetime::StepRange {
    datetime::StepRange::new(
        k,
        el.attr("min"),
        el.attr("max"),
        el.attr("step"),
        el.attr("value"),
    )
}

/// Snap `v` to the step grid and clamp it into `[min, max]`.
pub(crate) fn clamp_to_range(r: &NumberRange, mut v: f64) -> f64 {
    if let Some(step) = r.step {
        v = r.base + ((v - r.base) / step).round() * step;
    }
    if let Some(max) = r.max
        && v > max
    {
        v = match r.step {
            Some(step) => r.base + ((max - r.base) / step).floor() * step,
            None => max,
        };
    }
    if let Some(min) = r.min
        && v < min
    {
        v = min;
    }
    v
}

fn sanitize_range(el: &ElementData, v: &str) -> String {
    let r = number_range(el);
    let (min, max) = (r.min.unwrap_or(0.0), r.max.unwrap_or(100.0));
    let value = parse_number(v).unwrap_or(min + (max - min) / 2.0);
    format_number(clamp_to_range(&r, value))
}

// --- validity -----------------------------------------------------------------------------

/// Results of `pattern` checks, filled by the engine through
/// `ScriptContext::pattern_matches` (the host cannot call into script).
#[derive(Debug, Default)]
pub(crate) struct Patterns {
    results: HashMap<NodeId, (String, String, Option<bool>)>,
}

impl Patterns {
    /// The cached result for exactly this pattern and value.
    fn lookup(&self, id: NodeId, pattern: &str, value: &str) -> Option<Option<bool>> {
        self.results
            .get(&id)
            .filter(|(p, v, _)| p == pattern && v == value)
            .map(|&(_, _, r)| r)
    }

    pub fn store(&mut self, id: NodeId, pattern: String, value: String, result: Option<bool>) {
        self.results.insert(id, (pattern, value, result));
    }

    pub fn remove(&mut self, id: NodeId) {
        self.results.remove(&id);
    }
}

/// A pattern check the engine still has to run: (element, pattern, value).
pub(crate) type PatternMiss = (NodeId, String, String);

/// Candidate for constraint validation (`willValidate`).
fn is_candidate(doc: &Document, id: NodeId, k: Kind, disabled: bool) -> bool {
    let submittable = match k {
        Kind::Input(t) => !matches!(
            t,
            InputType::Hidden | InputType::Reset | InputType::Button | InputType::Image
        ),
        Kind::Select | Kind::Textarea | Kind::Custom => true,
        Kind::Button => doc
            .element(id)
            .is_some_and(|e| button_type(e) == ButtonType::Submit),
        _ => false,
    };
    submittable
        && !disabled
        // Chrome: `readonly` bars every input type, not only editable ones.
        && !(matches!(k, Kind::Input(_) | Kind::Textarea | Kind::Custom)
            && has(doc, id, "readonly"))
        && !in_datalist(doc, id)
}

/// What is wrong with the first of the email addresses `value` that is.
fn email_message(value: &str) -> String {
    let Some(s) = value.split(',').map(str::trim).find(|s| !valid_email(s)) else {
        return "Please enter an email address.".to_owned();
    };
    let Some((local, domain)) = s.split_once('@') else {
        return format!("Please include an '@' in the email address. '{s}' is missing an '@'.");
    };
    if local.is_empty() {
        return format!("Please enter a part followed by '@'. '{s}' is incomplete.");
    }
    if domain.is_empty() {
        return format!("Please enter a part following '@'. '{s}' is incomplete.");
    }
    const LOCAL: &str = ".!#$%&'*+/=?^_`{|}~-";
    if let Some(c) = local
        .chars()
        .find(|&c| !c.is_ascii_alphanumeric() && !LOCAL.contains(c))
    {
        return format!("A part followed by '@' should not contain the symbol '{c}'.");
    }
    if let Some(c) = domain
        .chars()
        .find(|&c| !c.is_ascii_alphanumeric() && !matches!(c, '.' | '-'))
    {
        return format!("A part following '@' should not contain the symbol '{c}'.");
    }
    if domain.split('.').any(str::is_empty) {
        return format!("'.' is used at a wrong position in '{domain}'.");
    }
    "Please enter an email address.".to_owned()
}

fn valid_email(s: &str) -> bool {
    let Some((local, domain)) = s.split_once('@') else {
        return false;
    };
    const LOCAL: &str = ".!#$%&'*+/=?^_`{|}~-";
    !local.is_empty()
        && local
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || LOCAL.contains(c))
        && !domain.is_empty()
        && domain.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
                && !label.starts_with('-')
                && !label.ends_with('-')
        })
}

/// The failing constraints of a candidate. `radio_missing`: the radio's
/// group is required and has nothing checked.
fn constraint_flags(
    doc: &Document,
    id: NodeId,
    k: Kind,
    radio_missing: bool,
    patterns: &Patterns,
    misses: &mut Vec<PatternMiss>,
) -> ValidityFlags {
    let mut flags = ValidityFlags::NONE;
    let Some(el) = doc.element(id) else {
        return flags;
    };
    let state = doc.control(id);
    if k == Kind::Custom {
        return state
            .and_then(|c| c.internals.as_ref())
            .map_or(flags, |i| i.flags);
    }
    if state
        .and_then(|c| c.custom_validity.as_deref())
        .is_some_and(|m| !m.is_empty())
    {
        flags = flags | ValidityFlags::CUSTOM_ERROR;
    }
    let required = k.required_applies() && el.has_attr("required");
    match k {
        Kind::Select => {
            if required {
                let selected: Vec<NodeId> = options(doc, id)
                    .into_iter()
                    .filter(|&o| is_selected(doc, o))
                    .collect();
                let placeholder = placeholder_option(doc, id);
                if selected.is_empty() || (selected.len() == 1 && Some(selected[0]) == placeholder)
                {
                    flags = flags | ValidityFlags::VALUE_MISSING;
                }
            }
        }
        Kind::Input(InputType::Checkbox) => {
            if required && !is_checked(doc, id) {
                flags = flags | ValidityFlags::VALUE_MISSING;
            }
        }
        Kind::Input(InputType::Radio) => {
            if radio_missing {
                flags = flags | ValidityFlags::VALUE_MISSING;
            }
        }
        Kind::Input(InputType::File) => {
            if required && files(doc, id).is_empty() {
                flags = flags | ValidityFlags::VALUE_MISSING;
            }
        }
        Kind::Input(t) if t.is_date_time() => {
            let k = DateKind::of(t).unwrap_or(DateKind::Date);
            let value = sanitize(el, t, &raw_value(doc, id)).into_owned();
            // Chrome: some editor fields set but no complete value.
            let partial = value.is_empty()
                && state
                    .and_then(|c| c.date_edit.as_deref())
                    .is_some_and(|e| e.values.iter().any(Option::is_some));
            if partial {
                flags = flags | ValidityFlags::BAD_INPUT;
            } else if required && value.is_empty() {
                flags = flags | ValidityFlags::VALUE_MISSING;
            }
            if let Some(m) = datetime::parse(k, &value) {
                let v = datetime::to_number(k, &m);
                let r = date_range(el, k);
                let (under, over) = datetime::range_flags(k, &r, v);
                if under {
                    flags = flags | ValidityFlags::RANGE_UNDERFLOW;
                }
                if over {
                    flags = flags | ValidityFlags::RANGE_OVERFLOW;
                }
                if r.step_mismatch(v) {
                    flags = flags | ValidityFlags::STEP_MISMATCH;
                }
            }
        }
        Kind::Textarea | Kind::Input(_) if k.is_text() || k == Kind::Input(InputType::Range) => {
            let raw = raw_value(doc, id);
            let t = match k {
                Kind::Input(t) => Some(t),
                _ => None,
            };
            let value: Cow<'_, str> = match t {
                Some(t) => sanitize(el, t, &raw),
                None => Cow::Borrowed(&*raw),
            };
            if required && raw.is_empty() {
                flags = flags | ValidityFlags::VALUE_MISSING;
            }
            if t == Some(InputType::Number) && !raw.is_empty() && value.is_empty() {
                flags = flags | ValidityFlags::BAD_INPUT;
            }
            if !value.is_empty() {
                let mismatch = match t {
                    Some(InputType::Email) if el.has_attr("multiple") => {
                        !value.split(',').all(valid_email)
                    }
                    Some(InputType::Email) => !valid_email(&value),
                    Some(InputType::Url) => Url::parse(&value).is_err(),
                    _ => false,
                };
                if mismatch {
                    flags = flags | ValidityFlags::TYPE_MISMATCH;
                }
                if k.pattern_applies()
                    && let Some(pattern) = el.attr("pattern")
                {
                    match patterns.lookup(id, pattern, &value) {
                        Some(Some(false)) => flags = flags | ValidityFlags::PATTERN_MISMATCH,
                        Some(_) => {}
                        None => misses.push((id, pattern.to_owned(), value.clone().into_owned())),
                    }
                }
                if k.length_applies() && state.is_some_and(|c| c.dirty_value) {
                    let len = editing::utf16_len(&value);
                    let limit =
                        |name: &str| el.attr(name).and_then(|v| v.trim().parse::<usize>().ok());
                    if limit("maxlength").is_some_and(|max| len > max) {
                        flags = flags | ValidityFlags::TOO_LONG;
                    }
                    if limit("minlength").is_some_and(|min| len < min) {
                        flags = flags | ValidityFlags::TOO_SHORT;
                    }
                }
                if matches!(t, Some(InputType::Number | InputType::Range))
                    && let Some(v) = parse_number(&value)
                {
                    let r = number_range(el);
                    if r.min.is_some_and(|min| v < min) {
                        flags = flags | ValidityFlags::RANGE_UNDERFLOW;
                    }
                    if r.max.is_some_and(|max| v > max) {
                        flags = flags | ValidityFlags::RANGE_OVERFLOW;
                    }
                    if let Some(step) = r.step {
                        let n = (v - r.base) / step;
                        if (n - n.round()).abs() > 1e-7 {
                            flags = flags | ValidityFlags::STEP_MISMATCH;
                        }
                    }
                }
            }
        }
        _ => {}
    }
    flags
}

/// The validation message for `flags` (English, PLAN.md §9.2).
pub(crate) fn message(doc: &Document, id: NodeId, flags: ValidityFlags) -> String {
    let el = doc.element(id);
    let a = |name: &str| {
        el.and_then(|e| e.attr(name))
            .unwrap_or("")
            .trim()
            .to_owned()
    };
    if !flags.is_valid()
        && let Some(internals) = doc.control(id).and_then(|c| c.internals.as_ref())
    {
        return internals.message.to_string();
    }
    if flags.contains(ValidityFlags::CUSTOM_ERROR) {
        return doc
            .control(id)
            .and_then(|c| c.custom_validity.as_deref())
            .unwrap_or("")
            .to_owned();
    }
    let k = kind(doc, id);
    if flags.contains(ValidityFlags::VALUE_MISSING) {
        return match k {
            Some(Kind::Select) => "Please select an item in the list.",
            Some(Kind::Input(InputType::Radio)) => "Please select one of these options.",
            Some(Kind::Input(InputType::Checkbox)) => {
                "Please check this box if you want to proceed."
            }
            Some(Kind::Input(InputType::File)) => "Please select a file.",
            _ => "Please fill out this field.",
        }
        .to_owned();
    }
    if let Some(Kind::Input(t)) = k
        && let Some(dk) = DateKind::of(t)
        && let Some(el) = el
    {
        if flags.contains(ValidityFlags::BAD_INPUT) {
            return "Please enter a valid value. The field is incomplete or has an invalid date."
                .to_owned();
        }
        let range = ValidityFlags::RANGE_UNDERFLOW
            .union(ValidityFlags::RANGE_OVERFLOW)
            .union(ValidityFlags::STEP_MISMATCH);
        if flags.bits() & range.bits() != 0 {
            let r = date_range(el, dk);
            let v = datetime::parse(dk, &value(doc, id).unwrap_or_default())
                .map_or(0.0, |m| datetime::to_number(dk, &m));
            return datetime::validation_message(
                dk,
                &r,
                v,
                flags.contains(ValidityFlags::RANGE_UNDERFLOW),
                flags.contains(ValidityFlags::RANGE_OVERFLOW),
                flags.contains(ValidityFlags::STEP_MISMATCH),
            );
        }
    }
    if flags.contains(ValidityFlags::BAD_INPUT) {
        return "Please enter a number.".to_owned();
    }
    if flags.contains(ValidityFlags::TYPE_MISMATCH) {
        return match k {
            Some(Kind::Input(InputType::Url)) => "Please enter a URL.",
            _ => return email_message(&value(doc, id).unwrap_or_default()),
        }
        .to_owned();
    }
    if flags.contains(ValidityFlags::PATTERN_MISMATCH) {
        return "Please match the requested format.".to_owned();
    }
    if flags.contains(ValidityFlags::TOO_LONG) {
        return format!(
            "Please shorten this text to {} characters or less.",
            a("maxlength")
        );
    }
    if flags.contains(ValidityFlags::TOO_SHORT) {
        return format!(
            "Please lengthen this text to {} characters or more.",
            a("minlength")
        );
    }
    if flags.contains(ValidityFlags::RANGE_OVERFLOW) {
        return format!("Value must be less than or equal to {}.", a("max"));
    }
    if flags.contains(ValidityFlags::RANGE_UNDERFLOW) {
        return format!("Value must be greater than or equal to {}.", a("min"));
    }
    if flags.contains(ValidityFlags::STEP_MISMATCH) {
        return "Please enter a valid value.".to_owned();
    }
    String::new()
}

fn radio_group_missing(doc: &Document, radio: NodeId) -> bool {
    let group = radio_group(doc, radio);
    group.iter().any(|&r| has(doc, r, "required")) && !group.iter().any(|&r| is_checked(doc, r))
}

/// `validity`/`willValidate`/`validationMessage` of one element (uses the
/// current flags; callers sync first). Pattern checks not in `patterns`
/// are skipped and reported in `misses`.
pub(crate) fn validity(
    doc: &Document,
    id: NodeId,
    patterns: &Patterns,
    misses: &mut Vec<PatternMiss>,
) -> Validity {
    let Some(k) = kind(doc, id) else {
        return Validity::default();
    };
    if !is_candidate(doc, id, k, is_disabled(doc, id)) {
        return Validity::default();
    }
    let radio_missing = k == Kind::Input(InputType::Radio) && radio_group_missing(doc, id);
    let flags = constraint_flags(doc, id, k, radio_missing, patterns, misses);
    Validity {
        flags,
        will_validate: true,
        message: message(doc, id, flags),
    }
}

/// The invalid candidates among `form`'s elements, in tree order.
pub(crate) fn invalid_controls(doc: &Document, form: NodeId) -> Vec<NodeId> {
    listed_of(doc, form, true)
        .into_iter()
        .filter(|&n| doc.element_state(n).contains(ElementState::INVALID))
        .collect()
}

// --- flag sync ----------------------------------------------------------------------------

/// Bring every form-derived [`ElementState`] flag of the document up to
/// date with the DOM and the control table, and store sanitized defaults
/// that differ from the raw default (one pass over the document; only
/// real flag changes are recorded). Returns the pattern checks the engine
/// should run.
pub(crate) fn sync(doc: &mut Document, patterns: &Patterns) -> Vec<PatternMiss> {
    sync_tree(doc, NodeId::ROOT, patterns)
}

/// [`sync`] for the tree of `root`: the document, or a tree script built and
/// has not inserted yet.
pub(crate) fn sync_tree(doc: &mut Document, root: NodeId, patterns: &Patterns) -> Vec<PatternMiss> {
    // Controls inside shadow trees participate too (`descendants` alone is
    // light-DOM); form owner/`form`-id lookup is scoped per tree below.
    let controls: Vec<(NodeId, Kind)> = std::iter::once(root)
        .chain(doc.shadow_including_descendants(root))
        .filter_map(|id| Some((id, kind(doc, id)?)))
        .collect();
    let mut misses = Vec::new();
    if controls.is_empty() {
        return misses;
    }

    // Sanitized defaults that differ from the raw default.
    for &(id, k) in &controls {
        let Kind::Input(t) = k else { continue };
        if mode(t) != Mode::Value || doc.control(id).is_some_and(|c| c.dirty_value) {
            continue;
        }
        let Some(el) = doc.element(id) else { continue };
        let def = el.attr("value").unwrap_or("");
        let clean = sanitize(el, t, def);
        if clean != def {
            let clean = clean.into_owned();
            if doc.control(id).and_then(|c| c.value.as_deref()) != Some(clean.as_str()) {
                doc.control_mut(id).value = Some(clean);
            }
        } else if doc.control(id).is_some_and(|c| c.value.is_some()) {
            doc.control_mut(id).value = None;
            if doc.control(id).is_some_and(ControlState::is_default) {
                doc.remove_control(id);
            }
        }
    }

    // Checkedness and selectedness.
    let mut checked: Vec<(NodeId, bool)> = Vec::new();
    let mut groups: HashMap<(NodeId, Option<NodeId>, String), Vec<NodeId>> = HashMap::new();
    let mut group_of: HashMap<NodeId, (NodeId, Option<NodeId>, String)> = HashMap::new();
    let stored = |doc: &Document, id: NodeId, attr_name: &str, dirty: bool| {
        if dirty {
            is_checked(doc, id)
        } else {
            has(doc, id, attr_name)
        }
    };
    for &(id, k) in &controls {
        match k {
            Kind::Input(InputType::Checkbox) => {
                let dirty = doc.control(id).is_some_and(|c| c.dirty_checked);
                checked.push((id, stored(doc, id, "checked", dirty)));
            }
            Kind::Input(InputType::Radio) => {
                let name = attr(doc, id, "name").unwrap_or("");
                let key = if name.is_empty() {
                    // Alone: a key no named group can have.
                    (tree_root(doc, id), Some(id), "\0".to_owned())
                } else {
                    (tree_root(doc, id), form_owner(doc, id), name.to_owned())
                };
                group_of.insert(id, key.clone());
                groups.entry(key).or_default().push(id);
            }
            Kind::Select => {
                let dirty = doc.control(id).is_some_and(|c| c.dirty_checked);
                let opts = options(doc, id);
                let mut sel: Vec<bool> = opts
                    .iter()
                    .map(|&o| stored(doc, o, "selected", dirty))
                    .collect();
                if !is_multiple(doc, id) {
                    if let Some(last) = sel.iter().rposition(|&s| s) {
                        sel.iter_mut().enumerate().for_each(|(i, s)| *s = i == last);
                    } else if !dirty
                        && display_size(doc, id) == 1
                        && let Some(first) = opts.iter().position(|&o| !is_disabled(doc, o))
                    {
                        sel[first] = true;
                    }
                }
                checked.extend(opts.into_iter().zip(sel));
            }
            Kind::OptionEl if option_select(doc, id).is_none() => {
                let dirty = doc.control(id).is_some_and(|c| c.dirty_checked);
                checked.push((id, stored(doc, id, "selected", dirty)));
            }
            _ => {}
        }
    }
    let mut group_checked: HashMap<(NodeId, Option<NodeId>, String), bool> = HashMap::new();
    for (key, members) in &groups {
        let states: Vec<bool> = members
            .iter()
            .map(|&r| {
                let dirty = doc.control(r).is_some_and(|c| c.dirty_checked);
                stored(doc, r, "checked", dirty)
            })
            .collect();
        let winner = states.iter().rposition(|&s| s);
        group_checked.insert(key.clone(), winner.is_some());
        for (i, &r) in members.iter().enumerate() {
            checked.push((r, Some(i) == winner));
        }
    }
    for (id, on) in checked {
        doc.set_element_state(id, ElementState::CHECKED, on);
    }

    // Default buttons.
    let mut default_buttons: HashMap<NodeId, NodeId> = HashMap::new();
    for &(id, _) in &controls {
        if is_submit_button(doc, id)
            && let Some(form) = form_owner(doc, id)
        {
            default_buttons.entry(form).or_insert(id);
        }
    }

    // Per-element flags.
    let mut updates: Vec<(NodeId, ElementState, ElementState)> = Vec::new();
    let mut invalid: Vec<NodeId> = Vec::new();
    for &(id, k) in &controls {
        let disabled = is_disabled(doc, id);
        let mut on = ElementState::NONE;
        let mut mask = SYNCED.difference(ElementState::CHECKED);
        if disabled {
            on = on.union(ElementState::DISABLED);
        }
        let el = doc.element(id).expect("control is an element");
        if k.readonly_applies() && !disabled && !el.has_attr("readonly") {
            on = on.union(ElementState::READ_WRITE);
        }
        if k == Kind::Editable {
            on = on.union(ElementState::READ_WRITE);
        }
        if k.placeholder_applies()
            && el
                .attr("placeholder")
                .is_some_and(|p| !p.trim_matches(['\r', '\n']).is_empty())
            && raw_value(doc, id).is_empty()
        {
            on = on.union(ElementState::PLACEHOLDER_SHOWN);
        }
        match k {
            Kind::Input(InputType::Checkbox | InputType::Radio) if el.has_attr("checked") => {
                on = on.union(ElementState::DEFAULT);
            }
            Kind::OptionEl if el.has_attr("selected") => on = on.union(ElementState::DEFAULT),
            _ => {}
        }
        if is_submit_button(doc, id)
            && form_owner(doc, id).is_some_and(|f| default_buttons.get(&f) == Some(&id))
        {
            on = on.union(ElementState::DEFAULT);
        }
        match k {
            Kind::Input(InputType::Radio) => {
                mask = mask.union(ElementState::INDETERMINATE);
                let key = &group_of[&id];
                if !group_checked[key] {
                    on = on.union(ElementState::INDETERMINATE);
                }
            }
            Kind::Progress => {
                mask = mask.union(ElementState::INDETERMINATE);
                if !el.has_attr("value") {
                    on = on.union(ElementState::INDETERMINATE);
                }
            }
            Kind::Input(InputType::Checkbox) => {}
            Kind::Input(_) => mask = mask.union(ElementState::INDETERMINATE),
            _ => {}
        }
        if is_candidate(doc, id, k, disabled) {
            let radio_missing = k == Kind::Input(InputType::Radio) && {
                let key = &group_of[&id];
                !group_checked[key] && groups[key].iter().any(|&r| has(doc, r, "required"))
            };
            let flags = constraint_flags(doc, id, k, radio_missing, patterns, &mut misses);
            if flags.is_valid() {
                on = on.union(ElementState::VALID);
            } else {
                on = on.union(ElementState::INVALID);
                invalid.push(id);
            }
            if doc.control(id).is_some_and(|c| c.touched) {
                on = on.union(if flags.is_valid() {
                    ElementState::USER_VALID
                } else {
                    ElementState::USER_INVALID
                });
            }
            let limited = matches!(k, Kind::Input(t) if t == InputType::Range
                || (t == InputType::Number || Kind::Input(t).is_date_time())
                    && (el.has_attr("min") || el.has_attr("max")));
            if limited {
                let out = ValidityFlags::RANGE_UNDERFLOW;
                let out = flags.contains(out) || flags.contains(ValidityFlags::RANGE_OVERFLOW);
                on = on.union(if out {
                    ElementState::OUT_OF_RANGE
                } else {
                    ElementState::IN_RANGE
                });
            }
        }
        updates.push((id, on, mask));
    }
    // Forms and fieldsets: invalid when they contain an invalid candidate.
    let mut invalid_groups: Vec<NodeId> = Vec::new();
    for &id in &invalid {
        let root = tree_root(doc, id);
        invalid_groups.extend(
            doc.ancestors(id)
                .take_while(|&a| a != root)
                .filter(|&a| is_el(doc, a, "fieldset")),
        );
        invalid_groups.extend(form_owner(doc, id));
    }
    for (id, on, _) in &mut updates {
        if is_el(doc, *id, "form") || is_el(doc, *id, "fieldset") {
            let flag = if invalid_groups.contains(id) {
                ElementState::INVALID
            } else {
                ElementState::VALID
            };
            *on = on.union(flag);
        }
    }
    for (id, on, mask) in updates {
        doc.set_element_state(id, on, true);
        doc.set_element_state(id, mask.difference(on), false);
    }
    misses
}

// --- entry list and encodings -------------------------------------------------------------

/// Greedy hard wrap at `cols` characters (textarea `wrap=hard`).
fn hard_wrap(value: &str, cols: usize) -> String {
    let mut out = String::with_capacity(value.len());
    for (i, line) in value.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let mut width = 0;
        for word in line.split_inclusive(' ') {
            let w = word.chars().count();
            if width > 0 && width + w.saturating_sub(usize::from(word.ends_with(' '))) > cols {
                out.push('\n');
                width = 0;
            }
            out.push_str(word);
            width += w;
        }
    }
    out
}

/// The entry list of `form` for `submitter` (tree order; disabled,
/// unnamed, unchecked and non-submitter buttons skipped). `coords`: the
/// click position inside an image submitter.
pub(crate) fn entry_list(
    doc: &Document,
    form: NodeId,
    submitter: Option<NodeId>,
    coords: (i32, i32),
) -> Vec<(String, EntryValue)> {
    let mut out = Vec::new();
    for id in listed_of(doc, form, true) {
        let Some(k) = kind(doc, id) else { continue };
        let Some(el) = doc.element(id) else { continue };
        if !matches!(
            k,
            Kind::Input(_) | Kind::Textarea | Kind::Select | Kind::Button | Kind::Custom
        ) || in_datalist(doc, id)
            || is_disabled(doc, id)
            || (is_button(k) && Some(id) != submitter)
            || (matches!(k, Kind::Input(t) if t.is_checkable()) && !is_checked(doc, id))
        {
            continue;
        }
        let name = el.attr("name").unwrap_or("");
        let text = |v: String| EntryValue::Text(v);
        if k == Kind::Custom {
            let value = doc.control(id).and_then(|c| c.internals.as_ref());
            for (own, v) in value.map_or(&[][..], |i| &i.value) {
                let key = own.as_deref().unwrap_or(name);
                if own.is_some() || !key.is_empty() {
                    out.push((key.to_owned(), v.clone()));
                }
            }
            continue;
        }
        if k == Kind::Input(InputType::Image) {
            let (x, y) = if name.is_empty() {
                ("x".to_owned(), "y".to_owned())
            } else {
                (format!("{name}.x"), format!("{name}.y"))
            };
            out.push((x, text(coords.0.to_string())));
            out.push((y, text(coords.1.to_string())));
            continue;
        }
        if name.is_empty() {
            continue;
        }
        match k {
            Kind::Select => {
                for o in options(doc, id) {
                    if is_selected(doc, o) && !is_disabled(doc, o) {
                        out.push((name.to_owned(), text(option_value(doc, o))));
                    }
                }
            }
            Kind::Input(InputType::File) => {
                let selected = files(doc, id);
                if selected.is_empty() {
                    out.push((name.to_owned(), EntryValue::File(None)));
                }
                for f in selected {
                    out.push((name.to_owned(), EntryValue::File(Some(f.clone()))));
                }
            }
            Kind::Input(InputType::Hidden) if name.eq_ignore_ascii_case("_charset_") => {
                out.push((
                    name.to_owned(),
                    text(form_encoding(doc, form).name().to_owned()),
                ));
            }
            Kind::Button => {
                out.push((
                    name.to_owned(),
                    text(el.attr("value").unwrap_or("").to_owned()),
                ));
            }
            Kind::Textarea => {
                let mut v = raw_value(doc, id).into_owned();
                if el
                    .attr("wrap")
                    .is_some_and(|w| w.eq_ignore_ascii_case("hard"))
                {
                    let cols = el
                        .attr("cols")
                        .and_then(|c| c.trim().parse::<usize>().ok())
                        .filter(|&c| c > 0)
                        .unwrap_or(20);
                    v = hard_wrap(&v, cols);
                }
                out.push((name.to_owned(), text(v)));
            }
            _ => out.push((name.to_owned(), text(value(doc, id).unwrap_or_default()))),
        }
        if let Some(dirname) = el.attr("dirname").filter(|d| !d.is_empty())
            && matches!(
                k,
                Kind::Textarea | Kind::Input(InputType::Text | InputType::Search)
            )
        {
            let dir = match lumen_common::direction::directionality(doc, id) {
                Direction::Rtl => "rtl",
                Direction::Ltr => "ltr",
            };
            out.push((dirname.to_owned(), text(dir.to_owned())));
        }
    }
    out
}

/// Every line break (CR, LF, CRLF) → CRLF.
fn crlf(s: &str) -> Cow<'_, str> {
    if !s.contains(['\r', '\n']) {
        return Cow::Borrowed(s);
    }
    Cow::Owned(editing::normalize_lf(s).replace('\n', "\r\n"))
}

/// `application/x-www-form-urlencoded` byte serializer.
fn urlencode_into(out: &mut String, s: &str, encoding: &'static Encoding) {
    // (`&#1234;` for what the encoding lacks: escaped as the rest.)
    for &b in &*charset::encode_html(encoding, s) {
        match b {
            b' ' => out.push('+'),
            b'*' | b'-' | b'.' | b'_' | b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z' => {
                out.push(b as char);
            }
            _ => {
                const HEX: &[u8; 16] = b"0123456789ABCDEF";
                out.push('%');
                out.push(HEX[usize::from(b >> 4)] as char);
                out.push(HEX[usize::from(b & 15)] as char);
            }
        }
    }
}

/// The text an entry contributes to the URL-encoded and plain-text
/// encodings: a file's name.
fn entry_text(value: &EntryValue) -> &str {
    match value {
        EntryValue::Text(t) => t,
        EntryValue::File(f) => f.as_ref().map_or("", |f| &f.name),
        EntryValue::Blob(f) => &f.name,
    }
}

pub(crate) fn urlencoded(entries: &[(String, EntryValue)], encoding: &'static Encoding) -> String {
    let mut out = String::new();
    for (i, (name, value)) in entries.iter().enumerate() {
        if i > 0 {
            out.push('&');
        }
        urlencode_into(&mut out, &crlf(name), encoding);
        out.push('=');
        urlencode_into(&mut out, &crlf(entry_text(value)), encoding);
    }
    out
}

pub(crate) fn text_plain(entries: &[(String, EntryValue)], encoding: &'static Encoding) -> Vec<u8> {
    let mut out = String::new();
    for (name, value) in entries {
        out.push_str(&crlf(name));
        out.push('=');
        out.push_str(&crlf(entry_text(value)));
        out.push_str("\r\n");
    }
    charset::encode_html(encoding, &out).into_owned()
}

fn escape_part_name(s: &str) -> String {
    s.replace('"', "%22")
        .replace('\r', "%0D")
        .replace('\n', "%0A")
}

/// `multipart/form-data`: file parts carry the file's name, type and its
/// contents read now (an unreadable file sends an empty part, as Chrome).
pub(crate) fn multipart(
    entries: &[(String, EntryValue)],
    boundary: &str,
    encoding: &'static Encoding,
) -> Vec<u8> {
    let encode = |s: &str| charset::encode_html(encoding, s).into_owned();
    let mut out = Vec::new();
    for (name, value) in entries {
        out.extend_from_slice(b"--");
        out.extend_from_slice(boundary.as_bytes());
        out.extend_from_slice(b"\r\nContent-Disposition: form-data; name=\"");
        out.extend_from_slice(&encode(&escape_part_name(name)));
        out.push(b'"');
        match value {
            EntryValue::Text(t) => {
                out.extend_from_slice(b"\r\n\r\n");
                out.extend_from_slice(&encode(&crlf(t)));
            }
            EntryValue::File(_) | EntryValue::Blob(_) => {
                let (filename, mime, bytes) = match value {
                    EntryValue::Blob(f) => (&*f.name, &*f.mime, Cow::Borrowed(&f.bytes)),
                    EntryValue::File(Some(f)) => {
                        (&*f.name, &*f.mime, Cow::Owned(f.read().unwrap_or_default()))
                    }
                    _ => ("", "", Cow::Owned(Vec::new())),
                };
                let mime = if mime.is_empty() {
                    "application/octet-stream"
                } else {
                    mime
                };
                out.extend_from_slice(b"; filename=\"");
                out.extend_from_slice(&encode(&escape_part_name(filename)));
                out.extend_from_slice(b"\"\r\nContent-Type: ");
                out.extend_from_slice(mime.as_bytes());
                out.extend_from_slice(b"\r\n\r\n");
                out.extend_from_slice(&bytes);
            }
        }
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"--");
    out.extend_from_slice(boundary.as_bytes());
    out.extend_from_slice(b"--\r\n");
    out
}

/// `----LumenFormBoundary` + 16 hex digits from a counter and the clock.
pub(crate) fn new_boundary() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let clock = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    let mixed = clock ^ n.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    format!("----LumenFormBoundary{mixed:016x}")
}

/// What submitting a form does.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Plan {
    Open {
        url: Url,
        /// `target`, of the submitter, the form or the `<base>`.
        target: String,
        post: Option<Arc<PostData>>,
    },
    /// A `javascript:` action: run it in the page.
    JavaScript(Url),
}

fn submitter_attr<'a>(
    doc: &'a Document,
    form: NodeId,
    submitter: Option<NodeId>,
    form_attr: &str,
    submitter_attr: &str,
) -> Option<&'a str> {
    submitter
        .and_then(|s| attr(doc, s, submitter_attr))
        .or_else(|| attr(doc, form, form_attr))
}

/// Where submitting `form` goes: `None` for an invalid URL.
pub(crate) fn action(doc: &Document, form: NodeId, submitter: Option<NodeId>) -> Option<Url> {
    let action = submitter_attr(doc, form, submitter, "action", "formaction").unwrap_or("");
    if action.trim().is_empty() {
        Some(doc.url.clone())
    } else {
        doc.resolve_url(action)
    }
}

/// What `form` sends its text in: the first encoding of `accept-charset`, else
/// the document's.
pub(crate) fn form_encoding(doc: &Document, form: NodeId) -> &'static Encoding {
    let stated = attr(doc, form, "accept-charset").and_then(|list| {
        list.split_ascii_whitespace()
            .find_map(|label| Encoding::for_label(label.as_bytes()))
    });
    stated.unwrap_or(doc.encoding).output_encoding()
}

/// The navigation for submitting `form` (no events, no validation).
pub(crate) fn plan_submission(
    doc: &Document,
    form: NodeId,
    submitter: Option<NodeId>,
    coords: (i32, i32),
    boundary: &str,
    changed: Option<Vec<(String, EntryValue)>>,
) -> Option<Plan> {
    let mut url = action(doc, form, submitter)?;
    let method = submitter_attr(doc, form, submitter, "method", "formmethod")
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    // `method=dialog` closes the form's `<dialog>` (script does, on the
    // trusted `submit` event); there is nothing to navigate.
    if method == "dialog" {
        return None;
    }
    if url.scheme() == "javascript" {
        return Some(Plan::JavaScript(url));
    }
    let target = submitter
        .and_then(|s| attr(doc, s, "formtarget"))
        .or_else(|| attr(doc, form, "target"))
        .or_else(|| {
            doc.elements_by_tag("base")
                .find_map(|b| attr(doc, b, "target"))
        })
        .unwrap_or("")
        .to_owned();
    let entries = changed.unwrap_or_else(|| entry_list(doc, form, submitter, coords));
    let encoding = form_encoding(doc, form);
    if method != "post" {
        url.set_query(Some(&urlencoded(&entries, encoding)));
        return Some(Plan::Open {
            url,
            target,
            post: None,
        });
    }
    let enctype = submitter_attr(doc, form, submitter, "enctype", "formenctype")
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if url.scheme() == "mailto" {
        let body = mail_body(&entries, enctype == "text/plain", encoding);
        let query = match url.query().filter(|q| !q.is_empty()) {
            Some(query) => format!("{query}&{body}"),
            None => body,
        };
        url.set_query(Some(&query));
        return Some(Plan::Open {
            url,
            target,
            post: None,
        });
    }
    let (content_type, body) = match enctype.as_str() {
        "multipart/form-data" => (
            format!("multipart/form-data; boundary={boundary}"),
            multipart(&entries, boundary, encoding),
        ),
        "text/plain" => (
            format!("text/plain;charset={}", encoding.name()),
            text_plain(&entries, encoding),
        ),
        _ => (
            "application/x-www-form-urlencoded".to_owned(),
            urlencoded(&entries, encoding).into_bytes(),
        ),
    };
    Some(Plan::Open {
        url,
        target,
        post: Some(Arc::new(PostData { content_type, body })),
    })
}

/// The `body=` a form posted to `mailto:` writes the letter with, as Chromium
/// has it: `text/plain` is read as if it were url-encoded and ends with an
/// empty line; anything else counts as url-encoded.
fn mail_body(entries: &[(String, EntryValue)], plain: bool, encoding: &'static Encoding) -> String {
    let mut text = urlencoded(entries, encoding);
    if plain {
        text = String::from_utf8_lossy(&text_plain(entries, UTF_8))
            .replace('&', "\r\n")
            .replace('+', " ");
        let decoded = lumen_common::net::percent_decode(text.as_bytes());
        text = String::from_utf8_lossy(&decoded).into_owned() + "\r\n";
    }
    let mut out = "body=".to_owned();
    urlencode_into(&mut out, &crlf(&text), UTF_8);
    out.replace('+', "%20")
}

/// Elements with an `autofocus` attribute, in tree order.
pub(crate) fn autofocus_candidates(doc: &Document) -> Vec<NodeId> {
    doc.descendants(NodeId::ROOT)
        .filter(|&n| {
            matches!(&doc.node(n).data, NodeData::Element(e) if e.namespace == Namespace::Html && e.has_attr("autofocus"))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use lumen_common::dom::{Attribute, ShadowRootData, ShadowRootMode};
    use lumen_common::fakes::DocBuilder;

    use super::*;

    /// (What Chromium 159 navigates to.)
    #[test]
    fn a_form_writes_a_letter() {
        let old = "mailto:x@y.z?subject=s%20t";
        let coded = "a%3Db%2Bc%252Bd%2526%2525%253D1%26t%3Dl1%250D%250Al2";
        let plain = "a%3Db%20c%20d%0D%0A%25%3D1%0D%0At%3Dl1%0D%0Al2%0D%0A%0D%0A";
        for (method, enctype, action, expected) in [
            (
                "get",
                "",
                old,
                "mailto:x@y.z?a=b+c%2Bd%26%25%3D1&t=l1%0D%0Al2".to_owned(),
            ),
            ("post", "", old, format!("{old}&body={coded}")),
            (
                "post",
                "",
                "mailto:x@y.z",
                format!("mailto:x@y.z?body={coded}"),
            ),
            ("post", "text/plain", old, format!("{old}&body={plain}")),
            (
                "post",
                "multipart/form-data",
                old,
                format!("{old}&body={coded}"),
            ),
        ] {
            let doc = DocBuilder::new("https://a.test/")
                .open("html", &[])
                .open("body", &[])
                .open(
                    "form",
                    &[
                        ("id", "f"),
                        ("method", method),
                        ("enctype", enctype),
                        ("action", action),
                    ],
                )
                .open("input", &[("name", "a"), ("value", "b c+d&%=1")])
                .close()
                .open(
                    "input",
                    &[("type", "hidden"), ("name", "t"), ("value", "l1\nl2")],
                )
                .close()
                .close()
                .close()
                .close()
                .finish();
            let form = doc.element_by_id("f").unwrap();
            let plan = plan_submission(&doc, form, None, (0, 0), "B", None);
            let Some(Plan::Open {
                url, post: None, ..
            }) = plan
            else {
                panic!("{plan:?}");
            };
            assert_eq!(url.as_str(), expected, "{method} {enctype}");
        }
    }

    fn form_doc(f: impl FnOnce(DocBuilder) -> DocBuilder) -> (Document, NodeId) {
        let b = DocBuilder::new("https://a.test/page?old=1#frag")
            .open("html", &[])
            .open("body", &[])
            .open("form", &[("id", "f")]);
        let doc = f(b).close().close().close().finish();
        let form = doc.element_by_id("f").unwrap();
        (doc, form)
    }

    fn id(doc: &Document, v: &str) -> NodeId {
        doc.element_by_id(v).unwrap()
    }

    #[test]
    fn numbers() {
        assert_eq!(parse_number("1.5e3"), Some(1500.0));
        assert_eq!(parse_number("-.5"), Some(-0.5));
        for bad in ["", "1.", "+1", "1e", "abc", "inf", " 1"] {
            assert_eq!(parse_number(bad), None, "{bad}");
        }
        assert_eq!(format_number(50.0), "50");
        assert_eq!(format_number(0.1 + 0.2), "0.3");
    }

    /// `checked = true` on a named radio before it is inserted sticks (it
    /// is its own tree root; Wikipedia's appearance menu built its radios
    /// that way and showed none selected).
    #[test]
    fn detached_named_radio_keeps_its_checkedness() {
        let (mut doc, _form) = form_doc(|b| b);
        let r = doc.create_element(
            "input",
            vec![
                lumen_common::dom::Attribute::new("type", "radio"),
                lumen_common::dom::Attribute::new("name", "g"),
            ],
        );
        set_checked(&mut doc, r, true);
        assert!(doc.element_state(r).contains(ElementState::CHECKED));
    }

    #[test]
    fn sync_sets_flags_and_radio_exclusivity() {
        let (mut doc, form) = form_doc(|b| {
            b.open(
                "input",
                &[("id", "c"), ("type", "checkbox"), ("checked", "")],
            )
            .close()
            .open(
                "input",
                &[
                    ("id", "r1"),
                    ("type", "radio"),
                    ("name", "g"),
                    ("checked", ""),
                ],
            )
            .close()
            .open(
                "input",
                &[
                    ("id", "r2"),
                    ("type", "radio"),
                    ("name", "g"),
                    ("checked", ""),
                ],
            )
            .close()
            .open(
                "input",
                &[("id", "t"), ("required", ""), ("placeholder", "x")],
            )
            .close()
            .open("fieldset", &[("id", "fs"), ("disabled", "")])
            .open("legend", &[])
            .open("input", &[("id", "in-legend")])
            .close()
            .close()
            .open("input", &[("id", "off")])
            .close()
            .close()
            .open("select", &[("id", "s")])
            .open("option", &[("id", "o1")])
            .text("A")
            .close()
            .open("option", &[("id", "o2"), ("disabled", "")])
            .text("B")
            .close()
            .close()
        });
        sync(&mut doc, &Patterns::default());
        let st = |n: &str| doc.element_state(id(&doc, n));
        assert!(st("c").contains(ElementState::CHECKED.union(ElementState::DEFAULT)));
        assert!(!st("r1").contains(ElementState::CHECKED));
        assert!(st("r2").contains(ElementState::CHECKED));
        assert!(st("t").contains(ElementState::INVALID.union(ElementState::PLACEHOLDER_SHOWN)));
        assert!(st("t").contains(ElementState::READ_WRITE));
        assert!(doc.element_state(form).contains(ElementState::INVALID));
        assert!(!st("in-legend").contains(ElementState::DISABLED));
        assert!(st("off").contains(ElementState::DISABLED));
        assert!(
            st("o1").contains(ElementState::CHECKED),
            "first enabled option"
        );
        assert!(st("o2").contains(ElementState::DISABLED));
        assert_eq!(
            doc.controls().count(),
            0,
            "untouched controls have no state"
        );

        let r1 = id(&doc, "r1");
        set_checked(&mut doc, r1, true);
        sync(&mut doc, &Patterns::default());
        assert!(is_checked(&doc, r1) && !is_checked(&doc, id(&doc, "r2")));
    }

    #[test]
    fn form_flags_reach_controls_inside_shadow_trees() {
        let mut doc = DocBuilder::new("https://a.test/")
            .open("html", &[])
            .open("body", &[])
            .open("x-host", &[("id", "host")])
            .close()
            .close()
            .close()
            .finish();
        let host = id(&doc, "host");
        let root = doc
            .attach_shadow(
                host,
                ShadowRootData {
                    mode: ShadowRootMode::Open,
                    delegates_focus: false,
                    ..ShadowRootData::default()
                },
            )
            .unwrap();
        let ta = doc.create_element(
            "textarea",
            vec![Attribute::new("placeholder", "Search Reddit")],
        );
        doc.append_child(root, ta);
        let light = doc.create_element("input", vec![Attribute::new("placeholder", "Search")]);
        let body = doc.elements_by_tag("body").next().unwrap();
        doc.append_child(body, light);
        sync(&mut doc, &Patterns::default());
        assert!(
            doc.element_state(ta)
                .contains(ElementState::PLACEHOLDER_SHOWN),
            "a shadow-tree control gets its form flags"
        );
        assert!(
            doc.element_state(light)
                .contains(ElementState::PLACEHOLDER_SHOWN),
            "light-DOM controls keep working"
        );
        doc.control_mut(ta).value = Some("typed".into());
        sync(&mut doc, &Patterns::default());
        assert!(
            !doc.element_state(ta)
                .contains(ElementState::PLACEHOLDER_SHOWN),
            "the flag follows the shadow control's value"
        );
    }

    #[test]
    fn shadow_controls_resolve_the_form_owner_in_their_own_tree() {
        let mut doc = DocBuilder::new("https://a.test/")
            .open("html", &[])
            .open("body", &[])
            .open("form", &[("id", "f")])
            .open("fieldset", &[("disabled", "")])
            .open("x-host", &[("id", "host")])
            .close()
            .close()
            .close()
            .close()
            .close()
            .finish();
        let host = id(&doc, "host");
        let root = doc
            .attach_shadow(
                host,
                ShadowRootData {
                    mode: ShadowRootMode::Open,
                    delegates_focus: false,
                    ..ShadowRootData::default()
                },
            )
            .unwrap();
        let inner = doc.create_element("form", vec![Attribute::new("id", "inner")]);
        doc.append_child(root, inner);
        let ta = doc.create_element("textarea", vec![Attribute::new("placeholder", "x")]);
        doc.append_child(inner, ta);
        let via_form = doc.create_element("input", vec![Attribute::new("form", "inner")]);
        doc.append_child(root, via_form);
        let outer_ref = doc.create_element("input", vec![Attribute::new("form", "f")]);
        doc.append_child(root, outer_ref);
        let light = doc.create_element("input", vec![]);
        let form = id(&doc, "f");
        doc.append_child(form, light);
        sync(&mut doc, &Patterns::default());
        assert_eq!(
            form_owner(&doc, ta),
            Some(inner),
            "nearest ancestor form in the same tree"
        );
        assert_eq!(
            form_owner(&doc, via_form),
            Some(inner),
            "form= looks the id up in the control's tree"
        );
        assert_eq!(
            form_owner(&doc, outer_ref),
            None,
            "a shadow control must not bind to an outer light-DOM form"
        );
        assert_eq!(
            form_owner(&doc, light),
            Some(form),
            "light-DOM ownership is unchanged"
        );
        assert!(
            !doc.element_state(ta).contains(ElementState::DISABLED),
            "an outer disabled fieldset must not reach into the shadow tree"
        );
        assert!(
            doc.element_state(ta)
                .contains(ElementState::PLACEHOLDER_SHOWN),
            "flags still land in the shadow tree"
        );
    }

    #[test]
    fn get_and_post_encodings() {
        let (mut doc, form) = form_doc(|b| {
            b.open("input", &[("name", "q"), ("value", "a b")])
                .close()
                .open("input", &[("name", "x"), ("value", "é")])
                .close()
                .open(
                    "input",
                    &[("name", "skip"), ("disabled", ""), ("value", "1")],
                )
                .close()
                .open("input", &[("type", "checkbox"), ("name", "c")])
                .close()
                .open("input", &[("type", "file"), ("name", "up")])
                .close()
                .open("textarea", &[("name", "t")])
                .text("l1\nl2")
                .close()
        });
        sync(&mut doc, &Patterns::default());
        let Some(Plan::Open { url, post, .. }) =
            plan_submission(&doc, form, None, (0, 0), "B", None)
        else {
            panic!("plan")
        };
        assert_eq!(
            url.as_str(),
            "https://a.test/page?q=a+b&x=%C3%A9&up=&t=l1%0D%0Al2#frag"
        );
        assert!(post.is_none());
        let entries = entry_list(&doc, form, None, (0, 0));
        let body = String::from_utf8(multipart(&entries, "B", UTF_8)).unwrap();
        assert_eq!(
            body,
            "--B\r\nContent-Disposition: form-data; name=\"q\"\r\n\r\na b\r\n\
             --B\r\nContent-Disposition: form-data; name=\"x\"\r\n\r\né\r\n\
             --B\r\nContent-Disposition: form-data; name=\"up\"; filename=\"\"\r\nContent-Type: application/octet-stream\r\n\r\n\r\n\
             --B\r\nContent-Disposition: form-data; name=\"t\"\r\n\r\nl1\r\nl2\r\n--B--\r\n"
        );
        assert_eq!(
            String::from_utf8(text_plain(&entries, encoding_rs::UTF_8)).unwrap(),
            "q=a b\r\nx=é\r\nup=\r\nt=l1\r\nl2\r\n"
        );
        assert_eq!(escape_part_name("a\"b\r\n"), "a%22b%0D%0A");
    }

    #[test]
    fn values_and_reset() {
        let (mut doc, form) = form_doc(|b| {
            b.open(
                "input",
                &[("id", "n"), ("type", "number"), ("value", "abc")],
            )
            .close()
            .open("input", &[("id", "r"), ("type", "range"), ("max", "10")])
            .close()
            .open("input", &[("id", "t"), ("value", "x")])
            .close()
        });
        sync(&mut doc, &Patterns::default());
        assert_eq!(value(&doc, id(&doc, "n")).unwrap(), "");
        assert_eq!(value(&doc, id(&doc, "r")).unwrap(), "5");
        let t = id(&doc, "t");
        assert!(set_value(&mut doc, t, "typed\n"));
        assert_eq!(value(&doc, t).unwrap(), "typed");
        reset(&mut doc, form);
        sync(&mut doc, &Patterns::default());
        assert_eq!(value(&doc, t).unwrap(), "x");
        assert!(doc.control(t).is_none());
    }

    /// `cargo test -p lumen-page --release -- --ignored sync_cost --nocapture`
    #[test]
    #[ignore = "timing probe"]
    fn sync_cost() {
        let mut b = DocBuilder::new("https://a.test/")
            .open("html", &[])
            .open("body", &[])
            .open("form", &[]);
        for i in 0..5000 {
            b = b.open("p", &[]).text("paragraph").close();
            if i % 5 == 0 {
                b = b.open("input", &[("name", "q"), ("required", "")]).close();
            }
        }
        let mut doc = b.close().close().close().finish();
        let start = std::time::Instant::now();
        let runs = 20;
        for _ in 0..runs {
            sync(&mut doc, &Patterns::default());
        }
        let per = start.elapsed() / runs;
        println!(
            "sync: {} nodes, 1000 inputs: {per:?} per pass; ControlState = {} B",
            doc.len(),
            std::mem::size_of::<ControlState>()
        );
        assert_eq!(doc.controls().count(), 0);
    }
}
