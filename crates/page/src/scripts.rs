//! Script loading (PLAN.md §8.2 steps 3–7): parse first, then run parser
//! scripts in document order — blocking classic scripts, then `defer` and
//! module scripts, `DOMContentLoaded`, then `async` scripts in
//! fetch-completion order — plus `document.write` output and the HTML
//! parser wrapper that marks fragment-parsed scripts "already started".
//! Each script runs as soon as it and the ones before it are fetched; the
//! engine's loop goes on in between (`load.rs`).

use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::iter;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Instant;

use encoding_rs::Encoding;
use lumen_common::Url;
use lumen_common::csp::Inline;
use lumen_common::dom::{Document, ElementData, HtmlParser, NodeId};
use lumen_common::net::{Credentials, Destination, Mode};
use lumen_common::script::{DomEvent, EventTarget, ImportFetcher, ScriptContext};

use crate::css;
use crate::engine::Engine;
use crate::load::{FIRST_FRAME_DELAY, Jobs, Load, SCRIPT_BUDGET};
use crate::loader::{Asker, FetchCx, InsertedBy};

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
    /// A parser-inserted classic script runs: `document.write` adds to the
    /// document.
    pub writer: bool,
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
/// ([`Document::is_writing`]) run next, all others are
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

    fn parse_beginning(&self, html: &str, url: &Url) -> Document {
        self.inner.parse_beginning(html, url)
    }

    fn parse_fragment(&self, doc: &mut Document, context: NodeId, html: &str) -> Vec<NodeId> {
        let nodes = self.inner.parse_fragment(doc, context, html);
        self.mark(doc, context, &nodes);
        nodes
    }

    fn parse_fragment_with_shadows(
        &self,
        doc: &mut Document,
        context: NodeId,
        html: &str,
    ) -> Vec<NodeId> {
        let nodes = self.inner.parse_fragment_with_shadows(doc, context, html);
        self.mark(doc, context, &nodes);
        nodes
    }

    fn serialize(&self, doc: &Document, node: NodeId, include_node: bool) -> String {
        self.inner.serialize(doc, node, include_node)
    }

    fn serialize_with_shadows(
        &self,
        doc: &Document,
        node: NodeId,
        serializable: bool,
        roots: &[NodeId],
    ) -> String {
        self.inner
            .serialize_with_shadows(doc, node, serializable, roots)
    }
}

impl MarkingParser {
    fn mark(&self, doc: &mut Document, context: NodeId, nodes: &[NodeId]) {
        doc.vet_parsed(nodes, Some(context));
        let scripts: Vec<NodeId> = nodes
            .iter()
            .flat_map(|&n| iter::once(n).chain(doc.shadow_including_descendants(n)))
            .filter(|&n| doc.element(n).is_some_and(|e| e.is_script()))
            .collect();
        if !scripts.is_empty() {
            let mut marks = lock(&self.marks);
            if doc.is_writing() {
                marks.written.extend(scripts);
            } else {
                marks.started.extend(scripts);
            }
        }
    }
}

/// The document's `<script>` elements in tree order.
fn script_elements(doc: &Document) -> impl Iterator<Item = NodeId> + '_ {
    doc.descendants(NodeId::ROOT)
        .filter(|&n| doc.element(n).is_some_and(ElementData::is_script))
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
    // Video players ask which codecs there are as soon as they run.
    let asks = ["isTypeSupported", "canPlayType", "decodingInfo"];
    if asks.iter().any(|name| text.contains(name)) {
        cx.media.prepare();
    }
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
    for node in script_elements(doc) {
        if doc.element(node).is_none_or(|e| e.script_src().is_some()) {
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
    /// `source` is final: nothing (more) to fetch.
    fetched: bool,
    /// What a module imports is there, too.
    linked: bool,
    /// Inside `<head>`.
    in_head: bool,
    /// How many scripts wrote it (`document.write` output of a written
    /// script).
    depth: usize,
    /// File line of an inline script's first line (1 when unknown).
    line: u32,
    /// [`ParserRun::prepare`] was there.
    prepared: bool,
}

impl ParserScript {
    fn new(doc: &Document, node: NodeId, by: InsertedBy) -> Option<ParserScript> {
        let el = doc.element(node)?;
        let kind = script_kind(el)?;
        if kind == ScriptKind::Classic && el.has_attr("nomodule") {
            return None;
        }
        let src = el.script_src().map(|s| match kind {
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
            fetched: !matches!(src, Some(Some(_))),
            linked: kind != ScriptKind::Module,
            in_head: doc
                .ancestors(node)
                .any(|a| doc.element(a).is_some_and(|e| e.is("head"))),
            src,
            fetch: ScriptFetch::of(doc, node, kind, by)?,
            depth: 0,
            line: 1,
            prepared: false,
        })
    }

    fn external(&self) -> bool {
        self.src.is_some()
    }

    /// It can run (or its fetch failed).
    fn runnable(&self) -> bool {
        self.fetched && (self.linked || self.source.is_none())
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

/// The fetch of an external script, or the compilation of an inline one.
enum ScriptJob {
    Fetch {
        url: Url,
        fetch: ScriptFetch,
        classic: bool,
    },
    Compile(String),
}

/// The parser scripts of the document being loaded.
pub(crate) struct ParserRun {
    scripts: Vec<ParserScript>,
    /// What runs in order (indices into `scripts`): blocking scripts, then
    /// deferred ones; `document.write` output comes in front.
    order: VecDeque<usize>,
    /// Fetched `async` scripts in completion order.
    arrived: VecDeque<usize>,
    /// `async` scripts still being fetched.
    awaited: usize,
    /// How many nodes the parser made (in document order; scripts add more).
    parsed: usize,
    /// The script engine woke the page: a module may have its imports.
    pub(crate) woken: bool,
    /// The blocking script of the document that ran last.
    reached: Option<NodeId>,
    jobs: Jobs<ScriptJob, Option<ScriptSource>>,
    /// Fetches the imports of the module scripts that arrive, also while the
    /// tab thread waits for those of another. Import maps say where imports
    /// are and what they have to be, so it is there only after them.
    imports: Arc<OnceLock<ImportFetcher>>,
    /// The document has a script context for them.
    runs: bool,
    /// The document's resource hints got their `load` events.
    hinted: bool,
    /// A sheet of the document's own links has to come in first.
    awaits_sheet: bool,
    /// The page had its chance to show before the scripts that do not keep it
    /// from that.
    pub(crate) shown: bool,
    /// `document.readyState` is `interactive`.
    interactive: bool,
    /// `DOMContentLoaded` was dispatched (or there was nothing to run).
    pub(crate) content_loaded: bool,
    pub(crate) started: Instant,
}

impl ParserRun {
    /// The document's scripts: the blocking ones, the deferred, the `async`.
    fn in_order(&self) -> Vec<usize> {
        let mut all: Vec<usize> = (0..self.scripts.len()).collect();
        all.sort_by_key(|&i| {
            let script = &self.scripts[i];
            (script.runs_async(), !script.blocking())
        });
        all
    }

    /// Queue what `scripts[index]` needs before it can run. Classic scripts
    /// are compiled off the tab thread as soon as their text is known.
    fn prepare(&mut self, index: usize) {
        let script = &mut self.scripts[index];
        if std::mem::replace(&mut script.prepared, true) {
            return;
        }
        let classic = script.kind == ScriptKind::Classic;
        let job = match (&script.src, &script.source) {
            (Some(Some(url)), _) => ScriptJob::Fetch {
                url: url.clone(),
                fetch: script.fetch.clone(),
                classic,
            },
            (None, Some(source)) if classic => {
                ScriptJob::Compile(at_line(&source.text, script.line).into_owned())
            }
            _ => return,
        };
        self.jobs.push(index, job);
    }

    /// Take over the fetches that ended.
    fn collect(&mut self) {
        while let Some((index, source)) = self.jobs.take() {
            // (There are none if the document got no context.)
            let Some(script) = self.scripts.get_mut(index) else {
                continue;
            };
            if script.fetched {
                continue; // an inline script was compiled
            }
            script.source = source;
            script.fetched = true;
            // (The helper may have been done before `imports` was there;
            // asking twice does nothing.)
            if script.kind == ScriptKind::Module
                && let (Some(imports), Some(source), Some(Some(url))) =
                    (self.imports.get(), &script.source, &script.src)
            {
                imports(Some(&source.text), url, script.fetch.asker.nonce());
            }
            if script.runs_async() {
                self.awaited -= 1;
                self.arrived.push_back(index);
            }
        }
    }

    /// Whether an import map has to run yet.
    fn awaits_map(&self) -> bool {
        (self.order.iter()).any(|&i| self.scripts[i].kind == ScriptKind::ImportMap)
    }

    /// The place in `arrived` of the `async` script to run now, before the
    /// next one of `order`: they run when they arrive, unless the parser has
    /// not got to them or goes on right away. Once it is through and nothing
    /// is deferred, `DOMContentLoaded` comes first (Samsung's videos are made
    /// in it, for what the `async` ones do with them).
    fn next_async(&self) -> Option<usize> {
        if self.order.is_empty() && !self.content_loaded && !self.awaits_sheet {
            return None;
        }
        let parsing = self.order.front().map(|&next| &self.scripts[next]);
        match parsing.filter(|next| next.blocking()) {
            Some(next) if next.fetched => None,
            Some(_) => (self.arrived.iter())
                .position(|&i| self.scripts[i].runnable() && !self.before(self.scripts[i].node)),
            None => (self.arrived.iter()).position(|&i| self.scripts[i].runnable()),
        }
    }

    /// The page may show, and what runs next is more than a few lines in the
    /// document. (Those run on the way, as in every browser: they often choose
    /// the page's colours.)
    fn takes_time(&self) -> bool {
        const FEW: usize = 4 << 10;
        let next = match self.next_async() {
            Some(at) => self.arrived.get(at),
            None => self.order.front(),
        };
        next.is_some_and(|&next| {
            let script = &self.scripts[next];
            let long = |s: &ScriptSource| s.text.len() > FEW;
            !self.blocks_rendering()
                && (script.external()
                    || script.kind == ScriptKind::Module
                    || script.source.as_ref().is_some_and(long))
        })
    }

    /// Something can be done without waiting.
    pub(crate) fn ready(&self) -> bool {
        self.jobs.ready()
            || self.woken
            || self.next_async().is_some()
            || match self.order.front() {
                _ if self.awaits_sheet => false,
                Some(&next) => self.scripts[next].runnable(),
                None => !self.content_loaded || (self.awaited == 0 && self.arrived.is_empty()),
            }
    }

    /// The script an incremental parser would wait for now: it has not seen
    /// what comes after.
    fn parser_at(&self) -> Option<NodeId> {
        let next = &self.scripts[*self.order.front()?];
        match next.depth {
            _ if !next.blocking() => None,
            0 => Some(next.node),
            _ => self.reached,
        }
    }

    /// Whether the parser waits for a script before `node`.
    pub(crate) fn before(&self, node: NodeId) -> bool {
        node.index() < self.parsed && self.parser_at().is_some_and(|at| at < node)
    }

    /// Whether the parser waits for a script at all.
    pub(crate) fn blocked(&self) -> bool {
        self.parser_at().is_some()
    }

    /// The next script blocks the parser before `<body>`.
    pub(crate) fn blocks_rendering(&self) -> bool {
        self.order.front().is_some_and(|&next| {
            let script = &self.scripts[next];
            script.in_head && script.blocking()
        })
    }
}

impl Engine {
    /// Step 3 for a freshly parsed document: collect its parser scripts and
    /// start fetching them, beside the style sheets (the `async` ones, which
    /// nothing waits for, last).
    pub(crate) fn collect_scripts(
        &self,
        doc: &Document,
        cx: FetchCx,
        encoding: &'static Encoding,
        lines: &HashMap<NodeId, u32>,
        scripting: bool,
    ) -> ParserRun {
        let service = cx.script.clone();
        let doc_url = doc.url.clone();
        let imports: Arc<OnceLock<ImportFetcher>> = Arc::default();
        let fetcher = imports.clone();
        let mut run = ParserRun {
            scripts: Vec::new(),
            order: VecDeque::new(),
            arrived: VecDeque::new(),
            awaited: 0,
            parsed: 0,
            woken: false,
            reached: None,
            jobs: Jobs::new(self.wake.clone(), move |job| match job {
                ScriptJob::Fetch {
                    url,
                    fetch,
                    classic,
                } => {
                    let source = fetch_script(&cx, &url, &fetch, encoding);
                    if classic && let (Some(source), Some(service)) = (&source, &service) {
                        service.precompile_classic(&source.text, &url, true, false);
                    }
                    if !classic && let (Some(source), Some(imports)) = (&source, fetcher.get()) {
                        imports(Some(&source.text), &url, fetch.asker.nonce());
                    }
                    source
                }
                ScriptJob::Compile(text) => {
                    if let Some(service) = &service {
                        service.precompile_classic(&text, &doc_url, false, false);
                    }
                    None
                }
            }),
            imports,
            runs: false,
            hinted: false,
            awaits_sheet: false,
            shown: false,
            interactive: false,
            content_loaded: false,
            started: Instant::now(),
        };
        if !scripting {
            return run;
        }
        run.scripts = script_elements(doc)
            .filter_map(|n| ParserScript::new(doc, n, InsertedBy::Parser))
            .map(|mut s| {
                if s.src.is_none() {
                    s.line = lines.get(&s.node).copied().unwrap_or(1);
                }
                s
            })
            .collect();
        // (A service worker wants to know the document first, and import maps
        // may say what modules have to be.)
        let service = self.services.script.as_ref();
        if !service.is_some_and(|s| s.serves(&doc.origin())) {
            let mapped = run.scripts.iter().any(|s| s.kind == ScriptKind::ImportMap);
            for i in run.in_order() {
                if !mapped || run.scripts[i].kind != ScriptKind::Module {
                    run.prepare(i);
                }
            }
        }
        run
    }

    /// Step 4 once the document is installed: a context for the scripts of
    /// `run`, and their order.
    pub(crate) fn parser_scripts(&mut self, mut run: ParserRun) -> ParserRun {
        run.started = Instant::now();
        let Some(state) = self.state() else {
            return run;
        };
        let origin = {
            let mut st = state.borrow_mut();
            run.parsed = st.doc.len();
            if !run.scripts.is_empty() {
                let nodes: Vec<NodeId> = script_elements(&st.doc).collect();
                st.started.extend(nodes);
            }
            st.doc.origin()
        };
        // (A service worker knows the documents of its origin, also those
        // without a script.)
        let service = self.services.script.as_ref();
        if service.is_some_and(|s| s.serves(&origin)) && self.ensure_context() {
            self.with_script(|ctx| ctx.run_pending(Instant::now()));
        }
        if run.scripts.is_empty() || !self.ensure_context() {
            run.scripts.clear();
            return run;
        }
        // Module scripts are fetched before the import maps run.
        if run.scripts.iter().any(|s| s.kind == ScriptKind::ImportMap) {
            let base = state.borrow().doc.base_url();
            let mut map = HashMap::new();
            for script in &mut run.scripts {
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

        run.runs = true;
        let mut last = run.in_order();
        for &i in &last {
            run.prepare(i);
        }
        let order: Vec<usize> = (last.iter().copied())
            .filter(|&i| !run.scripts[i].runs_async())
            .collect();
        run.order = order.into();
        self.parser_moves(run.parser_at(), run.parsed);
        last.retain(|&i| run.scripts[i].runs_async());
        for i in last {
            if run.scripts[i].fetched {
                run.arrived.push_back(i);
            } else {
                run.awaited += 1;
            }
        }
        if !run.awaits_map() {
            self.fetch_imports(&run);
        }
        run
    }

    /// Steps 4–7: run the parser scripts that can run, in order and for at
    /// most [`SCRIPT_BUDGET`], the `async` ones as they arrive;
    /// `readystatechange`, `DOMContentLoaded` and the first frame once the
    /// blocking and deferred ones are through. `true` when all of it is done, else
    /// the engine keeps the rest for its next turn.
    pub(crate) fn advance_scripts(&mut self, mut run: Box<ParserRun>) -> bool {
        let turn = Instant::now();
        loop {
            run.collect();
            if run.runs && run.imports.get().is_none() && !run.awaits_map() {
                self.fetch_imports(&run);
            }
            self.new_task();
            if run.runs && !run.blocked() && !std::mem::replace(&mut run.interactive, true) {
                // The parser is through; what is deferred runs next.
                let root = EventTarget::Node(NodeId::ROOT);
                self.dispatch(root, DomEvent::simple("readystatechange", false, false));
            }
            if run.runs && !run.content_loaded && !run.blocked() {
                run.awaits_sheet = self.hinted_sheets_load(&mut run);
            }
            self.link_modules(&mut run);
            // What is there shows before the first script in the body that takes
            // time, also when they are all here already.
            if run.runs
                && !self.painted
                && self.renders()
                && run.takes_time()
                && !std::mem::replace(&mut run.shown, true)
            {
                break;
            }
            let next = match (run.next_async(), run.order.front().copied()) {
                (Some(at), _) => run.arrived.remove(at),
                _ if run.awaits_sheet => break,
                (None, Some(next)) if !run.scripts[next].runnable() => break,
                (None, Some(_)) => run.order.pop_front(),
                (None, None) if !run.content_loaded => {
                    if run.runs {
                        let root = EventTarget::Node(NodeId::ROOT);
                        self.dispatch(root, DomEvent::simple("DOMContentLoaded", true, false));
                    }
                    self.document_ready();
                    run.content_loaded = true;
                    None
                }
                (None, None) if run.awaited == 0 && run.arrived.is_empty() => {
                    self.scripts_done();
                    return true;
                }
                (None, None) => break,
            };
            if let Some(next) = next {
                let script = &run.scripts[next];
                if script.depth == 0 && script.blocking() {
                    run.reached = Some(script.node);
                    self.parser_moves(run.reached, run.parsed);
                }
                let written = self.run_parser_script(&run.scripts[next]);
                run.scripts[next].source = None;
                self.report_violations();
                self.queue_written(&mut run, next, written);
                self.parser_moves(run.parser_at(), run.parsed);
            }
            // Input, timers and frames in between.
            if turn.elapsed() >= SCRIPT_BUDGET
                || (!self.painted
                    && !run.blocks_rendering()
                    && run.started.elapsed() > FIRST_FRAME_DELAY)
                || self.yields(turn)
            {
                break;
            }
        }
        self.load = Some(Load::Scripts(run));
        false
    }

    /// Look which modules have their imports (the import maps come first).
    fn link_modules(&mut self, run: &mut ParserRun) {
        run.woken = false;
        if run.blocked() {
            return;
        }
        let Some(state) = self.state() else { return };
        for &i in run.order.iter().chain(&run.arrived) {
            let script = &run.scripts[i];
            let (false, true, Some(source)) = (script.linked, script.fetched, &script.source)
            else {
                continue;
            };
            let url = match &script.src {
                Some(Some(url)) => url.clone(),
                _ => state.borrow().doc.url.clone(),
            };
            let node = Some(script.node);
            let linked = self.with_script(|ctx| ctx.module_ready(&source.text, &url, node));
            run.scripts[i].linked = linked.unwrap_or(true);
        }
    }

    /// Fetch what the module scripts of `run` import while others run, and
    /// what the document says they will: one after the other, each would wait
    /// for its own.
    fn fetch_imports(&mut self, run: &ParserRun) {
        let Some(state) = self.state() else { return };
        let Some(imports) = self.with_script(|ctx| ctx.import_fetcher()).flatten() else {
            return;
        };
        let imports = run.imports.get_or_init(|| imports);
        let document = state.borrow().doc.url.clone();
        for script in &run.scripts {
            if script.kind == ScriptKind::Module
                && let Some(source) = &script.source
            {
                let url = script.src.as_ref().and_then(Option::as_ref);
                let nonce = script.fetch.asker.nonce();
                imports(Some(&source.text), url.unwrap_or(&document), nonce);
            }
        }
        // (The page's own module scripts are on their way already.)
        let own = |url: &Url| {
            let mut all = run.scripts.iter().filter_map(|s| s.src.as_ref()?.as_ref());
            all.any(|src| src == url)
        };
        let st = state.borrow();
        for node in st.doc.descendants(NodeId::ROOT) {
            if let Some(link) = st.doc.element(node)
                && let Some(url) = css::preloaded_module(&st.doc, link)
                && !own(&url)
            {
                imports(None, &url, st.doc.usable_nonce(node));
            }
        }
    }

    /// The blocking scripts ran. Resource hints are loaded by now: those
    /// that turn into style sheets (`onload="this.rel='stylesheet'"`) block
    /// the deferred scripts, which read styles. Whether one is on its way.
    fn hinted_sheets_load(&mut self, run: &mut ParserRun) -> bool {
        let Some(state) = self.state() else {
            return false;
        };
        if !std::mem::replace(&mut run.hinted, true) {
            let hinted = {
                let mut st = state.borrow_mut();
                let before = st.tasks.len();
                st.queue_hint_events();
                st.tasks.len() > before
            };
            if hinted {
                self.run_tasks();
                state.borrow_mut().update_style();
            }
        }
        state.borrow().loader.loading_sheet_of(run.parsed)
    }

    /// The parser is at the script `at` now, which may start `<meta>`
    /// policies. What scripts asked for before that is not for them.
    fn parser_moves(&mut self, at: Option<NodeId>, parsed: usize) {
        self.show_parsed(at, parsed);
        let Some(state) = self.state() else { return };
        let Some(csp) = state.borrow().doc.csp.clone() else {
            return;
        };
        if csp.starts_by(at) {
            state.borrow_mut().update_style();
        }
        csp.parser_at(at);
    }

    /// Script sees the document up to `at` (`None`: all of it).
    fn show_parsed(&mut self, at: Option<NodeId>, parsed: usize) {
        let Some(state) = self.state() else { return };
        let nodes = state.borrow_mut().doc.parser_moves(at, parsed);
        if !nodes.is_empty() {
            self.with_script(|ctx| ctx.parser_moved(nodes));
        }
    }

    /// The load ends here: script sees what was parsed.
    pub(crate) fn parser_stops(&mut self) {
        if let Some(Load::Scripts(run)) = &self.load {
            self.show_parsed(None, run.parsed);
        }
    }

    /// The scripts in the `document.write` output of script `writer` run
    /// next, before the rest of the document's; deferred ones after them.
    fn queue_written(&mut self, run: &mut ParserRun, writer: usize, written: Vec<NodeId>) {
        let Some(state) = self.state() else { return };
        let depth = run.scripts[writer].depth + 1;
        if depth > MAX_WRITE_DEPTH {
            return;
        }
        let first = run.scripts.len();
        for node in written {
            let mut st = state.borrow_mut();
            if !st.doc.is_connected(node) || !st.started.insert(node) {
                continue;
            }
            if let Some(mut script) = ParserScript::new(&st.doc, node, InsertedBy::Write) {
                script.depth = depth;
                run.scripts.push(script);
            }
        }
        for i in (first..run.scripts.len()).rev() {
            if run.scripts[i].blocking() {
                run.order.push_front(i);
            }
        }
        for i in first..run.scripts.len() {
            let script = &run.scripts[i];
            match (script.runs_async(), script.fetched) {
                (true, false) => run.awaited += 1,
                (true, true) => run.arrived.push_back(i),
                (false, _) if script.blocking() => {}
                (false, _) => run.order.push_back(i),
            }
            if run.scripts[i].external() {
                run.prepare(i);
            }
        }
    }

    /// Run one parser script (or report its failed fetch). Returns the
    /// scripts its `document.write` output contained.
    fn run_parser_script(&mut self, script: &ParserScript) -> Vec<NodeId> {
        let Some(state) = self.state() else {
            return Vec::new();
        };
        let target = EventTarget::Node(script.node);
        let url = match &script.src {
            Some(Some(url)) => url.clone(),
            Some(None) => {
                self.dispatch(target, DomEvent::simple("error", false, false));
                return Vec::new();
            }
            None => state.borrow().doc.url.clone(),
        };
        let Some(source) = &script.source else {
            self.dispatch(target, DomEvent::simple("error", false, false));
            return Vec::new();
        };
        if script.src.is_none() && state.borrow().hiding.drops(&source.text) {
            return Vec::new();
        }
        let marks = match &self.content {
            crate::engine::Content::Page(page) => page.marks.clone(),
            _ => return Vec::new(),
        };
        // (The parser is elsewhere when an `async` one runs.)
        if script.kind == ScriptKind::Classic && !script.runs_async() {
            lock(&marks).writer = true;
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
            marks.writer = false;
            std::mem::take(&mut marks.written)
        };
        if script.external() || !fetched {
            let event = if fetched { "load" } else { "error" };
            self.dispatch(target, DomEvent::simple(event, false, false));
        }
        written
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
