//! Form-control natives (phase 3, `PLAN.md` §9.2 "Script API"): the object
//! `F` the `dom`, `net` and `win` chunks build on first use (`N.forms()`),
//! so a context that never touches a form pays for one native function only.
//!
//! The page owns HTML's form semantics; these functions forward to the
//! [`ScriptHost`](lumen_common::script::ScriptHost) form methods and to the
//! form-derived [`ElementState`] flags, converting selection offsets between
//! the host's UTF-8 bytes and script's UTF-16 code units. None of them
//! dispatch events: the chunks fire `invalid`/`submit`/`reset`/`input`/
//! `change` around them.

use std::rc::Rc;
use std::sync::{Arc, Weak};

use lumen_common::dom::{Document, ElementState, Namespace, NodeId};
use lumen_common::forms::{
    EntryValue, FileData, InputType, ScriptFile, SelectedFile, TextSelection, ValidityFlags,
};
use lumen_common::geom::Point;
use lumen_common::msg::{ConsoleLevel, ConsoleMessage, DragData, EngineEvent};
use lumen_common::script::DragOperation;
use lumen_common::security::Sandbox;
use rquickjs::{Array, ArrayBuffer, Ctx, Exception, FromJs, Function, Object, Result, Value};

use crate::natives::{Nullable, ids, js_bytes, node, opt};
use crate::shared::Shared;

/// UTF-16 offset of UTF-8 byte offset `byte` in `s` (clamped to the length;
/// an offset inside a character counts as that character's start).
pub(crate) fn utf16_offset(s: &str, byte: u32) -> u32 {
    let mut b = (byte as usize).min(s.len());
    while !s.is_char_boundary(b) {
        b -= 1;
    }
    s[..b].chars().map(|c| c.len_utf16() as u32).sum()
}

/// UTF-8 byte offset of UTF-16 offset `unit` in `s` (clamped to the length;
/// an offset between the halves of a surrogate pair rounds down).
pub(crate) fn byte_offset(s: &str, unit: u32) -> u32 {
    let mut u = 0u32;
    for (i, c) in s.char_indices() {
        let n = c.len_utf16() as u32;
        if u + n > unit {
            return i as u32;
        }
        u += n;
    }
    s.len() as u32
}

/// A file script knows by its handle. The contents of a script-made one
/// belong to the inputs it was assigned to.
pub struct HostFile {
    /// (Without its `data`.)
    file: SelectedFile,
    data: Option<Weak<[u8]>>,
}

impl HostFile {
    fn is(&self, other: &SelectedFile) -> bool {
        match (&self.data, &other.data) {
            (None, None) => self.file == *other,
            (Some(a), Some(b)) => a.ptr_eq(&Arc::downgrade(&b.0)),
            _ => false,
        }
    }

    /// The file, unless its contents are gone.
    fn get(&self) -> Option<SelectedFile> {
        let data = match &self.data {
            Some(data) => Some(FileData(data.upgrade()?)),
            None => None,
        };
        Some(SelectedFile {
            data,
            ..self.file.clone()
        })
    }
}

/// The handle of `file` in [`Shared::host_files`] (an equal snapshot
/// reuses its handle).
fn file_handle(sh: &Shared, mut file: SelectedFile) -> u32 {
    let mut files = sh.host_files.borrow_mut();
    let index = match files.iter().position(|f| f.is(&file)) {
        Some(i) => i,
        None => {
            let data = file.data.take().map(|d| Arc::downgrade(&d.0));
            files.push(HostFile { file, data });
            files.len() - 1
        }
    };
    index as u32
}

/// HTML listed elements (`form.elements` candidates).
fn is_listed(name: &str) -> bool {
    matches!(
        name,
        "button" | "fieldset" | "input" | "object" | "output" | "select" | "textarea"
    )
}

fn is_image_button(d: &Document, id: NodeId) -> bool {
    d.element(id)
        .and_then(InputType::of)
        .is_some_and(|t| t == InputType::Image)
}

/// A submit button: `<button>` of type submit (the default) or
/// `<input type=submit|image>`.
fn is_submit_button(d: &Document, id: NodeId) -> bool {
    let Some(e) = d.element(id).filter(|e| e.namespace == Namespace::Html) else {
        return false;
    };
    if e.is("button") {
        let t = e
            .attr("type")
            .unwrap_or("")
            .trim_matches(|c: char| c.is_ascii_whitespace());
        return !t.eq_ignore_ascii_case("reset") && !t.eq_ignore_ascii_case("button");
    }
    InputType::of(e).is_some_and(|t| matches!(t, InputType::Submit | InputType::Image))
}

/// Build `F`.
pub(crate) fn install<'js>(ctx: &Ctx<'js>, s: &Rc<Shared>) -> Result<Object<'js>> {
    let f = crate::natives::private_object(ctx)?;
    macro_rules! def {
        ($name:literal, |$sh:ident $(, $arg:ident : $ty:ty)*| -> $ret:ty $body:block) => {{
            let $sh = s.clone();
            f.set($name, Function::new(ctx.clone(), move |$($arg: $ty),*| -> $ret { $body })?)?;
        }};
    }
    // Validate a node number from script.
    fn id(ctx: &Ctx<'_>, sh: &Shared, raw: u32) -> Result<NodeId> {
        sh.with_doc(|d| node(ctx, d, raw))
    }

    def!("value", |sh,
                   ctx: Ctx<'js>,
                   raw: u32|
     -> Result<Nullable<String>> {
        let el = id(&ctx, &sh, raw)?;
        Ok(Nullable(sh.host.borrow_mut().control_value(el)))
    });
    def!("setValue", |sh,
                      ctx: Ctx<'js>,
                      raw: u32,
                      value: String|
     -> Result<bool> {
        let el = id(&ctx, &sh, raw)?;
        Ok(sh.host.borrow_mut().set_control_value(el, &value))
    });
    // An edit as the user makes it (`document.execCommand`).
    def!("edit", |sh,
                  ctx: Ctx<'js>,
                  raw: u32,
                  command: String,
                  text: String|
     -> Result<bool> {
        let el = id(&ctx, &sh, raw)?;
        Ok(sh.host.borrow_mut().edit_control(el, &command, &text))
    });
    // [editable, can undo, can redo].
    def!("edits", |sh,
                   ctx: Ctx<'js>,
                   raw: u32|
     -> Result<Vec<bool>> {
        let el = id(&ctx, &sh, raw)?;
        Ok(sh.host.borrow_mut().control_edits(el).to_vec())
    });
    // Form flags after bringing them up to date (`checked`, `selected`,
    // `disabled` state …).
    def!("flags", |sh, ctx: Ctx<'js>, raw: u32| -> Result<u32> {
        let el = id(&ctx, &sh, raw)?;
        let mut host = sh.host.borrow_mut();
        host.form_sync_around(el);
        Ok(host.document().element_state(el).bits())
    });
    // The `CHECKED` ones among `list` (option lists: one sync for all).
    def!("checkedAmong", |sh, list: Vec<u32>| -> Result<Vec<u32>> {
        let mut host = sh.host.borrow_mut();
        match list.first() {
            Some(&first) if (first as usize) < host.document().len() => {
                host.form_sync_around(NodeId::from_index(first as usize));
            }
            _ => return Ok(Vec::new()),
        }
        let d = host.document();
        Ok(list
            .into_iter()
            .filter(|&i| {
                (i as usize) < d.len()
                    && d.element_state(NodeId::from_index(i as usize))
                        .contains(ElementState::CHECKED)
            })
            .collect())
    });
    def!("setChecked", |sh,
                        ctx: Ctx<'js>,
                        raw: u32,
                        on: bool|
     -> Result<()> {
        let el = id(&ctx, &sh, raw)?;
        sh.host.borrow_mut().set_checked(el, on);
        Ok(())
    });
    // `indeterminate` is script-owned: the flag is written directly.
    def!("setIndeterminate", |sh,
                              ctx: Ctx<'js>,
                              raw: u32,
                              on: bool|
     -> Result<()> {
        sh.with_doc_mut(|d| {
            let el = node(&ctx, d, raw)?;
            d.set_element_state(el, ElementState::INDETERMINATE, on);
            Ok(())
        })
    });
    // The checked radio button of `raw`'s group other than `raw` (for
    // reverting a canceled `click()`).
    def!("checkedRadio", |sh,
                          ctx: Ctx<'js>,
                          raw: u32|
     -> Result<Nullable<u32>> {
        let el = id(&ctx, &sh, raw)?;
        let mut host = sh.host.borrow_mut();
        host.form_sync();
        let owner = host.form_owner(el);
        let candidates: Vec<NodeId> = {
            let d = host.document();
            let Some(name) = d
                .element(el)
                .filter(|e| InputType::of(e) == Some(InputType::Radio))
                .and_then(|e| e.attr("name"))
                .filter(|n| !n.is_empty())
            else {
                return Ok(Nullable(None));
            };
            let root = d.ancestors(el).last().unwrap_or(el);
            d.descendants(root)
                .filter(|&n| {
                    n != el
                        && d.element(n).is_some_and(|e| {
                            InputType::of(e) == Some(InputType::Radio)
                                && e.attr("name") == Some(name)
                                && e.state.contains(ElementState::CHECKED)
                        })
                })
                .collect()
        };
        Ok(opt(candidates
            .into_iter()
            .find(|&c| host.form_owner(c) == owner)))
    });
    // `[start, end, backward]` in UTF-16 units, or `null`.
    def!("sel", |sh,
                 ctx: Ctx<'js>,
                 raw: u32|
     -> Result<Nullable<Vec<u32>>> {
        let el = id(&ctx, &sh, raw)?;
        let mut host = sh.host.borrow_mut();
        let Some(sel) = host.selection(el) else {
            return Ok(Nullable(None));
        };
        let value = host.control_value(el).unwrap_or_default();
        Ok(Nullable(Some(vec![
            utf16_offset(&value, sel.start),
            utf16_offset(&value, sel.end),
            u32::from(sel.backward),
        ])))
    });
    def!("setSel", |sh,
                    ctx: Ctx<'js>,
                    raw: u32,
                    start: u32,
                    end: u32,
                    backward: bool|
     -> Result<()> {
        let el = id(&ctx, &sh, raw)?;
        let mut host = sh.host.borrow_mut();
        let value = host.control_value(el).unwrap_or_default();
        let end = byte_offset(&value, end);
        let start = byte_offset(&value, start).min(end);
        host.set_selection(
            el,
            TextSelection {
                start,
                end,
                backward,
            },
        );
        Ok(())
    });
    // `pattern, value` of each check the page has no result of.
    def!("patternMisses", |sh,
                           ctx: Ctx<'js>,
                           raw: u32|
     -> Result<Vec<String>> {
        let el = id(&ctx, &sh, raw)?;
        let misses = sh.host.borrow_mut().pattern_misses(el);
        Ok(misses.into_iter().flat_map(|(p, v)| [p, v]).collect())
    });
    def!("patternResult", |sh,
                           ctx: Ctx<'js>,
                           raw: u32,
                           pattern: String,
                           value: String,
                           matches: Option<bool>|
     -> Result<()> {
        let el = id(&ctx, &sh, raw)?;
        sh.host
            .borrow_mut()
            .pattern_result(el, pattern, value, matches);
        Ok(())
    });
    // `[flag bits, willValidate, validationMessage]`.
    def!("validity", |sh,
                      ctx: Ctx<'js>,
                      raw: u32|
     -> Result<Array<'js>> {
        let el = id(&ctx, &sh, raw)?;
        let v = sh.host.borrow_mut().validity(el);
        let a = Array::new(ctx.clone())?;
        a.set(0, v.flags.bits())?;
        a.set(1, v.will_validate)?;
        a.set(2, v.message)?;
        Ok(a)
    });
    def!("setCustom", |sh,
                       ctx: Ctx<'js>,
                       raw: u32,
                       message: String|
     -> Result<()> {
        let el = id(&ctx, &sh, raw)?;
        sh.host.borrow_mut().set_custom_validity(el, &message);
        Ok(())
    });
    def!("showMessage", |sh, ctx: Ctx<'js>, raw: u32| -> Result<()> {
        let el = id(&ctx, &sh, raw)?;
        sh.host.borrow_mut().show_validation_message(el);
        Ok(())
    });
    def!("owner", |sh,
                   ctx: Ctx<'js>,
                   raw: u32|
     -> Result<Nullable<u32>> {
        let el = id(&ctx, &sh, raw)?;
        Ok(opt(sh.host.borrow_mut().form_owner(el)))
    });
    // Listed elements of a form; `images`: keep image buttons (validation),
    // else `form.elements` (which skips them).
    def!("elements", |sh,
                      ctx: Ctx<'js>,
                      raw: u32,
                      images: bool|
     -> Result<Vec<u32>> {
        let form = id(&ctx, &sh, raw)?;
        let mut host = sh.host.borrow_mut();
        let list = host.form_elements(form);
        let d = host.document();
        Ok(ids(list
            .into_iter()
            .filter(|&n| images || !is_image_button(d, n))))
    });
    // `form[name]`: listed elements (not image buttons) owned by the form
    // with that `id` or `name`, else such `<img>` descendants.
    def!("named", |sh,
                   ctx: Ctx<'js>,
                   raw: u32,
                   name: String|
     -> Result<Vec<u32>> {
        let form = id(&ctx, &sh, raw)?;
        if name.is_empty() {
            return Ok(Vec::new());
        }
        let (listed, images) = sh.with_doc(|d| {
            let root = d.ancestors(form).last().unwrap_or(form);
            let mut listed = Vec::new();
            let mut images = Vec::new();
            for n in d.descendants(root) {
                let Some(e) = d.element(n) else { continue };
                if e.namespace != Namespace::Html
                    || (e.id() != Some(name.as_str()) && e.attr("name") != Some(name.as_str()))
                {
                    continue;
                }
                if is_listed(&e.name) {
                    if !is_image_button(d, n) {
                        listed.push(n);
                    }
                } else if e.is("img") && d.ancestors(n).any(|a| a == form) {
                    images.push(n);
                }
            }
            (listed, images)
        });
        let mut host = sh.host.borrow_mut();
        let owned: Vec<NodeId> = listed
            .into_iter()
            .filter(|&n| host.form_owner(n) == Some(form))
            .collect();
        Ok(ids(if owned.is_empty() { images } else { owned }))
    });
    def!("isSubmitButton", |sh,
                            ctx: Ctx<'js>,
                            raw: u32|
     -> Result<bool> {
        sh.with_doc(|d| Ok(is_submit_button(d, node(&ctx, d, raw)?)))
    });
    // Entry list, flattened `[name, value, …]`: a file entry's value is
    // its handle (`fileInfo`), `-1` for an empty file entry.
    def!("entries", |sh,
                     ctx: Ctx<'js>,
                     raw: u32,
                     submitter: Option<u32>|
     -> Result<Array<'js>> {
        let form = id(&ctx, &sh, raw)?;
        let submitter = submitter.map(|s| id(&ctx, &sh, s)).transpose()?;
        let entries = sh.host.borrow_mut().form_entries(form, submitter);
        let out = Array::new(ctx.clone())?;
        for (i, (name, value)) in entries.into_iter().enumerate() {
            out.set(2 * i, name)?;
            let value: Value<'js> = match value {
                EntryValue::Text(t) => rquickjs::String::from_str(ctx.clone(), &t)?.into_value(),
                EntryValue::File(Some(f)) => {
                    Value::new_int(ctx.clone(), file_handle(&sh, f) as i32)
                }
                EntryValue::File(None) => Value::new_int(ctx.clone(), -1),
                EntryValue::Blob(f) => {
                    let parts = Array::new(ctx.clone())?;
                    parts.set(0, &*f.name)?;
                    parts.set(1, &*f.mime)?;
                    parts.set(2, ArrayBuffer::new_copy(ctx.clone(), &f.bytes)?)?;
                    parts.into_value()
                }
            };
            out.set(2 * i + 1, value)?;
        }
        Ok(out)
    });
    // `ElementInternals` of custom elements. An entry list from script is
    // `[name | null, value, …]`: a value is a string, a file's handle, or
    // `[name, type, ArrayBuffer]`.
    fn entry_list<'js>(
        sh: &Shared,
        ctx: &Ctx<'js>,
        flat: &Array<'js>,
    ) -> Result<Vec<(Option<String>, EntryValue)>> {
        let mut out = Vec::with_capacity(flat.len() / 2);
        for i in (0..flat.len() / 2).map(|i| 2 * i) {
            let value: Value<'js> = flat.get(i + 1)?;
            let value = if let Some(handle) = value.as_int() {
                let known = sh.host_files.borrow();
                EntryValue::File(
                    usize::try_from(handle)
                        .ok()
                        .and_then(|h| known.get(h)?.get()),
                )
            } else if let Some(parts) = value.as_array() {
                EntryValue::Blob(std::sync::Arc::new(ScriptFile {
                    name: parts.get(0)?,
                    mime: parts.get(1)?,
                    bytes: crate::natives::js_bytes(parts.get(2)?).unwrap_or_default(),
                }))
            } else {
                EntryValue::Text(String::from_js(ctx, value)?)
            };
            out.push((flat.get::<Option<String>>(i)?, value));
        }
        Ok(out)
    }
    def!("associate", |sh, ctx: Ctx<'js>, raw: u32| -> Result<()> {
        let el = id(&ctx, &sh, raw)?;
        sh.with_doc_mut(|d| d.set_element_state(el, ElementState::FORM_ASSOCIATED, true));
        sh.host.borrow_mut().internals_changed();
        Ok(())
    });
    def!("associated", |sh,
                        ctx: Ctx<'js>,
                        raw: u32|
     -> Result<bool> {
        sh.with_doc(|d| {
            Ok(d.element_state(node(&ctx, d, raw)?)
                .contains(ElementState::FORM_ASSOCIATED))
        })
    });
    def!("setInternalsValue", |sh,
                               ctx: Ctx<'js>,
                               raw: u32,
                               flat: Array<'js>|
     -> Result<()> {
        let value = entry_list(&sh, &ctx, &flat)?;
        let el = id(&ctx, &sh, raw)?;
        sh.with_doc_mut(|d| d.control_mut(el).internals_mut().value = value);
        Ok(())
    });
    def!("setInternalsValidity", |sh,
                                  ctx: Ctx<'js>,
                                  raw: u32,
                                  flags: u16,
                                  message: String,
                                  anchor: Option<u32>|
     -> Result<()> {
        let el = id(&ctx, &sh, raw)?;
        let anchor = anchor.map(|a| id(&ctx, &sh, a)).transpose()?;
        sh.with_doc_mut(|d| {
            let internals = d.control_mut(el).internals_mut();
            internals.flags = ValidityFlags::from_bits(flags);
            internals.message = message.into();
            internals.anchor = anchor;
        });
        sh.host.borrow_mut().internals_changed();
        Ok(())
    });
    def!("setCustomStates", |sh,
                             ctx: Ctx<'js>,
                             raw: u32,
                             states: Vec<String>|
     -> Result<()> {
        let el = id(&ctx, &sh, raw)?;
        let states = states.into_iter().map(Into::into).collect();
        sh.with_doc_mut(|d| d.set_custom_states(el, states));
        Ok(())
    });
    def!("setEntries", |sh,
                        ctx: Ctx<'js>,
                        raw: u32,
                        flat: Array<'js>|
     -> Result<()> {
        let form = id(&ctx, &sh, raw)?;
        let entries = entry_list(&sh, &ctx, &flat)?;
        let entries = entries
            .into_iter()
            .map(|(name, value)| (name.unwrap_or_default(), value))
            .collect();
        sh.host.borrow_mut().set_form_entries(form, entries);
        Ok(())
    });
    // The selected files of a file input, as handles.
    def!("files", |sh, ctx: Ctx<'js>, raw: u32| -> Result<Vec<u32>> {
        let el = id(&ctx, &sh, raw)?;
        let files = sh.host.borrow_mut().selected_files(el);
        Ok(files.into_iter().map(|f| file_handle(&sh, f)).collect())
    });
    // `input.files = files` (what the `File`s hold): those script made get
    // a handle too. Returns the handles.
    def!("addFiles", |sh,
                      ctx: Ctx<'js>,
                      raw: u32,
                      files: Vec<Object<'js>>|
     -> Result<Vec<u32>> {
        let el = id(&ctx, &sh, raw)?;
        let mut chosen = Vec::with_capacity(files.len());
        for f in files {
            let handle: Option<u32> = f.get("handle")?;
            let known = handle.and_then(|h| sh.host_files.borrow().get(h as usize)?.get());
            chosen.push(match known {
                Some(file) => file,
                None => {
                    let bytes = js_bytes(f.get("bytes")?).unwrap_or_default();
                    SelectedFile {
                        name: f.get("name")?,
                        mime: f.get("type")?,
                        size: bytes.len() as u64,
                        data: Some(FileData(bytes.into())),
                        last_modified: f.get("lastModified")?,
                        ..SelectedFile::default()
                    }
                }
            });
        }
        let handles = chosen.iter().map(|f| file_handle(&sh, f.clone())).collect();
        sh.host.borrow_mut().set_selected_files(el, chosen);
        Ok(handles)
    });
    // `click()`/`showPicker()` on a file input: the chooser opens only
    // during user activation (Chrome warns otherwise).
    def!("chooseFiles", |sh,
                         ctx: Ctx<'js>,
                         raw: u32|
     -> Result<bool> {
        let el = id(&ctx, &sh, raw)?;
        let mut host = sh.host.borrow_mut();
        if !sh.activation() {
            host.emit(EngineEvent::Console(ConsoleMessage {
                level: ConsoleLevel::Warn,
                text: "File chooser dialog can only be shown with a user activation.".to_owned(),
                source: None,
            }));
            return Ok(false);
        }
        Ok(host.open_file_chooser(el))
    });
    // `showPicker()` on a date/time/color input (script checked the user
    // activation): the shell's picker opens.
    def!("openPicker", |sh,
                        ctx: Ctx<'js>,
                        raw: u32|
     -> Result<bool> {
        let el = id(&ctx, &sh, raw)?;
        if !sh.activation() {
            return Ok(false);
        }
        Ok(sh.host.borrow_mut().open_picker(el))
    });
    // `[name, type, size, lastModified, webkitRelativePath]` of a handle.
    def!("fileInfo", |sh,
                      ctx: Ctx<'js>,
                      handle: u32|
     -> Result<Array<'js>> {
        let files = sh.host_files.borrow();
        let f = &files
            .get(handle as usize)
            .ok_or_else(|| Exception::throw_type(&ctx, "invalid file"))?
            .file;
        let a = Array::new(ctx.clone())?;
        a.set(0, f.name.as_str())?;
        a.set(1, f.mime.as_str())?;
        a.set(2, f.size as f64)?;
        a.set(3, f.last_modified)?;
        a.set(4, f.relative_path.as_str())?;
        Ok(a)
    });
    // The file's bytes, read now (`NotReadableError` when it is gone).
    def!("fileBytes", |sh,
                       ctx: Ctx<'js>,
                       handle: u32|
     -> Result<ArrayBuffer<'js>> {
        let file = sh
            .host_files
            .borrow()
            .get(handle as usize)
            .ok_or_else(|| Exception::throw_type(&ctx, "invalid file"))?
            .get();
        match file.map(|f| f.read()) {
            Some(Ok(bytes)) => ArrayBuffer::new(ctx, bytes),
            _ => Err(Exception::throw_dom(
                &ctx,
                "NotReadableError",
                "The requested file could not be read, typically due to permission problems that have occurred after a reference to a file was acquired.",
            )),
        }
    });
    // Types of the files of the OS drag being dispatched.
    def!("dragFileTypes", |sh| -> Result<Vec<String>> {
        Ok(sh.host.borrow().drag_file_types())
    });
    // Handles of the files of the `drop` being dispatched (none before it:
    // a handle is all it takes to read a file).
    def!("dragFiles", |sh| -> Result<Vec<u32>> {
        let files = sh.host.borrow().drag_files();
        Ok(files.into_iter().map(|f| file_handle(&sh, f)).collect())
    });
    // `[effectAllowed, format, value, …]` of the drag being dispatched
    // (empty: files from the OS); the values are "" except for a `drop`.
    def!("dragItems", |sh| -> Result<Vec<String>> {
        let data = sh.host.borrow().drag_data();
        Ok(data.map_or(Vec::new(), |d| {
            std::iter::once(d.effect_allowed.clone())
                .chain(d.items.iter().flat_map(|(f, v)| [f.clone(), v.clone()]))
                .collect()
        }))
    });
    // The same list for the drag a `dragstart` here began.
    def!("dragStart", |sh, list: Vec<String>| -> Result<()> {
        let mut list = list.into_iter();
        let effect_allowed = list.next().unwrap_or_default();
        let mut items = Vec::new();
        while let (Some(format), Some(value)) = (list.next(), list.next()) {
            items.push((format, value));
        }
        sh.host.borrow_mut().set_drag_data(DragData {
            items,
            effect_allowed,
        });
        Ok(())
    });
    def!("dragImage", |sh,
                       ctx: Ctx<'js>,
                       raw: u32,
                       x: f32,
                       y: f32|
     -> Result<()> {
        let el = id(&ctx, &sh, raw)?;
        sh.host.borrow_mut().set_drag_image(el, Point::new(x, y));
        Ok(())
    });
    def!("dragOperation", |sh, effect: String| -> Result<()> {
        let operation = DragOperation::parse(&effect);
        sh.host.borrow_mut().set_drag_operation(operation);
        Ok(())
    });
    def!("takesText", |sh, ctx: Ctx<'js>, raw: u32| -> Result<bool> {
        let el = id(&ctx, &sh, raw)?;
        Ok(sh.host.borrow_mut().takes_dropped_text(el))
    });
    // Whether `submit` does nothing but say so: no validation, no events.
    def!("submitBlocked", |sh| -> Result<bool> {
        Ok(sh.with_doc(|d| d.is_sandboxed(Sandbox::FORMS)))
    });
    def!("submit", |sh,
                    ctx: Ctx<'js>,
                    raw: u32,
                    submitter: Option<u32>|
     -> Result<()> {
        let form = id(&ctx, &sh, raw)?;
        let submitter = submitter.map(|s| id(&ctx, &sh, s)).transpose()?;
        sh.host.borrow_mut().submit_form(form, submitter);
        Ok(())
    });
    def!("reset", |sh, ctx: Ctx<'js>, raw: u32| -> Result<()> {
        let form = id(&ctx, &sh, raw)?;
        sh.host.borrow_mut().reset_form(form);
        Ok(())
    });
    def!("clipboardText", |sh| -> Result<Nullable<String>> {
        Ok(Nullable(sh.host.borrow().clipboard_text()))
    });
    // `navigator.clipboard.writeText` (user activation) and
    // `clipboardData.setData` in a canceled `copy`/`cut`.
    def!("writeClipboard", |sh, text: String| -> Result<bool> {
        if !(sh.activation() || sh.clipboard_event.get()) {
            return Ok(false);
        }
        sh.host.borrow_mut().emit(EngineEvent::SetClipboard(text));
        Ok(true)
    });
    Ok(f)
}

#[cfg(test)]
mod tests {
    use super::{byte_offset, utf16_offset};

    #[test]
    fn utf16_byte_conversion() {
        let s = "😀a";
        assert_eq!(utf16_offset(s, 5), 3);
        assert_eq!(utf16_offset(s, 4), 2);
        assert_eq!(utf16_offset(s, 2), 0);
        assert_eq!(utf16_offset(s, 99), 3);
        assert_eq!(byte_offset(s, 3), 5);
        assert_eq!(byte_offset(s, 2), 4);
        assert_eq!(byte_offset(s, 1), 0);
        assert_eq!(byte_offset(s, 99), 5);
        assert_eq!(byte_offset("héllo", 2), 3);
        assert_eq!(utf16_offset("héllo", 3), 2);
    }
}
