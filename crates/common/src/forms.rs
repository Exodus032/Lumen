//! Form-control contract (phase 3, PLAN.md §9).
//!
//! Ownership of form semantics: **`lumen-page`** implements HTML's form
//! rules (value sanitization, radio groups, option selectedness, validity,
//! submission, editing). Everyone else sees the results:
//!
//! - **Element state flags** ([`crate::dom::ElementState`] `CHECKED`,
//!   `INDETERMINATE`, `DISABLED`, `READ_WRITE`, `PLACEHOLDER_SHOWN`,
//!   `DEFAULT`, `VALID`, `INVALID`), kept in sync by the page and read by the
//!   style engine (pseudo-classes) and layout (widget marks).
//! - **[`ControlState`]**, a sparse side table in [`crate::dom::Document`]
//!   ([`crate::dom::Document::control`]), created lazily — only for controls
//!   that were edited, focused, touched by script, or parser-associated with
//!   a non-ancestor form. Untouched controls have no entry and cost nothing.
//!   Layout reads it for the displayed value, selection and scroll offset.
//! - **Script** reaches the semantics through the form methods of
//!   [`crate::script::ScriptHost`] (no direct writes to `ControlState`).
//!
//! Offsets are UTF-8 **byte** offsets into the control's value, always on
//! `char` boundaries (script converts to/from UTF-16 code units).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use crate::Url;
use crate::dom::{ElementData, Namespace, NodeId};
use crate::geom::Point;

/// The state of an `<input>` element's `type` attribute (unknown or missing
/// values are `Text`).
///
/// `date`, `month`, `week`, `time` and `datetime-local` render as Chrome's
/// segmented editors with a picker indicator ([`crate::datetime`]; state in
/// [`ControlState::date_edit`]), `color` as Chrome's swatch button; both open
/// shell pickers ([`crate::msg::EngineEvent::Picker`]). `file` renders as
/// Chrome's "Choose File" button and label and picks files through the shell
/// ([`crate::msg::EngineEvent::FileChooser`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum InputType {
    Hidden,
    #[default]
    Text,
    Search,
    Tel,
    Url,
    Email,
    Password,
    Date,
    Month,
    Week,
    Time,
    DateTimeLocal,
    Number,
    Range,
    Color,
    Checkbox,
    Radio,
    File,
    Submit,
    Image,
    Reset,
    Button,
}

impl InputType {
    /// The `value` IDL attribute is in mode "value" (the value lives in
    /// the control state); else it reflects the `value` attribute
    /// (default, default/on) or is the file list (filename).
    pub fn has_value_mode(self) -> bool {
        !matches!(
            self,
            InputType::Hidden
                | InputType::Submit
                | InputType::Image
                | InputType::Reset
                | InputType::Button
                | InputType::Checkbox
                | InputType::Radio
                | InputType::File
        )
    }

    /// Parse a `type` attribute value (ASCII case-insensitive, surrounding
    /// whitespace ignored); `None`/unknown → `Text`.
    pub fn parse(value: Option<&str>) -> InputType {
        let Some(v) = value else {
            return InputType::Text;
        };
        let v = v.trim_matches(|c: char| c.is_ascii_whitespace());
        const TYPES: [(&str, InputType); 22] = [
            ("hidden", InputType::Hidden),
            ("text", InputType::Text),
            ("search", InputType::Search),
            ("tel", InputType::Tel),
            ("url", InputType::Url),
            ("email", InputType::Email),
            ("password", InputType::Password),
            ("date", InputType::Date),
            ("month", InputType::Month),
            ("week", InputType::Week),
            ("time", InputType::Time),
            ("datetime-local", InputType::DateTimeLocal),
            ("number", InputType::Number),
            ("range", InputType::Range),
            ("color", InputType::Color),
            ("checkbox", InputType::Checkbox),
            ("radio", InputType::Radio),
            ("file", InputType::File),
            ("submit", InputType::Submit),
            ("image", InputType::Image),
            ("reset", InputType::Reset),
            ("button", InputType::Button),
        ];
        TYPES
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(v))
            .map_or(InputType::Text, |&(_, t)| t)
    }

    /// The type of `el` if it is an HTML `<input>`.
    pub fn of(el: &ElementData) -> Option<InputType> {
        (el.namespace == Namespace::Html && el.is("input"))
            .then(|| InputType::parse(el.attr("type")))
    }

    /// Canonical (lowercase) keyword, as the `type` IDL attribute returns it.
    pub fn as_str(self) -> &'static str {
        match self {
            InputType::Hidden => "hidden",
            InputType::Text => "text",
            InputType::Search => "search",
            InputType::Tel => "tel",
            InputType::Url => "url",
            InputType::Email => "email",
            InputType::Password => "password",
            InputType::Date => "date",
            InputType::Month => "month",
            InputType::Week => "week",
            InputType::Time => "time",
            InputType::DateTimeLocal => "datetime-local",
            InputType::Number => "number",
            InputType::Range => "range",
            InputType::Color => "color",
            InputType::Checkbox => "checkbox",
            InputType::Radio => "radio",
            InputType::File => "file",
            InputType::Submit => "submit",
            InputType::Image => "image",
            InputType::Reset => "reset",
            InputType::Button => "button",
        }
    }

    /// A single-line text field in Lumen (caret, selection, typing):
    /// text/search/tel/url/email/password/number.
    pub fn is_text_entry(self) -> bool {
        matches!(
            self,
            InputType::Text
                | InputType::Search
                | InputType::Tel
                | InputType::Url
                | InputType::Email
                | InputType::Password
                | InputType::Number
        )
    }

    /// `date`, `month`, `week`, `time` or `datetime-local` (segmented
    /// editor, [`crate::datetime`]).
    pub fn is_date_time(self) -> bool {
        matches!(
            self,
            InputType::Date
                | InputType::Month
                | InputType::Week
                | InputType::Time
                | InputType::DateTimeLocal
        )
    }

    /// Checkbox or radio button (has checkedness).
    pub fn is_checkable(self) -> bool {
        matches!(self, InputType::Checkbox | InputType::Radio)
    }

    /// A push button (`submit`, `image`, `reset`, `button`).
    pub fn is_button(self) -> bool {
        matches!(
            self,
            InputType::Submit | InputType::Image | InputType::Reset | InputType::Button
        )
    }
}

/// A text selection inside a control; `start == end` is a caret.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct TextSelection {
    /// UTF-8 byte offset into the value, `start <= end`.
    pub start: u32,
    pub end: u32,
    /// The focus (moving end, where the caret is drawn) is `start`
    /// (`selectionDirection == "backward"`).
    pub backward: bool,
}

impl TextSelection {
    /// A collapsed selection (caret) at `offset`.
    pub const fn caret(offset: u32) -> TextSelection {
        TextSelection {
            start: offset,
            end: offset,
            backward: false,
        }
    }

    pub const fn is_collapsed(&self) -> bool {
        self.start == self.end
    }

    /// The moving end: where the caret is and what is kept in view.
    pub const fn focus(&self) -> u32 {
        if self.backward { self.start } else { self.end }
    }

    /// The fixed end.
    pub const fn anchor(&self) -> u32 {
        if self.backward { self.end } else { self.start }
    }
}

/// Per-control state that is not in the DOM tree, stored sparsely in
/// [`crate::dom::Document`] (see the module docs). Mutated only by the page
/// engine (user input, its [`crate::script::ScriptHost`] form methods) and by
/// the HTML parser sink (`parser_form`). Mutations are **not** recorded in the
/// change log: the page schedules its own relayout.
///
/// Size: ~104 bytes plus the value's heap buffer (and a file input's
/// selection), for touched controls only.
#[derive(Clone, Default, PartialEq)]
pub struct ControlState {
    /// Current value of a text-entry `<input>`/`<textarea>` (or the value of
    /// a `hidden`/`range`/button input set by script) whenever it differs
    /// from the raw default (dirty, or the sanitized default differs from
    /// the attribute/text). `None` = the raw default: the `value` attribute
    /// (`""` when absent) or the `<textarea>`'s child text.
    pub value: Option<String>,
    /// Value dirty flag: the user or script set the value, so changes of the
    /// default no longer affect it (until form reset).
    pub dirty_value: bool,
    /// Checkedness (checkbox/radio) or selectedness (`<option>`) dirty flag.
    /// The checkedness/selectedness itself is `ElementState::CHECKED`.
    pub dirty_checked: bool,
    /// The user changed it, or tried to submit its form.
    pub touched: bool,
    /// Selection in the value (text controls).
    pub selection: TextSelection,
    /// Scroll offset of the inner text in CSS px (x for `<input>`, x/y for
    /// `<textarea>`, y for list-box `<select>`), ≥ 0; layout clamps it and
    /// reports the used value ([`crate::layout::TextControlGeometry::scroll`]).
    pub scroll: Point,
    /// The user or script scrolled the text with this selection in a value
    /// of this length: the caret is not brought back into view until they
    /// change.
    pub scrolled_at: Option<(TextSelection, u32)>,
    /// `setCustomValidity()` message; `Some` (non-empty) = custom error.
    pub custom_validity: Option<Box<str>>,
    /// Form owner set by the parser's form element pointer when that form
    /// is not an ancestor (misnested `<form>` in tables etc.). Ignored unless
    /// both nodes are connected and the control has no `form` attribute.
    pub parser_form: Option<NodeId>,
    /// The selected files of a file input (chosen in the shell's file
    /// chooser or dropped from the OS), in order.
    pub files: Vec<SelectedFile>,
    /// The segmented editor of a date/time input while the user edits it
    /// (typed fields, focused segment).
    pub date_edit: Option<Box<crate::datetime::DateEdit>>,
    /// A browser-suggested value (a saved credential filled on load before
    /// any user interaction): rendered in the field while its value is
    /// empty, but never the value — script, submission, validation and
    /// selectors all see `""` until the page reveals it.
    pub suggested: Option<Box<str>>,
    /// What a custom element's `ElementInternals` set.
    pub internals: Option<Box<Internals>>,
}

/// The state behind `ElementInternals` that the browser reads.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Internals {
    /// `states`: what `:state(x)` matches.
    pub states: Vec<Box<str>>,
    /// `setValidity()`: failing constraints, their message and the element
    /// the message points at.
    pub flags: ValidityFlags,
    pub message: Box<str>,
    pub anchor: Option<NodeId>,
    /// `setFormValue()`: the entries to submit; without a name of their own
    /// they go under the element's `name`.
    pub value: Vec<(Option<String>, EntryValue)>,
}

/// The contents of a `File` script made. Equal only to itself.
#[derive(Clone)]
pub struct FileData(pub Arc<[u8]>);

impl PartialEq for FileData {
    fn eq(&self, other: &FileData) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl std::fmt::Debug for FileData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "FileData({} bytes)", self.0.len())
    }
}

/// A file of a file input: one on disk picked by the user (file chooser, OS
/// drop), what a `File` object exposes plus where to read its bytes
/// (snapshot of the metadata at selection time, as in Chrome); or a `File`
/// script made and assigned.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SelectedFile {
    pub path: PathBuf,
    /// The contents of a script-made `File` (`path` is empty).
    pub data: Option<FileData>,
    /// `File.name`: the path's last component.
    pub name: String,
    /// `File.type`: guessed from the extension, `""` when unknown.
    pub mime: String,
    /// Bytes at selection time.
    pub size: u64,
    /// `File.lastModified`: ms since the Unix epoch.
    pub last_modified: f64,
    /// `File.webkitRelativePath`: `dir/sub/name` for a directory upload
    /// (`webkitdirectory`), else `""`.
    pub relative_path: String,
}

/// How the names of files begin that a process without a disk was lent.
pub const LENT: &str = "lumen-file:";

type Lender = Box<dyn Fn(&str) -> std::io::Result<Vec<u8>> + Send + Sync>;

static LENDER: std::sync::OnceLock<Lender> = std::sync::OnceLock::new();

/// `lender` reads the files named with [`LENT`] for this process.
pub fn set_lender(lender: Lender) {
    let _ = LENDER.set(lender);
}

impl SelectedFile {
    /// The contents, read from disk now for a file there.
    pub fn read(&self) -> std::io::Result<Vec<u8>> {
        match &self.data {
            Some(data) => Ok(data.0.to_vec()),
            None => match (self.is_lent(), LENDER.get()) {
                (true, Some(lender)) => lender(&self.path.to_string_lossy()),
                _ => std::fs::read(&self.path),
            },
        }
    }

    /// Its path is a name only the browser process understands
    /// ([`set_lender`]).
    pub fn is_lent(&self) -> bool {
        self.path.to_string_lossy().starts_with(LENT)
    }

    /// The address of a file on disk.
    pub fn address(&self) -> Option<Url> {
        match self.is_lent() {
            true => Url::parse(&self.path.to_string_lossy()).ok(),
            false => Url::from_file_path(&self.path).ok(),
        }
    }

    /// What a document may know of a dragged file before it is dropped
    /// there: its type.
    pub fn before_drop(&self) -> SelectedFile {
        SelectedFile {
            mime: self.mime.clone(),
            ..SelectedFile::default()
        }
    }

    /// The regular file at `path` (`None`: missing, a directory, unreadable
    /// metadata).
    pub fn from_path(path: &Path) -> Option<SelectedFile> {
        let meta = std::fs::metadata(path).ok()?;
        if !meta.is_file() {
            return None;
        }
        let name = path.file_name()?.to_string_lossy().into_owned();
        let mime = path
            .extension()
            .and_then(|e| e.to_str())
            .and_then(crate::net::mime_from_extension)
            .unwrap_or("")
            .to_owned();
        let last_modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0.0, |d| d.as_millis() as f64);
        Some(SelectedFile {
            path: path.to_owned(),
            data: None,
            name,
            mime,
            size: meta.len(),
            last_modified,
            relative_path: String::new(),
        })
    }

    /// Every regular file below directory `dir` (depth first, names
    /// sorted), each with `relative_path` = `<dir name>/…/<name>`
    /// (`webkitdirectory`). At most `limit` files.
    pub fn from_dir(dir: &Path, limit: usize) -> Vec<SelectedFile> {
        fn walk(dir: &Path, prefix: &str, limit: usize, out: &mut Vec<SelectedFile>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            let mut paths: Vec<PathBuf> = entries.filter_map(|e| Some(e.ok()?.path())).collect();
            paths.sort();
            for path in paths {
                if out.len() >= limit {
                    return;
                }
                let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
                    continue;
                };
                let relative = format!("{prefix}/{name}");
                if path.is_dir() {
                    walk(&path, &relative, limit, out);
                } else if let Some(mut file) = SelectedFile::from_path(&path) {
                    file.relative_path = relative;
                    out.push(file);
                }
            }
        }
        let mut out = Vec::new();
        if let Some(name) = dir.file_name() {
            walk(dir, &name.to_string_lossy(), limit, &mut out);
        }
        out
    }
}

/// One value of a form's entry list: text, or a file input's file (`None`:
/// a file input without files, an empty file part).
#[derive(Clone, Debug, PartialEq)]
pub enum EntryValue {
    Text(String),
    File(Option<SelectedFile>),
    /// A `File` script made (`FormData`, `ElementInternals`).
    Blob(Arc<ScriptFile>),
}

/// A file whose bytes script provided.
#[derive(Debug, PartialEq)]
pub struct ScriptFile {
    pub name: String,
    pub mime: String,
    pub bytes: Vec<u8>,
}

/// Values are left out: they may be passwords.
impl std::fmt::Debug for ControlState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ControlState")
            .field("has_value", &self.value.is_some())
            .field("has_suggested", &self.suggested.is_some())
            .field("dirty_value", &self.dirty_value)
            .field("dirty_checked", &self.dirty_checked)
            .field("selection", &self.selection)
            .field("scroll", &self.scroll)
            .field("custom_validity", &self.custom_validity)
            .field("parser_form", &self.parser_form)
            .field("files", &self.files)
            .field("date_edit", &self.date_edit)
            .finish()
    }
}

impl ControlState {
    /// The custom element state, created on first use.
    pub fn internals_mut(&mut self) -> &mut Internals {
        self.internals.get_or_insert_default()
    }

    /// Nothing to remember: the entry can be dropped.
    pub fn is_default(&self) -> bool {
        *self == ControlState::default()
    }
}

/// Constraint-validation failure reasons (`ValidityState` members).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ValidityFlags(u16);

impl ValidityFlags {
    pub const NONE: ValidityFlags = ValidityFlags(0);
    pub const VALUE_MISSING: ValidityFlags = ValidityFlags(1);
    pub const TYPE_MISMATCH: ValidityFlags = ValidityFlags(1 << 1);
    pub const PATTERN_MISMATCH: ValidityFlags = ValidityFlags(1 << 2);
    pub const TOO_LONG: ValidityFlags = ValidityFlags(1 << 3);
    pub const TOO_SHORT: ValidityFlags = ValidityFlags(1 << 4);
    pub const RANGE_UNDERFLOW: ValidityFlags = ValidityFlags(1 << 5);
    pub const RANGE_OVERFLOW: ValidityFlags = ValidityFlags(1 << 6);
    pub const STEP_MISMATCH: ValidityFlags = ValidityFlags(1 << 7);
    pub const BAD_INPUT: ValidityFlags = ValidityFlags(1 << 8);
    pub const CUSTOM_ERROR: ValidityFlags = ValidityFlags(1 << 9);

    pub const fn bits(self) -> u16 {
        self.0
    }

    pub const fn from_bits(bits: u16) -> ValidityFlags {
        ValidityFlags(bits)
    }

    pub const fn contains(self, other: ValidityFlags) -> bool {
        self.0 & other.0 == other.0
    }

    pub const fn union(self, other: ValidityFlags) -> ValidityFlags {
        ValidityFlags(self.0 | other.0)
    }

    /// No failure (`validity.valid`).
    pub const fn is_valid(self) -> bool {
        self.0 == 0
    }
}

impl std::ops::BitOr for ValidityFlags {
    type Output = ValidityFlags;

    fn bitor(self, rhs: ValidityFlags) -> ValidityFlags {
        self.union(rhs)
    }
}

/// Result of [`crate::script::ScriptHost::validity`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Validity {
    pub flags: ValidityFlags,
    /// Candidate for constraint validation (`willValidate`): a submittable
    /// element that is not disabled, readonly-barred, `hidden`, a button
    /// other than submit, or inside a `<datalist>`.
    pub will_validate: bool,
    /// `validationMessage` (English; empty when valid or not a candidate).
    pub message: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_type_parsing() {
        assert_eq!(InputType::parse(None), InputType::Text);
        assert_eq!(InputType::parse(Some(" CheckBox ")), InputType::Checkbox);
        assert_eq!(
            InputType::parse(Some("datetime-local")),
            InputType::DateTimeLocal
        );
        assert_eq!(InputType::parse(Some("bogus")), InputType::Text);
        assert_eq!(InputType::Email.as_str(), "email");
        assert!(InputType::Password.is_text_entry() && !InputType::Range.is_text_entry());
        assert!(InputType::Radio.is_checkable() && InputType::Image.is_button());
        let input = ElementData::new("input", vec![crate::dom::Attribute::new("type", "radio")]);
        assert_eq!(InputType::of(&input), Some(InputType::Radio));
        assert_eq!(InputType::of(&ElementData::new("textarea", vec![])), None);
    }

    #[test]
    fn selection_ends() {
        let s = TextSelection {
            start: 2,
            end: 5,
            backward: true,
        };
        assert_eq!((s.focus(), s.anchor()), (2, 5));
        assert!(TextSelection::caret(3).is_collapsed());
        assert!(ValidityFlags::NONE.is_valid());
        let f = ValidityFlags::VALUE_MISSING | ValidityFlags::CUSTOM_ERROR;
        assert!(f.contains(ValidityFlags::CUSTOM_ERROR) && !f.is_valid());
    }
}
