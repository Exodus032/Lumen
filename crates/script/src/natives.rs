//! The private native object `N` handed to the prelude: small functions on
//! `NodeId` numbers and plain values. DOM mutation goes through `Document`'s
//! recording methods; layout/style through the `ScriptHost`; selectors and
//! media queries through `services.style`; fragment parse/serialize through
//! `services.html`; network through `services.fetcher`.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{LazyLock, Mutex};

use lumen_common::csp::{Inline, is_handler_attribute};
use lumen_common::dom::xml::{DOCUMENT, XML_DOCUMENT, XmlNode, split_name};
use lumen_common::dom::xml_parse;
use lumen_common::dom::{
    Attribute, Document, ElementData, ElementState, FRAGMENT, Namespace, NodeData, NodeId,
};
use lumen_common::geom::Point;
use lumen_common::integrity::Integrity;
use lumen_common::lookup::ElementKey;
use lumen_common::msg::{
    ConsoleLevel, DialogKind, DialogRequest, Disposition, EngineEvent, PopupShape, WindowPlace,
};
use lumen_common::net::{
    CacheMode, Credentials, Destination, FetchStream, Mode, Redirect, ReferrerPolicy, Request,
    ResponseHead, Tainting,
};
use lumen_common::script::CustomHighlight;
use lumen_common::security::{DOWNLOAD_SANDBOXED, Sandbox};
use lumen_common::style::{Display, MediaContext, PseudoElement};
use lumen_common::{Error, Url};
use rquickjs::context::EvalOptions;
use rquickjs::function::{Opt, Rest};
use rquickjs::{
    Array, ArrayBuffer, Ctx, Exception, FromJs, Function, IntoJs, Object, Persistent, Result,
    TypedArray, Value,
};

use crate::code::OwnFile;
use crate::hub::Parcel;
use crate::net::{self, ScriptRequest, ScriptResponse};
use crate::shared::{
    MAX_HISTORY_STATE_BYTES, MAX_PARALLEL_FETCHES, NetDone, NetRealm, NodeSet, ReadyState, Shared,
    StreamConn, StreamEvent, StreamHead,
};
use crate::{base64, css};
use lumen_common::script::{PostedMessage, ScriptHost};
use lumen_common::web_storage::{Area, Change, QuotaExceeded};

/// Lazily evaluated prelude chunks (`lazy.js`, split at `//# chunk <name>`).
const LAZY: &str = include_str!("lazy.js");
/// The Streams API chunk (its own file: large and mostly independent).
const STREAMS: &str = include_str!("streams.js");
/// The canvas 2D chunk (its own file: large and mostly independent).
const CANVAS: &str = include_str!("canvas.js");
/// The WebAssembly chunk (its own file: the namespace and its classes).
const WASM: &str = include_str!("wasm.js");
/// The media stream chunks (`mstream`: streams, tracks, capture devices;
/// `recorder`: `MediaRecorder`).
const MSTREAM: &str = include_str!("mstream.js");
/// The WebCodecs chunk (its own file: only pages that use it pay for it).
const CODECS: &str = include_str!("codecs.js");
/// The WebSocket/EventSource chunk (its own file: only pages that use them
/// pay for it).
const WS: &str = include_str!("ws.js");
/// The WebRTC chunk (its own file: only pages that connect to peers use it).
const RTC: &str = include_str!("rtc.js");
/// The software WebGL 1.0 chunk (its own file: large and only for pages that
/// use 3D or shader canvases).
const WEBGL: &str = include_str!("webgl.js");
/// The service worker chunks (`sw`: page-side `navigator.serviceWorker`;
/// `swglobal`: the service worker global scope).
const SW: &str = include_str!("sw.js");
/// The messaging chunk (structured clone, ports, channels, workers): page
/// and worker realms share it.
const MESSAGING: &str = include_str!("messaging.js");
/// Rarely used interfaces, a chunk per feature: XML documents and XPath,
/// Trusted Types, URLPattern and small ones.
const INTERFACES: &str = include_str!("interfaces.js");
/// APIs of modern Chrome that few pages use, a chunk per feature.
const WEBAPIS: &str = include_str!("webapis.js");
const MOTION: &str = include_str!("motion.js");
/// Encrypted Media Extensions.
const EME: &str = include_str!("eme.js");
/// The rarer members of element interfaces.
const ELEMENTS: &str = include_str!("elements.js");
/// For the developer tools: what they ask of a document, and what their own
/// page has.
const INSPECT: &str = include_str!("inspect.js");

/// The built-in script `file`, whose text is `built_in`. A debug build reads it
/// from the folder `LUMEN_SCRIPT_SRC` if that is set: changes to the scripts
/// can be tried without a build. (So does one built with `LUMEN_SCRIPT_TRY`,
/// to measure them.)
/// What is shown as `r` in px of an element zoomed by `zoom`.
pub(crate) fn over(r: lumen_common::geom::Rect, zoom: f32) -> lumen_common::geom::Rect {
    lumen_common::geom::Rect::new(r.x / zoom, r.y / zoom, r.width / zoom, r.height / zoom)
}

pub(crate) fn own_script(file: &'static str, built_in: &'static str) -> &'static str {
    use std::sync::{LazyLock, Mutex};
    static FOLDER: LazyLock<Option<std::path::PathBuf>> = LazyLock::new(|| {
        (cfg!(debug_assertions) || option_env!("LUMEN_SCRIPT_TRY").is_some())
            .then(|| std::env::var_os("LUMEN_SCRIPT_SRC").map(Into::into))
            .flatten()
    });
    static READ: Mutex<Vec<(&str, &str)>> = Mutex::new(Vec::new());
    let Some(folder) = &*FOLDER else {
        return built_in;
    };
    let mut read = READ
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((_, text)) = read.iter().find(|(name, _)| *name == file) {
        return text;
    }
    let text = std::fs::read_to_string(folder.join(file))
        .map_or(built_in, |t| Box::leak(t.into_boxed_str()));
    read.push((file, text));
    text
}

pub(crate) fn chunk_source(name: &str) -> Option<&'static str> {
    let (file, text) = match name {
        "streams" => ("streams.js", STREAMS),
        "canvas" => ("canvas.js", CANVAS),
        "wasm" => ("wasm.js", WASM),
        "ws" => ("ws.js", WS),
        "rtc" => ("rtc.js", RTC),
        "mstream" | "recorder" => ("mstream.js", MSTREAM),
        "webgl" => ("webgl.js", WEBGL),
        "codecs" | "tracks" => ("codecs.js", CODECS),
        "sw" | "swglobal" | "swmore" => ("sw.js", SW),
        "worker" => ("messaging.js", MESSAGING),
        "xml" | "trusted" | "urlpattern" | "misc" | "transition" | "svgmore" | "realms" => {
            ("interfaces.js", INTERFACES)
        }
        "elements" | "svgparts" | "internals" | "named" | "namedaudio" => ("elements.js", ELEMENTS),
        "navigation" | "vitals" | "highlight" | "typed" | "observable" | "reporting" => {
            ("webapis.js", WEBAPIS)
        }
        "marquee" | "smil" => ("motion.js", MOTION),
        "eme" => ("eme.js", EME),
        "inspect" | "toolspage" => ("inspect.js", INSPECT),
        _ => ("lazy.js", LAZY),
    };
    let src = own_script(file, text);
    // Tolerate CRLF: shared JS files are edited by several agents.
    let marker = format!("//# chunk {name}");
    let at = src
        .match_indices(&marker)
        .map(|(at, _)| at)
        .find(|at| src[at + marker.len()..].starts_with(['\r', '\n']))?;
    let start = at + src[at..].find('\n')? + 1;
    let rest = &src[start..];
    let end = rest
        .match_indices("//# chunk ")
        .map(|(i, _)| i)
        .find(|&i| i > 0)
        .map(|i| rest[..i].trim_end_matches(['\r', '\n']).len())
        .unwrap_or(rest.len());
    Some(&rest[..end])
}

/// An object for natives page script must never see: without a prototype,
/// so neither a missing-member lookup nor `set` reaches an accessor the page
/// defined on `Object.prototype` (it would get the object as `this`).
pub(crate) fn private_object<'js>(ctx: &Ctx<'js>) -> Result<Object<'js>> {
    Object::new_proto(ctx.clone(), None)
}

pub(crate) const PRIMORDIALS: &str = include_str!("primordials.js");

/// The builtins `messaging.js` uses, as they are before page script runs.
pub(crate) fn primordials<'js>(
    ctx: &Ctx<'js>,
    cache: Option<(&crate::code::CodeCache, u32)>,
) -> Result<Object<'js>> {
    let source = PRIMORDIALS;
    let file = OwnFile {
        name: "primordials",
        id: crate::code::id_of(source),
        text: &|| source.into(),
        strict: true,
    };
    Object::from_value(file.run(ctx, cache, None)?)
}

/// Evaluate the lazy chunk `name` (see [`eval_private`]).
pub(crate) fn eval_chunk<'js>(
    ctx: &Ctx<'js>,
    cache: Option<(&crate::code::CodeCache, u32)>,
    name: &str,
    internals: Object<'js>,
    natives: Object<'js>,
) -> Result<Object<'js>> {
    // (Finding a chunk in its file and preparing it takes a while, too.)
    static IDS: LazyLock<Mutex<HashMap<String, (usize, u64)>>> = LazyLock::new(Mutex::default);
    let text = || chunk_source(name).map(minify);
    let mut ids = IDS.lock().unwrap_or_else(|e| e.into_inner());
    let id = match ids.get(name) {
        Some(id) => *id,
        None => {
            let text = text().ok_or_else(|| type_err(ctx, &format!("unknown chunk {name}")))?;
            let id = crate::code::id_of(&text);
            ids.insert(name.to_owned(), id);
            id
        }
    };
    drop(ids);
    let file = OwnFile {
        name,
        id,
        text: &|| text().unwrap_or_default().into(),
        strict: false,
    };
    run_private(ctx, cache, &file, internals, natives)
}

/// Run `file` with `{ I, N }` (the realm's internals and native
/// object) as its top-level `this`: page script, which may already have
/// replaced any global or builtin, has no way to observe the hand-over.
pub(crate) fn run_private<'js>(
    ctx: &Ctx<'js>,
    cache: Option<(&crate::code::CodeCache, u32)>,
    file: &OwnFile<'_>,
    internals: Object<'js>,
    natives: Object<'js>,
) -> Result<Object<'js>> {
    let this = private_object(ctx)?;
    this.set("I", internals)?;
    this.set("N", natives)?;
    Object::from_value(file.run(ctx, cache, Some(this.as_value()))?)
}

/// The names of all page chunks.
#[cfg(debug_assertions)]
pub(crate) fn chunk_names() -> Vec<&'static str> {
    let files = [
        LAZY, STREAMS, CANVAS, WASM, MSTREAM, CODECS, WS, RTC, WEBGL, SW, MESSAGING, INTERFACES,
        WEBAPIS, MOTION, EME, ELEMENTS, INSPECT,
    ];
    let lines = files.into_iter().flat_map(str::lines);
    lines
        .filter_map(|l| l.strip_prefix("//# chunk "))
        .map(|rest| rest.split_whitespace().next().unwrap_or(rest))
        .collect()
}

/// Part `name` with the code around it (`worker.js`), as a worker runs it.
pub(crate) fn part_text(name: &str, before: &str, after: &str) -> Option<String> {
    let part = minify(&part_source(name)?);
    Some(format!(
        "'use strict';{{const {{I,N}}=this;const G=globalThis,{{KEY,EventTarget,Event,domErr,getters,defineProps,illegal,dispatch,needArgs}}=I;\n{before}\n{part}\n{after}\n}}"
    ))
}

/// The source of a part of a page chunk that worker realms evaluate on its
/// own: the lines between each `//# part <name>` and the next `//# end part`.
pub(crate) fn part_source(name: &str) -> Option<String> {
    let marker = format!("//# part {name}");
    let pieces = [LAZY, INTERFACES].into_iter().flat_map(|file| {
        file.match_indices(&marker).filter_map(|(at, _)| {
            let rest = &file[at + marker.len()..];
            let piece = &rest[..rest.find("//# end part")?];
            piece.starts_with(['\r', '\n']).then_some(piece)
        })
    });
    let source: String = pieces.collect();
    (!source.is_empty()).then_some(source)
}

/// The prelude statement listing the lazy globals: `'chunk Name …;'` strings.
const LAZY_START: &str = "const LAZY = '";

/// The prelude without its table of lazy globals (see [`lazy_globals`]).
pub(crate) fn without_lazy_globals(prelude: &str) -> String {
    match lazy_statement(prelude) {
        Some((from, to)) => [&prelude[..from], &prelude[to..]].concat(),
        None => prelude.to_owned(),
    }
}

fn lazy_statement(prelude: &str) -> Option<(usize, usize)> {
    let from = prelude.find(LAZY_START)?;
    // The statement's last line closes a string and ends it: `…;';`.
    let len = prelude[from..].find(";';")? + 3;
    Some((from, from + len))
}

/// Chunk by lazy global: read from the prelude once per process, so a
/// realm's heap holds none of the names.
pub(crate) fn lazy_globals(prelude: &'static str) -> HashMap<&'static str, &'static str> {
    let Some((from, to)) = lazy_statement(prelude) else {
        return HashMap::new();
    };
    prelude[from..to]
        .split('\'')
        .skip(1)
        .step_by(2)
        .flat_map(|strings| strings.split(';'))
        .filter_map(|group| group.split_once(' '))
        .flat_map(|(chunk, names)| {
            names
                .split(' ')
                .filter(|n| !n.is_empty())
                .map(move |n| (n, chunk))
        })
        .collect()
}

/// Drop full-line comments, blank lines and indentation from prelude code
/// (QuickJS keeps the source text of every function in the heap).
pub(crate) fn minify(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    for line in src.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with("//") {
            continue;
        }
        out.push_str(t);
        out.push('\n');
    }
    out
}

fn dom_err(ctx: &Ctx<'_>, name: &str, msg: &str) -> rquickjs::Error {
    Exception::throw_dom(ctx, name, msg)
}

fn type_err(ctx: &Ctx<'_>, msg: &str) -> rquickjs::Error {
    Exception::throw_type(ctx, msg)
}

/// Validate a node number coming from script.
pub(crate) fn node(ctx: &Ctx<'_>, doc: &Document, id: u32) -> Result<NodeId> {
    if (id as usize) < doc.len() {
        Ok(NodeId::from_index(id as usize))
    } else {
        Err(type_err(ctx, "invalid node"))
    }
}

pub(crate) fn ids(v: impl IntoIterator<Item = NodeId>) -> Vec<u32> {
    v.into_iter().map(|n| n.index() as u32).collect()
}

/// `Option` that converts `None` to JS `null` (not `undefined`).
pub(crate) struct Nullable<T>(pub Option<T>);

impl<'js, T: IntoJs<'js>> IntoJs<'js> for Nullable<T> {
    fn into_js(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
        match self.0 {
            Some(v) => v.into_js(ctx),
            None => Ok(Value::new_null(ctx.clone())),
        }
    }
}

pub(crate) fn opt(n: Option<NodeId>) -> Nullable<u32> {
    Nullable(n.map(|n| n.index() as u32))
}

/// A CSSOM block from flat `[name, value, important, …]` triples.
fn css_decls(flat: Vec<String>) -> Vec<lumen_common::style::CssDecl> {
    let mut it = flat.into_iter();
    let mut out = Vec::new();
    while let (Some(name), Some(value), Some(imp)) = (it.next(), it.next(), it.next()) {
        out.push(lumen_common::style::CssDecl {
            name,
            value,
            important: !imp.is_empty(),
        });
    }
    out
}

pub(crate) fn is_fragment(doc: &Document, id: NodeId) -> bool {
    doc.element(id).is_some_and(|e| e.name == FRAGMENT)
}

fn kind(doc: &Document, id: NodeId) -> u8 {
    match &doc.node(id).data {
        NodeData::Document => 9,
        NodeData::Doctype { .. } => 10,
        // (`#doc`: a script-created document.)
        NodeData::Element(e) if e.name == FRAGMENT => {
            if e.has_attr("#doc") {
                9
            } else {
                11
            }
        }
        NodeData::ShadowRoot(_) => 11,
        NodeData::Element(_) => 1,
        NodeData::Text(_) if doc.xml_node(id).is_some() => 4,
        NodeData::Text(_) => 3,
        NodeData::Comment(_) if doc.xml_node(id).is_some() => 7,
        NodeData::Comment(_) => 8,
    }
}

/// `innerHTML`/`outerHTML` of `id`: XML in script-created XML documents.
fn markup(sh: &Shared, doc: &Document, id: NodeId, include: bool) -> String {
    if doc.in_xml_tree(id) {
        crate::xml::serialize(doc, id, include)
    } else {
        sh.services.html.serialize(doc, id, include)
    }
}

fn ns_code(ns: Namespace) -> u8 {
    match ns {
        Namespace::Html => 0,
        Namespace::Svg => 1,
        Namespace::MathMl => 2,
        Namespace::Other(_) => 3,
    }
}

/// Attribute names are lowercased on HTML elements.
fn attr_name<'a>(doc: &Document, id: NodeId, name: &'a str) -> Cow<'a, str> {
    match doc.element(id) {
        Some(e)
            if e.namespace == Namespace::Html && name.bytes().any(|c| c.is_ascii_uppercase()) =>
        {
            Cow::Owned(name.to_ascii_lowercase())
        }
        _ => Cow::Borrowed(name),
    }
}

/// What `matches` and its like throw for `sel`.
fn selector_error(ctx: &Ctx<'_>, sel: &str, error: &Error) -> rquickjs::Error {
    if !matches!(error, Error::Syntax(_)) {
        return dom_err(ctx, "NotSupportedError", &error.to_string());
    }
    let message = if sel.is_empty() {
        "The provided selector is empty.".to_owned()
    } else {
        format!("'{sel}' is not a valid selector.")
    };
    dom_err(ctx, "SyntaxError", &message)
}

/// Whether attribute `name` (already normalized) of `id` selects the source
/// of a disconnected `<img>` or how it is requested, which the change log
/// does not report (see `ScriptHost::detached_image_changed`).
fn detached_image_source(doc: &Document, id: NodeId, name: &str) -> bool {
    doc.element(id).is_some_and(|e| {
        e.is("img")
            && match name {
                "src" | "srcset" | "sizes" => true,
                // Usually set before the source.
                "crossorigin" => e.has_attr("src") || e.has_attr("srcset"),
                _ => false,
            }
    }) && !doc.is_connected(id)
}

/// Tell the host if `added` brought sources to the disconnected media element
/// `parent`.
fn report_sources(sh: &Shared, parent: NodeId, added: &[NodeId]) {
    let sources = sh.with_doc(|doc| {
        let media = |e: &ElementData| e.is("video") || e.is("audio");
        let source = |id: &NodeId| doc.element(*id).is_some_and(|e| e.is("source"));
        doc.element(parent).is_some_and(media)
            && !doc.is_connected(parent)
            && added.iter().any(source)
    });
    if sources {
        sh.host.borrow_mut().detached_sources(parent);
    }
}

/// "Valid attribute local name" (DOM §1.4).
pub(crate) fn valid_attribute_name(name: &str) -> bool {
    !name.is_empty()
        && !name
            .bytes()
            .any(|c| is_space(c) || matches!(c, b'\0' | b'/' | b'=' | b'>'))
}

/// "Valid element local name": what the HTML parser can make, or a letter-like
/// start followed by letters, digits and `-._:`.
pub(crate) fn valid_element_name(name: &str) -> bool {
    let Some(first) = name.bytes().next() else {
        return false;
    };
    if first.is_ascii_alphabetic() {
        return !name
            .bytes()
            .any(|c| is_space(c) || matches!(c, b'\0' | b'/' | b'>'));
    }
    (matches!(first, b':' | b'_') || first >= 0x80)
        && name.bytes().all(|c| {
            c.is_ascii_alphanumeric() || c >= 0x80 || matches!(c, b'-' | b'.' | b':' | b'_')
        })
}

/// ASCII whitespace of the web, which has no vertical tab.
fn is_space(c: u8) -> bool {
    matches!(c, b'\t' | b'\n' | 0x0C | b'\r' | b' ')
}

/// Inclusive: `b` is `a` or inside it (in `a`'s tree: shadow trees of hosts
/// inside `a` are not part of it).
fn contains(doc: &Document, a: NodeId, b: NodeId) -> bool {
    a == b || tree_ancestors(doc, b).any(|x| x == a)
}

/// Ancestors of `id` within its own tree: up to and including its shadow
/// root (whose host is outside the tree), else up to the tree's root.
fn tree_ancestors(doc: &Document, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
    let mut stop = doc.is_shadow_root(id);
    doc.ancestors(id).take_while(move |&a| {
        let keep = !stop;
        stop = doc.is_shadow_root(a);
        keep
    })
}

/// The event path of `target` (DOM "get the parent"): an assigned light
/// child's parent is its slot, a shadow root's parent is its host — unless
/// the event is not `composed` and the root is the target's own tree root.
fn event_path(doc: &Document, target: NodeId, composed: bool) -> Vec<NodeId> {
    if !doc.has_shadow_roots() {
        return std::iter::once(target)
            .chain(doc.ancestors(target))
            .collect();
    }
    let own_root = doc.root_node(target);
    let mut path = vec![target];
    let mut n = target;
    loop {
        let next = if doc.is_shadow_root(n) {
            if !composed && n == own_root {
                None
            } else {
                doc.shadow_host(n)
            }
        } else {
            doc.assigned_slot(n).or_else(|| doc.node(n).parent())
        };
        match next {
            Some(p) => {
                path.push(p);
                n = p;
            }
            None => return path,
        }
    }
}

/// See the native `hearers`.
fn hearers(
    doc: &Document,
    hearing: &NodeSet,
    path: &[NodeId],
    attr: Option<&str>,
    found: &mut Vec<u32>,
) {
    let before = found.len();
    let mut attrs = 0;
    for (i, &n) in path.iter().enumerate() {
        let has = attr.is_some_and(|attr| doc.element(n).is_some_and(|e| e.has_attr(attr)));
        attrs |= u32::from(has);
        if i > 0 && (has || hearing.contains(n)) {
            found.push(i as u32);
        }
    }
    found.push((found.len() - before) as u32 * 2 + attrs);
}

fn compare_position(doc: &Document, a: NodeId, b: NodeId) -> u16 {
    const DISCONNECTED: u16 = 1;
    const PRECEDING: u16 = 2;
    const FOLLOWING: u16 = 4;
    const CONTAINS: u16 = 8;
    const CONTAINED_BY: u16 = 16;
    const IMPLEMENTATION_SPECIFIC: u16 = 32;
    if a == b {
        return 0;
    }
    let chain = |n: NodeId| {
        let mut c: Vec<NodeId> = tree_ancestors(doc, n).collect();
        c.reverse();
        c.push(n);
        c
    };
    let (ca, cb) = (chain(a), chain(b));
    if ca[0] != cb[0] {
        return DISCONNECTED | IMPLEMENTATION_SPECIFIC | if b < a { PRECEDING } else { FOLLOWING };
    }
    if cb.contains(&a) {
        return CONTAINED_BY | FOLLOWING;
    }
    if ca.contains(&b) {
        return CONTAINS | PRECEDING;
    }
    let mut i = 0;
    while ca[i] == cb[i] {
        i += 1;
    }
    let (sa, sb) = (ca[i], cb[i]);
    let parent = ca[i - 1];
    for c in doc.children(parent) {
        if c == sa {
            return FOLLOWING;
        }
        if c == sb {
            return PRECEDING;
        }
    }
    DISCONNECTED
}

/// Whether `other` has the attribute `at` of `id`: with its namespace, local
/// name and value.
fn same_attribute(
    doc: &Document,
    (id, at): (NodeId, &Attribute),
    (other, e): (NodeId, &ElementData),
) -> bool {
    let uri = doc.attribute_namespace(id, &at.name);
    if e.attr(&at.name) == Some(at.value.as_str()) {
        return doc.attribute_namespace(other, &at.name) == uri;
    }
    !uri.is_empty()
        && e.attrs.iter().any(|o| {
            o.value == at.value
                && split_name(&o.name).1 == split_name(&at.name).1
                && doc.attribute_namespace(other, &o.name) == uri
        })
}

fn nodes_equal(doc: &Document, a: NodeId, b: NodeId) -> bool {
    // (Explicit stacks here and in `clone_node`: the depth of a tree is the
    // page's choice.)
    let mut stack = vec![(a, b)];
    while let Some((a, b)) = stack.pop() {
        let same = match (&doc.node(a).data, &doc.node(b).data) {
            (NodeData::Element(x), NodeData::Element(y)) => {
                x.name == y.name
                    && x.namespace == y.namespace
                    && x.attrs.len() == y.attrs.len()
                    && x.attrs
                        .iter()
                        .all(|at| same_attribute(doc, (a, at), (b, y)))
            }
            (x, y) => x == y,
        };
        // (Prefix, a doctype's identifiers, an instruction's target.)
        let same = same && doc.xml_node(a) == doc.xml_node(b);
        if !same || doc.children(a).count() != doc.children(b).count() {
            return false;
        }
        stack.extend(doc.children(a).zip(doc.children(b)));
    }
    true
}

/// Whether `id` is an HTML `<template>`.
fn is_template(doc: &Document, id: NodeId) -> bool {
    doc.element(id).is_some_and(|e| e.is("template"))
}

/// Whether `id` lives in the document, template contents included: its
/// wrapper stays (expandos on template contents survive).
fn is_kept(doc: &Document, id: NodeId) -> bool {
    doc.owning_root(id) == NodeId::ROOT
}

/// Pre-insertion validity (DOM §4.2.3): `HierarchyRequestError` / `NotFoundError`.
fn check_insert(
    ctx: &Ctx<'_>,
    doc: &Document,
    parent: NodeId,
    child: NodeId,
    reference: Option<NodeId>,
    replace: bool,
) -> Result<()> {
    let hierarchy = |m: &str| Err(dom_err(ctx, "HierarchyRequestError", m));
    let pk = kind(doc, parent);
    if !matches!(pk, 1 | 9 | 11) {
        return hierarchy("This node type does not support this method.");
    }
    // Host-including: a host cannot go into its own shadow tree either, a
    // template not into its content.
    let mut top = parent;
    let inside = loop {
        if top == child || doc.ancestors(top).any(|x| x == child) {
            break true;
        }
        let root = doc.ancestors(top).last().unwrap_or(top);
        match doc.template_host(root) {
            Some(host) => top = host,
            None => break false,
        }
    };
    if child == NodeId::ROOT || inside {
        return hierarchy("The new child element contains the parent.");
    }
    if doc.is_shadow_root(child) {
        return hierarchy("A shadow root cannot be inserted.");
    }
    if let Some(r) = reference
        && doc.node(r).parent() != Some(parent)
    {
        return Err(dom_err(
            ctx,
            "NotFoundError",
            if replace {
                "The node to be replaced is not a child of this node."
            } else {
                "The node before which the new node is to be inserted is not a child of this node."
            },
        ));
    }
    let ck = kind(doc, child);
    if ck == 10 && pk != 9 {
        return hierarchy("Doctypes can only be children of the document.");
    }
    if pk == 9 {
        let incoming: Vec<NodeId> = if ck == 11 {
            doc.children(child).collect()
        } else {
            vec![child]
        };
        let is_doctype = |n: NodeId| kind(doc, n) == 10;
        let elements = incoming
            .iter()
            .filter(|&&n| doc.node(n).is_element())
            .count();
        // The children that stay, in order; `at`: how many of them are
        // before the new ones.
        let gone = |n: NodeId| n == child || (replace && Some(n) == reference);
        let before = |n: &NodeId| Some(*n) != reference;
        let at = match reference {
            Some(_) => doc
                .children(parent)
                .take_while(before)
                .filter(|&n| !gone(n))
                .count(),
            None => usize::MAX,
        };
        let stay: Vec<NodeId> = doc.children(parent).filter(|&n| !gone(n)).collect();
        let (left, right) = stay.split_at(at.min(stay.len()));
        if incoming.iter().any(|&n| doc.node(n).is_text()) {
            return hierarchy(
                "Nodes of type '#text' may not be inserted inside nodes of type '#document'.",
            );
        }
        let existing = stay.iter().filter(|&&n| doc.node(n).is_element()).count();
        if elements > 0 {
            if elements + existing > 1 {
                return hierarchy("Only one element on document allowed.");
            }
            if right.iter().any(|&n| is_doctype(n)) {
                return hierarchy("Cannot insert an element before a doctype.");
            }
        }
        if ck == 10 {
            if stay.iter().any(|&n| is_doctype(n)) {
                return hierarchy("Only one doctype on document allowed.");
            }
            if left.iter().any(|&n| doc.node(n).is_element()) {
                return hierarchy("Cannot insert a doctype after an element.");
            }
        }
    }
    Ok(())
}

/// Insert `child` (or, for fragments, its children) into `parent` before
/// `reference`; returns the inserted nodes.
fn insert(
    doc: &mut Document,
    parent: NodeId,
    child: NodeId,
    reference: Option<NodeId>,
    move_children: bool,
) -> Vec<NodeId> {
    let reference = if reference == Some(child) {
        doc.node(child).next_sibling()
    } else {
        reference
    };
    let nodes: Vec<NodeId> = if move_children {
        doc.children(child).collect()
    } else {
        vec![child]
    };
    let reference = reference.or_else(|| doc.first_unseen_child(parent));
    for &n in &nodes {
        match reference {
            Some(r) => doc.insert_before(parent, n, r),
            None => doc.append_child(parent, n),
        }
    }
    nodes
}

/// Who hears of an insertion: `note(ids)` before anything of it runs, `report`
/// of the errors of scripts (none run without), `frame_loaded(id)` of frames
/// that started.
struct Insertion<'js> {
    report: Option<Function<'js>>,
    frame_loaded: Option<Function<'js>>,
    note: Option<Function<'js>>,
}

/// Insert `child`, with `move_children` the children if it is a fragment, and
/// do what follows from that before script goes on; returns the inserted nodes.
fn insert_at_once<'js>(
    ctx: &Ctx<'js>,
    sh: &Rc<Shared>,
    parent: u32,
    child: u32,
    reference: Option<u32>,
    move_children: bool,
    hooks: Insertion<'js>,
) -> Result<Vec<NodeId>> {
    // (What moves is removed first.)
    let moved = sh.with_doc(|d| node(ctx, d, child))?;
    crate::leave::removing(sh, &[moved]);
    let (parent, added, steps) = sh.with_doc_mut(|d| {
        let (p, c) = (node(ctx, d, parent)?, node(ctx, d, child)?);
        let r = reference.map(|r| node(ctx, d, r)).transpose()?;
        check_insert(ctx, d, p, c, r.filter(|&r| r != c), false)?;
        let added = insert(d, p, c, r, move_children && is_fragment(d, c));
        settle_policies(d, &added);
        let steps = if hooks.report.is_some() {
            connected_steps(d, &added)
        } else {
            Vec::new()
        };
        Ok::<_, rquickjs::Error>((p, added, steps))
    })?;
    sync_policies(ctx, sh);
    // (Observers know before anything of it runs.)
    if let Some(note) = hooks.note
        && !added.is_empty()
    {
        note.call::<_, ()>((ids(added.clone()),))?;
    }
    report_sources(sh, parent, &added);
    // Post-connection steps in tree order: inline scripts of the
    // inserted subtrees run, `about:blank` iframes get their browsing
    // context and fire `load` (`frame_loaded`), as in browsers.
    if let Some(report) = hooks.report {
        for id in steps {
            let frame = sh.with_doc(|d| d.element(id).is_some_and(|e| e.is_frame()));
            if !frame {
                run_inserted_scripts(ctx, sh, &[id], &report)?;
            } else if !start_frames(sh, vec![id], true).is_empty()
                && let Some(loaded) = &hooks.frame_loaded
            {
                loaded.call::<_, ()>((id.index() as u32,))?;
            }
        }
    }
    Ok(added)
}

/// Whether the HTML parser makes a text of all of `markup` inside `id`, or
/// nothing if it is empty: pages write numbers and labels this way.
fn is_plain_text(doc: &Document, id: NodeId, markup: &str) -> bool {
    const HOLD_TEXT: [&str; 28] = [
        "a", "article", "b", "button", "code", "dd", "div", "dt", "em", "footer", "h1", "h2", "h3",
        "h4", "h5", "h6", "header", "i", "label", "li", "main", "nav", "p", "section", "small",
        "span", "strong", "td",
    ];
    let e = doc.element(id);
    e.is_some_and(|e| e.namespace == Namespace::Html && HOLD_TEXT.contains(&&*e.name))
        && !markup.contains(['<', '&', '\r', '\0'])
        && !doc.in_xml_tree(id)
}

/// Detach all children of `id`, recycling those subtrees nothing refers to.
fn clear_children(s: &Rc<Shared>, id: NodeId) {
    crate::leave::removing(s, &s.with_doc(|d| d.children(id).collect::<Vec<_>>()));
    let removed: Vec<NodeId> = s.with_doc_mut(|d| {
        let c: Vec<NodeId> = d.children(id).collect();
        d.remove_children(id);
        c
    });
    for c in removed {
        s.recycle_if_unreferenced(c);
    }
}

/// Whether element `id` is laid out as a flex or grid item (its flat-tree
/// parent is a flex or grid container): `min-width: auto` stays `auto`.
fn flex_or_grid_item(s: &Shared, id: NodeId) -> bool {
    let Some(parent) = s.with_doc(|d| d.flat_parent(id)) else {
        return false;
    };
    let style = s.host.borrow_mut().computed_style(parent, None);
    style.is_some_and(|p| {
        matches!(
            p.display,
            Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid
        )
    })
}

fn pseudo(p: Option<&str>) -> Option<PseudoElement> {
    match p? {
        "before" => Some(PseudoElement::Before),
        "after" => Some(PseudoElement::After),
        "marker" => Some(PseudoElement::Marker),
        "first-line" => Some(PseudoElement::FirstLine),
        "first-letter" => Some(PseudoElement::FirstLetter),
        "backdrop" => Some(PseudoElement::Backdrop),
        "placeholder" => Some(PseudoElement::Placeholder),
        "selection" => Some(PseudoElement::Selection),
        "file-selector-button" | "-webkit-file-upload-button" => Some(PseudoElement::FileButton),
        "target-text" => Some(PseudoElement::TargetText),
        name => {
            PseudoElement::highlight(name.strip_prefix("highlight(")?.strip_suffix(')')?.trim())
        }
    }
}

/// The pseudo-element of an animation's selector (`::before`).
fn animated_pseudo(selector: Option<&str>) -> Option<PseudoElement> {
    let selector = selector?;
    let all = PseudoElement::ANIMATED.into_iter();
    all.into_iter().find(|p| p.selector() == Some(selector))
}

/// The node and pseudo-element `ps` (without colons) of element `id` stands
/// for; `None` for a pseudo-element that is a node and does not exist.
fn pseudo_target(sh: &Shared, id: NodeId, ps: Option<String>) -> Option<(NodeId, Option<String>)> {
    // (Names in parentheses keep their case.)
    let ps = ps.map(|mut p| {
        let end = p.find('(').unwrap_or(p.len());
        p[..end].make_ascii_lowercase();
        p
    });
    match ps {
        Some(ps)
            if [
                "view-transition",
                "scroll-",
                "picker",
                "checkmark",
                "details-content",
            ]
            .iter()
            .any(|p| ps.starts_with(p)) =>
        {
            // (Styles first: they are what makes the node.)
            let selector = format!("::{ps}");
            Some((sh.with_doc(|d| d.find_generated(id, &selector))?, None))
        }
        ps => Some((id, ps)),
    }
}

/// Bytes from a JS string: Latin-1 code units for binary data, else UTF-8.
fn latin1(s: &str) -> Vec<u8> {
    s.chars().map(|c| c as u32 as u8).collect()
}

fn latin1_string(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| b as char).collect()
}

/// CSPRNG bytes (`BCryptGenRandom`, the Windows system-preferred RNG).
pub(crate) fn random_bytes(n: usize) -> Vec<u8> {
    crate::webcrypto::random_bytes(n)
}

/// The packed message `json` for another window, with what it transfers.
fn posted(sh: &Shared, json: String) -> PostedMessage {
    let cargo = Parcel::cargo(&sh.hub, &json);
    PostedMessage::new(json, cargo.map(|c| std::sync::Arc::new(c) as _))
}

/// Percent-decode (for `javascript:` URLs).
pub(crate) fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(h), Some(l)) = (
                (b[i + 1] as char).to_digit(16),
                (b[i + 2] as char).to_digit(16),
            )
        {
            out.push((h * 16 + l) as u8);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Display URL of a script/module name (inline module names carry a
/// `#lumen-inline-N` suffix).
pub(crate) fn source_url(file: &str) -> Option<Url> {
    let mut url = Url::parse(file).ok()?;
    if url
        .fragment()
        .is_some_and(|f| f.starts_with("lumen-inline-"))
    {
        url.set_fragment(None);
    }
    Some(url)
}

pub(crate) fn url_parts(u: &Url) -> Vec<String> {
    let port = u.port().map(|p| p.to_string()).unwrap_or_default();
    let host = match (u.host_str(), u.port()) {
        (Some(h), Some(p)) => format!("{h}:{p}"),
        (Some(h), None) => h.to_owned(),
        _ => String::new(),
    };
    let search = match u.query() {
        Some(q) if !q.is_empty() => format!("?{q}"),
        _ => String::new(),
    };
    let hash = match u.fragment() {
        Some(f) if !f.is_empty() => format!("#{f}"),
        _ => String::new(),
    };
    vec![
        u.as_str().to_owned(),
        u.origin().ascii_serialization(),
        format!("{}:", u.scheme()),
        u.username().to_owned(),
        u.password().unwrap_or("").to_owned(),
        host,
        u.host_str().unwrap_or("").to_owned(),
        port,
        u.path().to_owned(),
        search,
        hash,
    ]
}

pub(crate) fn url_set(href: &str, part: &str, value: &str) -> Option<String> {
    let mut u = Url::parse(href).ok()?;
    match part {
        "href" => u = Url::parse(value).ok()?,
        "protocol" => u.set_scheme(value.trim_end_matches(':')).ok()?,
        "username" => u.set_username(value).ok()?,
        "password" => u.set_password(Some(value)).ok()?,
        "host" => {
            let (h, p) = match value.rsplit_once(':') {
                Some((h, p)) if !h.ends_with(']') || value.ends_with(']') => {
                    (h, p.parse::<u16>().ok())
                }
                _ => (value, None),
            };
            u.set_host(Some(h)).ok()?;
            if p.is_some() {
                u.set_port(p).ok()?;
            }
        }
        "hostname" => u.set_host(Some(value)).ok()?,
        "port" => {
            if value.is_empty() {
                u.set_port(None).ok()?
            } else {
                u.set_port(Some(value.parse().ok()?)).ok()?
            }
        }
        "pathname" => u.set_path(value),
        "search" => {
            let q = value.strip_prefix('?').unwrap_or(value);
            u.set_query((!q.is_empty()).then_some(q));
        }
        "hash" => {
            let f = value.strip_prefix('#').unwrap_or(value);
            u.set_fragment((!f.is_empty()).then_some(f));
        }
        _ => return None,
    }
    Some(u.into())
}

/// The document's `localStorage` origin (`None`: opaque, no access).
fn local_origin(sh: &Shared) -> Option<String> {
    sh.origin_key().storage().map(str::to_owned)
}

fn storage_origin(ctx: &Ctx<'_>, sh: &Shared) -> Result<String> {
    local_origin(sh)
        .ok_or_else(|| dom_err(ctx, "SecurityError", "Access is denied for this document."))
}

/// Whose cookies `document.cookie` reads and writes (`None`: the document
/// has none); a `SecurityError` in a sandboxed document.
fn cookie_client(ctx: &Ctx<'_>, sh: &Shared) -> Result<Option<lumen_common::net::Client>> {
    if sh.sandboxed_origin() {
        return Err(dom_err(
            ctx,
            "SecurityError",
            "Failed to access the 'cookie' property on 'Document': The document is sandboxed and lacks the 'allow-same-origin' flag.",
        ));
    }
    Ok(Some(sh.client()).filter(|c| matches!(c.url.scheme(), "http" | "https")))
}

/// HTML "can have its URL rewritten": same scheme, credentials, host and
/// port; HTTP(S) documents may also change the path, all others (`file:`,
/// opaque-origin schemes) only the query and fragment.
fn can_rewrite_url(document: &Url, target: &Url) -> bool {
    if target.scheme() != document.scheme()
        || target.username() != document.username()
        || target.password() != document.password()
        || target.host() != document.host()
        || target.port() != document.port()
    {
        return false;
    }
    matches!(target.scheme(), "http" | "https") || target.path() == document.path()
}

/// `[x, y, width, height]` (NaN: not said) of a small window.
fn popup_shape(asked: Vec<f64>) -> PopupShape {
    let get = |i: usize| asked.get(i).filter(|v| !v.is_nan()).map(|&v| v as i32);
    PopupShape {
        x: get(0),
        y: get(1),
        width: get(2),
        height: get(3),
        on_top: asked.get(4) == Some(&1.0),
    }
}

/// The window of the document `doc` of this runtime: its parent has it, or,
/// as the outermost one, each document in it.
fn window_of(sh: &Shared, doc: u32) -> Option<Persistent<Object<'static>>> {
    let realm = sh.realms.shared_of_doc(doc).filter(|r| !r.gone.get())?;
    Some(sh.realms.window(realm.context)?.object)
}

/// The realm whose script called the browser, which may have reached a window
/// another one made.
fn calling(ctx: &Ctx<'_>, sh: &Rc<Shared>) -> Rc<Shared> {
    crate::realm::caller(ctx)
        .and_then(|c| sh.realms.shared_for(c))
        .unwrap_or_else(|| sh.clone())
}

/// Script of another document is at work on this one.
fn by_another(sh: &Shared) -> bool {
    sh.realms.entry().is_some_and(|doc| doc != sh.doc_id)
}

/// The HTML `<script>` and `<iframe>` elements of the inserted subtrees
/// `added` in tree order, when they are connected: their post-connection
/// steps (scripts run, frames start and fire `load`) happen in that order.
fn connected_steps(d: &Document, added: &[NodeId]) -> Vec<NodeId> {
    let Some(&first) = added.first() else {
        return Vec::new();
    };
    if !d.is_connected(first) {
        return Vec::new();
    }
    added
        .iter()
        .flat_map(|&a| std::iter::once(a).chain(d.shadow_including_descendants(a)))
        .filter(|&id| {
            d.element(id)
                .is_some_and(|e| e.namespace == Namespace::Html && (e.is_frame() || e.is("script")))
        })
        .collect()
}

/// Start the browsing contexts of `frames` through the host
/// ([`ScriptHost::frame_starter`]; the host is not borrowed meanwhile: the
/// frame's engine runs inside). Returns the started ones. `inserted`: they
/// just got their place in the document.
fn start_frames(sh: &Shared, frames: Vec<NodeId>, inserted: bool) -> Vec<u32> {
    // (A document nobody shows has no frames.)
    if frames.is_empty() || sh.gone.get() {
        return Vec::new();
    }
    let Some(start) = sh.host.borrow().frame_starter() else {
        return Vec::new();
    };
    frames
        .into_iter()
        .filter(|&f| start(f, inserted))
        .map(|f| f.index() as u32)
        .collect()
}

/// Ask the document's policies about the attribute script sets. A refused
/// `style` declares nothing, a refused event handler is never compiled.
/// `cssom`: the element's `style` object writes it.
pub(crate) fn vet_attribute(d: &mut Document, id: NodeId, name: &str, value: &str, cssom: bool) {
    let Some(csp) = d.csp.clone() else { return };
    let ask =
        |kind, d: &Document| csp.allows_inline(kind, value, "", Some(id), false, d.url.as_str());
    if name == "style" {
        let refused = !cssom && !ask(Inline::StyleAttribute, d);
        d.set_element_state(id, ElementState::STYLE_REFUSED, refused);
    } else if is_handler_attribute(name) && !d.is_inert(id) {
        ask(Inline::Handler, d);
    }
}

/// `added` became connected: a `<meta>` puts its policy in force before the
/// inserting call returns, nonces disappear from their attributes.
fn settle_policies(d: &mut Document, added: &[NodeId]) {
    let hides = d.csp.as_ref().is_some_and(|csp| csp.hides_nonces());
    for &id in added {
        if !d.is_connected(id) {
            return;
        }
        if hides {
            let tree: Vec<NodeId> = std::iter::once(id)
                .chain(d.shadow_including_descendants(id))
                .collect();
            tree.into_iter().for_each(|n| d.hide_nonce(n));
        }
        d.declare_meta_policy(id, false);
    }
}

/// Run the inline classic scripts among `added` that the host starts now
/// ([`ScriptHost::start_inserted_scripts`]), as their element's script.
fn run_inserted_scripts<'js>(
    ctx: &Ctx<'js>,
    sh: &Rc<Shared>,
    added: &[NodeId],
    report: &Function<'js>,
) -> Result<()> {
    let roots: Vec<NodeId> = sh.with_doc(|d| {
        added
            .iter()
            .copied()
            .filter(|&id| d.element(id).is_some_and(|e| e.is("script")))
            .collect()
    });
    if roots.is_empty() {
        return Ok(());
    }
    let mut ready = sh.host.borrow_mut().start_inserted_scripts(&roots);
    ready.retain(|(id, _)| !sh.trusted.denied.borrow_mut().remove(id));
    if ready.is_empty() {
        return Ok(());
    }
    let file = sh.doc_url().as_str().to_owned();
    for (script, source) in ready {
        let outer = sh.current_script.replace(Some(script));
        let mut opts = EvalOptions::default();
        opts.strict = false;
        opts.filename = Some(file.clone());
        let result = ctx.eval_with_options::<Value, _>(source.as_str(), opts);
        sh.current_script.set(outer);
        match result {
            Err(rquickjs::Error::Exception) => report.call::<_, ()>((ctx.catch(),))?,
            other => drop(other?),
        }
    }
    Ok(())
}

/// The primary monitor and its work area in device pixels: `[width,
/// height, work left, work top, work width, work height]`.
#[cfg(windows)]
#[allow(unsafe_code)]
fn screen_metrics() -> Option<[f64; 6]> {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN, SPI_GETWORKAREA, SystemParametersInfoW,
    };
    // SAFETY: plain metric queries; `SystemParametersInfoW` writes one RECT
    // into the live local.
    let (w, h) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
    if w <= 0 || h <= 0 {
        return None;
    }
    let screen = RECT {
        left: 0,
        top: 0,
        right: w,
        bottom: h,
    };
    let mut r = screen;
    if unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, (&raw mut r).cast(), 0) } == 0 {
        r = screen;
    }
    Some([
        w as f64,
        h as f64,
        r.left as f64,
        r.top as f64,
        (r.right - r.left) as f64,
        (r.bottom - r.top) as f64,
    ])
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn monitors() -> i32 {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CMONITORS};
    // SAFETY: a plain metric query.
    unsafe { GetSystemMetrics(SM_CMONITORS) }
}

#[cfg(not(windows))]
fn monitors() -> i32 {
    1
}

#[cfg(not(windows))]
fn screen_metrics() -> Option<[f64; 6]> {
    None
}

/// `navigator.deviceMemory`: the computer's memory in GiB as the Device
/// Memory API reports it, the nearest power of two between Chrome's bounds
/// for desktops.
#[allow(unsafe_code)]
pub(crate) fn device_memory() -> f64 {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut status = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: writes the live local, whose size `dwLength` gives.
    let known = unsafe { GlobalMemoryStatusEx(&raw mut status) } != 0;
    rounded_memory(if known { status.ullTotalPhys } else { 8 << 30 })
}

fn rounded_memory(bytes: u64) -> f64 {
    let mib = (bytes >> 20).max(1);
    let lower = 1 << mib.ilog2();
    let nearest = if mib - lower <= 2 * lower - mib {
        lower
    } else {
        2 * lower
    };
    (nearest as f64 / 1024.0).clamp(2.0, 32.0)
}

#[cfg(test)]
mod memory_tests {
    /// The nearest power of two (reserved memory does not halve 32 GB),
    /// between 2 and 32.
    #[test]
    fn device_memory_is_rounded() {
        let gib = |g: f64| super::rounded_memory((g * 1024.0 * 1024.0 * 1024.0) as u64);
        assert_eq!(
            [1.0, 3.9, 5.0, 7.8, 11.9, 12.5, 31.8, 128.0].map(gib),
            [2.0, 4.0, 4.0, 8.0, 8.0, 16.0, 32.0, 32.0]
        );
    }
}

/// Whether `value` is a Proxy, asked without running any of its traps (the
/// console formats objects without invoking page code).
#[allow(unsafe_code)]
pub(crate) fn is_proxy(value: &Value<'_>) -> bool {
    // SAFETY: `as_raw` is a live value borrowed for the call; `JS_IsProxy`
    // only reads its class id.
    unsafe { rquickjs::qjs::JS_IsProxy(value.as_raw()) }
}

/// Marks an object with the [[IsHTMLDDA]] internal slot (HTML §3.1.6:
/// `document.all`). `typeof` then reports "undefined" and loose equality with
/// `null` holds, while strict comparison against `undefined` stays false.
#[allow(unsafe_code)]
fn mark_htmldda(ctx: &Ctx<'_>, value: &Value<'_>) {
    unsafe { rquickjs::qjs::JS_SetIsHTMLDDA(ctx.as_raw().as_ptr(), value.as_raw()) };
}

/// A Navigation API entry's `key` or `id`: a UUID.
pub(crate) fn nav_name(n: u64) -> String {
    let m = n.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (n >> 29);
    format!(
        "{:08x}-{:04x}-4{:03x}-{:04x}-{:012x}",
        n >> 32,
        (n >> 16) & 0xffff,
        n & 0xfff,
        0x8000 | ((n >> 12) & 0x3) << 12 | (m >> 48) & 0xfff,
        m & 0xffff_ffff_ffff,
    )
}

/// Tell the shell the names and state of the current entry, which this
/// document made or changed (pages without the Navigation API never saw them).
fn report_entry(sh: &Shared, host: &mut dyn ScriptHost) {
    if !sh.navigation_api.get() {
        return;
    }
    let entry = host.session_entry();
    if let Some(e) = entry.nav.current() {
        host.emit(EngineEvent::NavigationEntry {
            index: entry.index,
            key: e.key,
            id: e.id,
            state: e.state.clone(),
        });
    }
}

/// The addresses in the `src` of the `@font-face` block `body`.
pub(crate) fn font_face_urls(
    services: &lumen_common::EngineServices,
    body: &str,
    base: &Url,
) -> Vec<String> {
    let face = services.style.parse_font_face(body, base);
    let sources = face.iter().flat_map(|f| f.sources.iter());
    sources
        .filter_map(|s| s.url())
        .map(|u| u.to_string())
        .collect()
}

/// A list of numbers from script, an array or a typed one of 32-bit elements;
/// short ones without an allocation.
pub(crate) struct Numbers {
    few: [f64; 16],
    len: usize,
    many: Vec<f64>,
}

impl Numbers {
    fn collect(len: usize, mut at: impl FnMut(usize) -> Result<f64>) -> Result<Numbers> {
        let mut out = Numbers {
            few: [0.0; 16],
            len,
            many: Vec::new(),
        };
        if len <= out.few.len() {
            for (i, to) in out.few[..len].iter_mut().enumerate() {
                *to = at(i)?;
            }
        } else {
            out.many = (0..len).map(at).collect::<Result<_>>()?;
        }
        Ok(out)
    }
}

impl std::ops::Deref for Numbers {
    type Target = [f64];

    fn deref(&self) -> &[f64] {
        if self.len <= self.few.len() {
            &self.few[..self.len]
        } else {
            &self.many
        }
    }
}

impl<'js> FromJs<'js> for Numbers {
    #[allow(unsafe_code)]
    fn from_js(ctx: &Ctx<'js>, value: Value<'js>) -> Result<Numbers> {
        macro_rules! typed {
            ($($element:ty),*) => {$(
                if let Ok(list) = TypedArray::<$element>::from_value(value.clone()) {
                    // SAFETY: no JavaScript runs while the numbers are copied.
                    let bytes = unsafe { list.as_bytes() };
                    if bytes.is_none() && ctx.has_exception() {
                        // (Detached: it has no elements.)
                        let _ = ctx.catch();
                    }
                    let (list, _) = bytes.unwrap_or_default().as_chunks();
                    let at = |i: usize| Ok(<$element>::from_ne_bytes(list[i]).into());
                    return Numbers::collect(list.len(), at);
                }
            )*};
        }
        if !value.is_array() {
            typed!(f32, i32, u32);
        }
        let array = Array::from_js(ctx, value)?;
        Numbers::collect(array.len(), |i| array.get(i))
    }
}

/// Bytes of a JS BufferSource (`ArrayBuffer` or any typed-array view).
#[allow(unsafe_code)]
pub(crate) fn js_bytes(value: Value<'_>) -> Option<Vec<u8>> {
    if value.is_null() || value.is_undefined() {
        return None;
    }
    // `ArrayBuffer::from_value` calls `JS_GetArrayBuffer`, which throws a
    // TypeError ("ArrayBuffer object expected") for *every* non-ArrayBuffer.
    // Probing first would leave that exception pending in the context, where
    // it surfaces much later at an unrelated call (e.g. a typed-array chunk
    // written by a stream codec). Check the class id, which never throws.
    if unsafe { rquickjs::qjs::JS_IsArrayBuffer(value.as_raw()) } {
        let ctx = value.ctx();
        let pending = ctx.has_exception();
        let bytes = ArrayBuffer::from_value(value.clone())
            // SAFETY: no JavaScript runs while the slice is copied.
            .and_then(|ab| unsafe { ab.as_bytes() }.map(<[u8]>::to_vec));
        // A detached buffer throws without producing bytes; drop that
        // exception instead of letting it leak into the next native call.
        if !pending && bytes.is_none() && ctx.has_exception() {
            let _ = ctx.catch();
        }
        return bytes;
    }
    if let Ok(ta) = TypedArray::<u8>::from_value(value.clone()) {
        // SAFETY: no JavaScript runs while the slice is copied.
        return Some(unsafe { ta.as_slice() }.to_vec());
    }
    // Float32Array/etc: read the underlying buffer through its view fields
    // (used by WebGL buffer and texture uploads).
    if let Some(obj) = value.as_object() {
        let buffer: Option<ArrayBuffer<'_>> = obj.get("buffer").ok();
        let offset: Option<usize> = obj.get("byteOffset").ok();
        let length: Option<usize> = obj.get("byteLength").ok();
        if let (Some(buffer), Some(offset), Some(length)) = (buffer, offset, length) {
            // SAFETY: no JavaScript runs while the slice is copied.
            let bytes = unsafe { buffer.as_bytes() }?;
            if offset <= bytes.len() && length <= bytes.len() - offset {
                return Some(bytes[offset..offset + length].to_vec());
            }
        }
    }
    None
}

/// Parse a request description object from the prelude.
pub(crate) fn script_request(desc: &Object<'_>, destination: Destination) -> Result<ScriptRequest> {
    let headers: Vec<String> = desc.get("headers")?;
    let body: Option<String> = desc.get("body")?;
    let body_bytes: Option<Value<'_>> = desc.get("bodyBytes")?;
    let mode: Option<String> = desc.get("mode")?;
    let credentials: Option<String> = desc.get("credentials")?;
    let cache: Option<String> = desc.get("cache")?;
    let redirect: Option<String> = desc.get("redirect")?;
    Ok(ScriptRequest {
        url: desc.get("url")?,
        method: desc.get("method")?,
        headers: headers
            .chunks(2)
            .filter(|c| c.len() == 2)
            .map(|c| (c[0].clone(), c[1].clone()))
            .collect(),
        body: body_bytes
            .and_then(js_bytes)
            .or_else(|| body.map(String::into_bytes)),
        mode: match mode.as_deref() {
            Some("no-cors") => Mode::NoCors,
            // (A service worker sends on the navigation it was given.)
            Some("same-origin" | "navigate") => Mode::SameOrigin,
            _ => Mode::Cors,
        },
        credentials: match credentials.as_deref() {
            Some("omit") => Credentials::Omit,
            Some("include") => Credentials::Include,
            _ => Credentials::SameOrigin,
        },
        destination,
        cache: match cache.as_deref() {
            Some("no-store") => CacheMode::NoStore,
            Some("reload") => CacheMode::Reload,
            Some("no-cache") => CacheMode::Validate,
            Some("force-cache") => CacheMode::Stored,
            Some("only-if-cached") => CacheMode::OnlyStored,
            _ => CacheMode::Default,
        },
        redirect: match redirect.as_deref() {
            Some("manual") => Redirect::Manual,
            Some("error") => Redirect::Error,
            _ => Redirect::Follow,
        },
        integrity: desc
            .get::<_, Option<String>>("integrity")?
            .unwrap_or_default(),
        keepalive: desc.get::<_, Option<bool>>("keepalive")? == Some(true),
        referrer_policy: desc
            .get::<_, Option<String>>("referrerPolicy")?
            .and_then(|p| ReferrerPolicy::parse(&p)),
        referrer: desc.get("referrer")?,
        by: desc.get("by")?,
    })
}

/// A result is queued without a helper thread that would wake the loop.
fn wake_now(s: &impl NetRealm) {
    if let Some(wake) = s.waker() {
        wake();
    }
}

/// The result object for `I.netDone` / `N.netSync`.
pub(crate) fn net_result<'js>(
    ctx: &Ctx<'js>,
    s: &impl NetRealm,
    result: std::result::Result<ScriptResponse, String>,
) -> Result<Object<'js>> {
    let o = Object::new(ctx.clone())?;
    match result {
        Err(e) => o.set("error", e)?,
        Ok(r) => {
            o.set("status", r.status)?;
            o.set("statusText", net::status_text(r.status))?;
            let opaque = r.kind == Tainting::Opaque;
            o.set("url", if opaque { "" } else { r.url.as_str() })?;
            let flat: Vec<String> = r.headers.into_iter().flat_map(|(k, v)| [k, v]).collect();
            o.set("headers", flat)?;
            o.set("type", net::type_name(r.kind))?;
            o.set("redirected", r.redirected)?;
            let body = if r.kind.is_opaque() {
                None
            } else {
                Some(s.store_body(r.body))
            };
            o.set("body", body)?;
        }
    }
    Ok(o)
}

/// Start an asynchronous request; the result arrives through `run_pending`.
/// A `blob:` URL registered by `URL.createObjectURL` in this document.
pub(crate) fn blob_response(s: &Shared, href: &str) -> Option<ScriptResponse> {
    let (content_type, bytes) = s.blobs.borrow().get(href)?.clone();
    Some(ScriptResponse {
        url: Url::parse(href).ok()?,
        status: 200,
        headers: vec![
            ("content-type".to_owned(), content_type),
            ("content-length".to_owned(), bytes.len().to_string()),
        ],
        body: bytes,
        kind: Tainting::Basic,
        redirected: false,
    })
}

fn net_start(s: &impl NetRealm, req: ScriptRequest) -> u32 {
    let (integrity, notes) = Integrity::parse(&req.integrity);
    notes.iter().for_each(|note| s.console_error(note));
    if let Some(response) = s.blob(&req.url) {
        let checked = integrity.map_or(Ok(()), |i| {
            i.check(
                &response.url,
                req.destination,
                response.kind,
                &response.body,
            )
        });
        let mut net = s.net().borrow_mut();
        let id = net.next_id;
        net.next_id = net.next_id.wrapping_add(1).max(1);
        net.outstanding += 1;
        let _ = net.tx.send(NetDone {
            id,
            result: checked.map(|()| response),
            from_thread: false,
            finished: false,
        });
        wake_now(s);
        return id;
    }
    let plan = s.plan(req);
    let mut net = s.net().borrow_mut();
    let id = net.next_id;
    net.next_id = net.next_id.wrapping_add(1).max(1);
    net.outstanding += 1;
    match plan {
        Err(e) => {
            let _ = net.tx.send(NetDone {
                id,
                result: Err(e),
                from_thread: false,
                finished: false,
            });
            wake_now(s);
        }
        Ok(plan) => {
            // (What outlives the document does not wait for the others.)
            if plan.keepalive || net.threads < MAX_PARALLEL_FETCHES {
                net.threads += 1;
                drop(net);
                spawn_fetch(s, id, plan);
            } else {
                net.queue.push_back((id, plan));
            }
        }
    }
    id
}

const TOO_MUCH_KEPT: &str =
    "Fetch API cannot load a keepalive request: the bodies under way exceed 64 KiB";

/// What `plan` holds while it runs (`Some(None)`: nothing). `None`: it may
/// not, as there is too much under way already.
fn kept(s: &impl NetRealm, plan: &Request) -> Option<Option<net::Kept>> {
    if !plan.keepalive {
        return Some(None);
    }
    net::Kept::new(plan, &s.net().borrow().kept).map(Some)
}

/// `navigator.sendBeacon`: whether the request is on its way.
fn send_beacon(s: &Shared, request: ScriptRequest) -> bool {
    let plan = match s.plan(request) {
        Ok(plan) => plan,
        Err(why) => {
            s.console_error(&why);
            return false;
        }
    };
    let Some(Some(kept)) = kept(s, &plan) else {
        return false;
    };
    let fetcher = s.services.fetcher.clone();
    std::thread::Builder::new()
        .name("lumen-beacon".into())
        .spawn(move || {
            let _kept = kept;
            let _ = net::guarded(|| fetcher.fetch(&plan));
        })
        .is_ok()
}

pub(crate) fn spawn_fetch(s: &impl NetRealm, id: u32, plan: Request) {
    let fetcher = s.services().fetcher.clone();
    let tx = s.net().borrow().tx.clone();
    let fallback = tx.clone();
    let waker = s.waker();
    let failed = waker.clone();
    let kept = kept(s, &plan);
    let spawned = std::thread::Builder::new()
        .name("lumen-script-fetch".into())
        .spawn(move || {
            let result = match kept {
                Some(_kept) => net::execute(&*fetcher, &plan),
                None => Err(TOO_MUCH_KEPT.to_owned()),
            };
            let _ = tx.send(NetDone {
                id,
                result,
                from_thread: true,
                finished: false,
            });
            if let Some(wake) = waker {
                wake();
            }
        });
    if let Err(e) = spawned {
        let _ = fallback.send(NetDone {
            id,
            result: Err(format!("cannot start request: {e}")),
            from_thread: true,
            finished: false,
        });
        if let Some(wake) = failed {
            wake();
        }
    }
}

/// Start a streaming fetch. Its head and chunks travel through
/// [`crate::shared::StreamEvent`]; the JS side pulls chunks with `netRead`.
fn net_stream_start(s: &impl NetRealm, req: ScriptRequest) -> u32 {
    if let Some(response) = s.blob(&req.url) {
        let (tx, rx) = std::sync::mpsc::sync_channel(8);
        let head = StreamHead {
            url: response.url,
            status: response.status,
            status_text: net::status_text(response.status),
            headers: response.headers,
            kind: Tainting::Basic,
            redirected: false,
        };
        let _ = tx.send(StreamEvent::Head(head));
        if !response.body.is_empty() {
            let _ = tx.send(StreamEvent::Chunk(response.body));
        }
        let _ = tx.send(StreamEvent::End);
        let mut net = s.net().borrow_mut();
        let id = net.next_id;
        net.next_id = net.next_id.wrapping_add(1).max(1);
        net.outstanding += 1;
        net.streams.insert(
            id,
            StreamConn {
                rx,
                pending: None,
                head_delivered: false,
                error: None,
            },
        );
        wake_now(s);
        return id;
    }
    let plan = s.plan(req);
    let mut net = s.net().borrow_mut();
    let id = net.next_id;
    net.next_id = net.next_id.wrapping_add(1).max(1);
    net.outstanding += 1;
    match plan {
        Err(e) => {
            let (_tx, rx) = std::sync::mpsc::channel();
            net.streams.insert(
                id,
                StreamConn {
                    rx,
                    pending: None,
                    head_delivered: false,
                    error: Some(e),
                },
            );
            wake_now(s);
        }
        Ok(plan) => {
            let (tx, rx) = std::sync::mpsc::sync_channel(8);
            net.streams.insert(
                id,
                StreamConn {
                    rx,
                    pending: None,
                    head_delivered: false,
                    error: None,
                },
            );
            // (What outlives the document does not wait for the others.)
            if plan.keepalive || net.threads < MAX_PARALLEL_FETCHES {
                net.threads += 1;
                drop(net);
                spawn_stream(s, id, plan, tx);
            } else {
                net.stream_queue.push_back((id, plan, tx));
            }
        }
    }
    id
}

struct StreamSink {
    request: Request,
    tx: std::sync::mpsc::SyncSender<StreamEvent>,
    /// Streaming fetch threads have no other wake channel: without this the
    /// tab only sees heads/chunks/EOF on its next unrelated timer.
    waker: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
}

impl StreamSink {
    fn wake(&self) {
        if let Some(waker) = &self.waker {
            waker();
        }
    }
}

impl FetchStream for StreamSink {
    fn head(&mut self, head: ResponseHead) -> bool {
        let head = net::stream_head(&self.request, head);
        // The body of an opaque response is not for script.
        let opaque = head.kind.is_opaque();
        let ok = self.tx.send(StreamEvent::Head(head)).is_ok() && !opaque;
        self.wake();
        ok
    }

    fn chunk(&mut self, chunk: &[u8]) -> bool {
        let ok = self.tx.send(StreamEvent::Chunk(chunk.to_vec())).is_ok();
        self.wake();
        ok
    }
}

pub(crate) fn spawn_stream(
    s: &impl NetRealm,
    id: u32,
    plan: Request,
    tx: std::sync::mpsc::SyncSender<StreamEvent>,
) {
    let fetcher = s.services().fetcher.clone();
    let done = s.net().borrow().tx.clone();
    let fallback = done.clone();
    let waker = s.waker();
    let failed = waker.clone();
    let thread_waker = waker.clone();
    let kept = kept(s, &plan);
    let spawned = std::thread::Builder::new()
        .name("lumen-script-stream".into())
        .spawn(move || {
            let mut sink = StreamSink {
                request: plan.clone(),
                tx: tx.clone(),
                waker: thread_waker.clone(),
            };
            let end = match kept {
                Some(_kept) => match net::guarded(|| fetcher.fetch_stream(&plan, &mut sink)) {
                    Ok(Ok(())) => StreamEvent::End,
                    Ok(Err(e)) => StreamEvent::Fail(e.to_string()),
                    Err(e) => StreamEvent::Fail(e),
                },
                None => StreamEvent::Fail(TOO_MUCH_KEPT.to_owned()),
            };
            let _ = tx.send(end);
            if let Some(wake) = &thread_waker {
                wake();
            }
            let _ = done.send(NetDone {
                id,
                result: Err(String::new()),
                from_thread: true,
                finished: true,
            });
            if let Some(wake) = &waker {
                wake();
            }
        });
    if let Err(e) = spawned {
        let _ = fallback.send(NetDone {
            id,
            result: Err(format!("cannot start request: {e}")),
            from_thread: true,
            finished: true,
        });
        if let Some(wake) = failed {
            wake();
        }
    }
}

/// Build the JS object `I.netHead` receives.
pub(crate) fn stream_head_result<'js>(ctx: &Ctx<'js>, head: &StreamHead) -> Result<Object<'js>> {
    let o = Object::new(ctx.clone())?;
    // Where an opaque response came from is not for script.
    let opaque = head.kind == Tainting::Opaque;
    o.set("url", if opaque { "" } else { head.url.as_str() })?;
    o.set("status", head.status)?;
    o.set("statusText", head.status_text)?;
    let flat: Vec<String> = head
        .headers
        .iter()
        .flat_map(|(k, v)| [k.clone(), v.clone()])
        .collect();
    o.set("headers", flat)?;
    o.set("type", net::type_name(head.kind))?;
    o.set("redirected", head.redirected)?;
    Ok(o)
}

pub(crate) fn console_level(level: u8) -> ConsoleLevel {
    match level {
        0 => ConsoleLevel::Debug,
        2 => ConsoleLevel::Info,
        3 => ConsoleLevel::Warn,
        4 => ConsoleLevel::Error,
        _ => ConsoleLevel::Log,
    }
}

/// Media facts for `matchMedia`; `prefers-color-scheme` is the user's
/// preference from the viewport info; a running script means scripting
/// is enabled.
pub(crate) fn media_context(s: &Shared) -> MediaContext {
    let vp = s.host.borrow().viewport();
    MediaContext {
        viewport: vp.size,
        device_pixel_ratio: vp.device_pixel_ratio,
        color_scheme: vp.preferred_color_scheme,
        scripting: true,
        print: vp.print,
    }
}

/// Whether written markup stands on its own, so that script finds its
/// elements right after `document.write()`: every element is closed. Scripts
/// wait for the end of the running one.
fn is_complete_markup(markup: &str) -> bool {
    const VOID: [&str; 13] = [
        "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source",
        "track", "wbr",
    ];
    let mut open: Vec<String> = Vec::new();
    let mut rest = markup;
    while let Some(at) = rest.find('<') {
        rest = &rest[at + 1..];
        if let Some(comment) = rest.strip_prefix("!--") {
            let Some(end) = comment.find("-->") else {
                return false;
            };
            rest = &comment[end + 3..];
            continue;
        }
        let close = rest.starts_with('/');
        let name: String = rest[usize::from(close)..]
            .chars()
            .take_while(|c| !c.is_whitespace() && !matches!(c, '>' | '/' | '<'))
            .flat_map(char::to_lowercase)
            .collect();
        let mut quote = None;
        let end = rest.char_indices().find(|&(_, c)| match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                }
                false
            }
            None => {
                if matches!(c, '"' | '\'') {
                    quote = Some(c);
                }
                c == '>'
            }
        });
        let Some((end, _)) = end else {
            return false;
        };
        rest = &rest[end + 1..];
        if close {
            if open.last().is_some_and(|o| *o == name) {
                open.pop();
            }
        } else if name == "script" {
            return false;
        } else if name.starts_with(|c: char| c.is_ascii_alphabetic())
            && !VOID.contains(&name.as_str())
        {
            open.push(name);
        }
    }
    open.is_empty()
}

/// Insert `document.write` output of the parser-inserted script `script`
/// right after it and what it wrote before. In `<head>`, the first element
/// that does not belong there starts the body, as in the parser.
pub(crate) fn flush_document_write(s: &Shared, script: NodeId, markup: &str) {
    const HEAD: [&str; 8] = [
        "base", "link", "meta", "noscript", "script", "style", "template", "title",
    ];
    let html = s.services.html.clone();
    let mut host = s.host.borrow_mut();
    let doc = host.document_mut();
    let Some(parent) = doc.node(script).parent() else {
        return;
    };
    let in_head = doc.element(parent).is_some_and(|e| e.is("head"));
    let body = doc.body().filter(|_| in_head);
    doc.set_writing(true);
    let nodes = html.parse_fragment_with_shadows(doc, body.unwrap_or(parent), markup);
    doc.set_writing(false);
    let tail = |cell: &std::cell::Cell<Option<NodeId>>, doc: &Document, parent| {
        cell.get().filter(|&t| doc.node(t).parent() == Some(parent))
    };
    let mut last = tail(&s.written, doc, parent).unwrap_or(script);
    let mut in_body = tail(&s.written_to_body, doc, body.unwrap_or(parent));
    for &n in &nodes {
        let fits = body.is_none()
            || match doc.element(n) {
                Some(e) => HEAD.contains(&e.name.as_str()),
                None => doc.text(n).is_none_or(|t| t.trim().is_empty()),
            };
        if let (Some(body), true) = (body, !fits || in_body.is_some()) {
            let next = match in_body {
                Some(t) => doc.node(t).next_sibling(),
                None => doc.node(body).first_child(),
            };
            insert_at(doc, body, n, next);
            in_body = Some(n);
        } else {
            let next = doc.node(last).next_sibling();
            insert_at(doc, parent, n, next);
            last = n;
        }
    }
    let written: Vec<NodeId> = nodes
        .iter()
        .flat_map(|&n| std::iter::once(n).chain(doc.shadow_including_descendants(n)))
        .collect();
    doc.vet_written(&written);
    s.written.set(Some(last));
    if let Some(body) = body {
        s.written_to_body.set(in_body);
        if in_body.is_some() {
            doc.open_body(body);
        }
    }
}

fn insert_at(doc: &mut Document, parent: NodeId, node: NodeId, next: Option<NodeId>) {
    match next {
        Some(r) => doc.insert_before(parent, node, r),
        None => doc.append_child(parent, node),
    }
}

/// The text of stripped script `url` again, for `toString` (`fnsource.rs`):
/// normally served by the fetcher's memory cache, which holds the response
/// the page ran. UTF-8 only (other encodings fail the caller's hash check).
fn refetch_script(s: &Shared, url: &str, cors: Option<Credentials>) -> Option<String> {
    let mut req = Request::from_client(Url::parse(url).ok()?, Destination::Script, &s.client());
    if let Some(credentials) = cors {
        req.mode = Mode::Cors;
        req.credentials = credentials;
    }
    // (It was allowed when it ran.)
    req.checks.clear();
    let fetcher = s.services.fetcher.clone();
    let resp = s.paused(|| fetcher.fetch(&req)).ok()?;
    if !resp.is_success() {
        return None;
    }
    let mut body = resp.body;
    if body.starts_with(b"\xEF\xBB\xBF") {
        body.drain(..3);
    }
    String::from_utf8(body).ok()
}

/// `eval` obeys the document's policies as they are now.
pub(crate) fn sync_policies(ctx: &Ctx<'_>, s: &Shared) {
    let stale = s.with_doc(|d| (!s.gate.is_current(d.csp.as_ref())).then(|| d.csp.clone()));
    if let Some(csp) = stale {
        s.gate.set_policies(ctx, csp);
    }
}

/// `markLink(object, kind)`: see [`crate::realm::mark_link`]; returns the
/// object.
pub(crate) fn mark_link<'js>(ctx: &Ctx<'js>) -> Result<Function<'js>> {
    Function::new(ctx.clone(), |object: Value<'js>, kind: Opt<u32>| {
        crate::realm::mark_link(&object, kind.0.unwrap_or(0));
        object
    })
}

/// Build the native object. Its members are installed by [`fill`] on first
/// use: an empty context (no script, no chunk loaded) pays one function and
/// one trampoline instead of every native function in the JS heap.
pub(crate) fn install<'js>(ctx: &Ctx<'js>, s: &Rc<Shared>) -> Result<Object<'js>> {
    let n = private_object(ctx)?;
    let sh = s.clone();
    n.set(
        "__initN",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, target: Object<'js>| -> Result<()> { fill(&ctx, &sh, &target) },
        )?,
    )?;
    // Read while the prelude loads (the realm's document id), so it stays
    // eager; everything else is installed by `fill` on first use.
    let sh = s.clone();
    n.set(
        "docId",
        Function::new(ctx.clone(), move || -> u32 { sh.doc_id })?,
    )?;
    let sh = s.clone();
    n.set(
        "realmHook",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, owner: Value<'js>, hook: Value<'js>| {
                crate::realm::set_hook(&ctx, sh.doc_id, &owner, &hook)
            },
        )?,
    )?;
    // The wrappers of the nodes, whose number and document they have under
    // these symbols (`node-table.h` of the vendored QuickJS).
    let sh = s.clone();
    n.set(
        "nodeTable",
        Function::new(ctx.clone(), move |id: Value<'js>, owner: Value<'js>| {
            crate::realm::node_table(sh.doc_id, &id, &owner)
        })?,
    )?;
    // Objects whose members load when inspected (`realm.rs`).
    n.set(
        "lateOwnHook",
        Function::new(ctx.clone(), |ctx: Ctx<'js>, hook: Value<'js>| {
            crate::realm::set_late_own_hook(&ctx, &hook)
        })?,
    )?;
    n.set(
        "markLateOwn",
        Function::new(ctx.clone(), |object: Value<'js>, late: bool| {
            crate::realm::mark_late_own(&object, late)
        })?,
    )?;
    n.set("xmlDocument", s.with_doc(Document::is_xml))?;
    n.set("markLink", mark_link(ctx)?)?;
    n.set(
        "fixInterface",
        Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>, object: Value<'js>, is_ctor: bool, lock: bool| {
                crate::realm::fix_interface(&ctx, &object, is_ctor, lock)
            },
        )?,
    )?;
    n.set(
        "member",
        Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>, func: Value<'js>, home: Value<'js>, promise: bool| {
                crate::realm::mark_member(&ctx, &func, &home, promise)
            },
        )?,
    )?;
    n.set(
        "failed",
        Function::new(ctx.clone(), |ctx: Ctx<'js>| crate::realm::call_prefix(&ctx))?,
    )?;
    n.set(
        "illegal",
        Function::new(ctx.clone(), |ctx: Ctx<'js>| {
            crate::realm::illegal_constructor(&ctx)
        })?,
    )?;
    // The names of all chunks with lazy globals.
    n.set(
        "lazyChunks",
        Function::new(ctx.clone(), || {
            let mut chunks: Vec<&str> = crate::context::LAZY_GLOBALS.values().copied().collect();
            chunks.sort_unstable();
            chunks.dedup();
            chunks.join(" ")
        })?,
    )?;
    // The chunk of a lazy global, "" if an element or frame may have the name
    // (`windowNamed` tells), else null (eager: undeclared names ask it before
    // any other native runs).
    let sh = s.clone();
    n.set(
        "lazyOf",
        Function::new(ctx.clone(), move |name: String| {
            let chunk = crate::context::LAZY_GLOBALS.get(name.as_str()).copied();
            Nullable(chunk.or_else(|| sh.may_name(&name).then_some("")))
        })?,
    )?;
    // Whether this document has the Chrome-shaped UA (`window.chrome`).
    n.set("__chromeUa", s.user_agent().contains(" Chrome/"))?;
    Ok(n)
}

/// Defines `def!("name", |sh, arg: Type…| -> Ret { … })` for the function it
/// is used in: a native `name` on `$n` with a clone of `$s` as `sh`.
macro_rules! define_natives {
    ($ctx:ident, $n:ident, $s:ident, $d:tt) => {
        macro_rules! def {
            ($d name:literal, |$d sh:ident $d(, $d arg:ident : $d ty:ty)*| -> $d ret:ty $d body:block) => {{
                let $d sh = $s.clone();
                $n.set($d name, Function::new($ctx.clone(), move |$d($d arg: $d ty),*| -> $d ret {
                    let _timer = crate::profile::NativeTimer::new($d name);
                    $d body
                })?)?;
            }};
            ($d name:literal, |$d sh:ident $d(, $d arg:ident : $d ty:ty)*| $d body:expr) => {{
                let $d sh = $s.clone();
                $n.set($d name, Function::new($ctx.clone(), move |$d($d arg: $d ty),*| {
                    let _timer = crate::profile::NativeTimer::new($d name);
                    $d body
                })?)?;
            }};
        }
    };
}

/// `[change, node, name, transition, delay, duration, iterations, paused]`
/// per event (`I.motion`).
pub(crate) fn motion_rows<'js>(
    ctx: &Ctx<'js>,
    events: &[lumen_common::style::MotionEvent],
) -> Result<rquickjs::Array<'js>> {
    use lumen_common::style::MotionChange as C;
    let rows = rquickjs::Array::new(ctx.clone())?;
    for (k, m) in events.iter().enumerate() {
        let row = rquickjs::Array::new(ctx.clone())?;
        row.set(
            0,
            match m.change {
                C::Start => "start",
                C::Cancel => "cancel",
                C::Retime => "retime",
            },
        )?;
        row.set(1, m.node.index() as u32)?;
        row.set(2, &*m.name)?;
        row.set(3, m.transition)?;
        row.set(4, m.delay)?;
        row.set(5, m.duration)?;
        row.set(6, m.iterations)?;
        row.set(7, m.paused)?;
        row.set(8, m.driven)?;
        if let Some((owner, selector)) = &m.origin {
            row.set(9, owner.index() as u32)?;
            row.set(10, &**selector)?;
        }
        rows.set(k, row)?;
    }
    Ok(rows)
}

/// Install every native function into `n` (once: the prelude asks no more then).
fn fill<'js>(ctx: &Ctx<'js>, s: &Rc<Shared>, n: &Object<'js>) -> Result<()> {
    crate::csp::install_document(ctx, n, s)?;
    define_natives!(ctx, n, s, $);
    macro_rules! doc_fn {
        ($name:literal, |$ctx:ident, $d:ident, $id:ident $(, $arg:ident : $ty:ty)*| $body:expr) => {{
            let sh = s.clone();
            n.set($name, Function::new(ctx.clone(), move |$ctx: Ctx<'js>, raw: u32 $(, $arg: $ty)*| -> Result<_> {
                let host = sh.host.borrow();
                let $d = host.document();
                let $id = node(&$ctx, $d, raw)?;
                Ok($body)
            })?)?;
        }};
    }

    // --- wrappers -------------------------------------------------------------
    {
        let sh = s.clone();
        n.set(
            "wrap",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, raw: u32| -> Result<Option<Array<'js>>> {
                    let (k, root, name, ns) = {
                        let host = sh.host.borrow();
                        let d = host.document();
                        let id = node(&ctx, d, raw)?;
                        // An id kept past its node's recycling (a queued
                        // event of a removed `<img>` whose wrapper died)
                        // gets no wrapper: one would alias the slot's next
                        // node (Twitch's React got a `Comment` wrapper from
                        // `createElement`).
                        if d.is_recycled(id) {
                            return Ok(None);
                        }
                        sh.wrapped.borrow_mut().insert(id);
                        let (name, ns) = match &d.node(id).data {
                            NodeData::Element(e) => (e.name.clone(), ns_code(e.namespace)),
                            NodeData::Doctype { name } => (name.clone(), 0),
                            NodeData::ShadowRoot(_) => ("#shadow-root".to_owned(), 0),
                            _ => (String::new(), 0),
                        };
                        (kind(d, id), d.owning_root(id), name, ns)
                    };
                    let a = Array::new(ctx.clone())?;
                    a.set(0, k)?;
                    a.set(1, root == NodeId::ROOT)?;
                    a.set(2, name)?;
                    a.set(3, ns)?;
                    a.set(4, root.index() as u32)?;
                    Ok(Some(a))
                },
            )?,
        )?;
    }
    // `document.all`'s [[IsHTMLDDA]] slot (HTML §3.1.6): `typeof` reports
    // "undefined" and `== null` holds, but it is a distinct object.
    def!("markHTMLDDA", |_sh,
                         ctx: Ctx<'js>,
                         value: Value<'js>|
     -> Result<()> {
        mark_htmldda(&ctx, &value);
        Ok(())
    });
    // Move the `:fullscreen` state flag (the UA sheet sizes the element to
    // the viewport). `old` and `new` are node ids from the JS wrapper.
    def!("fullscreen", |sh,
                        ctx: Ctx<'js>,
                        old: Option<u32>,
                        new: Option<u32>|
     -> Result<()> {
        sh.fullscreen.set(new.is_some());
        sh.with_doc_mut(|d| {
            for (raw, on) in [(old, false), (new, true)] {
                let Some(raw) = raw else { continue };
                let id = node(&ctx, d, raw)?;
                if d.element_state(id).contains(ElementState::FULLSCREEN) != on {
                    d.set_top_layer(id, ElementState::FULLSCREEN, on, None);
                }
            }
            Ok(())
        })
    });
    // `requestFullscreen()` of a node, or its end; whether the answer comes
    // later (`I.fullscreenTold`).
    def!("askFullscreen", |sh,
                           ctx: Ctx<'js>,
                           raw: Option<u32>|
     -> Result<bool> {
        let id = raw
            .map(|raw| sh.with_doc(|d| node(&ctx, d, raw)))
            .transpose()?;
        Ok(sh.host.borrow_mut().ask_fullscreen(id))
    });
    // Whether documents here may fill the screen at all.
    def!("mayFill", |sh| -> bool {
        let policy = sh.with_doc(|d| {
            let policy = d.security.as_ref().map(|s| &s.policy);
            policy.and_then(|p| p.allows_feature("fullscreen"))
        });
        policy.unwrap_or(true)
    });
    // `location.ancestorOrigins`.
    def!("ancestorOrigins", |sh| -> Vec<String> {
        sh.with_doc(|d| {
            let all = d.security.as_ref().map_or(&[][..], |s| &s.ancestors);
            all.iter().map(|o| o.ascii_serialization()).collect()
        })
    });
    // `[feature, origin…]` for each feature of the permissions policy: of the
    // document, or as its frame `raw` has it.
    def!("featureLists", |sh,
                          ctx: Ctx<'js>,
                          raw: Option<u32>|
     -> Result<Vec<Vec<String>>> {
        sh.with_doc(|d| {
            let security = match &d.security {
                Some(security) => (**security).clone(),
                None => lumen_common::security::DocSecurity::of_url(&d.url),
            };
            let lists = if let Some(raw) = raw {
                let id = node(&ctx, d, raw)?;
                let attr = |name| d.element(id).and_then(|e| e.attr(name));
                let src = attr("src").filter(|_| attr("srcdoc").is_none());
                let src = src.and_then(|src| d.resolve_url(src));
                let url = src.filter(|u| !matches!(u.scheme(), "about" | "javascript"));
                let mut allow = attr("allow").unwrap_or("").to_owned();
                if attr("allowfullscreen").is_some() {
                    allow += "; fullscreen *";
                }
                let container = lumen_common::security::FrameContainer {
                    sandbox: security.sandbox,
                    allow: Some(allow),
                    csp: None,
                    directive: lumen_common::csp::Directive::FrameSrc,
                    src: url
                        .as_ref()
                        .map_or_else(|| security.origin.clone(), Url::origin),
                    parent: security,
                };
                container.allowlists(&url.unwrap_or_else(|| d.url.clone()))
            } else {
                security.policy.allowlists(&security.origin)
            };
            Ok(lists
                .into_iter()
                .map(|(name, list)| std::iter::once(name.to_owned()).chain(list).collect())
                .collect())
        })
    });
    // `requestPointerLock()` of a node, or its end; `false` in a sandbox
    // that forbids it.
    def!("lockPointer", |sh,
                         ctx: Ctx<'js>,
                         raw: Option<u32>,
                         unadjusted: bool|
     -> Result<bool> {
        if raw.is_some() && sh.with_doc(|d| d.sandbox().contains(Sandbox::POINTER_LOCK)) {
            return Ok(false);
        }
        let id = raw
            .map(|raw| sh.with_doc(|d| node(&ctx, d, raw)))
            .transpose()?;
        sh.host.borrow_mut().lock_pointer(id, unadjusted);
        Ok(true)
    });
    // The wrappers of these nodes died.
    def!("unwrapped", |sh, list: Vec<u32>| {
        let len = sh.with_doc(Document::len);
        for raw in list.into_iter().map(|i| i as usize).filter(|&i| i < len) {
            sh.unwrapped(NodeId::from_index(raw));
        }
    });
    // The wrapper of this node has listeners (`path`).
    def!("hears", |sh, raw: u32| {
        sh.hearing
            .borrow_mut()
            .insert(NodeId::from_index(raw as usize));
    });
    def!("keptAmong", |sh, list: Vec<u32>| sh.with_doc(|d| {
        list.into_iter()
            .filter(|&i| (i as usize) < d.len() && is_kept(d, NodeId::from_index(i as usize)))
            .collect::<Vec<u32>>()
    }));
    // The root of each node's tree (a template's content is part of its tree).
    def!("rootsOf", |sh, list: Vec<u32>| sh.with_doc(|d| {
        list.into_iter()
            .map(|i| match (i as usize) < d.len() {
                true => d.owning_root(NodeId::from_index(i as usize)).index() as u32,
                false => i,
            })
            .collect::<Vec<u32>>()
    }));
    // The nodes with a wrapper that are not in the document (any more): of
    // those taken out since the last call and of `also`, or (`all`) of every
    // one.
    def!("unkept", |sh, also: Vec<u32>, all: bool| {
        let loosened = sh.with_doc_mut(Document::take_loosened);
        let wrapped = sh.wrapped.borrow();
        sh.with_doc(|d| {
            let mut found: Vec<NodeId> = Vec::new();
            match loosened.filter(|_| !all) {
                Some(mut trees) => {
                    trees.extend(also.into_iter().map(|i| NodeId::from_index(i as usize)));
                    trees.retain(|&n| n.index() < d.len() && !is_kept(d, n));
                    while let Some(tree) = trees.pop() {
                        for n in std::iter::once(tree).chain(d.shadow_including_descendants(tree)) {
                            if wrapped.contains(n) {
                                found.push(n);
                            }
                            trees.extend(d.existing_template_content(n));
                        }
                    }
                }
                None => found.extend(wrapped.iter().filter(|&n| !is_kept(d, n))),
            }
            found.sort_unstable();
            found.dedup();
            ids(found)
        })
    });

    // --- tree -------------------------------------------------------------------
    doc_fn!("kind", |ctx, d, id| kind(d, id));
    doc_fn!("name", |ctx, d, id| match &d.node(id).data {
        NodeData::Element(e) => e.name.clone(),
        NodeData::Doctype { name } => name.clone(),
        NodeData::ShadowRoot(_) => "#shadow-root".to_owned(),
        NodeData::Comment(_) => match d.xml_node(id) {
            Some(XmlNode::Instruction { target }) => target.to_string(),
            _ => String::new(),
        },
        NodeData::Text(_) if d.xml_node(id).is_some() => "#cdata-section".to_owned(),
        NodeData::Text(_) | NodeData::Document => String::new(),
    });
    doc_fn!("tagName", |ctx, d, id| {
        let name = d.qualified_name(id);
        // (Only XML documents and `createElementNS` make HTML elements with
        // upper-case letters: those names stay.)
        if d.element(id)
            .is_some_and(|e| e.namespace == Namespace::Html)
            && !name.contains(|c: char| c.is_ascii_uppercase())
            && !d.in_xml_tree(id)
        {
            name.to_ascii_uppercase()
        } else {
            name.into_owned()
        }
    });
    doc_fn!("nsUri", |ctx, d, id| Nullable(
        d.element(id)
            .map(|e| d.namespace_uri(e.namespace).to_owned())
            .filter(|u| !u.is_empty())
    ));
    doc_fn!("prefix", |ctx, d, id| Nullable(
        d.prefix(id).map(str::to_owned)
    ));
    // The qualified name of the attribute `local` in namespace `uri`.
    doc_fn!("attrNS", |ctx, d, id, uri: String, local: String| Nullable(
        d.element(id).and_then(|e| {
            e.attrs
                .iter()
                .find(|a| {
                    let ns = d.attribute_namespace(id, &a.name);
                    ns == uri
                        && local
                            == if ns.is_empty() {
                                a.name.as_str()
                            } else {
                                split_name(&a.name).1
                            }
                })
                .map(|a| a.name.clone())
        })
    ));
    def!("setAttrNS", |sh,
                       ctx: Ctx<'js>,
                       raw: u32,
                       name: String,
                       uri: String|
     -> Result<()> {
        sh.with_doc_mut(|d| {
            let id = node(&ctx, d, raw)?;
            let name = attr_name(d, id, &name);
            d.set_attribute_namespace(id, &name, &uri);
            Ok(())
        })
    });
    doc_fn!("ns", |ctx, d, id| d
        .element(id)
        .map_or(0, |e| ns_code(e.namespace)));
    // A shadow root's parent link is its host, but `parentNode` is null.
    doc_fn!("parent", |ctx, d, id| opt(d
        .node(id)
        .parent()
        .filter(|_| !d.is_shadow_root(id))));
    // (Of what the parser has got to: `Document::unseen`.)
    doc_fn!("first", |ctx, d, id| opt(d
        .children(id)
        .find(|&c| !d.unseen(c))));
    doc_fn!("last", |ctx, d, id| opt(match d.first_unseen_child(id) {
        Some(unseen) => d.node(unseen).prev_sibling(),
        None => d.node(id).last_child(),
    }));
    doc_fn!("next", |ctx, d, id| {
        let mut next = d.node(id).next_sibling();
        while let Some(n) = next.filter(|&n| d.unseen(n)) {
            next = d.node(n).next_sibling();
        }
        opt(next)
    });
    doc_fn!("prev", |ctx, d, id| opt(d.node(id).prev_sibling()));
    doc_fn!("childIds", |ctx, d, id| ids(d
        .children(id)
        .filter(|&c| !d.unseen(c))));
    doc_fn!("elementChildIds", |ctx, d, id| ids(d
        .children(id)
        .filter(|&c| d.node(c).is_element() && !d.unseen(c))));
    // The parser made the nodes `from..to`: starts the blank frames among
    // them, whose `load` fires now.
    def!("parsedFrames", |sh, from: u32, to: u32| -> Vec<u32> {
        let frames = sh.with_doc(|d| {
            (from as usize..(to as usize).min(d.len()))
                .map(NodeId::from_index)
                .filter(|&n| {
                    d.element(n)
                        .is_some_and(|e| e.namespace == Namespace::Html && e.is_frame())
                        && d.is_connected(n)
                })
                .collect()
        });
        start_frames(&sh, frames, true)
    });
    // The connected ones of the nodes with the numbers `from..to`, as
    // `[parent, how many, ids…]` for each run of siblings.
    def!("parsed", |sh, from: u32, to: u32| -> Vec<u32> {
        sh.with_doc(|d| {
            let mut out: Vec<u32> = Vec::new();
            let mut run: Option<(NodeId, usize)> = None;
            for n in (from as usize..(to as usize).min(d.len())).map(NodeId::from_index) {
                let Some(parent) = d.node(n).parent().filter(|_| d.is_connected(n)) else {
                    continue;
                };
                match run {
                    Some((p, at)) if p == parent => out[at] += 1,
                    _ => {
                        out.extend([parent.index() as u32, 1]);
                        run = Some((parent, out.len() - 1));
                    }
                }
                out.push(n.index() as u32);
            }
            out
        })
    });
    doc_fn!("connected", |ctx, d, id| d.is_connected(id));
    doc_fn!("kept", |ctx, d, id| is_kept(d, id));
    // In a document without a browsing context (template contents, script-
    // created documents): custom elements stay as they are.
    doc_fn!("inert", |ctx, d, id| {
        let root = d.ancestors(id).last().unwrap_or(id);
        d.template_host(root).is_some()
            || d.element(root)
                .is_some_and(|e| e.name == FRAGMENT && e.has_attr("#doc"))
    });
    doc_fn!("inTemplate", |ctx, d, id| {
        let root = d.ancestors(id).last().unwrap_or(id);
        d.template_host(root).is_some()
    });
    // A `<template>`'s content fragment, any other node itself.
    def!("content", |sh, ctx: Ctx<'js>, raw: u32| -> Result<u32> {
        sh.with_doc_mut(|d| {
            let id = node(&ctx, d, raw)?;
            let id = if is_template(d, id) {
                d.template_content(id)
            } else {
                id
            };
            Ok(id.index() as u32)
        })
    });
    doc_fn!(
        "root",
        |ctx, d, id| tree_ancestors(d, id).last().unwrap_or(id).index() as u32
    );
    doc_fn!("ancestors", |ctx, d, id| ids(tree_ancestors(d, id)));
    // The event path of a node. With the name of a handler's attribute or
    // null: then what `hearers` tells of it.
    def!("path", |sh,
                  ctx: Ctx<'js>,
                  raw: u32,
                  composed: bool,
                  attr: Opt<Option<String>>|
     -> Result<Vec<u32>> {
        sh.with_doc(|d| {
            let path = event_path(d, node(&ctx, d, raw)?, composed);
            let mut found = ids(path.iter().copied());
            if let Some(attr) = attr.0 {
                let hearing = sh.hearing.borrow();
                hearers(d, &hearing, &path, attr.as_deref(), &mut found);
            }
            Ok(found)
        })
    });
    // The places in an event path, but for the first, of the nodes with
    // listeners or the attribute; then how many, doubled, and one if any node
    // has the attribute.
    def!("hearers", |sh,
                     ctx: Ctx<'js>,
                     path: Vec<u32>,
                     attr: Option<String>|
     -> Result<Vec<u32>> {
        sh.with_doc(|d| {
            let path: Vec<NodeId> = path
                .into_iter()
                .map(|raw| node(&ctx, d, raw))
                .collect::<Result<_>>()?;
            let mut found = Vec::new();
            hearers(d, &sh.hearing.borrow(), &path, attr.as_deref(), &mut found);
            Ok(found)
        })
    });
    doc_fn!("closedRoot", |ctx, d, id| d
        .shadow_root_data(id)
        .is_some_and(
            |x| x.mode == lumen_common::dom::ShadowRootMode::Closed
        ));
    doc_fn!("contains", |ctx, d, id, other: u32| {
        let o = node(&ctx, d, other)?;
        contains(d, id, o)
    });
    doc_fn!("position", |ctx, d, id, other: u32| {
        let o = node(&ctx, d, other)?;
        compare_position(d, id, o)
    });
    doc_fn!("equal", |ctx, d, id, other: u32| {
        let o = node(&ctx, d, other)?;
        nodes_equal(d, id, o)
    });
    doc_fn!("data", |ctx, d, id| match &d.node(id).data {
        NodeData::Text(t) | NodeData::Comment(t) => t.clone(),
        _ => String::new(),
    });
    doc_fn!("text", |ctx, d, id| d.text_content(id));
    def!("innerText", |sh,
                       ctx: Ctx<'js>,
                       raw: u32|
     -> Result<String> {
        let id = sh.with_doc(|d| node(&ctx, d, raw))?;
        Ok(crate::inner_text::inner_text(&sh, id))
    });
    {
        let sh = s.clone();
        n.set(
            "setData",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, raw: u32, value: String| -> Result<()> {
                    sh.with_doc_mut(|d| {
                        let id = node(&ctx, d, raw)?;
                        match &mut d.node_mut(id).data {
                            NodeData::Comment(c) => *c = value,
                            NodeData::Text(_) => d.set_text(id, value),
                            _ => {}
                        }
                        Ok(())
                    })
                },
            )?,
        )?;
    }
    {
        let sh = s.clone();
        n.set(
            "setText",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, raw: u32, value: String| -> Result<()> {
                    let id = sh.with_doc(|d| node(&ctx, d, raw))?;
                    clear_children(&sh, id);
                    if !value.is_empty() {
                        sh.with_doc_mut(|d| {
                            let t = d.create_text(value);
                            d.append_child(id, t);
                        });
                    }
                    Ok(())
                },
            )?,
        )?;
    }
    def!("createElement", |sh,
                           ctx: Ctx<'js>,
                           name: String,
                           ns: u8|
     -> Result<u32> {
        if !valid_element_name(&name) {
            return Err(dom_err(
                &ctx,
                "InvalidCharacterError",
                &format!("The tag name provided ('{name}') is not a valid name."),
            ));
        }
        let namespace = match ns {
            1 => Namespace::Svg,
            2 => Namespace::MathMl,
            _ => Namespace::Html,
        };
        let name = if namespace == Namespace::Html {
            name.to_ascii_lowercase()
        } else {
            name
        };
        let id = sh.with_doc_mut(|d| {
            d.create_node(NodeData::Element(ElementData {
                namespace,
                ..ElementData::new(name, Vec::new())
            }))
        });
        Ok(id.index() as u32)
    });
    def!("createText", |sh, text: String| sh
        .with_doc_mut(|d| d.create_text(text).index() as u32));
    // The wrapper, with prototype `proto`, of a new HTML element whose
    // (lowercase) name is known to be valid; `nodes`: the table of wrappers.
    def!("element", |sh,
                     nodes: Value<'js>,
                     proto: Value<'js>,
                     name: String|
     -> Result<Value<'js>> {
        let id = sh
            .with_doc_mut(|d| d.create_node(NodeData::Element(ElementData::new(name, Vec::new()))));
        sh.wrapped.borrow_mut().insert(id);
        crate::realm::new_wrapper(&nodes, &proto, id.index() as u32)
    });
    def!("textNode", |sh,
                      nodes: Value<'js>,
                      proto: Value<'js>,
                      text: String|
     -> Result<Value<'js>> {
        let id = sh.with_doc_mut(|d| d.create_text(text));
        sh.wrapped.borrow_mut().insert(id);
        crate::realm::new_wrapper(&nodes, &proto, id.index() as u32)
    });
    def!("createComment", |sh, text: String| sh
        .with_doc_mut(
            |d| d.create_node(NodeData::Comment(text)).index() as u32
        ));
    // A fragment standing for a script-created document (`:root` matches
    // its element child); its content type, `""` for HTML.
    def!("markDocument", |sh,
                          ctx: Ctx<'js>,
                          raw: u32,
                          content_type: String|
     -> Result<()> {
        let id = sh.with_doc(|d| node(&ctx, d, raw))?;
        sh.with_doc_mut(|d| {
            if !content_type.is_empty() {
                d.set_attribute(id, XML_DOCUMENT, "");
            }
            d.set_attribute(id, DOCUMENT, content_type);
        });
        Ok(())
    });
    def!("createFragment", |sh| sh.with_doc_mut(
        |d| d.create_element(FRAGMENT, Vec::new()).index() as u32
    ));
    def!("checkInsert", |sh,
                         ctx: Ctx<'js>,
                         parent: u32,
                         child: u32,
                         reference: Option<u32>,
                         replace: Opt<bool>|
     -> Result<()> {
        sh.with_doc(|d| {
            let (p, c) = (node(&ctx, d, parent)?, node(&ctx, d, child)?);
            let r = reference.map(|r| node(&ctx, d, r)).transpose()?;
            let replace = replace.0 == Some(true);
            check_insert(&ctx, d, p, c, r.filter(|&r| replace || r != c), replace)
        })
    });
    // Inline classic `<script>`s the insertion connected run before it
    // returns (HTML "prepare the script element"; Ad-Shield's loader checks
    // that an appended inline script already patched `EventTarget`); their
    // errors go to `report`, not to the inserting code.
    def!("insert", |sh,
                    ctx: Ctx<'js>,
                    parent: u32,
                    child: u32,
                    reference: Option<u32>,
                    move_children: bool,
                    hooks: Rest<Option<Function<'js>>>|
     -> Result<Vec<u32>> {
        let mut hooks = hooks.0.into_iter();
        let mut hook = || hooks.next().flatten();
        let hooks = Insertion {
            report: hook(),
            frame_loaded: hook(),
            note: hook(),
        };
        let added = insert_at_once(&ctx, &sh, parent, child, reference, move_children, hooks)?;
        Ok(ids(added))
    });
    // `insert` for script nobody watches, with `report` and `frame_loaded`: 0
    // if the children of a fragment moved, else whether the node is in the
    // document now (2) or not (1).
    def!("put", |sh,
                 ctx: Ctx<'js>,
                 parent: u32,
                 child: u32,
                 reference: Option<u32>,
                 report: Function<'js>,
                 frame_loaded: Function<'js>|
     -> Result<u8> {
        let hooks = Insertion {
            report: Some(report),
            frame_loaded: Some(frame_loaded),
            note: None,
        };
        insert_at_once(&ctx, &sh, parent, child, reference, true, hooks)?;
        sh.with_doc(|d| {
            let (parent, child) = (node(&ctx, d, parent)?, node(&ctx, d, child)?);
            Ok(match is_fragment(d, child) {
                true => 0,
                false => 1 + u8::from(is_kept(d, parent)),
            })
        })
    });
    // `remove`, unless something has the focus, which may have to go first.
    def!("take", |sh, ctx: Ctx<'js>, raw: u32| -> Result<bool> {
        let (id, focused) = sh.with_doc(|d| {
            let id = node(&ctx, d, raw)?;
            Ok::<_, rquickjs::Error>((id, d.focused().is_some()))
        })?;
        if focused {
            return Ok(false);
        }
        crate::leave::removing(&sh, &[id]);
        sh.with_doc_mut(|d| d.detach(id));
        Ok(true)
    });
    def!("remove", |sh, ctx: Ctx<'js>, raw: u32| -> Result<()> {
        let id = sh.with_doc(|d| node(&ctx, d, raw))?;
        crate::leave::removing(&sh, &[id]);
        sh.with_doc_mut(|d| {
            let id = node(&ctx, d, raw)?;
            d.detach(id);
            Ok(())
        })
    });
    def!("clone", |sh,
                   ctx: Ctx<'js>,
                   raw: u32,
                   deep: bool|
     -> Result<u32> {
        sh.with_doc_mut(|d| {
            let id = node(&ctx, d, raw)?;
            if id == NodeId::ROOT || d.is_shadow_root(id) {
                return Err(dom_err(
                    &ctx,
                    "NotSupportedError",
                    "The node provided is a document, which may not be imported.",
                ));
            }
            Ok(d.clone_node(id, deep).index() as u32)
        })
    });

    // --- attributes ---------------------------------------------------------------
    doc_fn!("getAttr", |ctx, d, id, name: String| {
        let name = attr_name(d, id, &name);
        Nullable(d.element(id).and_then(|e| e.attr(&name)).map(str::to_owned))
    });
    doc_fn!("hasAttr", |ctx, d, id, name: String| {
        let name = attr_name(d, id, &name);
        d.element(id).is_some_and(|e| e.attr(&name).is_some())
    });
    // Whether a list attribute (`class`) holds `token`.
    doc_fn!("hasToken", |ctx, d, id, name: String, token: String| {
        let space = |c: char| matches!(c, ' ' | '\t' | '\n' | '\x0C' | '\r');
        let list = d.element(id).and_then(|e| e.attr(&name)).unwrap_or("");
        !token.is_empty() && list.split(space).any(|t| t == token)
    });
    doc_fn!("attrNames", |ctx, d, id| d
        .element(id)
        .map(|e| e.attrs.iter().map(|a| a.name.clone()).collect::<Vec<_>>())
        .unwrap_or_default());
    doc_fn!("attrs", |ctx, d, id| d
        .element(id)
        .map(|e| e
            .attrs
            .iter()
            .flat_map(|a| [a.name.clone(), a.value.clone()])
            .collect::<Vec<String>>())
        .unwrap_or_default());
    // Both return whether the change was a disconnected `<img>`'s source
    // (reported to the host, which answers with one `load`/`error`).
    def!("setAttr", |sh,
                     ctx: Ctx<'js>,
                     raw: u32,
                     name: String,
                     value: String,
                     cssom: Opt<bool>|
     -> Result<bool> {
        if !valid_attribute_name(&name) {
            return Err(dom_err(
                &ctx,
                "InvalidCharacterError",
                &format!("'{name}' is not a valid attribute name."),
            ));
        }
        let mut again = false;
        let changed = sh.with_doc_mut(|d| -> Result<Option<NodeId>> {
            let id = node(&ctx, d, raw)?;
            let name = attr_name(d, id, &name);
            vet_attribute(d, id, &name, &value, cssom.0 == Some(true));
            let el = d.element(id);
            if el.and_then(|e| e.attr(&name)) == Some(value.as_str()) {
                // (Images and frames load again when their source is set again.)
                again = name == "src"
                    && el.is_some_and(|e| e.is("img") || e.is_frame())
                    && d.is_connected(id);
                return Ok(again.then_some(id));
            }
            d.set_attribute(id, &name, value);
            Ok(detached_image_source(d, id, &name).then_some(id))
        })?;
        if again && let Some(id) = changed {
            sh.host.borrow_mut().source_repeated(id);
            return Ok(false);
        }
        if let Some(id) = changed {
            sh.host.borrow_mut().detached_image_changed(id);
        }
        Ok(changed.is_some())
    });
    def!("removeAttr", |sh,
                        ctx: Ctx<'js>,
                        raw: u32,
                        name: String|
     -> Result<bool> {
        let changed = sh.with_doc_mut(|d| -> Result<Option<NodeId>> {
            let id = node(&ctx, d, raw)?;
            let name = attr_name(d, id, &name);
            Ok(
                (d.remove_attribute(id, &name) && detached_image_source(d, id, &name))
                    .then_some(id),
            )
        })?;
        if let Some(id) = changed {
            sh.host.borrow_mut().detached_image_changed(id);
        }
        Ok(changed.is_some())
    });

    // Whether the script element runs in the order of insertion, unless it has
    // `async`; `set`: from now on.
    def!("scriptInOrder", |sh,
                           ctx: Ctx<'js>,
                           raw: u32,
                           set: bool|
     -> Result<bool> {
        sh.with_doc_mut(|d| {
            let id = node(&ctx, d, raw)?;
            if set {
                d.order_script(id);
            }
            Ok(d.script_in_order(id))
        })
    });
    def!("checkAttrName", |_sh,
                           ctx: Ctx<'js>,
                           name: String|
     -> Result<()> {
        if valid_attribute_name(&name) {
            return Ok(());
        }
        Err(dom_err(
            &ctx,
            "InvalidCharacterError",
            &format!("'{name}' is not a valid attribute name."),
        ))
    });

    // --- queries -------------------------------------------------------------------
    doc_fn!("byIdIn", |ctx, d, scope, value: String| {
        opt((!value.is_empty())
            .then(|| {
                let mut found = None;
                d.find_elements(scope, &[ElementKey::Id(&value)], |id, e| {
                    if e.id() == Some(value.as_str()) && !d.unseen(id) {
                        found = Some(id);
                    }
                    found.is_none()
                });
                found
            })
            .flatten())
    });
    doc_fn!("byTag", |ctx, d, scope, name: String| {
        // (Names with capitals are rare, so are trees that keep them.)
        let lower = name.to_ascii_lowercase();
        let html = lower == name || !d.in_xml_tree(scope);
        let key = [ElementKey::Tag(&lower)];
        // (Of `svg:rect` it is the other half that is the tag.)
        let keys: &[_] = if name == "*" || name.contains(':') {
            &[]
        } else {
            &key
        };
        let mut found = Vec::new();
        d.find_elements(scope, keys, |n, e| {
            let name = if html && e.namespace == Namespace::Html {
                &lower
            } else {
                &name
            };
            let is = name == "*"
                || if name.contains(':') {
                    d.qualified_name(n) == *name
                } else {
                    e.name == *name && d.prefix(n).is_none()
                };
            if is && !d.unseen(n) {
                found.push(n);
            }
            true
        });
        ids(found)
    });
    // `document.head`, or `document.body`: the child of the root element.
    doc_fn!("docPart", |ctx, d, scope, head: bool| {
        let root = d.children(scope).find(|&n| d.node(n).is_element());
        opt(root.and_then(|root| {
            d.children(root).filter(|&n| !d.unseen(n)).find(|&n| {
                d.element(n).is_some_and(|e| {
                    if head {
                        e.is("head")
                    } else {
                        e.is("body") || e.is("frameset")
                    }
                })
            })
        }))
    });
    // `uri` null: any namespace.
    doc_fn!("byTagNS", |ctx,
                        d,
                        scope,
                        uri: Option<String>,
                        name: String| ids(d
        .descendants(scope)
        .filter(|&n| !d.unseen(n))
        .filter(|&n| d.element(n).is_some_and(|e| {
            (name == "*" || e.name == name)
                && uri
                    .as_deref()
                    .is_none_or(|u| u == d.namespace_uri(e.namespace))
        }))));
    doc_fn!("byClass", |ctx, d, scope, names: String| {
        let wanted: Vec<&str> = names.split_ascii_whitespace().collect();
        let quirks = d.quirks_mode == lumen_common::dom::QuirksMode::Quirks;
        if wanted.is_empty() {
            Vec::new()
        } else {
            let mut found = Vec::new();
            d.find_elements(scope, &[ElementKey::Class(wanted[0])], |n, e| {
                let has = |w: &&str| match quirks {
                    true => e.classes().any(|c| c.eq_ignore_ascii_case(w)),
                    false => e.has_class(w),
                };
                if wanted.iter().all(has) && !d.unseen(n) {
                    found.push(n);
                }
                true
            });
            ids(found)
        }
    });
    def!("select", |sh,
                    ctx: Ctx<'js>,
                    raw: u32,
                    sel: String,
                    first: bool|
     -> Result<Vec<u32>> {
        // Form pseudo-classes (`:checked`, `:invalid` …) see this task's
        // mutations.
        sh.host.borrow_mut().form_sync();
        let r = sh.with_doc(|d| -> Result<lumen_common::Result<Vec<NodeId>>> {
            let scope = node(&ctx, d, raw)?;
            let mut found = sh.services.style.select(d, scope, &sel, first);
            if let Ok(found) = &mut found {
                found.retain(|&n| !d.unseen(n));
            }
            Ok(found)
        })?;
        match r {
            Ok(v) => Ok(ids(v)),
            Err(Error::Syntax(_)) => Err(dom_err(
                &ctx,
                "SyntaxError",
                &if sel.is_empty() {
                    "The provided selector is empty.".to_owned()
                } else {
                    format!("'{sel}' is not a valid selector.")
                },
            )),
            Err(e) => Err(dom_err(&ctx, "NotSupportedError", &e.to_string())),
        }
    });
    def!("matches", |sh,
                     ctx: Ctx<'js>,
                     raw: u32,
                     sel: String|
     -> Result<bool> {
        sh.host.borrow_mut().form_sync();
        let r = sh.with_doc(|d| -> Result<lumen_common::Result<bool>> {
            let id = node(&ctx, d, raw)?;
            Ok(if d.node(id).is_element() {
                sh.services.style.matches(d, id, &sel)
            } else {
                Ok(false)
            })
        })?;
        r.map_err(|e| selector_error(&ctx, &sel, &e))
    });
    def!("closest", |sh,
                     ctx: Ctx<'js>,
                     raw: u32,
                     sel: String|
     -> Result<Option<u32>> {
        sh.host.borrow_mut().form_sync();
        let r = sh.with_doc(|d| -> Result<lumen_common::Result<Option<u32>>> {
            let id = node(&ctx, d, raw)?;
            for id in std::iter::once(id).chain(tree_ancestors(d, id)) {
                if d.node(id).is_element() {
                    match sh.services.style.matches(d, id, &sel) {
                        Ok(true) => return Ok(Ok(Some(id.index() as u32))),
                        Ok(false) => {}
                        Err(e) => return Ok(Err(e)),
                    }
                }
            }
            Ok(Ok(None))
        })?;
        r.map_err(|e| selector_error(&ctx, &sel, &e))
    });
    def!("body", |sh| sh
        .with_doc(|d| opt(d.body().filter(|&b| !d.unseen(b)))));
    def!("focused", |sh| sh.with_doc(|d| opt(d.focused())));
    // `:focus-visible` for script focus (Selectors 4 heuristic, as Chrome):
    // a ring when the previously focused element has one, or when nothing
    // has focus and the last focusing input was not a pointer press (a
    // consent dialog focusing its button at load).
    def!("focusRing", |sh| sh.with_doc(|d| match d.focused() {
        Some(p) => d.element_state(p).contains(ElementState::FOCUS_VISIBLE),
        None => !d.pointer_focus,
    }));
    def!("setFocus", |sh,
                      ctx: Ctx<'js>,
                      raw: Option<u32>,
                      ring: bool|
     -> Result<()> {
        sh.with_doc_mut(|d| {
            d.set_focus(raw.map(|r| node(&ctx, d, r)).transpose()?);
            if ring && let Some(t) = d.focused() {
                d.set_element_state(t, ElementState::FOCUS_VISIBLE, true);
            }
            Ok(())
        })
    });

    // --- HTML parse / serialize ------------------------------------------------------
    def!("innerHTML", |sh,
                       ctx: Ctx<'js>,
                       raw: u32|
     -> Result<String> {
        sh.with_doc(|d| Ok(markup(&sh, d, node(&ctx, d, raw)?, false)))
    });
    def!("outerHTML", |sh,
                       ctx: Ctx<'js>,
                       raw: u32|
     -> Result<String> {
        sh.with_doc(|d| Ok(markup(&sh, d, node(&ctx, d, raw)?, true)))
    });
    def!("getHTML", |sh,
                     ctx: Ctx<'js>,
                     raw: u32,
                     serializable: bool,
                     roots: Vec<u32>|
     -> Result<String> {
        sh.with_doc(|d| {
            let id = node(&ctx, d, raw)?;
            let roots = roots
                .into_iter()
                .map(|r| node(&ctx, d, r))
                .collect::<Result<Vec<NodeId>>>()?;
            Ok(sh
                .services
                .html
                .serialize_with_shadows(d, id, serializable, &roots))
        })
    });
    def!("setInnerHTML", |sh,
                          ctx: Ctx<'js>,
                          raw: u32,
                          markup: String,
                          shadows: Opt<bool>|
     -> Result<()> {
        let id = sh.with_doc(|d| node(&ctx, d, raw))?;
        let html = sh.services.html.clone();
        let nodes = sh.with_doc_mut(|d| {
            if is_plain_text(d, id, &markup) {
                // (What the parser would make of it.)
                let text = (!markup.is_empty()).then(|| d.create_text(&markup));
                return Some(text.into_iter().collect());
            }
            if d.in_xml_tree(id) {
                let named = |name: &str| xml_parse::named_entity(&*html, name);
                return xml_parse::parse_fragment(d, id, &markup, &named);
            }
            // A shadow root parses in the context of its host, a template's
            // content in that of the template.
            let context = d.shadow_host(id).or(d.template_host(id)).unwrap_or(id);
            // (`setHTMLUnsafe`: with the shadow roots it declares.)
            Some(if shadows.0 == Some(true) {
                html.parse_fragment_with_shadows(d, context, &markup)
            } else {
                html.parse_fragment(d, context, &markup)
            })
        });
        let Some(nodes) = nodes else {
            return Err(dom_err(
                &ctx,
                "SyntaxError",
                "Failed to set the 'innerHTML' property on 'Element': The provided markup is invalid XML, and therefore cannot be inserted into an XML document.",
            ));
        };
        clear_children(&sh, id);
        sh.with_doc_mut(|d| {
            for &c in &nodes {
                d.append_child(id, c);
            }
        });
        report_sources(&sh, id, &nodes);
        Ok(())
    });
    def!("insertHTML", |sh,
                        ctx: Ctx<'js>,
                        raw: u32,
                        pos: String,
                        markup: String|
     -> Result<Vec<u32>> {
        let html = sh.services.html.clone();
        sh.with_doc_mut(|d| {
            let id = node(&ctx, d, raw)?;
            let parent = d.node(id).parent();
            let (context, at, before) = match pos.as_str() {
                "beforebegin" => (parent, parent, Some(id)),
                "afterbegin" => (Some(id), Some(id), d.node(id).first_child()),
                "beforeend" => (Some(id), Some(id), d.first_unseen_child(id)),
                "afterend" => (parent, parent, d.node(id).next_sibling()),
                _ => return Err(dom_err(&ctx, "SyntaxError", &format!("The value provided ('{pos}') is not one of 'beforeBegin', 'afterBegin', 'beforeEnd', or 'afterEnd'."))),
            };
            let (Some(context), Some(at)) = (context, at) else { return Ok(Vec::new()) };
            if at == NodeId::ROOT {
                return Err(dom_err(&ctx, "NoModificationAllowedError", "The element has no parent."));
            }
            // (What goes beside `<head>` and `<body>` is parsed as in a body.)
            let context = if d.element(context).is_some_and(|e| e.is("html")) {
                d.create_node(NodeData::Element(ElementData::new("body", Vec::new())))
            } else {
                context
            };
            let nodes = html.parse_fragment(d, context, &markup);
            for &c in &nodes {
                match before {
                    Some(r) => d.insert_before(at, c, r),
                    None => d.append_child(at, c),
                }
            }
            Ok(ids(nodes))
        })
    });
    def!("setOuterHTML", |sh,
                          ctx: Ctx<'js>,
                          raw: u32,
                          markup: String|
     -> Result<()> {
        let html = sh.services.html.clone();
        let id = sh.with_doc(|d| node(&ctx, d, raw))?;
        crate::leave::removing(&sh, &[id]);
        sh.with_doc_mut(|d| {
            let id = node(&ctx, d, raw)?;
            let Some(parent) = d.node(id).parent() else {
                return Ok(());
            };
            let nodes = html.parse_fragment(d, parent, &markup);
            for c in nodes {
                d.insert_before(parent, c, id);
            }
            d.detach(id);
            Ok(())
        })
    });

    // --- layout / style -----------------------------------------------------------------
    def!("rects", |sh, ctx: Ctx<'js>, raw: u32| -> Result<Vec<f64>> {
        let id = sh.with_doc(|d| node(&ctx, d, raw))?;
        let rects = sh.host.borrow_mut().layout_rects(id);
        Ok(rects
            .into_iter()
            .flat_map(|r| [r.x as f64, r.y as f64, r.width as f64, r.height as f64])
            .collect())
    });
    // Whether only scripts see the boxes of a node.
    def!("concealed", |sh, ctx: Ctx<'js>, raw: u32| -> Result<bool> {
        let id = sh.with_doc(|d| node(&ctx, d, raw))?;
        Ok(sh.host.borrow_mut().concealed(id))
    });
    // `rects` of UTF-16 units `from..to` of a text node.
    def!("textRects", |sh,
                       ctx: Ctx<'js>,
                       raw: u32,
                       from: usize,
                       to: usize|
     -> Result<Vec<f64>> {
        let (id, bytes) = sh.with_doc(|d| -> Result<_> {
            let id = node(&ctx, d, raw)?;
            let text = d.text(id).unwrap_or("");
            let byte = |units: usize| {
                let mut seen = 0;
                text.char_indices()
                    .find(|(_, c)| {
                        let found = seen >= units;
                        seen += c.len_utf16();
                        found
                    })
                    .map_or(text.len(), |(i, _)| i)
            };
            Ok((id, byte(from)..byte(to)))
        })?;
        let rects = sh.host.borrow_mut().text_rects(id, bytes);
        Ok(rects
            .into_iter()
            .flat_map(|r| [r.x as f64, r.y as f64, r.width as f64, r.height as f64])
            .collect())
    });
    // The caret position under a client point: `[text node, UTF-16 offset]`.
    def!("caretAt", |sh, x: f64, y: f64| -> Nullable<Vec<u32>> {
        let scroll = sh.host.borrow().viewport().scroll;
        let point = Point::new(x as f32 + scroll.x, y as f32 + scroll.y);
        let at = sh.host.borrow_mut().caret_at(point);
        Nullable(at.map(|(n, offset)| vec![n.index() as u32, offset]))
    });
    // `elementFromPoint` (client px): the hit node's element, retargeted out
    // of shadow trees to their hosts.
    def!("hitTest", |sh, x: f64, y: f64| -> Nullable<u32> {
        let scroll = sh.host.borrow().viewport().scroll;
        let point = Point::new(x as f32 + scroll.x, y as f32 + scroll.y);
        let hit = sh.host.borrow_mut().hit_test(point);
        // The deepest element (shadow-tree internals included): callers
        // retarget it to the document or shadow root asking.
        sh.with_doc(|d| {
            opt(hit.and_then(|n| {
                std::iter::once(n)
                    .chain(d.ancestors(n))
                    .find(|&a| d.node(a).is_element())
            }))
        })
    });
    def!("docSize", |sh| {
        let size = sh.host.borrow_mut().document_size();
        vec![size.width as f64, size.height as f64]
    });
    def!("viewport", |sh| {
        sh.host.borrow_mut().settle_viewport();
        let v = sh.host.borrow().viewport();
        vec![
            v.size.width as f64,
            v.size.height as f64,
            v.scroll.x as f64,
            v.scroll.y as f64,
            v.device_pixel_ratio as f64,
            if sh.visible.get() { 1.0 } else { 0.0 },
            if v.focused { 1.0 } else { 0.0 },
        ]
    });
    // The browser's window in CSS px: `[x, y, width, height, small]`; no width:
    // not known.
    def!("windowPlace", |sh| {
        let host = sh.host.borrow();
        let (place, dpr) = (host.window_place(), host.viewport().device_pixel_ratio);
        let css = |v: i32| f64::from((v as f32 / dpr.max(0.1)).round());
        vec![
            css(place.x),
            css(place.y),
            css(place.width),
            css(place.height),
            f64::from(u8::from(place.popup)),
        ]
    });
    // Move and size it, if it is a small one.
    def!("placeWindow", |sh,
                         x: f64,
                         y: f64,
                         width: f64,
                         height: f64| {
        let (now, dpr) = {
            let host = sh.host.borrow();
            (host.window_place(), host.viewport().device_pixel_ratio)
        };
        let px = |v: f64| (v * f64::from(dpr)).round() as i32;
        if now.popup {
            sh.host.borrow_mut().place_window(WindowPlace {
                x: px(x),
                y: px(y),
                width: px(width),
                height: px(height),
                ..now
            });
        }
    });
    // `screen`: the monitor and its work area in CSS px (the viewport
    // without monitor information) — `[width, height, availLeft, availTop,
    // availWidth, availHeight]`.
    def!("screen", |sh| {
        let v = sh.host.borrow().viewport();
        let dpr = f64::from(v.device_pixel_ratio).max(0.1);
        match screen_metrics() {
            Some(m) => m.map(|x| (x / dpr).round()).to_vec(),
            None => {
                let (w, h) = (v.size.width as f64, v.size.height as f64);
                vec![w, h, 0.0, 0.0, w, h]
            }
        }
    });
    // How many monitors there are (`screen.isExtended`).
    def!("screens", |sh| {
        let _ = &sh;
        monitors()
    });
    // The tab gave up this document while hidden and loaded it again.
    def!("wasDiscarded", |sh| sh
        .host
        .borrow()
        .session_entry()
        .discarded);
    // Whether the document has its cookies where it is
    // (`document.hasStorageAccess()`).
    def!("storageAccess", |sh| {
        let client = sh.client();
        sh.origin().is_tuple()
            && !(sh.services.prefs.get().block_third_party_cookies
                && lumen_common::site::is_third_party(&client.url, &client.top_level))
    });
    // `currentSrc` of an `<img>` ("": it has no source).
    def!("imgSource", |sh,
                       ctx: Ctx<'js>,
                       raw: u32|
     -> Result<String> {
        let id = sh.with_doc(|d| node(&ctx, d, raw))?;
        Ok(sh.host.borrow_mut().image_source(id).unwrap_or_default())
    });
    // `[naturalWidth, naturalHeight, state]` of an `<img>` (state: 0 no
    // source, 1 loading, 2 loaded, 3 broken).
    def!("imgState", |sh,
                      ctx: Ctx<'js>,
                      raw: u32|
     -> Result<Vec<f64>> {
        let id = sh.with_doc(|d| node(&ctx, d, raw))?;
        let (w, h, state) = sh.host.borrow_mut().image_state(id);
        let code = match state {
            lumen_common::script::ImageState::Empty => 0.0,
            lumen_common::script::ImageState::Loading => 1.0,
            lumen_common::script::ImageState::Loaded => 2.0,
            lumen_common::script::ImageState::Broken => 3.0,
        };
        Ok(vec![f64::from(w), f64::from(h), code])
    });
    def!("cs", |sh,
                ctx: Ctx<'js>,
                raw: u32,
                ps: Option<String>,
                prop: String|
     -> Result<String> {
        let id = sh.with_doc(|d| node(&ctx, d, raw))?;
        if !sh.with_doc(|d| d.node(id).is_element()) {
            return Ok(String::new());
        }
        let Some((id, ps)) = pseudo_target(&sh, id, ps) else {
            return Ok(String::new());
        };
        if prop.starts_with("--") {
            return Ok(sh
                .host
                .borrow_mut()
                .custom_property(id, &prop)
                .unwrap_or_default());
        }
        let pseudo = pseudo(ps.as_deref());
        let style = sh.host.borrow_mut().computed_style(id, pseudo);
        let Some(style) = style else {
            return Ok(String::new());
        };
        let prop = prop.to_ascii_lowercase();
        let zoom = sh.host.borrow_mut().zoom(id, pseudo);
        let rect = if matches!(
            css::canonical(&prop),
            "width"
                | "height"
                | "inline-size"
                | "block-size"
                | "transform"
                | "transform-origin"
                | "perspective-origin"
        ) {
            match pseudo {
                Some(which) => sh.host.borrow_mut().pseudo_rect(id, which),
                // Layout geometry: a scaled box keeps its used size.
                None => {
                    let mut host = sh.host.borrow_mut();
                    // Shapes inside an SVG image have a matrix, no box.
                    host.layout_box(id).or_else(|| {
                        let shape = prop == "transform" && host.svg_transform(id).is_some();
                        shape.then(lumen_common::geom::Rect::default)
                    })
                }
            }
        } else {
            None
        };
        let rect = rect.map(|r| over(r, zoom));
        // (Inline boxes keep their specified margins, as in Chrome.)
        let edges = if pseudo.is_none()
            && style.display != lumen_common::style::Display::Inline
            && (prop.starts_with("margin")
                || prop.starts_with("padding")
                || matches!(&*prop, "width" | "height" | "inline-size" | "block-size"))
        {
            sh.host.borrow_mut().layout_edges(id)
        } else {
            None
        };
        let edges = edges.map(|(m, p)| (m.map(|v| v / zoom), p.map(|v| v / zoom)));
        let tracks = match prop.as_str() {
            "grid-template-columns" | "grid-template-rows" if pseudo.is_none() => {
                sh.host.borrow_mut().grid_tracks(id)
            }
            _ => None,
        };
        // Positioned boxes: used insets.
        let insets = if pseudo.is_none()
            && style.position != lumen_common::style::Position::Static
            && (matches!(prop.as_str(), "top" | "right" | "bottom" | "left")
                || prop.starts_with("inset"))
        {
            sh.host.borrow_mut().layout_insets(id)
        } else {
            None
        };
        let insets = insets.map(|i| i.map(|v| v.map(|v| v / zoom)));
        let replaced = rect.is_some() && pseudo.is_none() && sh.with_doc(|d| d.is_replaced(id));
        let value = match tracks {
            Some(t) if prop == "grid-template-columns" => {
                css::with_line_names(&t.columns, &style, true)
            }
            Some(t) => css::with_line_names(&t.rows, &style, false),
            None => edges
                .and_then(|(m, p)| css::used_edge(&style, &prop, m, p))
                .or_else(|| insets.and_then(|i| css::used_inset(&style, &prop, i)))
                .or_else(|| css::value_of(&style, &prop, rect, edges.map(|(_, p)| p), replaced))
                .unwrap_or_default(),
        };
        // (`none` is for generated boxes.)
        if value == "none" && prop == "content" && pseudo.is_none() {
            return Ok("normal".into());
        }
        let item = || flex_or_grid_item(&sh, id);
        Ok(if value == "auto" && prop.starts_with("min-") {
            css::resolve_auto_min(&prop, value, item())
        } else {
            value
        })
    });
    // The computed (not the used) value of a property.
    def!("csComputed", |sh,
                        ctx: Ctx<'js>,
                        raw: u32,
                        prop: String|
     -> Result<String> {
        let id = sh.with_doc(|d| node(&ctx, d, raw))?;
        let mut host = sh.host.borrow_mut();
        if prop.starts_with("--") {
            return Ok(host.custom_property(id, &prop).unwrap_or_default());
        }
        let style = host.computed_style(id, None);
        Ok(style
            .and_then(|s| css::value(&s, &prop, None))
            .unwrap_or_default())
    });
    def!("csAll", |sh,
                   ctx: Ctx<'js>,
                   raw: u32,
                   ps: Option<String>|
     -> Result<Vec<Vec<String>>> {
        let id = sh.with_doc(|d| node(&ctx, d, raw))?;
        let Some((id, ps)) = pseudo_target(&sh, id, ps) else {
            return Ok(Vec::new());
        };
        let pseudo = pseudo(ps.as_deref());
        let style = if sh.with_doc(|d| d.node(id).is_element()) {
            sh.host.borrow_mut().computed_style(id, pseudo)
        } else {
            None
        };
        let Some(style) = style else {
            return Ok(Vec::new());
        };
        let rect = match pseudo {
            Some(which) => sh.host.borrow_mut().pseudo_rect(id, which),
            None => sh.host.borrow_mut().layout_box(id),
        };
        let zoom = sh.host.borrow_mut().zoom(id, pseudo);
        let rect = rect.map(|r| over(r, zoom));
        let item = flex_or_grid_item(&sh, id);
        let edges = match pseudo {
            None if style.display != lumen_common::style::Display::Inline => {
                sh.host.borrow_mut().layout_edges(id)
            }
            _ => None,
        };
        let edges = edges.map(|(m, p)| (m.map(|v| v / zoom), p.map(|v| v / zoom)));
        let tracks = match pseudo {
            None => sh.host.borrow_mut().grid_tracks(id),
            _ => None,
        };
        let insets = match pseudo {
            None if style.position != lumen_common::style::Position::Static => {
                sh.host.borrow_mut().layout_insets(id)
            }
            _ => None,
        };
        let insets = insets.map(|i| i.map(|v| v.map(|v| v / zoom)));
        let replaced = rect.is_some() && pseudo.is_none() && sh.with_doc(|d| d.is_replaced(id));
        Ok(css::COMPUTED
            .iter()
            .map(|(p, _)| {
                let value = match (&tracks, *p) {
                    (Some(t), "grid-template-columns") => {
                        css::with_line_names(&t.columns, &style, true)
                    }
                    (Some(t), "grid-template-rows") => css::with_line_names(&t.rows, &style, false),
                    _ => edges
                        .and_then(|(m, pad)| css::used_edge(&style, p, m, pad))
                        .or_else(|| insets.and_then(|i| css::used_inset(&style, p, i)))
                        .or_else(|| {
                            css::value_of(&style, p, rect, edges.map(|(_, pad)| pad), replaced)
                        })
                        .unwrap_or_default(),
                };
                vec![
                    (*p).to_owned(),
                    css::resolve_auto_min(p, value, item),
                    String::new(),
                ]
            })
            .collect())
    });
    // The `Selection` changed by script: anchor/focus ids and offsets
    // (`anchor` < 0: no selection) for the page to paint.
    def!("setSelection", |sh,
                          anchor: i32,
                          ao: u32,
                          focus: i32,
                          fo: u32| {
        let selection = (anchor >= 0 && focus >= 0).then(|| {
            (
                NodeId::from_index(anchor as usize),
                ao,
                NodeId::from_index(focus as usize),
                fo,
            )
        });
        sh.host.borrow_mut().set_document_selection(selection);
    });
    // The console's text for what the page must not see, else null.
    def!("mutedText", |_sh, e: Value<'js>, thrown: bool| Nullable(
        crate::muted::text(&e, thrown)
    ));
    def!("errorInfo", |_sh, e: Value<'js>| crate::muted::info(&e));
    def!("selectionText", |sh| sh
        .host
        .borrow_mut()
        .document_selection_text());
    // `Selection.modify`: [anchor id, offset, focus id, offset] or `null`.
    def!(
        "modifySelection",
        |sh, extend: bool, forward: bool, granularity: String| {
            sh.host
                .borrow_mut()
                .modify_selection(extend, forward, &granularity)
                .map(|(a, ao, f, fo)| vec![a.index() as u32, ao, f.index() as u32, fo])
        }
    );
    def!("matchMedia", |sh, query: String| {
        let media = media_context(&sh);
        sh.services
            .style
            .media_matches(&query, &media)
            .unwrap_or(false)
    });
    // `CSS.supports`; `undefined` when the style engine cannot tell.
    def!("cssSupports", |sh, condition: String| sh
        .services
        .style
        .supports(&condition));
    // Script `FontFace`s: the source URLs of descriptor block `body`, and
    // registering loaded font data for the document.
    def!("fontFaceUrls", |sh, body: String| -> Vec<String> {
        let base = sh.with_doc(|d| d.url.clone());
        font_face_urls(&sh.services, &body, &base)
    });
    def!("addFontFace", |sh,
                         body: String,
                         data: Value<'js>|
     -> bool {
        let base = sh.with_doc(|d| d.url.clone());
        let Some(face) = sh.services.style.parse_font_face(&body, &base) else {
            return false;
        };
        let Some(bytes) = js_bytes(data) else {
            return false;
        };
        sh.host.borrow_mut().add_font_face(face, bytes)
    });
    // The indices in `cssFontFaces` of the faces `text` uses with the CSS
    // `families`; `load` starts loading them.
    def!("matchFontFaces", |sh,
                            families: String,
                            weight: u16,
                            style: String,
                            text: String,
                            load: bool|
     -> Vec<usize> {
        let names = families.split(',').map(|name| {
            let name = name.trim().trim_matches(['"', '\'']);
            name.to_lowercase()
        });
        let style = match style.as_str() {
            "italic" => lumen_common::style::FontStyle::Italic,
            "oblique" => lumen_common::style::FontStyle::Oblique,
            _ => lumen_common::style::FontStyle::Normal,
        };
        let weight = lumen_common::style::FontWeight(weight);
        let names: Vec<String> = names.collect();
        let mut host = sh.host.borrow_mut();
        host.match_font_faces(&names, weight, style, &text, load)
    });
    // `[family, style, weight, unicodeRange, status]` of the `@font-face`
    // rules.
    def!("cssFontFaces", |sh| -> Vec<Vec<String>> {
        sh.host
            .borrow_mut()
            .css_font_faces()
            .into_iter()
            .map(|(f, status)| {
                use lumen_common::style::FontStatus;
                let weight = match f.weight {
                    None => "normal".to_owned(),
                    Some((a, b)) if a == b => a.0.to_string(),
                    Some((a, b)) => format!("{} {}", a.0, b.0),
                };
                let range = f
                    .unicode_range
                    .iter()
                    .map(|&(lo, hi)| {
                        if lo == hi {
                            format!("U+{lo:X}")
                        } else {
                            format!("U+{lo:X}-{hi:X}")
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                let style = match f.style {
                    lumen_common::style::FontStyle::Normal => "normal",
                    lumen_common::style::FontStyle::Italic => "italic",
                    lumen_common::style::FontStyle::Oblique => "oblique",
                };
                let range = if range.is_empty() {
                    "U+0-10FFFF".to_owned()
                } else {
                    range
                };
                vec![
                    f.family.to_string(),
                    style.to_owned(),
                    weight,
                    range,
                    match status {
                        FontStatus::Unloaded => "unloaded",
                        FontStatus::Loading => "loading",
                        FontStatus::Loaded => "loaded",
                        FontStatus::Failed => "error",
                    }
                    .to_owned(),
                ]
            })
            .collect()
    });
    def!("isProperty", |_sh, name: String| {
        crate::inline_style::is_property(&name)
    });
    def!("cssWhole", |_sh, value: String, custom: bool| {
        Nullable(crate::inline_style::whole(&value, custom))
    });
    def!("properties", |_sh| crate::inline_style::properties());
    def!("cssRules", |_sh, text: String| {
        crate::inline_style::rule_texts(&text)
    });
    // One property of the element's `style` attribute.
    def!("styleGet", |sh,
                      ctx: Ctx<'js>,
                      raw: u32,
                      name: String|
     -> Result<String> {
        sh.with_doc(|d| {
            let id = node(&ctx, d, raw)?;
            let quirks = d.quirks_mode == lumen_common::dom::QuirksMode::Quirks;
            let Some(text) = d.element(id).and_then(|e| e.inline_style()) else {
                return Ok(String::new());
            };
            let mut styles = sh.inline_styles.borrow_mut();
            Ok(styles.get(&*sh.services.style, quirks, text, &name))
        })
    });
    // The `style` attribute after `setProperty()` (`null`: as it is).
    def!("styleSet", |sh,
                      ctx: Ctx<'js>,
                      raw: u32,
                      name: String,
                      value: String,
                      important: bool|
     -> Result<Nullable<String>> {
        sh.with_doc(|d| {
            let id = node(&ctx, d, raw)?;
            let quirks = d.quirks_mode == lumen_common::dom::QuirksMode::Quirks;
            let text = d
                .element(id)
                .and_then(|e| e.inline_style())
                .unwrap_or_default();
            let mut styles = sh.inline_styles.borrow_mut();
            let set = (&*name, &*value, important);
            Ok(Nullable(styles.set(&*sh.services.style, quirks, text, set)))
        })
    });
    // CSSOM declaration blocks (`el.style`, rule styles) in the engine's
    // model, as flat `[name, value, important ('' | '1'), …]` triples.
    def!("cssParse", |sh,
                      text: String,
                      descriptors: bool|
     -> Vec<String> {
        let quirks = sh.with_doc(|d| d.quirks_mode == lumen_common::dom::QuirksMode::Quirks);
        sh.services
            .style
            .cssom_parse(&text, quirks, descriptors)
            .into_iter()
            .flat_map(|d| {
                [
                    d.name,
                    d.value,
                    if d.important { "1" } else { "" }.to_owned(),
                ]
            })
            .collect()
    });
    // `setProperty(name, value)`: the `[name, value, …]` pairs it sets,
    // `null` when the value is invalid.
    def!("cssExpand", |sh,
                       name: String,
                       value: String,
                       descriptors: bool|
     -> Nullable<Vec<String>> {
        let quirks = sh.with_doc(|d| d.quirks_mode == lumen_common::dom::QuirksMode::Quirks);
        Nullable(
            sh.services
                .style
                .cssom_expand(&name, &value, quirks, descriptors)
                .map(|v| v.into_iter().flat_map(|(n, v)| [n, v]).collect()),
        )
    });
    def!("cssText", |sh, flat: Vec<String>| -> String {
        sh.services.style.cssom_serialize(&css_decls(flat))
    });
    // `getPropertyValue(name)` → `[value, important ('' | '1')]`.
    def!("cssValue", |sh,
                      flat: Vec<String>,
                      name: String|
     -> Vec<String> {
        let (v, imp) = sh.services.style.cssom_value(&css_decls(flat), &name);
        vec![v, if imp { "1" } else { "" }.to_owned()]
    });
    // The product of the zooms from the root to an element; 1 without a box.
    def!("zoom", |sh, ctx: Ctx<'js>, raw: u32| -> Result<f64> {
        let id = sh.with_doc(|d| node(&ctx, d, raw))?;
        let mut host = sh.host.borrow_mut();
        // (Brings the styles up to date.)
        host.computed_style(id, None);
        // (As written: 1.1 is no f32.)
        Ok(host.zoom(id, None).to_string().parse().unwrap_or(1.0))
    });
    def!("scrollTo", |sh, x: f64, y: f64| {
        sh.host
            .borrow_mut()
            .emit(EngineEvent::ScrollTo(Point::new(x as f32, y as f32)));
    });
    // `[scrollLeft, scrollTop, scrollWidth, scrollHeight, clientWidth,
    // clientHeight]` of an inner scroll container (empty for non-containers)
    // in its own px, the offsets whole as shown.
    def!("scrollInfo", |sh,
                        ctx: Ctx<'js>,
                        raw: u32|
     -> Result<Vec<f64>> {
        let id = sh.with_doc(|d| node(&ctx, d, raw))?;
        let mut host = sh.host.borrow_mut();
        let info = host.element_scroll(id);
        let zoom = f64::from(host.zoom(id, None));
        // (Script rounds the others.)
        let offset = |v: f32| match zoom {
            1.0 => f64::from(v),
            zoom => f64::from(v).round() / zoom,
        };
        let size = |v: f32| f64::from(v) / zoom;
        Ok(match info {
            Some(e) => vec![
                offset(e.offset.x),
                offset(e.offset.y),
                size(e.scroll.width),
                size(e.scroll.height),
                size(e.client.width),
                size(e.client.height),
                zoom,
            ],
            None => Vec::new(),
        })
    });
    // `offsetParent` (-1: none), `offsetLeft`, `offsetTop`, `offsetWidth`,
    // `offsetHeight`; empty when not rendered.
    def!("offsets", |sh,
                     ctx: Ctx<'js>,
                     raw: u32|
     -> Result<Vec<f64>> {
        let id = sh.with_doc(|d| node(&ctx, d, raw))?;
        let found = crate::offsets::offsets(&sh, id);
        Ok(found.map_or(Vec::new(), |o| {
            let r = o.rect;
            let px = |v: f32| f64::from(v).round();
            let parent = o.parent.map_or(-1.0, |p| p.index() as f64);
            vec![parent, px(r.x), px(r.y), px(r.width), px(r.height)]
        }))
    });
    // `Element.animate()`: animation `id` of `raw` with keyframes `[offset,
    // declarations, easing, adds]` (null: as before) and its numbers
    // `[duration, delay, iterations, iteration start, current time, rate]`
    // (seconds).
    def!("animate", |sh,
                     ctx: Ctx<'js>,
                     raw: u32,
                     id: u32,
                     frames: Option<Vec<rquickjs::Array<'js>>>,
                     numbers: Vec<f64>,
                     words: Vec<String>|
     -> Result<()> {
        use lumen_common::style as css;
        let node = sh.with_doc(|d| node(&ctx, d, raw))?;
        let easing = |s: &str| css::TimingFunction::from_css(s).unwrap_or_default();
        let frames = frames.map(|frames| {
            let frame = |f: rquickjs::Array<'js>| -> Result<css::ScriptKeyframe> {
                Ok(css::ScriptKeyframe {
                    offset: f.get::<f64>(0)? as f32,
                    css: f.get(1)?,
                    easing: easing(&f.get::<String>(2)?),
                    add: f.get(3)?,
                })
            };
            frames.into_iter().map(frame).collect::<Result<Vec<_>>>()
        });
        let number = |i: usize| numbers.get(i).map_or(0.0, |v| *v as f32);
        let word = |i: usize| words.get(i).map_or("", |w| w.as_str());
        let animation = css::ScriptAnimation {
            id,
            node,
            pseudo: animated_pseudo(words.get(4).map(String::as_str)),
            frames: frames.transpose()?,
            run: css::AnimationRun {
                name: "".into(),
                duration: number(0),
                delay: number(1),
                iterations: number(2),
                direction: css::AnimationDirection::from_css(word(0)).unwrap_or_default(),
                fill: css::AnimationFillMode::from_css(word(1)).unwrap_or_default(),
                timing: easing(word(2)),
                paused: word(3) == "paused",
                drive: None,
            },
            iteration_start: number(3),
            time: number(4),
            rate: number(5),
        };
        sh.host.borrow_mut().set_animation(animation);
        Ok(())
    });
    def!(
        "animateStop",
        |sh, raw: u32, id: u32, pseudo: Opt<Option<String>>| {
            // (Its element may be gone: ids of freed nodes name nothing.)
            let node = sh.with_doc(|d| {
                let node = NodeId::from_index(raw as usize);
                (raw as usize) < d.len() && d.node(node).is_element()
            });
            if node {
                let node = NodeId::from_index(raw as usize);
                let pseudo = animated_pseudo(pseudo.0.flatten().as_deref());
                sh.host.borrow_mut().remove_animation(node, pseudo, id);
            }
        }
    );
    // The animation elements in the document's SVG images, in tree order.
    def!("smilElements", |sh| sh.with_doc(|d| {
        d.descendants(NodeId::ROOT)
            .filter(|&n| d.element(n).is_some_and(|e| e.is_smil()))
            .map(|n| n.index() as u32)
            .collect::<Vec<u32>>()
    }));
    // What an attribute is animated to (null: no more).
    def!(
        "setAnimated",
        |sh, raw: u32, name: String, value: Option<String>| {
            sh.with_doc_mut(|d| {
                let id = NodeId::from_index(raw as usize);
                if (raw as usize) < d.len() && d.node(id).is_element() {
                    d.set_animated(id, &name, value);
                }
            });
        }
    );
    // Whether `I.timelines` wants to know of layouts.
    def!("watchTimelines", |sh, on: bool| sh.timelines.set(on));
    // What the CSS animation `name` of a node runs on: `[source, axis,
    // subject, insets]` (-1: the viewport, none), empty for the clock.
    def!("cssTimeline", |sh,
                         ctx: Ctx<'js>,
                         raw: u32,
                         name: String|
     -> Result<Vec<String>> {
        let id = sh.with_doc(|d| node(&ctx, d, raw))?;
        let found = sh.host.borrow_mut().animation_timeline(id, &name);
        let Some(watched) = found else {
            return Ok(Vec::new());
        };
        let of = |n: Option<NodeId>| n.map_or(-1, |n| n.index() as i32).to_string();
        let insets = watched.view.map_or(String::new(), |(_, [a, b])| {
            let one = |o: lumen_common::timeline::Offset| match o.percent {
                0.0 => format!("{}px", o.px),
                p => format!("{}%", p * 100.0),
            };
            format!("{} {}", one(a), one(b))
        });
        let vertical = watched.axis == lumen_common::timeline::Axis::Vertical;
        Ok(vec![
            of(watched.source),
            if vertical { "block" } else { "inline" }.to_owned(),
            of(watched.view.map(|v| v.0)),
            insets,
        ])
    });
    // The scroll container around a node (-1: the viewport).
    def!("scrollerOf", |sh, ctx: Ctx<'js>, raw: u32| -> Result<i32> {
        let id = sh.with_doc(|d| node(&ctx, d, raw))?;
        let found = sh.host.borrow_mut().scroller_of(id);
        Ok(found.map_or(-1, |n| n.index() as i32))
    });
    // A scroll timeline: the scroll offset now, those where the timeline
    // starts and ends, and those of the edges `from` and `to`. Empty when it
    // is inactive.
    def!("timelineAt", |sh,
                        ctx: Ctx<'js>,
                        source: i32,
                        axis: String,
                        subject: i32,
                        insets: String,
                        from: String,
                        to: String|
     -> Result<Vec<f32>> {
        use lumen_common::timeline::{Axis, Edge, Watched, parse_insets};
        let of = |raw: i32| -> Result<Option<NodeId>> {
            u32::try_from(raw)
                .ok()
                .map(|raw| sh.with_doc(|d| node(&ctx, d, raw)))
                .transpose()
        };
        let subject = of(subject)?;
        let watched = Watched {
            source: of(source)?,
            axis: Axis::parse(&axis).unwrap_or_default(),
            view: subject.map(|n| (n, parse_insets(&insets))),
        };
        let at = sh.host.borrow_mut().timeline_position(&watched);
        let Some(at) = at.filter(|at| at.view.is_some() || at.range > 0.0) else {
            return Ok(Vec::new());
        };
        let edge = |text: &str, end| at.at(Edge::parse(text, end));
        Ok(vec![
            at.offset,
            edge("", false),
            edge("", true),
            edge(&from, false),
            edge(&to, true),
        ])
    });
    // A CSS animation or transition: `what` is `cancel`, `pause`, `run` or
    // `seek` (to `to` seconds).
    def!("motionControl", |sh,
                           ctx: Ctx<'js>,
                           raw: u32,
                           name: String,
                           transition: bool,
                           what: String,
                           to: f64,
                           pseudo: Opt<Option<String>>|
     -> Result<()> {
        use lumen_common::style::MotionControl as C;
        let node = sh.with_doc(|d| node(&ctx, d, raw))?;
        let control = match what.as_str() {
            "cancel" => C::Cancel,
            "pause" => C::Pause(true),
            "run" => C::Pause(false),
            _ => C::Seek(to as f32),
        };
        sh.host.borrow_mut().control_motion(
            node,
            animated_pseudo(pseudo.0.flatten().as_deref()),
            &name,
            transition,
            control,
        );
        Ok(())
    });
    // What bringing styles up to date does to animations (`I.motion` rows).
    def!("takeMotion", |sh,
                        ctx: Ctx<'js>|
     -> Result<rquickjs::Array<'js>> {
        let events = sh.host.borrow_mut().take_motion();
        motion_rows(&ctx, &events)
    });
    def!("easing", |sh, text: String, t: f64| -> Option<f64> {
        let _ = &sh;
        let easing = lumen_common::style::TimingFunction::from_css(&text)?;
        Some(if (0.0..=1.0).contains(&t) {
            f64::from(easing.eval(t as f32))
        } else {
            t
        })
    });
    // The CSS transform of an element inside an SVG image as
    // `[a, b, c, d, e, f]` (empty: none).
    def!("svgTransform", |sh,
                          ctx: Ctx<'js>,
                          raw: u32|
     -> Result<Vec<f32>> {
        let id = sh.with_doc(|d| node(&ctx, d, raw))?;
        let found = sh.host.borrow_mut().svg_transform(id);
        Ok(found.map_or(Vec::new(), |m| m.0.to_vec()))
    });
    // The element `focus()` on `raw` focuses, if any.
    def!("focusTarget", |sh,
                         ctx: Ctx<'js>,
                         raw: u32,
                         kind: bool|
     -> Result<Option<u32>> {
        let id = sh.with_doc(|d| node(&ctx, d, raw))?;
        let target = sh.host.borrow_mut().focus_target(id, kind);
        Ok(target.map(|t| t.index() as u32))
    });
    def!("frameTakesFocus", |sh,
                             ctx: Ctx<'js>,
                             raw: u32|
     -> Result<bool> {
        let id = sh.with_doc(|d| node(&ctx, d, raw))?;
        Ok(sh.host.borrow_mut().frame_takes_focus(id))
    });
    // `[scrollWidth, scrollHeight]` of an element that does not scroll
    // (empty: not a box).
    def!("overflowSize", |sh,
                          ctx: Ctx<'js>,
                          raw: u32|
     -> Result<Vec<f32>> {
        let id = sh.with_doc(|d| node(&ctx, d, raw))?;
        let mut host = sh.host.borrow_mut();
        let size = host.overflow_size(id);
        let zoom = host.zoom(id, None);
        let px = |v: f32| (v / zoom).round();
        Ok(size.map_or(Vec::new(), |s| vec![px(s.width), px(s.height)]))
    });
    // Set an inner scroll container's offsets; returns the applied
    // `[scrollLeft, scrollTop]` (empty when it does not scroll).
    def!("setScroll", |sh,
                       ctx: Ctx<'js>,
                       raw: u32,
                       x: f64,
                       y: f64|
     -> Result<Vec<f64>> {
        let id = sh.with_doc(|d| node(&ctx, d, raw))?;
        let mut host = sh.host.borrow_mut();
        let zoom = f64::from(host.zoom(id, None));
        let shown = |v: f64| (v * zoom) as f32;
        let point = host.set_element_scroll(id, shown(x), shown(y));
        Ok(match point {
            Some(p) => vec![f64::from(p.x) / zoom, f64::from(p.y) / zoom],
            None => Vec::new(),
        })
    });
    // `scrollIntoView`: scrolls the element's scroll containers; returns
    // the document's target `[x, y]` for the caller (empty: it stays).
    def!("scrollInto", |sh,
                        ctx: Ctx<'js>,
                        raw: u32,
                        block: String,
                        inline: String|
     -> Result<Vec<f64>> {
        use lumen_common::script::ScrollAlignment as A;
        let align = |s: &str| match s {
            "center" => A::Center,
            "end" => A::End,
            "nearest" => A::Nearest,
            "if-needed" => A::CenterIfNeeded,
            _ => A::Start,
        };
        let (b, i) = (align(&block), align(&inline));
        let id = sh.with_doc(|d| node(&ctx, d, raw))?;
        let target = sh.host.borrow_mut().scroll_element_into_view(id, b, i);
        Ok(target.map_or(Vec::new(), |p| vec![p.x as f64, p.y as f64]))
    });

    // --- document facts -------------------------------------------------------------------
    def!("docReferrer", |sh| sh.with_doc(|d| d
        .referrer
        .as_deref()
        .unwrap_or_default()
        .to_owned()));
    // The next navigation has a referrer policy of its own (empty: no more).
    def!("referWith", |sh, policy: String| sh
        .refers_with
        .set(ReferrerPolicy::parse(&policy)));
    def!("docUrl", |sh| sh.with_doc(|d| d.url.as_str().to_owned()));
    // The document's serialized origin (not its URL's: see
    // `Document::origin`).
    def!("origin", |sh| sh.origin().ascii_serialization());
    def!("baseUrl", |sh| sh
        .with_doc(|d| d.base_url().as_str().to_owned()));
    // (`utf8`: whatever encoding the document is in.)
    def!("resolve", |sh, href: String, utf8: Opt<bool>| Nullable(
        sh.with_doc(|d| {
            if utf8.0 == Some(true) {
                d.base_url().join(&href).ok()
            } else {
                d.resolve_url(&href)
            }
            .map(String::from)
        })
    ));
    def!("quirks", |sh| sh.with_doc(
        |d| d.quirks_mode == lumen_common::dom::QuirksMode::Quirks
    ));
    // `document.characterSet` of the page.
    def!("charset", |sh| sh.with_doc(|d| d.encoding.name()));
    def!("contentType", |sh| sh.with_doc(|d| d
        .content_type
        .as_deref()
        .unwrap_or("text/html")
        .to_owned()));
    def!("readyState", |sh| sh.ready_state.get().as_str());
    def!("currentScript", |sh| opt(sh.current_script.get()));
    // What `name` is on `window` (HTML's named access): `[1, id]` for a frame
    // of that name, `[0, ids…]` for the elements with it as their id, or as the
    // `name` of an embed, form, iframe, img or object; else null.
    def!("windowNamed", |sh, name: String| -> Nullable<Vec<u32>> {
        if !sh.may_name(&name) {
            return Nullable(None);
        }
        let version = sh.with_doc(|d| d.tree_version());
        if let Some((v, n, ids)) = &*sh.last_named.borrow()
            && *v == version
            && *n == name
        {
            return Nullable(Some(ids.clone()));
        }
        let mut ids = vec![0];
        let mut iframes = sh.frame_names.borrow().contains(&name);
        sh.with_doc(|d| {
            const NAMED: [&str; 6] = ["embed", "form", "iframe", "frame", "img", "object"];
            let mut keys = vec![ElementKey::Id(&name)];
            keys.extend(NAMED.map(ElementKey::Tag));
            d.find_elements(NodeId::ROOT, &keys, |n, e| {
                let by_name = e.namespace == Namespace::Html
                    && NAMED.contains(&e.name.as_str())
                    && e.attr("name") == Some(&name);
                if (by_name || e.id() == Some(&name)) && !d.unseen(n) {
                    iframes |= by_name && e.is_frame();
                    ids.push(n.index() as u32);
                }
                true
            });
        });
        // The frame of that name goes before elements. (One may have renamed
        // itself; those in shadow trees do not count.)
        if iframes {
            let frames = sh.host.borrow_mut().frame_list();
            let frame = sh.with_doc(|d| {
                let mut frames = frames.into_iter().filter(|f| f.name == name);
                frames.find(|f| d.root_node(f.element) == NodeId::ROOT)
            });
            if let Some(frame) = frame {
                return Nullable(Some(vec![1, frame.element.index() as u32]));
            }
        }
        if ids.len() == 1 {
            return Nullable(None);
        }
        if !iframes {
            *sh.last_named.borrow_mut() = Some((version, name, ids.clone()));
        }
        Nullable(Some(ids))
    });
    // `[sticky, transient]` user activation (`navigator.userActivation`).
    def!("activation", |sh| vec![
        sh.sticky_activation.get(),
        sh.activation()
    ]);
    def!("cookie", |sh, ctx: Ctx<'js>| -> Result<String> {
        Ok(cookie_client(&ctx, &sh)?
            .map(|client| sh.services.fetcher.document_cookies(&client))
            .unwrap_or_default())
    });
    def!("setCookie", |sh,
                       ctx: Ctx<'js>,
                       value: String|
     -> Result<()> {
        if let Some(client) = cookie_client(&ctx, &sh)? {
            sh.services.fetcher.set_document_cookie(&client, &value);
        }
        Ok(())
    });
    // `document.write`: 1 = buffered for the running parser script, 2 = for
    // the script-created parser (`docwrite.rs`), 3 = an `about:` document, or
    // one another document writes, that finished loading (the write opens it
    // again, as in browsers), 0 = ignored.
    def!("write", |sh, markup: String| -> u8 {
        if sh.script_parser.borrow().is_some() {
            return 2;
        }
        let mut buf = sh.write_buffer.borrow_mut();
        match buf.as_mut() {
            Some(b) if sh.ready_state.get() == ReadyState::Loading => {
                b.push_str(&markup);
                let script = sh.current_script.get();
                let (Some(script), true) = (script, is_complete_markup(b)) else {
                    return 1;
                };
                let markup = std::mem::take(b);
                drop(buf);
                flush_document_write(&sh, script, &markup);
                4
            }
            _ if sh.ready_state.get() != ReadyState::Loading
                && (sh.doc_url().scheme() == "about" || by_another(&sh)) =>
            {
                3
            }
            _ => 0,
        }
    });
    // --- script-created parser (`document.open()` of a loaded frame
    // document, see `docwrite.rs`) ---------------------------------------
    // `open()` replaces the document (not while a parser runs).
    def!("docOpenable", |sh| sh.script_parser.borrow().is_none()
        && sh.ready_state.get() != ReadyState::Loading);
    def!("docOpens", |sh| sh.is_frame.get()
        || sh.script_parser.borrow().is_some()
        || sh.doc_url().scheme() == "about"
        || by_another(&sh));
    def!("docOpen", |sh| {
        // (No longer the empty document its window began with.)
        sh.realms.set_initial(sh.context, false);
        sh.host.borrow_mut().document_written(true);
        // `document.open()` by script of another document: the address is
        // that of the document whose script runs.
        let entry = sh.realms.entry().filter(|&e| e != sh.doc_id);
        if let Some(caller) = entry.and_then(|e| sh.realms.shared_of_doc(e)) {
            let mut url = caller.client().url;
            url.set_fragment(None);
            sh.with_doc_mut(|d| {
                d.url = url;
                d.fallback_base = None;
            });
        }
        clear_children(&sh, NodeId::ROOT);
        *sh.script_parser.borrow_mut() = Some(crate::docwrite::ScriptParser::default());
        sh.ready_state.set(ReadyState::Loading);
    });
    // Queue written markup; a write from a script the parser runs goes to
    // the insertion point. Returns the byte length a nested write may parse
    // now (-1: all of the input).
    def!("docFeed", |sh, markup: String| -> f64 {
        let mut p = sh.script_parser.borrow_mut();
        let Some(parser) = p.as_mut() else {
            return -1.0;
        };
        let current = sh.current_script.get();
        // The external script the parser waited for is running now.
        let from_blocker = current.is_some() && parser.blocker == current;
        if from_blocker {
            parser.blocker = None;
        }
        let nested = parser.running > 0 || from_blocker;
        parser.feed(&markup, nested);
        if nested { markup.len() as f64 } else { -1.0 }
    });
    // Parse the next segment: `null`, or `[consumed bytes, script id or -1,
    // parser-blocking external script, inline script to run now, style
    // sheet links created]`.
    def!("docStep", |sh,
                     ctx: Ctx<'js>,
                     limit: f64|
     -> Result<Value<'js>> {
        let url = sh.doc_url();
        let html = sh.services.html.clone();
        let step = {
            let mut p = sh.script_parser.borrow_mut();
            let Some(parser) = p.as_mut() else {
                return Ok(Value::new_null(ctx));
            };
            let limit = if limit < 0.0 {
                usize::MAX
            } else {
                limit as usize
            };
            let Some(step) = sh.with_doc_mut(|d| parser.step(d, html.as_ref(), &url, limit)) else {
                return Ok(Value::new_null(ctx));
            };
            step
        };
        sh.with_doc_mut(|d| d.vet_written(&step.created));
        sync_policies(&ctx, &sh);
        sh.host.borrow_mut().scripts_written(&step.created);
        let (blocking, inline) = step.script.map_or((false, false), |id| {
            sh.with_doc(|d| {
                let Some(e) = d.element(id) else {
                    return (false, false);
                };
                let ty = e.attr("type").unwrap_or("").trim().to_ascii_lowercase();
                let classic =
                    ty.is_empty() || ty.contains("javascript") || ty.contains("ecmascript");
                let src = e.attr("src").is_some_and(|s| !s.trim().is_empty());
                // `nomodule` never runs (no `load`/`error` to wait for);
                // `async`/`defer` ones do not hold the parser.
                let waits = !["async", "defer", "nomodule"].iter().any(|a| e.has_attr(a));
                (
                    classic && src && waits,
                    classic && !src && !e.has_attr("nomodule"),
                )
            })
        });
        if blocking && let Some(parser) = sh.script_parser.borrow_mut().as_mut() {
            parser.blocker = step.script;
        }
        let out = Array::new(ctx.clone())?;
        out.set(0, step.consumed as f64)?;
        out.set(1, step.script.map_or(-1.0, |id| id.index() as f64))?;
        out.set(2, blocking)?;
        out.set(3, inline)?;
        out.set(4, ids(step.sheets))?;
        Ok(out.into_value())
    });
    // An inline script waits for style sheets still loading: hold the
    // parser on it.
    def!("docHold", |sh, id: u32| {
        if let Some(parser) = sh.script_parser.borrow_mut().as_mut() {
            parser.blocker = Some(NodeId::from_index(id as usize));
        }
    });
    // Run the inline script the parser just inserted (as `appendChild` does).
    def!("docRun", |sh,
                    ctx: Ctx<'js>,
                    id: u32,
                    report: Function<'js>|
     -> Result<()> {
        let id = sh.with_doc(|d| node(&ctx, d, id))?;
        if let Some(parser) = sh.script_parser.borrow_mut().as_mut() {
            parser.running += 1;
        }
        let result = run_inserted_scripts(&ctx, &sh, &[id], &report);
        if let Some(parser) = sh.script_parser.borrow_mut().as_mut() {
            parser.running -= 1;
        }
        result
    });
    // The parser no longer waits for the script `id`. (What that one wrote
    // may have made it wait for another meanwhile: false then.)
    def!("docUnblock", |sh, id: u32| -> bool {
        let id = Some(NodeId::from_index(id as usize));
        let mut parser = sh.script_parser.borrow_mut();
        match parser.as_mut() {
            Some(parser) if parser.blocker.is_none() || parser.blocker == id => {
                parser.blocker = None;
                true
            }
            _ => false,
        }
    });
    def!("docClose", |sh| {
        if let Some(parser) = sh.script_parser.borrow_mut().as_mut() {
            parser.closed = true;
        }
    });
    // The parser is done: closed, everything parsed, no script pending.
    def!("docDone", |sh| sh
        .script_parser
        .borrow()
        .as_ref()
        .is_some_and(|p| {
            p.ended() && p.blocker.is_none() && p.running == 0
        }));
    // End of the script-created parse: stage 1 = interactive (the parser
    // goes away), 2 = complete.
    def!("docFinish", |sh, stage: u8| {
        if stage == 1 {
            sh.script_parser.borrow_mut().take();
            sh.ready_state.set(ReadyState::Interactive);
        } else {
            sh.ready_state.set(ReadyState::Complete);
            sh.host.borrow_mut().document_written(false);
        }
    });

    // --- console / dialogs ------------------------------------------------------------------
    def!("console", |sh, level: u8, text: String| sh.console(
        console_level(level),
        &text,
        None
    ));
    // To the developer tools, and what their own page wants.
    def!("toolsSend", |sh, json: String| {
        let from = sh.context;
        let event = lumen_common::inspect::InspectEvent { from, json };
        sh.host.borrow_mut().emit(EngineEvent::Inspect(event));
    });
    def!("toolsDo", |sh, json: String| {
        if let Some(wanted) = lumen_common::inspect::ToolsRequest::parse(&json) {
            sh.host.borrow_mut().emit(EngineEvent::Tools(wanted));
        }
    });
    def!("consoleWarn", |sh, text: String| sh.console(
        ConsoleLevel::Warn,
        &text,
        None
    ));
    def!("consoleError", |sh,
                          text: String,
                          file: String,
                          line: u32| {
        let source = source_url(&file).map(|u| (u, line));
        sh.console(ConsoleLevel::Error, &text, source);
    });
    // `window.print()` steps (see `I.printNow`): 0 settings, 1 print media,
    // 2 pages. Blocking time (the print dialog) does not count against the
    // script deadline.
    def!("print", |sh, step: u8| {
        if let Some(event) = sh.dismissal.get() {
            let message = format!("Blocked print during {event}.");
            sh.console(ConsoleLevel::Error, &message, None);
            return false;
        }
        let step = match step {
            0 => lumen_common::script::PrintStep::Settings,
            1 => lumen_common::script::PrintStep::Media,
            _ => lumen_common::script::PrintStep::Pages,
        };
        sh.paused(|| sh.host.borrow_mut().print(step))
    });
    def!("dialog", |sh,
                    ctx: Ctx<'js>,
                    kind: u8,
                    message: String,
                    default_text: String|
     -> Result<Value<'js>> {
        let kind = match kind {
            0 => DialogKind::Alert,
            1 => DialogKind::Confirm,
            _ => DialogKind::Prompt,
        };
        let name = match kind {
            DialogKind::Alert => "alert",
            DialogKind::Confirm => "confirm",
            _ => "prompt",
        };
        let refusal = if let Some(event) = sh.dismissal.get() {
            Some(format!("Blocked {name}('{message}') during {event}."))
        } else if sh.with_doc(|d| d.is_sandboxed(Sandbox::MODALS)) {
            Some(format!(
                "Ignored call to '{name}()'. The document is sandboxed, and the 'allow-modals' keyword is not set."
            ))
        } else {
            None
        };
        if let Some(why) = refusal {
            sh.console(ConsoleLevel::Error, &why, None);
            return match kind {
                DialogKind::Alert => Ok(Value::new_undefined(ctx)),
                DialogKind::Confirm => false.into_js(&ctx),
                _ => Ok(Value::new_null(ctx)),
            };
        }
        let reply = sh.paused(|| {
            sh.host.borrow_mut().dialog(DialogRequest {
                kind,
                message,
                default_text,
            })
        });
        match kind {
            DialogKind::Alert => Ok(Value::new_undefined(ctx)),
            DialogKind::Confirm => reply.accepted.into_js(&ctx),
            _ => {
                if reply.accepted {
                    reply.text.unwrap_or_default().into_js(&ctx)
                } else {
                    Ok(Value::new_null(ctx))
                }
            }
        }
    });

    // --- leaving the page (leave.rs) ----------------------------------------------------------
    def!("guard", |sh, on: bool| sh.guarded.set(on));
    def!("beacon", |sh, desc: Object<'js>| -> Result<bool> {
        Ok(send_beacon(&sh, script_request(&desc, Destination::Other)?))
    });
    def!("dismissing", |sh| sh.dismissal.get().is_some());
    // A listener for `unload`, which most documents do not get.
    def!("wantsUnload", |sh| if !crate::leave::may_unload(&sh) {
        let message = "Permissions policy violation: unload is not allowed in this document.";
        sh.console(ConsoleLevel::Error, message, None);
    });

    // --- timers / frames ----------------------------------------------------------------------
    def!("timerAdd", |sh, delay: f64, repeat: bool| {
        let now = sh.now();
        let mut timers = sh.timers.borrow_mut();
        let id = timers.add(now, delay, repeat);
        if sh.no_scripts.get() {
            timers.clear(id);
        }
        id
    });
    def!("taskAdd", |sh| {
        let now = sh.now();
        sh.timers.borrow_mut().add_task(now)
    });
    def!("timerClear", |sh, id: u32| sh.timers.borrow_mut().clear(id));
    def!("rafWanted", |sh, wanted: bool| sh.raf_wanted.set(wanted));
    // --- resize and intersection observers (observe.rs) ---------------------------------------
    def!("roObserve", |sh,
                       ctx: Ctx<'js>,
                       observer: u32,
                       raw: u32,
                       kind: u8|
     -> Result<()> {
        use crate::observe::BoxKind;
        let (id, shape) = sh.with_doc(|d| -> Result<_> {
            let id = node(&ctx, d, raw)?;
            Ok((id, crate::observe::is_shape(d, id)))
        })?;
        let kind = match kind {
            0 => BoxKind::Content,
            1 => BoxKind::Border,
            _ => BoxKind::DevicePixelContent,
        };
        sh.observers.observe_size(observer, id, kind, shape);
        Ok(())
    });
    // (Both give the nodes no longer observed.)
    def!("roUnobserve", |sh, observer: u32, raw: Opt<u32>| sh
        .observers
        .unobserve_size(
            observer,
            raw.0.map(|r| NodeId::from_index(r as usize))
        ));
    // Targets that left the document are held until the next look.
    def!("observersHold", |sh| sh.observers.hold());
    // What was seen and not told yet: when, and the rows.
    def!("ioNews", |sh| {
        let (at, mut rows) = sh.observers.take_news();
        rows.insert(0, at);
        rows
    });
    // `root`: null, the tab's viewport; -1: the document's. `margins`: value
    // and whether it is a percentage, four of the root and four of scrollers.
    def!("ioAdd", |sh,
                   observer: u32,
                   root: Option<i64>,
                   margins: Vec<f64>,
                   thresholds: Vec<f64>,
                   delay: Option<f64>| {
        use lumen_common::sight::{Margin, SightRoot};
        let side = |i: usize| Margin {
            value: margins.get(2 * i).copied().unwrap_or(0.0) as f32,
            percent: margins.get(2 * i + 1).is_some_and(|&p| p != 0.0),
        };
        let root = match root {
            None => SightRoot::Tab,
            Some(id) => match usize::try_from(id) {
                Ok(id) => SightRoot::Element(NodeId::from_index(id)),
                Err(_) => SightRoot::Document,
            },
        };
        sh.observers.add(crate::observe::SightObserver::new(
            observer,
            root,
            [0, 1, 2, 3].map(side),
            [4, 5, 6, 7].map(side),
            thresholds,
            delay,
        ));
    });
    def!("ioObserve", |sh,
                       ctx: Ctx<'js>,
                       observer: u32,
                       raw: u32|
     -> Result<bool> {
        let (id, shape) = sh.with_doc(|d| -> Result<_> {
            let id = node(&ctx, d, raw)?;
            Ok((id, crate::observe::is_shape(d, id)))
        })?;
        Ok(sh.observers.observe_sight(observer, id, shape))
    });
    def!("ioUnobserve", |sh, observer: u32, raw: Opt<u32>| sh
        .observers
        .unobserve_sight(
            observer,
            raw.0.map(|r| NodeId::from_index(r as usize))
        ));
    // `performance.now()` keeps running inside a task (busy-wait loops and
    // schedulers' deadline checks); timers use the turn's pinned clock.
    def!("now", |sh| sh.since_origin(std::time::Instant::now()));
    def!("navTiming", |sh| sh.nav_timing.get().to_vec());
    def!("timeOrigin", |sh| sh.unix_origin);
    // `CSS.highlights`, lowest first: names and flat ranges
    // `[node, offset, node, offset, …]`.
    def!("setHighlights", |sh,
                           ctx: Ctx<'js>,
                           names: Vec<String>,
                           ranges: Vec<Vec<u32>>|
     -> Result<()> {
        let list = sh.with_doc(|d| {
            let list = names.iter().zip(&ranges).filter_map(|(name, flat)| {
                let which = PseudoElement::highlight(name)?;
                let ranges = flat.chunks_exact(4).map(|r| {
                    let (a, b) = (node(&ctx, d, r[0])?, node(&ctx, d, r[2])?);
                    Ok((a, r[1], b, r[3]))
                });
                let ranges = ranges.collect::<Result<_>>();
                Some(ranges.map(|ranges| CustomHighlight { which, ranges }))
            });
            list.collect::<Result<Vec<_>>>()
        })?;
        sh.host.borrow_mut().set_highlights(list);
        Ok(())
    });
    def!(
        "navInfo",
        |sh, ctx: Ctx<'js>| crate::vitals::navigation_row(&ctx, &sh)
    );
    def!("vitals", |sh, ctx: Ctx<'js>, after: f64| {
        crate::vitals::rows(&ctx, &sh, after)
    });
    def!("vitalsWant", |sh, kinds: u8| crate::vitals::want(
        &sh, kinds
    ));
    def!("frameWant", |sh| sh.frame_wanted.set(true));
    // Resource timing rows (`vitals::resource_row`), oldest first. The JS `performance`
    // implementation mirrors them into PerformanceResourceTiming entries.
    def!("perfResources", |sh, ctx: Ctx<'js>| -> Result<Array<'js>> {
        let out = Array::new(ctx.clone())?;
        for (i, r) in sh.perf_resources.borrow().iter().enumerate() {
            let row = crate::vitals::resource_row(&ctx, &sh, r)?;
            out.set(i, row)?;
        }
        Ok(out)
    });
    // `[first-paint, first-contentful-paint]` in milliseconds relative to the
    // time origin (-1 = not painted).
    def!("perfPaintTimes", |sh,
                            ctx: Ctx<'js>|
     -> Result<Array<'js>> {
        let t = sh.perf_paint.get();
        let out = Array::new(ctx.clone())?;
        out.set(0, t[0])?;
        out.set(1, t[1])?;
        Ok(out)
    });
    def!("perfReady", |sh| sh.perf_win_loaded.set(true));
    def!("perfClearResources", |sh| sh
        .perf_resources
        .borrow_mut()
        .clear());
    def!("perfSetLimit", |sh, n: f64| {
        let limit = n.clamp(0.0, 10000.0) as usize;
        sh.perf_limit.set(limit);
    });
    // Resources that found the buffer full move in as far as there is room;
    // how many still wait (`drop`: none does any more).
    def!("perfOverflow", |sh, drop: bool| -> usize {
        let mut waiting = sh.perf_overflow.borrow_mut();
        if drop {
            waiting.clear();
        }
        let mut rows = sh.perf_resources.borrow_mut();
        while rows.len() < sh.perf_limit.get()
            && let Some(row) = waiting.pop_front()
        {
            rows.push_back(row);
        }
        waiting.len()
    });

    // --- encoding --------------------------------------------------------------------------------
    def!("atob", |sh,
                  ctx: Ctx<'js>,
                  input: String|
     -> Result<String> {
        let _ = &sh;
        base64::decode(&input)
            .map(|b| latin1_string(&b))
            .ok_or_else(|| {
                dom_err(
                    &ctx,
                    "InvalidCharacterError",
                    "The string to be decoded is not correctly encoded.",
                )
            })
    });
    def!("btoa", |sh,
                  ctx: Ctx<'js>,
                  input: String|
     -> Result<String> {
        let _ = &sh;
        if input.chars().any(|c| c as u32 > 0xFF) {
            return Err(dom_err(
                &ctx,
                "InvalidCharacterError",
                "The string to be encoded contains characters outside of the Latin1 range.",
            ));
        }
        Ok(base64::encode(&latin1(&input)))
    });
    def!("utf8Encode", |sh,
                        ctx: Ctx<'js>,
                        text: String|
     -> Result<ArrayBuffer<'js>> {
        let _ = &sh;
        ArrayBuffer::new(ctx, text.into_bytes())
    });
    crate::decoder::install(ctx, n)?;
    def!("utf8Decode", |sh,
                        bytes: String,
                        fatal: bool,
                        keep_bom: bool|
     -> Nullable<String> {
        let _ = &sh;
        let raw = latin1(&bytes);
        let raw = if !keep_bom && raw.starts_with(&[0xEF, 0xBB, 0xBF]) {
            &raw[3..]
        } else {
            &raw[..]
        };
        Nullable(match std::str::from_utf8(raw) {
            Ok(s) => Some(s.to_owned()),
            Err(_) if fatal => None,
            Err(_) => Some(String::from_utf8_lossy(raw).into_owned()),
        })
    });
    def!("random", |sh,
                    ctx: Ctx<'js>,
                    len: u32|
     -> Result<ArrayBuffer<'js>> {
        let _ = &sh;
        ArrayBuffer::new(ctx, random_bytes(len.min(65536) as usize))
    });
    def!("cpus", |sh| {
        let _ = &sh;
        std::thread::available_parallelism().map_or(4, |n| n.get() as u32)
    });
    def!("deviceMemory", |sh| {
        let _ = &sh;
        device_memory()
    });
    def!("userAgent", |sh| sh.user_agent());
    // `performance.memory`: the heap limit and what the heap holds.
    def!("heap", |sh, ctx: Ctx<'js>| vec![
        sh.limits.memory_limit as f64,
        crate::realm::heap_size(&ctx) as f64,
    ]);
    // `navigator.doNotTrack` (bit 1), `globalPrivacyControl` (bit 2) and
    // `pdfViewerEnabled` (bit 3), read once per document from the engine
    // preferences.
    def!("privacy", |sh| {
        let prefs = sh.services.prefs.get();
        u32::from(prefs.do_not_track)
            | (u32::from(prefs.global_privacy_control) << 1)
            | (u32::from(!prefs.download_pdfs) << 2)
    });
    // Source text of a function of a script compiled without it.
    def!("fnSource", |sh,
                      file: String,
                      line: u32,
                      column: u32|
     -> Option<String> {
        let started = std::time::Instant::now();
        let r = sh
            .stripped
            .borrow_mut()
            .function_source(&file, line, column, |url, cors| {
                refetch_script(&sh, url, cors)
            })
            .map(str::to_owned);
        if *crate::profile::TRACE && started.elapsed().as_millis() >= 10 {
            eprintln!(
                "lumen-engine: fnSource {line}:{column} -> {} bytes in {} ms",
                r.as_ref().map_or(0, String::len),
                started.elapsed().as_millis()
            );
        }
        r
    });

    // --- URLs ----------------------------------------------------------------------------------------
    def!("urlParse", |sh,
                      input: String,
                      base: Option<String>|
     -> Nullable<Vec<String>> {
        let _ = &sh;
        let url = match base {
            Some(b) => Url::parse(&b).ok().and_then(|b| b.join(&input).ok()),
            None => Url::parse(&input).ok(),
        };
        Nullable(url.map(|u| url_parts(&u)))
    });
    def!("urlSet", |sh, href: String, part: String, value: String| {
        let _ = &sh;
        Nullable(url_set(&href, &part, &value))
    });
    def!("formDecode", |sh, query: String| {
        let _ = &sh;
        let mut u = Url::parse("http://x/").expect("static URL");
        u.set_query(Some(&query));
        u.query_pairs()
            .flat_map(|(k, v)| [k.into_owned(), v.into_owned()])
            .collect::<Vec<String>>()
    });
    def!("formEncode", |sh, flat: Vec<String>| {
        let _ = &sh;
        let mut u = Url::parse("http://x/").expect("static URL");
        u.query_pairs_mut().extend_pairs(
            flat.chunks(2)
                .filter(|c| c.len() == 2)
                .map(|c| (c[0].as_str(), c[1].as_str())),
        );
        u.query().unwrap_or("").to_owned()
    });

    install_net(ctx, n, s)?;
    install_codecs(ctx, n)?;
    fill_platform(ctx, s, n)
}

/// The `fetch`/`XMLHttpRequest` natives of a document or worker realm.
pub(crate) fn install_net<'js, R: NetRealm>(
    ctx: &Ctx<'js>,
    n: &Object<'js>,
    s: &Rc<R>,
) -> Result<()> {
    define_natives!(ctx, n, s, $);
    // --- network ---------------------------------------------------------------------------------------
    def!("netStart", |sh, desc: Object<'js>| -> Result<u32> {
        let is =
            |name: &str| Ok::<_, rquickjs::Error>(desc.get::<_, Option<bool>>(name)? == Some(true));
        // (`FontFace.load()`, `<track src>`.)
        let destination = if is("font")? {
            Destination::Font
        } else if is("track")? {
            Destination::Track
        } else {
            Destination::Other
        };
        Ok(net_start(&*sh, script_request(&desc, destination)?))
    });
    def!("netStreamStart", |sh, desc: Object<'js>| -> Result<u32> {
        let req = script_request(&desc, Destination::Other)?;
        Ok(net_stream_start(&*sh, req))
    });
    def!("netRead", |sh,
                     ctx: Ctx<'js>,
                     id: u32|
     -> Result<Value<'js>> {
        let event = {
            let mut net = sh.net().borrow_mut();
            match net.streams.get_mut(&id) {
                None => None,
                Some(conn) => conn.pending.take().or_else(|| conn.rx.try_recv().ok()),
            }
        };
        match event {
            None => Ok(Value::new_undefined(ctx.clone())),
            Some(StreamEvent::Chunk(bytes)) => Ok(ArrayBuffer::new(ctx, bytes)?.into_value()),
            Some(StreamEvent::End) => {
                let mut net = sh.net().borrow_mut();
                if net.streams.remove(&id).is_some() {
                    net.outstanding = net.outstanding.saturating_sub(1);
                }
                Ok(Value::new_null(ctx))
            }
            Some(StreamEvent::Fail(message)) => {
                let mut net = sh.net().borrow_mut();
                if net.streams.remove(&id).is_some() {
                    net.outstanding = net.outstanding.saturating_sub(1);
                }
                Err(type_err(&ctx, &message))
            }
            Some(StreamEvent::Head(_)) => Ok(Value::new_undefined(ctx.clone())),
        }
    });
    def!("netSync", |sh,
                     ctx: Ctx<'js>,
                     desc: Object<'js>|
     -> Result<Object<'js>> {
        let req = script_request(&desc, Destination::Other)?;
        if let Some(response) = sh.blob(&req.url) {
            return net_result(&ctx, &*sh, Ok(response));
        }
        let result = sh.plan(req).and_then(|plan| {
            let fetcher = sh.services().fetcher.clone();
            sh.paused(|| net::execute(&*fetcher, &plan))
        });
        if let Err(e) = &result
            && e != lumen_common::net::POLICY_REFUSAL
        {
            sh.console_error(e);
        }
        net_result(&ctx, &*sh, result)
    });
    def!("netCancel", |sh, id: u32| {
        let mut net = sh.net().borrow_mut();
        if net.streams.remove(&id).is_some() {
            net.outstanding = net.outstanding.saturating_sub(1);
        } else if let Some(pos) = net.queue.iter().position(|(q, _)| *q == id) {
            net.queue.remove(pos);
            net.outstanding -= 1;
        } else {
            net.cancelled.insert(id);
        }
    });
    def!("bodyText", |sh, id: u32| {
        let body = sh.bodies().borrow_mut().remove(&id).unwrap_or_default();
        match String::from_utf8(body) {
            Ok(s) => s.strip_prefix('\u{feff}').map(str::to_owned).unwrap_or(s),
            Err(e) => encoding_rs::UTF_8.decode(e.as_bytes()).0.into_owned(),
        }
    });
    def!("bodyBytes", |sh,
                       ctx: Ctx<'js>,
                       id: u32|
     -> Result<ArrayBuffer<'js>> {
        let body = sh.bodies().borrow_mut().remove(&id).unwrap_or_default();
        ArrayBuffer::new(ctx, body)
    });
    def!("bodyFree", |sh, id: u32| {
        sh.bodies().borrow_mut().remove(&id);
    });
    def!("bodyClone", |sh, id: u32| {
        let copy = sh.bodies().borrow().get(&id).cloned().unwrap_or_default();
        sh.store_body(copy)
    });

    Ok(())
}

/// The codecs of a realm's compression streams, by id.
#[derive(Default)]
struct Codecs {
    map: RefCell<HashMap<u32, crate::codec::Codec>>,
    next: Cell<u32>,
}

impl Codecs {
    fn insert(&self, codec: crate::codec::Codec) -> u32 {
        let id = self.next.get().wrapping_add(1).max(1);
        self.next.set(id);
        self.map.borrow_mut().insert(id, codec);
        id
    }
}

/// The `CompressionStream`/`DecompressionStream` natives of a realm.
pub(crate) fn install_codecs<'js>(ctx: &Ctx<'js>, n: &Object<'js>) -> Result<()> {
    let s = Rc::new(Codecs::default());
    define_natives!(ctx, n, s, $);
    // --- compression streams ---------------------------------------------------------
    def!("compressor", |sh,
                        ctx: Ctx<'js>,
                        format: String|
     -> Result<u32> {
        let codec = crate::codec::compressor(&format).ok_or_else(|| {
            Exception::throw_type(&ctx, &format!("Unsupported compression format: '{format}'"))
        })?;
        Ok(sh.insert(codec))
    });
    def!("decompressor", |sh,
                          ctx: Ctx<'js>,
                          format: String|
     -> Result<u32> {
        let codec = crate::codec::decompressor(&format).ok_or_else(|| {
            Exception::throw_type(&ctx, &format!("Unsupported compression format: '{format}'"))
        })?;
        Ok(sh.insert(codec))
    });
    def!("codecWrite", |sh,
                        ctx: Ctx<'js>,
                        id: u32,
                        value: Value<'js>|
     -> Result<ArrayBuffer<'js>> {
        let input = js_bytes(value).unwrap_or_default();
        let out = {
            let mut codecs = sh.map.borrow_mut();
            match codecs.get_mut(&id) {
                Some(codec) => codec.write(&input),
                None => return Err(Exception::throw_type(&ctx, "The codec has been released")),
            }
        };
        let bytes = out.map_err(|e| Exception::throw_type(&ctx, &e))?;
        ArrayBuffer::new(ctx, bytes)
    });
    def!("codecFinish", |sh,
                         ctx: Ctx<'js>,
                         id: u32|
     -> Result<ArrayBuffer<'js>> {
        let codec = sh.map.borrow_mut().remove(&id);
        let bytes = match codec {
            Some(codec) => codec
                .finish()
                .map_err(|e| Exception::throw_type(&ctx, &e))?,
            None => Vec::new(),
        };
        ArrayBuffer::new(ctx, bytes)
    });
    def!("codecFree", |sh, id: u32| {
        sh.map.borrow_mut().remove(&id);
    });

    Ok(())
}

/// The rest of [`fill`]: the platform natives of a document.
fn fill_platform<'js>(ctx: &Ctx<'js>, s: &Rc<Shared>, n: &Object<'js>) -> Result<()> {
    define_natives!(ctx, n, s, $);
    def!(
        "blobRegister",
        |sh, url: String, content_type: String, value: Value<'js>| {
            let bytes = js_bytes(value).unwrap_or_default();
            if let Ok(parsed) = Url::parse(&url) {
                sh.services
                    .fetcher
                    .register_blob(&parsed, &content_type, bytes.clone());
            }
            sh.blobs.borrow_mut().insert(url, (content_type, bytes));
        }
    );
    def!("blobRevoke", |sh, url: String| {
        sh.blobs.borrow_mut().remove(&url);
        if let Ok(parsed) = Url::parse(&url) {
            sh.services.fetcher.revoke_blob(&parsed);
        }
    });

    // --- navigation / history ---------------------------------------------------------------------------
    // `true`: a fragment navigation, already committed (the caller fires
    // `popstate`, moves focus and scrolls). `anchor`: an activated link.
    def!("navigate", |sh,
                      ctx: Ctx<'js>,
                      href: String,
                      replace: bool,
                      anchor: bool|
     -> Result<bool> {
        // (The script of another window that sets `location` here navigates.)
        let by = match anchor {
            true => sh.clone(),
            false => calling(&ctx, &sh),
        };
        let url = by.with_doc(|d| d.resolve_url(&href)).ok_or_else(|| {
            dom_err(
                &ctx,
                "SyntaxError",
                &format!("'{href}' is not a valid URL."),
            )
        })?;
        // A script's navigation before the load event has finished replaces
        // the entry, so Back does not land on a redirecting page (Chrome).
        let replace = replace || (!anchor && sh.loading() && !sh.activation());
        if sh.host.borrow_mut().navigate_fragment(&url, replace) {
            return Ok(true);
        }
        if url.scheme() != "javascript" && !crate::leave::may_go(&sh, false) {
            return Ok(false);
        }
        let disposition = if replace {
            Disposition::CurrentTabReplace
        } else {
            Disposition::CurrentTab
        };
        let initiator = by.navigation_initiator();
        sh.host.borrow_mut().emit(EngineEvent::OpenUrl {
            url,
            disposition,
            post: None,
            initiator,
        });
        Ok(false)
    });
    // After a committed fragment navigation: the element the URL's fragment
    // names, and the `[x, y]` to scroll to (empty: nowhere).
    def!("fragmentTarget", |sh| {
        let target = sh.host.borrow().fragment_target();
        opt(target)
    });
    def!("fragmentPoint", |sh| {
        let point = sh.host.borrow_mut().fragment_point();
        point.map_or(Vec::new(), |p| vec![p.x as f64, p.y as f64])
    });
    // Tab continues from here while nothing has focus.
    def!("focusStart", |sh, ctx: Ctx<'js>, raw: u32| -> Result<()> {
        sh.with_doc_mut(|d| {
            d.focus_start = Some(node(&ctx, d, raw)?);
            Ok(())
        })
    });
    // `<a download>` activated by script (`a.click()`): same-origin, `blob:`
    // and `data:` targets are saved instead of followed; `false` = follow.
    def!("download", |sh, href: String, name: String| {
        let Some((url, same_origin)) = sh.with_doc(|d| {
            let url = d.resolve_url(&href)?;
            let same = matches!(url.scheme(), "blob" | "data") || url.origin() == d.origin();
            Some((url, same))
        }) else {
            return false;
        };
        if !same_origin {
            return false;
        }
        if sh.with_doc(|d| d.sandbox().contains(Sandbox::DOWNLOADS)) {
            sh.console(ConsoleLevel::Error, DOWNLOAD_SANDBOXED, None);
            return true;
        }
        let name = name.trim();
        let filename = if name.is_empty() {
            lumen_common::msg::DownloadRequest::name_from_url(&url)
        } else {
            name.to_owned()
        };
        let filename = lumen_common::msg::DownloadRequest::sanitize_name(&filename);
        let client = Some(Box::new(sh.client()));
        let gesture = sh.activation();
        sh.host
            .borrow_mut()
            .emit(EngineEvent::Download(lumen_common::msg::DownloadRequest {
                url,
                filename,
                mime: None,
                body: None,
                stream: None,
                client,
                gesture,
            }));
        true
    });
    // Navigate the browsing context `target` names to `href` (null: only find
    // it): its number, 0 this one (the caller navigates), -1 not allowed, -2
    // there is none, -3 a frame that has none yet.
    def!("openTarget", |sh,
                        href: Option<String>,
                        target: String|
     -> f64 {
        use lumen_common::script::Targeted;
        let url = match href.map(|href| sh.with_doc(|d| d.resolve_url(&href))) {
            Some(None) => return -1.0,
            Some(url) => url,
            None => None,
        };
        let done = sh.host.borrow_mut().navigate_target(url, &target);
        match done {
            Targeted::Here => 0.0,
            Targeted::Context(id) => f64::from(id),
            Targeted::Refused => -1.0,
            Targeted::Missing => -2.0,
            Targeted::Frame => -3.0,
        }
    });
    // Where links go that name no target.
    def!("baseTarget", |sh| sh.with_doc(|d| {
        let base = d
            .elements_by_tag("base")
            .find_map(|b| d.element(b)?.attr("target"));
        base.unwrap_or_default().to_owned()
    }));
    // `window.open` of a window script will know (null: empty): its browsing
    // context, 0 if it may not open.
    // `href` as the document whose script called means it (`null`: no address).
    def!("callerUrl", |sh, ctx: Ctx<'js>, href: String| Nullable(
        calling(&ctx, &sh).with_doc(|d| d.resolve_url(&href).map(String::from))
    ));
    def!("openPopup", |sh,
                       ctx: Ctx<'js>,
                       href: Option<String>,
                       name: String,
                       shape: Option<Vec<f64>>|
     -> f64 {
        let url = match href.map(|href| sh.with_doc(|d| d.resolve_url(&href))) {
            Some(None) => return 0.0,
            Some(url) => url,
            None => None,
        };
        let by = calling(&ctx, &sh);
        let base = (by.doc_id != sh.doc_id).then(|| by.with_doc(|d| d.base_url()));
        if !sh.activation() {
            let shown = url.as_ref().map_or("about:blank", |u| u.as_str());
            sh.console(ConsoleLevel::Warn, &format!("Blocked opening '{shown}' in a new window because the request was made outside a user gesture."), None);
            return 0.0;
        }
        if sh.goes_away() {
            return 0.0;
        }
        let opened = sh
            .host
            .borrow_mut()
            .open_window(url, &name, shape.map(popup_shape), base);
        sh.consume_activation();
        opened.map_or(0.0, f64::from)
    });
    def!(
        "openWindow",
        |sh, href: String, name: String, shape: Option<Vec<f64>>| {
            let Some(url) = sh.with_doc(|d| d.resolve_url(&href)) else {
                return false;
            };
            if !sh.activation() {
                sh.console(ConsoleLevel::Warn, &format!("Blocked opening '{url}' in a new window because the request was made outside a user gesture."), None);
                return false;
            }
            if sh.goes_away() {
                return false;
            }
            let initiator = sh.navigation_initiator();
            if !name.is_empty() || shape.is_some() {
                sh.host
                    .borrow_mut()
                    .next_window(&name, shape.map(popup_shape));
            }
            sh.host.borrow_mut().emit(EngineEvent::OpenUrl {
                url,
                disposition: Disposition::NewForegroundTab,
                post: None,
                initiator,
            });
            sh.consume_activation();
            true
        }
    );
    def!("pushState", |sh,
                       ctx: Ctx<'js>,
                       json: Option<String>,
                       href: Option<String>,
                       replace: bool|
     -> Result<()> {
        if json
            .as_ref()
            .is_some_and(|j| j.len() > MAX_HISTORY_STATE_BYTES)
        {
            return Err(dom_err(
                &ctx,
                "DataCloneError",
                "The history state object is too large.",
            ));
        }
        let current = sh.doc_url();
        let url = match href {
            Some(h) => sh.with_doc(|d| d.resolve_url(&h)).ok_or_else(|| {
                dom_err(
                    &ctx,
                    "SecurityError",
                    &format!("A history state object with URL '{h}' cannot be created."),
                )
            })?,
            None => current.clone(),
        };
        if !can_rewrite_url(&current, &url) {
            return Err(dom_err(
                &ctx,
                "SecurityError",
                &format!(
                    "A history state object with URL '{url}' cannot be created in a document with origin '{}' and URL '{current}'.",
                    current.origin().ascii_serialization()
                ),
            ));
        }
        let state: Option<std::sync::Arc<str>> = json.map(Into::into);
        let mut host = sh.host.borrow_mut();
        let mut entry = host.session_entry();
        if replace {
            entry.state = state.clone();
            entry.nav.replace(url.clone());
        } else {
            entry = entry.pushed(state.clone());
            entry.nav.push(url.clone());
        }
        host.set_session_entry(entry);
        host.document_mut().url = url.clone();
        if let Some(client) = sh.sw_client.borrow().as_ref() {
            client.moved(&url);
        }
        host.emit(EngineEvent::HistoryUpdate {
            url,
            replace,
            state,
        });
        Ok(())
    });
    // The Navigation API: `[index of the current entry, key, id, url,
    // same document, state, …]`, the entries this document may see (a frame
    // only its own: it has no place in the tab's list).
    def!("navEntries", |sh, ctx: Ctx<'js>| -> Result<Array<'js>> {
        let host = sh.host.borrow();
        let entry = host.session_entry();
        let origin = host.document().origin();
        let visible = match sh.is_frame.get() {
            true if entry.nav.current().is_some() => entry.nav.at..entry.nav.at + 1,
            true => 0..0,
            false => entry.nav.visible(&origin),
        };
        let out = Array::new(ctx.clone())?;
        out.set(0, entry.nav.at as i32 - visible.start as i32)?;
        for (i, e) in entry.nav.entries[visible].iter().enumerate() {
            out.set(5 * i + 1, nav_name(e.key))?;
            out.set(5 * i + 2, nav_name(e.id))?;
            out.set(5 * i + 3, e.url.as_str())?;
            out.set(5 * i + 4, e.document == entry.document)?;
            out.set(5 * i + 5, Nullable(e.state.as_deref()))?;
        }
        Ok(out)
    });
    def!("navReport", |sh| report_entry(
        &sh,
        &mut *sh.host.borrow_mut()
    ));
    // From now on `navigate` events are asked for, and the shell learns the
    // names of the entries this document made.
    def!("navUse", |sh| {
        if !sh.navigation_api.replace(true) {
            let mut host = sh.host.borrow_mut();
            let entry = host.session_entry();
            let start = entry.index as usize + 1 - (entry.nav.at + 1).min(entry.index as usize + 1);
            for (i, e) in entry.nav.entries.iter().enumerate() {
                host.emit(EngineEvent::NavigationEntry {
                    index: (start + i) as u32,
                    key: e.key,
                    id: e.id,
                    state: e.state.clone(),
                });
            }
        }
    });
    // The state of the current entry, or of the one the navigation to `next`
    // makes.
    def!("navState", |sh,
                      ctx: Ctx<'js>,
                      json: Option<String>,
                      next: Option<String>|
     -> Result<()> {
        if json
            .as_ref()
            .is_some_and(|j| j.len() > MAX_HISTORY_STATE_BYTES)
        {
            return Err(dom_err(
                &ctx,
                "DataCloneError",
                "The navigation state object is too large.",
            ));
        }
        let state: Option<std::sync::Arc<str>> = json.map(Into::into);
        let mut host = sh.host.borrow_mut();
        if let Some(url) = next {
            if let (Some(state), Ok(url)) = (state, Url::parse(&url)) {
                host.emit(EngineEvent::NavigationState { url, state });
            }
            return Ok(());
        }
        let mut entry = host.session_entry();
        if let Some(e) = entry.nav.current_mut() {
            e.state = state;
        }
        host.set_session_entry(entry);
        report_entry(&sh, &mut *host);
        Ok(())
    });
    // The offset the user left the current entry at (nothing: it is not
    // restored).
    def!("navScroll", |sh| {
        let entry = sh.host.borrow().session_entry();
        if entry.manual_scroll {
            return Vec::new();
        }
        vec![f64::from(entry.scroll.x), f64::from(entry.scroll.y)]
    });
    def!("historyState", |sh| {
        let state = sh.host.borrow().session_entry().state;
        Nullable(state.map(|s| s.to_string()))
    });
    def!("historyLength", |sh| sh
        .host
        .borrow()
        .session_entry()
        .length);
    // `scrollRestoration`: whether it is "manual", after setting it.
    def!("historyManual", |sh, set: Option<bool>| {
        let mut host = sh.host.borrow_mut();
        let mut entry = host.session_entry();
        if let Some(manual) = set.filter(|&m| m != entry.manual_scroll) {
            entry.manual_scroll = manual;
            host.set_session_entry(entry);
            host.emit(EngineEvent::ScrollRestoration(manual));
            return manual;
        }
        entry.manual_scroll
    });
    def!("historyGo", |sh, delta: i32| {
        if delta != 0 || crate::leave::may_go(&sh, true) {
            sh.host
                .borrow_mut()
                .emit(EngineEvent::HistoryTraverse(delta));
        }
    });

    // --- storage -------------------------------------------------------------------------------------------
    def!("storage", |sh,
                     ctx: Ctx<'js>,
                     area: u8,
                     op: u8,
                     key: String,
                     value: String|
     -> Result<Value<'js>> {
        let session = area != 0;
        // The access check: 5 is what both getters of the window ask first,
        // 8 the other kinds of site storage.
        if sh.sandboxed_origin() && op != 7 {
            let message = match (op, session) {
                (8, _) => "Access is denied for this document.".to_owned(),
                _ => format!(
                    "Failed to read the '{}' property from 'Window': The document is sandboxed and lacks the 'allow-same-origin' flag.",
                    if session {
                        "sessionStorage"
                    } else {
                        "localStorage"
                    }
                ),
            };
            return Err(dom_err(&ctx, "SecurityError", &message));
        }
        // 7: subscribe to other documents' changes (a `storage` listener);
        // never throws.
        if op == 7 {
            if let Some(origin) = local_origin(&sh) {
                sh.storage_sub(&origin);
                sh.session_sub();
            }
            return Ok(Value::new_undefined(ctx.clone()));
        }
        if op == 8 {
            return Ok(Value::new_undefined(ctx.clone()));
        }
        let origin = if session {
            String::new()
        } else {
            storage_origin(&ctx, &sh)?
        };
        let storage = sh.storage();
        let read = |f: &dyn Fn(&Area) -> Result<Value<'js>>| {
            if session {
                sh.session_area().read(f)
            } else {
                f(storage.local().area(&origin))
            }
        };
        // A change: (key, old value, new value); `None` key = cleared.
        let change = match op {
            0 => return read(&|a| Nullable(a.get(&key).map(str::to_owned)).into_js(&ctx)),
            1 => {
                let set = if session {
                    sh.session_area().write(|a| a.set(&key, &value))
                } else {
                    storage.local().set(&origin, &key, &value)
                };
                match set {
                    Ok(Change::Same) => None,
                    Ok(Change::Changed(old)) => Some((Some(key), old, Some(value))),
                    Err(QuotaExceeded) => {
                        let message = format!("Setting the value of '{key}' exceeded the quota.");
                        return Err(dom_err(&ctx, "QuotaExceededError", &message));
                    }
                }
            }
            2 => {
                let old = if session {
                    sh.session_area().write(|a| a.remove(&key))
                } else {
                    storage.local().remove(&origin, &key)
                };
                old.map(|old| (Some(key), Some(old), None))
            }
            3 => {
                let had = if session {
                    sh.session_area().write(Area::clear)
                } else {
                    storage.local().clear(&origin)
                };
                had.then_some((None, None, None))
            }
            4 => {
                let index = key.parse().unwrap_or(usize::MAX);
                return read(&|a| Nullable(a.key(index).map(str::to_owned)).into_js(&ctx));
            }
            5 => return read(&|a| (a.len() as u32).into_js(&ctx)),
            _ => return read(&|a| a.keys().into_js(&ctx)),
        };
        if let Some((key, old, new)) = change {
            let sub = if session {
                sh.session_sub()
            } else {
                storage.schedule();
                Some(sh.storage_sub(&origin))
            };
            if let Some(sub) = sub.filter(|&sub| sh.hub.has_peers(sub)) {
                let url = sh.doc_url().to_string();
                let event = crate::hub::HubEvent::Storage {
                    session,
                    key,
                    old,
                    new,
                    url,
                };
                sh.hub.post_peers(sub, event);
            }
        }
        Ok(Value::new_undefined(ctx.clone()))
    });

    install_webcrypto(ctx, n)?;
    fill_chunks(ctx, s, n)
}

/// The `crypto.subtle` natives of a document or worker realm.
pub(crate) fn install_webcrypto<'js>(ctx: &Ctx<'js>, n: &Object<'js>) -> Result<()> {
    use crate::webcrypto::Sealed as Key;
    type Sealed<'js> = rquickjs::Class<'js, Key>;
    // (Stateless: `def!` clones something.)
    let s = Rc::new(());
    define_natives!(ctx, n, s, $);
    // --- Web Crypto (`crypto.subtle`) ---------------------------------------------------------
    // Binary arguments/results travel as Latin-1 strings (`latin1`); the JS
    // chunk converts to/from typed arrays. All CNG work is synchronous here;
    // the JS side resolves the returned promise asynchronously.
    def!("keySeal", |_sh,
                     kind: String,
                     extractable: bool,
                     material: String,
                     algorithm: Vec<String>,
                     usages: Vec<String>|
     -> Key {
        let key = Key::new(&kind, extractable, latin1(&material));
        key.describe(algorithm, usages);
        key
    });
    // For one of a generated pair; a key that has them keeps its own.
    def!(
        "keyDescribe",
        |_sh, key: Sealed<'js>, algorithm: Vec<String>, usages: Vec<String>| {
            key.borrow().describe(algorithm, usages);
        }
    );
    def!("keyAlgorithm", |_sh, key: Sealed<'js>| -> Vec<String> {
        key.borrow().algorithm().to_vec()
    });
    def!("keyUsages", |_sh, key: Sealed<'js>| -> Vec<String> {
        key.borrow().usages().to_vec()
    });
    // The material, for an operation the key is for.
    def!("keyOpen", |_sh,
                     ctx: Ctx<'js>,
                     key: Sealed<'js>,
                     algorithm: String,
                     usage: String|
     -> Result<String> {
        match key.borrow().open(&algorithm, &usage) {
            Ok(material) => Ok(latin1_string(material)),
            Err(why) => Err(dom_err(&ctx, "InvalidAccessError", why)),
        }
    });
    def!("keyType", |_sh, key: Sealed<'js>| -> &'static str {
        key.borrow().kind
    });
    def!("keyExtractable", |_sh, key: Sealed<'js>| -> bool {
        key.borrow().extractable
    });
    def!("keyMaterial", |_sh, key: Sealed<'js>| -> String {
        latin1_string(key.borrow().material())
    });
    def!("randomLatin", |_sh, len: u32| -> String {
        latin1_string(&random_bytes(len.min(65536) as usize))
    });
    def!("subtleDigest", |_sh,
                          ctx: Ctx<'js>,
                          alg: String,
                          data: String|
     -> Result<String> {
        crate::webcrypto::digest(&alg, &latin1(&data))
            .map(|v| latin1_string(&v))
            .map_err(|m| dom_err(&ctx, "OperationError", &m))
    });
    def!("subtleHmac", |_sh,
                        ctx: Ctx<'js>,
                        alg: String,
                        key: String,
                        data: String|
     -> Result<String> {
        crate::webcrypto::hmac(&alg, &latin1(&key), &latin1(&data))
            .map(|v| latin1_string(&v))
            .map_err(|m| dom_err(&ctx, "OperationError", &m))
    });
    def!("subtlePbkdf2", |_sh,
                          ctx: Ctx<'js>,
                          alg: String,
                          pass: String,
                          salt: String,
                          iterations: u32,
                          len: u32|
     -> Result<String> {
        crate::webcrypto::pbkdf2(
            &alg,
            &latin1(&pass),
            &latin1(&salt),
            iterations,
            len as usize,
        )
        .map(|v| latin1_string(&v))
        .map_err(|m| dom_err(&ctx, "OperationError", &m))
    });
    def!("subtleHkdf", |_sh,
                        ctx: Ctx<'js>,
                        alg: String,
                        ikm: String,
                        salt: String,
                        info: String,
                        len: u32|
     -> Result<String> {
        crate::webcrypto::hkdf(
            &alg,
            &latin1(&ikm),
            &latin1(&salt),
            &latin1(&info),
            len as usize,
        )
        .map(|v| latin1_string(&v))
        .map_err(|m| dom_err(&ctx, "OperationError", &m))
    });
    def!("subtleAes", |_sh,
                       ctx: Ctx<'js>,
                       mode: String,
                       encrypt: bool,
                       key: String,
                       iv: String,
                       data: String,
                       aad: String|
     -> Result<String> {
        let key = latin1(&key);
        let iv = latin1(&iv);
        let data = latin1(&data);
        let aad = latin1(&aad);
        let r = match (mode.as_str(), encrypt) {
            ("AES-CBC", true) => crate::webcrypto::aes_cbc_encrypt(&key, &iv, &data),
            ("AES-CBC", false) => crate::webcrypto::aes_cbc_decrypt(&key, &iv, &data),
            ("AES-CTR", _) => crate::webcrypto::aes_ctr(&key, &iv, &data),
            ("AES-GCM", true) => crate::webcrypto::aes_gcm_encrypt(&key, &iv, &aad, &data),
            ("AES-GCM", false) => crate::webcrypto::aes_gcm_decrypt(&key, &iv, &aad, &data),
            (m, _) => {
                return Err(dom_err(
                    &ctx,
                    "NotSupportedError",
                    &format!("unsupported AES mode {m}"),
                ));
            }
        };
        r.map(|v| latin1_string(&v))
            .map_err(|m| dom_err(&ctx, "OperationError", &m))
    });
    def!("subtleAesKw", |_sh,
                         ctx: Ctx<'js>,
                         wrap: bool,
                         key: String,
                         data: String|
     -> Result<String> {
        let key = latin1(&key);
        let data = latin1(&data);
        let r = if wrap {
            crate::webcrypto::aes_kw_wrap(&key, &data)
        } else {
            crate::webcrypto::aes_kw_unwrap(&key, &data)
        };
        r.map(|v| latin1_string(&v))
            .map_err(|m| dom_err(&ctx, "OperationError", &m))
    });

    // --- Web Crypto: asymmetric keys (RSA/ECDSA/ECDH) --------------------------------------
    def!("subtleRsaGenerate", |_sh,
                               ctx: Ctx<'js>,
                               bits: u32,
                               extractable: bool|
     -> Result<Vec<Key>> {
        crate::webcrypto::rsa_generate(bits)
            .map(|pair| Key::pair(pair, extractable))
            .map_err(|m| dom_err(&ctx, "OperationError", &m))
    });
    def!("subtleEcGenerate", |_sh,
                              ctx: Ctx<'js>,
                              curve: String,
                              extractable: bool|
     -> Result<Vec<Key>> {
        crate::webcrypto::ec_generate(&curve)
            .map(|pair| Key::pair(pair, extractable))
            .map_err(|m| dom_err(&ctx, "OperationError", &m))
    });
    def!("subtleRsaSign", |_sh,
                           ctx: Ctx<'js>,
                           der: String,
                           hash_alg: String,
                           hash: String,
                           pss: bool,
                           salt: u32|
     -> Result<String> {
        crate::webcrypto::rsa_sign(&latin1(&der), &hash_alg, &latin1(&hash), pss, salt)
            .map(|v| latin1_string(&v))
            .map_err(|m| dom_err(&ctx, "OperationError", &m))
    });
    def!("subtleRsaVerify", |_sh,
                             ctx: Ctx<'js>,
                             der: String,
                             hash_alg: String,
                             hash: String,
                             sig: String,
                             pss: bool,
                             salt: u32|
     -> Result<bool> {
        crate::webcrypto::rsa_verify(
            &latin1(&der),
            &hash_alg,
            &latin1(&hash),
            &latin1(&sig),
            pss,
            salt,
        )
        .map_err(|m| dom_err(&ctx, "OperationError", &m))
    });
    def!("subtleRsaEncrypt", |_sh,
                              ctx: Ctx<'js>,
                              der: String,
                              hash_alg: String,
                              label: String,
                              data: String|
     -> Result<String> {
        crate::webcrypto::rsa_oaep(
            &latin1(&der),
            false,
            &hash_alg,
            &latin1(&label),
            &latin1(&data),
        )
        .map(|v| latin1_string(&v))
        .map_err(|m| dom_err(&ctx, "OperationError", &m))
    });
    def!("subtleRsaDecrypt", |_sh,
                              ctx: Ctx<'js>,
                              der: String,
                              hash_alg: String,
                              label: String,
                              data: String|
     -> Result<String> {
        crate::webcrypto::rsa_oaep(
            &latin1(&der),
            true,
            &hash_alg,
            &latin1(&label),
            &latin1(&data),
        )
        .map(|v| latin1_string(&v))
        .map_err(|m| dom_err(&ctx, "OperationError", &m))
    });
    def!("subtleEcSign", |_sh,
                          ctx: Ctx<'js>,
                          der: String,
                          hash: String|
     -> Result<String> {
        crate::webcrypto::ec_sign(&latin1(&der), &latin1(&hash))
            .map(|v| latin1_string(&v))
            .map_err(|m| dom_err(&ctx, "OperationError", &m))
    });
    def!("subtleEcVerify", |_sh,
                            ctx: Ctx<'js>,
                            der: String,
                            hash: String,
                            sig: String|
     -> Result<bool> {
        crate::webcrypto::ec_verify(&latin1(&der), &latin1(&hash), &latin1(&sig))
            .map_err(|m| dom_err(&ctx, "OperationError", &m))
    });
    def!("subtleEcdh", |_sh,
                        ctx: Ctx<'js>,
                        priv_der: String,
                        pub_der: String,
                        len: u32|
     -> Result<String> {
        crate::webcrypto::ecdh(&latin1(&priv_der), &latin1(&pub_der), len as usize)
            .map(|v| latin1_string(&v))
            .map_err(|m| dom_err(&ctx, "OperationError", &m))
    });
    // Only the modulus and the public exponent of a key of either kind.
    def!("subtleRsaPublic", |_sh,
                             ctx: Ctx<'js>,
                             der: String,
                             private: bool|
     -> Result<Vec<String>> {
        crate::webcrypto::rsa_parts(&latin1(&der), private)
            .map(|parts| parts.iter().take(2).map(|v| latin1_string(v)).collect())
            .map_err(|m| dom_err(&ctx, "OperationError", &m))
    });
    def!("subtleRsaParts", |_sh,
                            ctx: Ctx<'js>,
                            der: String,
                            private: bool|
     -> Result<Vec<String>> {
        crate::webcrypto::rsa_parts(&latin1(&der), private)
            .map(|v| v.iter().map(|p| latin1_string(p)).collect())
            .map_err(|m| dom_err(&ctx, "OperationError", &m))
    });
    def!("subtleRsaFromParts", |_sh,
                                ctx: Ctx<'js>,
                                parts_in: Vec<String>,
                                private: bool|
     -> Result<String> {
        let parts: Vec<Vec<u8>> = parts_in.iter().map(|v| latin1(v)).collect();
        crate::webcrypto::rsa_from_parts(&parts, private)
            .map(|v| latin1_string(&v))
            .map_err(|m| dom_err(&ctx, "OperationError", &m))
    });
    def!("subtleEcParts", |_sh,
                           ctx: Ctx<'js>,
                           der: String,
                           private: bool|
     -> Result<Vec<String>> {
        crate::webcrypto::ec_parts(&latin1(&der), private)
            .map(|v| v.iter().map(|p| latin1_string(p)).collect())
            .map_err(|m| dom_err(&ctx, "OperationError", &m))
    });
    def!("subtleEcFromParts", |_sh,
                               ctx: Ctx<'js>,
                               curve: String,
                               x: String,
                               y: String,
                               d: String|
     -> Result<String> {
        let d = latin1(&d);
        crate::webcrypto::ec_from_parts(
            &curve,
            &latin1(&x),
            &latin1(&y),
            if d.is_empty() { None } else { Some(&d) },
        )
        .map(|v| latin1_string(&v))
        .map_err(|m| dom_err(&ctx, "OperationError", &m))
    });

    Ok(())
}

/// The rest of [`fill`]: natives of lazily loaded chunks and of frames.
fn fill_chunks<'js>(ctx: &Ctx<'js>, s: &Rc<Shared>, n: &Object<'js>) -> Result<()> {
    define_natives!(ctx, n, s, $);
    // --- lazy chunks -------------------------------------------------------------------------------------------
    def!("chunk", |sh,
                   ctx: Ctx<'js>,
                   name: String,
                   internals: Object<'js>,
                   natives: Object<'js>|
     -> Result<Object<'js>> {
        let _ = &sh;
        eval_chunk(&ctx, crate::code::cache(&sh), &name, internals, natives)
    });
    // Form-control natives, built on first use (see `forms.rs`).
    def!("forms", |sh, ctx: Ctx<'js>| -> Result<Object<'js>> {
        crate::forms::install(&ctx, &sh)
    });
    // Permission natives, built when the `perm` chunk loads.
    def!("perm", |sh, ctx: Ctx<'js>| -> Result<Object<'js>> {
        crate::permissions::install(&ctx, &sh)
    });
    // Web-components / CSSOM natives, built on first use (see `wc.rs`).
    def!("wc", |sh, ctx: Ctx<'js>| -> Result<Object<'js>> {
        crate::wc::install(&ctx, &sh)
    });
    // Dedicated-worker natives, built when the `worker` chunk first loads
    // (see `worker.rs`).
    def!("worker", |sh, ctx: Ctx<'js>| -> Result<Object<'js>> {
        crate::worker::install_page(&ctx, &sh)
    });
    // Service worker container/registration natives and the shared
    // CacheStorage (the `sw` chunk and the `net` chunk's `caches`).
    def!("sw", |sh, ctx: Ctx<'js>| -> Result<Object<'js>> {
        crate::sw::install_page(&ctx, &sh)
    });
    // The CacheStorage natives live on the main object (`caches` in the `net`
    // chunk); installed by the same lazy fill.
    crate::sw::install_caches_page(ctx, n, s)?;
    // IndexedDB files and `navigator.storage.estimate()` (the `idb` chunk,
    // the `win` chunk's StorageManager).
    {
        let sh = s.clone();
        let origin = Rc::new(move || sh.origin_key().storage().map(str::to_owned))
            as Rc<dyn Fn() -> Option<String>>;
        crate::storage::install_natives(ctx, n, s.storage(), origin)?;
    }
    // Canvas 2D natives, built when the `canvas` chunk first loads (see
    // `canvas.rs`).
    def!("canvas", |sh, ctx: Ctx<'js>| -> Result<Object<'js>> {
        crate::canvas::install(&ctx, &sh)
    });
    // WebCodecs natives, built when the `codecs` chunk first loads (see
    // `codecs.rs`).
    def!("codecs", |sh, ctx: Ctx<'js>| -> Result<Object<'js>> {
        let page = sh.clone();
        let realm = crate::codecs::Realm {
            services: sh.services.clone(),
            hub: sh.hub.clone(),
            id: Rc::new(move || page.hub_realm()),
            handles: sh.canvas_handles.clone(),
            page: Some(sh.clone()),
        };
        crate::codecs::install(&ctx, realm)
    });
    // Software WebGL natives, built when the `webgl` chunk first loads (see
    // `webgl/mod.rs`).
    def!("webgl", |sh, ctx: Ctx<'js>| -> Result<Object<'js>> {
        let realm = crate::webgl::Realm {
            gl: Default::default(),
            canvas: sh.services.canvas.clone(),
            handles: sh.canvas_handles.clone(),
            deadline: sh.deadline.clone(),
            pace: sh.gl_pace.clone(),
            host: Box::new(sh.clone()),
        };
        crate::webgl::install(&ctx, realm)
    });
    // WebAssembly natives, built when the `wasm` chunk first loads (see
    // `wasm.rs`).
    def!("wasm", |sh, ctx: Ctx<'js>| -> Result<Object<'js>> {
        crate::wasm::install(&ctx, &sh)
    });
    // Media players and MSE natives, built when the `media` chunk first
    // loads (see `media.rs`).
    def!("media", |sh, ctx: Ctx<'js>| -> Result<Object<'js>> {
        crate::media::install(&ctx, &sh)
    });
    // Media stream natives, built when the `mstream` chunk first loads (see
    // `mstream.rs`).
    def!("mstream", |sh, ctx: Ctx<'js>| -> Result<Object<'js>> {
        crate::mstream::install(&ctx, &sh)
    });
    // Web Audio natives, built when the `audio` chunk first loads (see
    // `audio.rs`).
    def!("audio", |sh, ctx: Ctx<'js>| -> Result<Object<'js>> {
        crate::audio::install(ctx.clone(), &sh)
    });
    // WebSocket/EventSource natives, built when the `ws` chunk first loads
    // (see `socket.rs`).
    def!("ws", |sh, ctx: Ctx<'js>| -> Result<Object<'js>> {
        crate::socket::install(&ctx, &sh)
    });
    // WebRTC natives, built when the `rtc` chunk first loads (see `rtc.rs`).
    def!("rtc", |sh, ctx: Ctx<'js>| -> Result<Object<'js>> {
        crate::rtc::install(&ctx, &sh)
    });
    // Trusted Types natives, built when the `trusted` chunk first loads (see
    // `trusted.rs`).
    def!("trusted", |sh, ctx: Ctx<'js>| -> Result<Object<'js>> {
        crate::trusted::install(&ctx, &sh)
    });
    // XML, XPath and namespace natives, built when the `xml` chunk first
    // loads (see `webxml.rs`).
    def!("xml", |sh, ctx: Ctx<'js>| -> Result<Object<'js>> {
        crate::webxml::install(&ctx, &sh)
    });
    // The system UI language (`navigator.language`) and the ECMA-402
    // formatter natives (built when the `intl` chunk first loads).
    def!("language", |sh| {
        let _ = &sh;
        crate::intl::system_locale()
    });
    def!("intl", |sh, ctx: Ctx<'js>| -> Result<Object<'js>> {
        let _ = &sh;
        crate::intl::install(&ctx)
    });

    // --- frames (same-runtime child realms and cross-origin window proxies) --
    // The browsing context of the `<iframe>` `id`; -1: it has none yet.
    def!("frameContext", |sh, id: u32| -> f64 {
        let element = NodeId::from_index(id as usize);
        if let Some(&context) = sh.frames.borrow().get(&element) {
            return f64::from(context);
        }
        let listed = sh.host.borrow_mut().frame_list();
        let frame = listed.into_iter().find(|f| f.element == element);
        frame.and_then(|f| f.context).map_or(-1.0, f64::from)
    });
    // The window of the browsing context `id`, if it is one of this runtime or
    // script has got it before.
    def!("windowOf", |sh,
                      ctx: Ctx<'js>,
                      id: u32|
     -> Result<Value<'js>> {
        let known = || {
            sh.realms
                .window(id)
                .filter(|w| w.foreign || sh.realms.shared_of_context(id).is_some())
        };
        let mut window = known();
        if window.as_ref().is_none_or(|w| w.foreign) {
            // (Its document may be of this origin without a realm yet.)
            let start = sh.host.borrow().context_starter();
            if start.is_some_and(|start| start(id)) {
                window = known();
            }
        }
        match window.or_else(|| sh.realms.window(id)) {
            Some(window) => Ok(window.object.restore(&ctx)?.into_value()),
            None => Ok(Value::new_undefined(ctx)),
        }
    });
    // `window` stands for the browsing context `id` of another origin.
    def!("keepWindow", |sh,
                        ctx: Ctx<'js>,
                        id: u32,
                        window: Object<'js>| {
        sh.realms
            .forget_windows(|id, w| w.foreign && sh.host.borrow().context_closed(id));
        sh.realms.set_window(
            id,
            crate::shared::Window {
                object: Persistent::save(&ctx, window),
                doc: sh.doc_id,
                foreign: true,
                initial: false,
            },
        );
    });
    // --- browsing contexts, for the windows of other origins. What one does
    // is done for the document whose script called it.
    def!("context", |sh| sh.context);
    // What the browsing context `id` is connected with: 0 its parent, 1 the
    // top, 2 its opener; -1: nothing.
    def!("contextLink", |sh, id: u32, which: u8| -> f64 {
        let info = sh.host.borrow().context_info(id);
        let to = info.and_then(|info| match which {
            0 => info.parent,
            1 => Some(info.top),
            _ => info.opener,
        });
        to.map_or(-1.0, f64::from)
    });
    def!("contextClosed", |sh, id: u32| sh
        .host
        .borrow()
        .context_closed(id));
    def!("contextFrames", |sh, id: u32| -> Vec<u32> {
        let info = sh.host.borrow().context_info(id);
        info.map_or_else(Vec::new, |i| {
            i.frames.into_iter().map(|(id, _)| id).collect()
        })
    });
    // Its frame called `name`; -1: none.
    def!("contextFrame", |sh, id: u32, name: String| -> f64 {
        let info = sh.host.borrow().context_info(id);
        let frame = info.and_then(|i| {
            i.frames
                .into_iter()
                .find(|(_, n)| *n == name && !n.is_empty())
        });
        frame.map_or(-1.0, |(id, _)| f64::from(id))
    });
    // Navigate it: 0 done, 1 not allowed, 2 no valid address.
    def!("contextGo", |sh,
                       ctx: Ctx<'js>,
                       id: u32,
                       href: String,
                       replace: bool|
     -> u8 {
        let by = calling(&ctx, &sh);
        let Some(url) = by.with_doc(|d| d.resolve_url(&href)) else {
            return 2;
        };
        // (A `javascript:` URL runs in documents of the caller's origin only.)
        if url.scheme() == "javascript" {
            return 1;
        }
        let done = by.host.borrow_mut().navigate_context(id, url, replace);
        u8::from(!done)
    });
    def!("contextPost", |sh,
                         ctx: Ctx<'js>,
                         id: u32,
                         json: String,
                         target: String| {
        let by = calling(&ctx, &sh);
        let message = posted(&by, json);
        by.host.borrow_mut().post_to_context(id, message, &target);
    });
    def!("contextFocus", |sh, ctx: Ctx<'js>, id: u32| {
        calling(&ctx, &sh).host.borrow_mut().focus_context(id)
    });
    def!("focusOwnFrame", |sh| sh.host.borrow_mut().focus_own_frame());
    def!("unfocusFrame", |sh, id: u32| {
        let element = NodeId::from_index(id as usize);
        sh.host.borrow_mut().unfocus_frame(element);
    });
    // `window.close()`. A document of this runtime is asked right here.
    def!("contextClose", |sh, ctx: Ctx<'js>, id: u32| {
        let by = calling(&ctx, &sh);
        if !by.host.borrow_mut().may_close(id) {
            return;
        }
        let own = sh.realms.shared_of_context(id);
        if let Some(own) = &own
            && crate::leave::ask(own, false, true) == lumen_common::script::Leave::Stay
        {
            return;
        }
        by.host.borrow_mut().close_context(id, own.is_some());
    });
    def!("disownOpener", |sh| sh.host.borrow_mut().disown_opener());
    // The origin of the document whose script called, and an error of its
    // realm.
    def!("callerOrigin", |sh, ctx: Ctx<'js>| calling(&ctx, &sh)
        .origin()
        .ascii_serialization());
    def!("callerError", |sh,
                         ctx: Ctx<'js>,
                         name: String,
                         message: String|
     -> Result<Value<'js>> {
        let by = calling(&ctx, &sh).doc_id;
        let realm = sh.realms.linker(by).or_else(|| sh.realms.linker(sh.doc_id));
        let Some(realm) = realm else {
            return Ok(Value::new_undefined(ctx));
        };
        let make: Function = realm.internals.clone().restore(&ctx)?.get("domErr")?;
        make.call((name, message))
    });
    // `error` left the function `callback`: the window it was made in is told,
    // if that is another one (`false`: it is this one).
    def!("reportIn", |sh,
                      ctx: Ctx<'js>,
                      callback: Value<'js>,
                      error: Value<'js>|
     -> Result<bool> {
        let made_in = sh
            .realms
            .shared_for(crate::realm::of_function(&ctx, &callback));
        let other = made_in.filter(|o| o.doc_id != sh.doc_id && !o.gone.get());
        let Some(realm) = other.and_then(|o| sh.realms.linker(o.doc_id)) else {
            return Ok(false);
        };
        let report: Function = realm.internals.clone().restore(&ctx)?.get("report")?;
        report.call::<_, ()>((error,))?;
        Ok(true)
    });
    // `contentWindow` of an `about:blank` frame not started at insertion
    // (parsed or `innerHTML` iframes): its browsing context starts now.
    def!("startFrame", |sh, id: u32| !start_frames(
        &sh,
        vec![NodeId::from_index(id as usize)],
        false
    )
    .is_empty());
    def!("isProxy", |sh, value: Value<'js>| {
        let _ = &sh;
        is_proxy(&value)
    });
    // `window` stands for what `next` stood for from now on. (Each a global
    // object or a proxy: plain objects have no room for these.)
    def!("becomeWindow", |_sh,
                          ctx: Ctx<'js>,
                          window: Value<'js>,
                          next: Value<'js>| {
        crate::realm::swap(&ctx, &window, &next)
    });
    def!("frameParent", |sh, ctx: Ctx<'js>| -> Result<Value<'js>> {
        let parent = sh.parent_context.get();
        match parent.and_then(|id| sh.realms.window(id)) {
            Some(window) => Ok(window.object.restore(&ctx)?.into_value()),
            None => Ok(Value::new_undefined(ctx)),
        }
    });
    def!("frameIsFrame", |sh| sh.is_frame.get());
    // The window whose script called into this realm (`postMessage`'s
    // source), wherever it is among the documents of this runtime;
    // `undefined`: this one.
    def!("entryWindow", |sh, ctx: Ctx<'js>| -> Result<Value<'js>> {
        let caller = crate::realm::caller(&ctx)
            .and_then(|c| sh.realms.shared_for(c))
            .map(|s| s.doc_id)
            .or_else(|| sh.realms.entry());
        match caller
            .filter(|&c| c != sh.doc_id)
            .and_then(|c| window_of(&sh, c))
        {
            Some(window) => Ok(window.restore(&ctx)?.into_value()),
            None => Ok(Value::new_undefined(ctx)),
        }
    });
    // `window.frameElement` of a same-runtime frame: the parent realm's
    // wrapper of its `<iframe>` (its prototypes, methods on the parent's
    // document); `null` otherwise (cross-origin or isolated parents).
    def!("frameElement", |sh, ctx: Ctx<'js>| -> Result<Value<'js>> {
        let link = sh.frame_element.borrow().clone();
        let Some((id, parent)) = link else {
            return Ok(Value::new_null(ctx));
        };
        let wrap: Function = parent.restore(&ctx)?.get("wrap")?;
        wrap.call((id.index() as u32,))
    });
    // What the function `name` of the parent realm's internals says about
    // this frame; `undefined` if the parent does not share the runtime.
    def!("fromParent", |sh,
                        ctx: Ctx<'js>,
                        name: String|
     -> Result<Value<'js>> {
        // (The frame shows another document, or its element was inserted
        // again and has another frame.)
        let of_parent = sh.parent_doc.get().and_then(|p| sh.realms.shared_of_doc(p));
        if name == "frameKept"
            && (sh.gone.get()
                || of_parent.is_some_and(|p| !p.frame_docs.borrow().contains_key(&sh.doc_id)))
        {
            return Ok(Value::new_bool(ctx, false));
        }
        let link = sh.frame_element.borrow().clone();
        let Some((id, parent)) = link else {
            return Ok(Value::new_undefined(ctx));
        };
        let ask: Function = parent.restore(&ctx)?.get(name)?;
        ask.call((id.index() as u32,))
    });
    // A script-created parser finished this frame's document: `load` at
    // its `<iframe>` (dispatched by the parent realm, trusted).
    def!("frameLoaded", |sh, ctx: Ctx<'js>| -> Result<()> {
        let link = sh.frame_element.borrow().clone();
        let Some((id, parent)) = link else {
            return Ok(());
        };
        let dispatch: Function = parent.restore(&ctx)?.get("dispatchTrusted")?;
        dispatch.call::<_, Value>((id.index() as u32, "load", false, false, "plain"))?;
        Ok(())
    });
    def!("frameName", |sh| sh.window_name.borrow().clone());
    def!("setFrameName", |sh, name: String| {
        sh.host.borrow_mut().set_window_name(&name);
        *sh.window_name.borrow_mut() = name;
    });
    def!("frameList", |sh, ctx: Ctx<'js>| -> Result<Array<'js>> {
        let mut info = sh.host.borrow_mut().frame_list();
        sh.with_doc(|d| info.retain(|f| !d.unseen(f.element)));
        *sh.frame_names.borrow_mut() = info
            .iter()
            .filter(|f| !f.name.is_empty())
            .map(|f| f.name.clone())
            .collect();
        let own = sh.origin();
        let own = own.is_tuple().then(|| own.ascii_serialization());
        let out = Array::new(ctx.clone())?;
        for (i, frame) in info.into_iter().enumerate() {
            let o = Object::new(ctx.clone())?;
            o.set("element", frame.element.index() as u32)?;
            o.set("name", frame.name)?;
            // Of this document's origin, reachable from here or not. Where
            // another site's frame went is not for script to know.
            let same = frame.same_origin || own.as_ref() == Some(&frame.origin);
            o.set("match", same)?;
            o.set("url", if same { frame.url.as_str() } else { "" })?;
            o.set("origin", frame.origin)?;
            o.set("sameOrigin", frame.same_origin)?;
            o.set("loaded", frame.loaded)?;
            out.set(i, o)?;
        }
        Ok(out)
    });
    def!("docId", |sh| sh.doc_id);
    def!("adopt", |sh,
                   ctx: Ctx<'js>,
                   doc: u32,
                   raw: u32|
     -> Result<Array<'js>> {
        let out = Array::new(ctx.clone())?;
        if doc == sh.doc_id {
            return Ok(out);
        }
        let Some(source) = sh.realms.host(doc) else {
            return Ok(out);
        };
        let id = NodeId::from_index(raw as usize);
        if let Some(from) = sh.realms.shared_of_doc(doc) {
            crate::leave::removing(&from, &[id]);
        }
        let map = {
            let src = source.borrow();
            let mut dst = sh.host.borrow_mut();
            dst.document_mut().clone_foreign(src.document(), id)
        };
        if map.is_empty() {
            return Ok(out);
        }
        source.borrow_mut().document_mut().detach(id);
        for (i, (old, new)) in map.into_iter().enumerate() {
            let pair = Array::new(ctx.clone())?;
            pair.set(0, old.index() as u32)?;
            pair.set(1, new.index() as u32)?;
            out.set(i, pair)?;
        }
        Ok(out)
    });
    def!("importForeign", |sh, doc: u32, raw: u32| -> u32 {
        if doc == sh.doc_id {
            return raw;
        }
        let Some(source) = sh.realms.host(doc) else {
            return 0;
        };
        let id = NodeId::from_index(raw as usize);
        let map = {
            let src = source.borrow();
            let mut dst = sh.host.borrow_mut();
            dst.document_mut().clone_foreign(src.document(), id)
        };
        map.first().map_or(0, |(_, new)| new.index() as u32)
    });

    // Nodes keep the prototypes of the realm that made them when another
    // realm's document adopts them (`realm.rs`; `realmHook` is eager).
    def!("markAdopted", |_sh, node: Value<'js>| {
        crate::realm::mark_adopted(&node)
    });
    def!("askRealm", |_sh,
                      ctx: Ctx<'js>,
                      doc: u32,
                      question: Value<'js>|
     -> Result<Value<'js>> {
        crate::realm::ask(&ctx, doc, &question)
    });

    def!("askRealms", |_sh,
                       ctx: Ctx<'js>,
                       question: Value<'js>|
     -> Result<Value<'js>> {
        crate::realm::ask_others(&ctx, &question)
    });

    Ok(())
}
