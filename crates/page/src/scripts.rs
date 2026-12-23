//! Script loading (PLAN.md §8.2 steps 3–7): parse first, then run parser
//! scripts in document order — blocking classic scripts, then `defer` and
//! module scripts, `DOMContentLoaded`, then `async` scripts in
//! fetch-completion order — plus `document.write` output and the HTML
//! parser wrapper that marks fragment-parsed scripts "already started".

use std::borrow::Cow;
use std::collections::HashMap;
use std::iter;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use encoding_rs::Encoding;
use lumen_common::Url;
use lumen_common::csp::Inline;
use lumen_common::dom::{Document, ElementData, HtmlParser, NodeId};
use lumen_common::net::{Credentials, Destination, Mode};
use lumen_common::script::{DomEvent, EventTarget, ScriptContext};

use crate::engine::{Cancelled, Engine};
use crate::loader::{Asker, FetchCx, InsertedBy};

/// If running parser scripts takes longer than this, a frame is emitted
/// between two scripts so slow scripts never leave the tab blank.
pub(crate) const FIRST_FRAME_DELAY: Duration = Duration::from_millis(200);

/// Deepest nesting of `document.write` output that itself writes scripts.
const MAX_WRITE_DEPTH: usize = 16;

/// JavaScript MIME types (HTML "JavaScript MIME type essence match").
const JS_TYPES: [&str; 16] = [
    "application/ecmascript",
    "application/javascript",
    "application/x-ecmascript",
    "application/x-javascript",
    "text/ecmascript",
    "text/javascript",
    "text/javascript1.0",
    "text/javascript1.1",
    "text/javascript1.2",
    "text/javascript1.3",
    "text/javascript1.4",
    "text/javascript1.5",
    "text/jscript",
    "text/livescript",
    "text/x-ecmascript",
    "text/x-javascript",
];

/// Scripts created by fragment parsing, reported by [`MarkingParser`].
#[derive(Debug, Default)]
pub(crate) struct FragmentMarks {
    /// While a parser-inserted classic script runs: its parent, the context
    /// `document.write` output is parsed with.
    pub write_context: Option<NodeId>,
    /// `<script>`s from `innerHTML` & co.: never executed.
    pub started: Vec<NodeId>,
    /// `<script>`s from `document.write`: run right after the writer.
    pub written: Vec<NodeId>,
}

fn lock(marks: &Mutex<FragmentMarks>) -> std::sync::MutexGuard<'_, FragmentMarks> {
    marks.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The HTML parser handed to the script context. Fragment parsing reports
/// the `<script>` elements it created: those parsed for `document.write`
/// (context = the running parser script's parent) run next, all others are
/// "already started" and never run (per spec for `innerHTML`).
pub(crate) struct MarkingParser {
    pub inner: Arc<dyn HtmlParser>,
    pub marks: Arc<Mutex<FragmentMarks>>,
}

impl HtmlParser for MarkingParser {
    fn parse(
        &self,
        bytes: &[u8],
        charset_hint: Option<&str>,
        url: &Url,
        scripting: bool,
    ) -> Document {
        self.inner.parse(bytes, charset_hint, url, scripting)
    }

    fn parse_fragment(&self, doc: &mut Document, context: NodeId, html: &str) -> Vec<NodeId> {
        let nodes = self.inner.parse_fragment(doc, context, html);
        doc.vet_parsed(&nodes, Some(context));
        let scripts: Vec<NodeId> = nodes
            .iter()
            .flat_map(|&n| iter::once(n).chain(doc.descendants(n)))
            .filter(|&n| doc.element(n).is_some_and(|e| e.is("script")))
            .collect();
        if !scripts.is_empty() {
            let mut marks = lock(&self.marks);
            if marks.write_context == Some(context) {
                marks.written.extend(scripts);
            } else {
                marks.started.extend(scripts);
            }
        }
        nodes
    }

    fn serialize(&self, doc: &Document, node: NodeId, include_node: bool) -> String {
        self.inner.serialize(doc, node, include_node)
    }
}

/// What a `<script>` element is (HTML "prepare the script element" type
/// determination).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScriptKind {
    Classic,
    Module,
    /// `type=importmap`: registered with the context, in document order
    /// (always inline; a `src` fires `error`).
    ImportMap,
}

/// The kind of script `el` is; `None` not executable (data blocks,
/// templates, unknown languages).
pub(crate) fn script_kind(el: &ElementData) -> Option<ScriptKind> {
    let ty = match el.attr("type") {
        Some(t) => t.trim().to_ascii_lowercase(),
        None => match el.attr("language").filter(|l| !l.is_empty()) {
            Some(lang) => format!("text/{}", lang.trim().to_ascii_lowercase()),
            None => String::new(),
        },
    };
    if ty.is_empty() || JS_TYPES.contains(&ty.as_str()) {
        Some(ScriptKind::Classic)
    } else if ty == "module" {
        Some(ScriptKind::Module)
    } else if ty == "importmap" {
        Some(ScriptKind::ImportMap)
    } else {
        None
    }
}

/// A fetched script.
#[derive(Clone, Debug)]
pub(crate) struct ScriptSource {
    pub text: String,
    /// Its errors are not for the page (an opaque response).
    pub muted: bool,
}

/// Run `source` in `ctx` as a script of `kind`; an import map's relative
/// URLs resolve against `base` (the document's base URL). `false`: a module
/// it imports could not be loaded, it did not run.
pub(crate) fn run_script(
    ctx: &mut dyn ScriptContext,
    kind: ScriptKind,
    source: &str,
    url: &Url,
    node: Option<NodeId>,
    base: &Url,
) -> bool {
    match kind {
        ScriptKind::Classic => ctx.run_classic(source, url, node),
        ScriptKind::Module => return ctx.run_module(source, url, node),
        ScriptKind::ImportMap => ctx.register_import_map(source, base),
    }
    true
}

/// How a `<script src>` asks for its file.
#[derive(Clone, Debug)]
pub(crate) struct ScriptFetch {
    charset: Option<String>,
    /// A CORS request with these credentials: module scripts, and classic
    /// ones with `crossorigin`.
    cors: Option<Credentials>,
    /// The element has an `integrity` attribute.
    own_integrity: bool,
    asker: Asker,
}

impl ScriptFetch {
    pub fn of(
        doc: &Document,
        node: NodeId,
        kind: ScriptKind,
        by: InsertedBy,
    ) -> Option<ScriptFetch> {
        let el = doc.element(node)?;
        let cors = match el.attr("crossorigin") {
            Some(v) if v.eq_ignore_ascii_case("use-credentials") => Some(Credentials::Include),
            None if kind != ScriptKind::Module => None,
            _ => Some(Credentials::SameOrigin),
        };
        Some(ScriptFetch {
            charset: el.attr("charset").map(str::to_owned),
            cors,
            own_integrity: el.has_attr("integrity"),
            asker: Asker::of(doc, node, by),
        })
    }

    /// A module script without `integrity` has the import maps' (`map`).
    pub fn map_integrity(&mut self, kind: ScriptKind, url: &Url, map: &HashMap<String, String>) {
        if kind == ScriptKind::Module
            && !self.own_integrity
            && let Some(attr) = map.get(url.as_str())
        {
            self.asker.set_integrity(attr);
        }
    }
}

/// Whether the content security policy lets the inline script `node` with
/// this text run.
pub(crate) fn inline_allowed(doc: &Document, node: NodeId, text: &str, by: InsertedBy) -> bool {
    doc.csp.as_ref().is_none_or(|csp| {
        csp.allows_inline(
            Inline::Script {
                dynamic: by == InsertedBy::Script,
            },
            text,
            doc.usable_nonce(node),
            Some(node),
            by == InsertedBy::Parser,
            doc.url.as_str(),
        )
    })
}

/// Fetch and decode an external script: `charset` attribute →
/// `Content-Type` charset → document encoding (a BOM overrides all).
pub(crate) fn fetch_script(
    cx: &FetchCx,
    url: &Url,
    fetch: &ScriptFetch,
    fallback: &'static Encoding,
) -> Option<ScriptSource> {
    let mut request = cx.request(&fetch.asker, url, Destination::Script);
    if let Some(credentials) = fetch.cors {
        request.mode = Mode::Cors;
        request.credentials = credentials;
    }
    let response = cx.send(request)?;
    let label = |l: &str| Encoding::for_label(l.trim().as_bytes());
    let encoding = fetch
        .charset
        .as_deref()
        .and_then(label)
        .or_else(|| response.charset().and_then(label))
        .unwrap_or(fallback);
    let (text, _, _) = encoding.decode(&response.body);
    Some(ScriptSource {
        text: text.into_owned(),
        muted: response.tainting.is_opaque(),
    })
}

/// The 1-based file line on which the text of each inline `<script>`
/// starts. Script text is raw text, so it appears verbatim in the decoded
/// source (after newline normalization) right between a `<script …>` start
/// tag and a `</script` end tag; scripts are searched for in document order.
/// Scripts not found (empty, `<` inside the start tag's attributes, or a
/// source decoded differently) are left out.
pub(crate) fn inline_script_lines(doc: &Document, html: &str) -> HashMap<NodeId, u32> {
    let html: Cow<'_, str> = if html.contains('\r') {
        Cow::Owned(html.replace("\r\n", "\n").replace('\r', "\n"))
    } else {
        Cow::Borrowed(html)
    };
    let mut lines = HashMap::new();
    let (mut from, mut counted, mut line) = (0, 0, 1);
    for node in doc.elements_by_tag("script") {
        if doc.element(node).is_none_or(|e| e.has_attr("src")) {
            continue;
        }
        let text = doc.text_content(node);
        if text.is_empty() {
            continue;
        }
        let found = html[from..]
            .match_indices(text.as_str())
            .map(|(i, _)| from + i)
            .find(|&start| {
                let before = &html[..start];
                let tag = before.rfind('<').map_or("", |lt| &before[lt..]);
                before.ends_with('>')
                    && is_script_tag(tag, "<script")
                    && is_script_tag(&html[start + text.len()..], "</script")
            });
        let Some(start) = found else { continue };
        line += html[counted..start].matches('\n').count();
        counted = start;
        from = start + text.len();
        lines.insert(node, u32::try_from(line).unwrap_or(u32::MAX));
    }
    lines
}

/// `s` starts with `prefix` (ASCII case-insensitively), then a tag-name end.
fn is_script_tag(s: &str, prefix: &str) -> bool {
    s.get(..prefix.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(prefix))
        && s[prefix.len()..].starts_with(|c: char| c.is_ascii_whitespace() || c == '>' || c == '/')
}

/// `source` preceded by enough newlines that its first line is reported as
/// file line `line` (QuickJS has no line-offset option).
fn at_line(source: &str, line: u32) -> Cow<'_, str> {
    match line {
        0 | 1 => Cow::Borrowed(source),
        n => {
            let pad = n as usize - 1;
            let mut s = String::with_capacity(pad + source.len());
            s.extend(iter::repeat_n('\n', pad));
            s.push_str(source);
            Cow::Owned(s)
        }
    }
}

/// A parser-inserted script (collected after the parse, step 3).
pub(crate) struct ParserScript {
    node: NodeId,
    kind: ScriptKind,
    is_async: bool,
    defer: bool,
    /// `Some(None)`: a `src` attribute that does not resolve.
    src: Option<Option<Url>>,
    fetch: ScriptFetch,
    /// Inline text, or the fetched source (`None`: fetch failed).
    source: Option<ScriptSource>,
    /// Fetch completion order (external scripts).
    seq: usize,
    /// File line of an inline script's first line (1 when unknown).
    line: u32,
}

impl ParserScript {
    fn new(doc: &Document, node: NodeId, by: InsertedBy) -> Option<ParserScript> {
        let el = doc.element(node)?;
        let kind = script_kind(el)?;
        if kind == ScriptKind::Classic && el.has_attr("nomodule") {
            return None;
        }
        let src = el.attr("src").map(|s| match kind {
            // External import maps are not supported by any browser.
            ScriptKind::ImportMap => None,
            _ => doc.resolve_url(s).filter(|_| !s.trim().is_empty()),
        });
        let source = src.is_none().then(|| ScriptSource {
            text: doc.text_content(node),
            muted: false,
        });
        if let Some(source) = &source
            && !inline_allowed(doc, node, &source.text, by)
        {
            return None;
        }
        Some(ParserScript {
            node,
            kind,
            is_async: el.has_attr("async"),
            defer: el.has_attr("defer"),
            source,
            src,
            fetch: ScriptFetch::of(doc, node, kind, by)?,
            seq: 0,
            line: 1,
        })
    }

    fn external(&self) -> bool {
        self.src.is_some()
    }

    /// Step 4: classic, not (external and async/defer); import maps (they
    /// must precede the modules that use them).
    fn blocking(&self) -> bool {
        match self.kind {
            ScriptKind::Classic => !(self.external() && (self.is_async || self.defer)),
            ScriptKind::Module => false,
            ScriptKind::ImportMap => true,
        }
    }

    /// Step 7: external async classic; async modules (inline too).
    fn runs_async(&self) -> bool {
        self.is_async
            && match self.kind {
                ScriptKind::Classic => self.external(),
                ScriptKind::Module => true,
                ScriptKind::ImportMap => false,
            }
    }
}

impl Engine {
    /// Steps 3–6 for a freshly installed document: collect and fetch the
    /// parser scripts (≤ 6 in parallel), run blocking ones, then deferred
    /// and module ones (a frame between two scripts once 200 ms passed),
    /// then `readystatechange` + `DOMContentLoaded`. Returns the `async`
    /// scripts in fetch-completion order (step 7, run after the first frame).
    pub(crate) fn run_parser_scripts(
        &mut self,
        cx: &FetchCx,
        encoding: &'static Encoding,
        lines: &HashMap<NodeId, u32>,
    ) -> Result<Vec<ParserScript>, Cancelled> {
        let Some(state) = self.state() else {
            return Ok(Vec::new());
        };
        let mut scripts = {
            let mut st = state.borrow_mut();
            let doc = &st.doc;
            let nodes: Vec<NodeId> = doc.elements_by_tag("script").collect();
            st.started.extend(nodes.iter().copied());
            let doc = &st.doc;
            nodes
                .into_iter()
                .filter_map(|n| ParserScript::new(doc, n, InsertedBy::Parser))
                .map(|mut s| {
                    if s.src.is_none() {
                        s.line = lines.get(&s.node).copied().unwrap_or(1);
                    }
                    s
                })
                .collect::<Vec<_>>()
        };
        if scripts.is_empty() || !self.ensure_context() {
            return Ok(Vec::new());
        }

        // Module scripts are fetched before the import maps run.
        if scripts.iter().any(|s| s.kind == ScriptKind::ImportMap) {
            let base = state.borrow().doc.base_url();
            let mut map = HashMap::new();
            for script in &mut scripts {
                if script.kind != ScriptKind::ImportMap {
                    if let Some(Some(url)) = &script.src {
                        script.fetch.map_integrity(script.kind, url, &map);
                    }
                } else if let Some(source) = &script.source {
                    let found = self
                        .with_script(|ctx| ctx.import_map_integrity(&source.text, &base))
                        .unwrap_or_default();
                    for (url, integrity) in found {
                        map.entry(url).or_insert(integrity);
                    }
                }
            }
            state.borrow_mut().module_integrity = map;
        }

        // Classic scripts start compiling off this thread as soon as their
        // text is known (external ones on arrival), while this thread runs
        // the scripts before them.
        let doc_url = state.borrow().doc.url.clone();
        let completed = AtomicUsize::new(1);
        let fetched = self.parallel(scripts.len(), |i| {
            let script = &scripts[i];
            let classic = script.kind == ScriptKind::Classic;
            match &script.src {
                Some(Some(url)) => {
                    let source = fetch_script(cx, url, &script.fetch, encoding);
                    let seq = completed.fetch_add(1, Ordering::Relaxed);
                    if classic && let (Some(source), Some(service)) = (&source, &cx.script) {
                        service.precompile_classic(&source.text, url, true, false);
                    }
                    (source, seq)
                }
                Some(None) => (None, 0),
                None => {
                    if classic && let (Some(text), Some(service)) = (&script.source, &cx.script) {
                        let text = at_line(&text.text, script.line);
                        service.precompile_classic(&text, &doc_url, false, false);
                    }
                    (None, 0)
                }
            }
        })?;
        for (script, (source, seq)) in scripts.iter_mut().zip(fetched) {
            if script.external() {
                script.source = source;
                script.seq = seq;
            }
        }

        let mut last_frame = Instant::now();
        let (blocking, rest): (Vec<_>, Vec<_>) =
            scripts.into_iter().partition(ParserScript::blocking);
        let (mut asynchronous, deferred): (Vec<_>, Vec<_>) =
            rest.into_iter().partition(ParserScript::runs_async);
        for script in blocking.iter().chain(&deferred) {
            if last_frame.elapsed() > FIRST_FRAME_DELAY {
                self.render(true);
                last_frame = Instant::now();
            }
            self.run_parser_script(script, 0);
            self.report_violations();
            self.checkpoint()?;
        }

        let root = EventTarget::Node(NodeId::ROOT);
        self.dispatch(root, DomEvent::simple("readystatechange", false, false));
        self.dispatch(root, DomEvent::simple("DOMContentLoaded", true, false));
        self.checkpoint()?;
        asynchronous.sort_by_key(|s| s.seq);
        Ok(asynchronous)
    }

    /// Run one parser script (or report its failed fetch), then the scripts
    /// its `document.write` output contained, in order.
    pub(crate) fn run_parser_script(&mut self, script: &ParserScript, depth: usize) {
        let Some(state) = self.state() else { return };
        let target = EventTarget::Node(script.node);
        let url = match &script.src {
            Some(Some(url)) => url.clone(),
            Some(None) => {
                self.dispatch(target, DomEvent::simple("error", false, false));
                return;
            }
            None => state.borrow().doc.url.clone(),
        };
        let Some(source) = &script.source else {
            self.dispatch(target, DomEvent::simple("error", false, false));
            return;
        };
        let marks = match &self.content {
            crate::engine::Content::Page(page) => page.marks.clone(),
            _ => return,
        };
        if script.kind == ScriptKind::Classic {
            lock(&marks).write_context = state.borrow().doc.node(script.node).parent();
        }
        let node = Some(script.node);
        let muted = source.muted;
        let source = at_line(&source.text, script.line);
        let base = state.borrow().doc.base_url();
        let fetched = self.with_script(|ctx| {
            if muted {
                ctx.mute_script(&url);
            }
            run_script(ctx, script.kind, &source, &url, node, &base)
        });
        let fetched = fetched.unwrap_or(true);
        let written = {
            let mut marks = lock(&marks);
            marks.write_context = None;
            std::mem::take(&mut marks.written)
        };
        if script.external() || !fetched {
            let event = if fetched { "load" } else { "error" };
            self.dispatch(target, DomEvent::simple(event, false, false));
        }
        for node in written {
            if depth >= MAX_WRITE_DEPTH {
                break;
            }
            let next = {
                let mut st = state.borrow_mut();
                if !st.doc.is_connected(node) || !st.started.insert(node) {
                    continue;
                }
                let Some(mut next) = ParserScript::new(&st.doc, node, InsertedBy::Write) else {
                    continue;
                };
                if let Some(Some(url)) = &next.src {
                    // Written external scripts block like parser scripts.
                    let cx = st.loader.cx().clone();
                    next.source = fetch_script(&cx, url, &next.fetch, st.encoding);
                }
                next
            };
            self.run_parser_script(&next, depth + 1);
        }
    }

    /// Step 7: `async` scripts in fetch-completion order.
    pub(crate) fn run_async_scripts(
        &mut self,
        scripts: Vec<ParserScript>,
    ) -> Result<(), Cancelled> {
        for script in &scripts {
            self.run_parser_script(script, 0);
            self.checkpoint()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use lumen_common::dom::Attribute;

    use super::*;

    fn el(attrs: &[(&str, &str)]) -> ElementData {
        ElementData::new(
            "script",
            attrs.iter().map(|(k, v)| Attribute::new(*k, *v)).collect(),
        )
    }

    #[test]
    fn script_kinds() {
        use ScriptKind::*;
        assert_eq!(script_kind(&el(&[])), Some(Classic));
        assert_eq!(script_kind(&el(&[("type", "")])), Some(Classic));
        assert_eq!(
            script_kind(&el(&[("type", " Text/JavaScript ")])),
            Some(Classic)
        );
        assert_eq!(script_kind(&el(&[("type", "module")])), Some(Module));
        assert_eq!(script_kind(&el(&[("type", "ImportMap")])), Some(ImportMap));
        assert_eq!(script_kind(&el(&[("type", "text/template")])), None);
        assert_eq!(script_kind(&el(&[("type", "application/json")])), None);
        assert_eq!(
            script_kind(&el(&[("language", "javascript")])),
            Some(Classic)
        );
        assert_eq!(script_kind(&el(&[("language", "vbscript")])), None);
    }
}
