//! The browser's own scripts as realms run them, piece by piece: their text,
//! and the bytecode `build.rs` makes of it. (That is a part of both: what is
//! compiled there is found here under the same [`key`].)

use std::hash::{DefaultHasher, Hash, Hasher};

use rquickjs::{Ctx, Error, Result, qjs};

/// Compile functions without a copy of their text (the generated bindings
/// have the flag under its old name).
pub(crate) const JS_EVAL_FLAG_STRIP_SOURCE: u32 = qjs::JS_EVAL_FLAG_UNUSED;

/// How a piece is made and run.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub(crate) enum Kind {
    /// The first script of a realm, strict.
    Prelude,
    Chunk,
    /// A piece of a chunk; what a worker puts around it has this digest.
    Part(u64),
}

/// What finds the bytecode of the piece `name`.
pub(crate) fn key(name: &str, kind: Kind) -> u64 {
    let mut h = DefaultHasher::new();
    "own".hash(&mut h);
    name.hash(&mut h);
    kind.hash(&mut h);
    h.finish()
}

pub(crate) fn digest(text: &str) -> u64 {
    let mut h = DefaultHasher::new();
    h.write(text.as_bytes());
    h.finish()
}

/// Compiled, owned by the caller.
pub(crate) fn compile(ctx: &Ctx<'_>, name: &str, kind: Kind, text: &str) -> Result<qjs::JSValue> {
    let file = std::ffi::CString::new(format!("lumen:{name}"))?;
    let mut input = Vec::with_capacity(text.len() + 1);
    input.extend_from_slice(text.as_bytes());
    input.push(0);
    let mut flags =
        qjs::JS_EVAL_TYPE_GLOBAL | qjs::JS_EVAL_FLAG_COMPILE_ONLY | JS_EVAL_FLAG_STRIP_SOURCE;
    if kind == Kind::Prelude {
        flags |= qjs::JS_EVAL_FLAG_STRICT;
    }
    // SAFETY: `ctx` is live and its runtime lock held; `input` and `file`
    // are NUL-terminated and outlive the call. The result is an owned value
    // or the exception marker, which owns nothing.
    unsafe {
        let code = qjs::JS_Eval(
            ctx.as_raw().as_ptr(),
            input.as_ptr().cast(),
            text.len() as _,
            file.as_ptr(),
            flags as i32,
        );
        if qjs::JS_IsException(code) {
            return Err(Error::Exception);
        }
        Ok(code)
    }
}

/// `code`, which stays the caller's, as bytecode.
pub(crate) fn write_bytecode(ctx: &Ctx<'_>, code: qjs::JSValue) -> Option<Vec<u8>> {
    let raw = ctx.as_raw().as_ptr();
    let mut size = 0;
    // SAFETY: `ctx` is live and its runtime lock held; `code` is a live
    // function object. The buffer is the caller's: copied, then freed with
    // the context's allocator.
    let bytes = unsafe {
        let flags = qjs::JS_WRITE_OBJ_BYTECODE as i32;
        let buf = qjs::JS_WriteObject(raw, &mut size, code, flags);
        if buf.is_null() {
            None
        } else {
            let bytes = std::slice::from_raw_parts(buf, size as usize).to_vec();
            qjs::js_free(raw, buf.cast());
            Some(bytes)
        }
    };
    if bytes.is_none() {
        let _ = ctx.catch();
    }
    bytes
}

/// One of the scripts.
pub(crate) struct Piece {
    pub name: String,
    pub kind: Kind,
    pub text: String,
}

/// All of them: those of pages, and those only workers run.
pub(crate) fn pieces(ctx: &Ctx<'_>) -> (Vec<Piece>, Vec<Piece>) {
    let piece = |name: &str, kind, text| Piece {
        name: name.to_owned(),
        kind,
        text,
    };
    let mut pages = vec![
        piece("prelude", Kind::Prelude, prelude_text()),
        piece("primordials", Kind::Prelude, PRIMORDIALS.to_owned()),
    ];
    for name in chunk_names() {
        let text = minify(chunk_source(name).expect("a chunk"));
        pages.push(piece(name, Kind::Chunk, text));
    }
    let text = worker_text();
    let (_, parts) = worker_tables(ctx, &text);
    let mut workers = vec![piece("worker", Kind::Prelude, text)];
    for part in parts {
        let [name, before, after] = &part[..] else {
            panic!("{part:?}");
        };
        let text = part_text(name, before, after).expect("a part");
        workers.push(piece(name, part_kind(before, after), text));
    }
    (pages, workers)
}

/// The two tables of `worker.js`: the chunks a worker runs as they are, and
/// the parts of chunks with what it puts around them.
pub(crate) fn worker_tables(ctx: &Ctx<'_>, worker: &str) -> (Vec<String>, Vec<Vec<String>>) {
    let from = worker.find("const WORKER_CHUNKS").expect("its chunks");
    let end = from + worker[from..].find("\nfunction shape(").expect("its parts");
    let tables = format!(
        "{{{};[[...WORKER_CHUNKS], ...Object.entries(WORKER_PARTS).map(([k, [a, b]]) => [k, a, b])]}}",
        &worker[from..end]
    );
    let tables = ctx.eval::<Vec<Vec<String>>, _>(tables);
    let mut parts = tables.expect("the tables of worker.js");
    let chunks = parts.remove(0);
    (chunks, parts)
}

/// The DOM/window prelude.
pub(crate) fn prelude() -> &'static str {
    own_script("prelude.js", include_str!("prelude.js"))
}

/// … without comments and indentation.
pub(crate) fn prelude_text() -> String {
    minify(&without_lazy_globals(prelude()))
}

/// The dedicated-worker global prelude, as it is run.
pub(crate) fn worker_text() -> String {
    minify(own_script("worker.js", include_str!("worker.js")))
}

pub(crate) fn part_kind(before: &str, after: &str) -> Kind {
    Kind::Part(digest(&format!("{before}\n//\n{after}")))
}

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

/// A debug build reads the scripts from the folder `LUMEN_SCRIPT_SRC` if that
/// is set: changes to them can be tried without a build. (So does one built
/// with `LUMEN_SCRIPT_TRY`, to measure them.)
pub(crate) fn folder() -> Option<&'static std::path::Path> {
    use std::sync::LazyLock;
    static FOLDER: LazyLock<Option<std::path::PathBuf>> = LazyLock::new(|| {
        (cfg!(debug_assertions) || option_env!("LUMEN_SCRIPT_TRY").is_some())
            .then(|| std::env::var_os("LUMEN_SCRIPT_SRC").map(Into::into))
            .flatten()
    });
    FOLDER.as_deref()
}

/// The script `file`, whose text is `built_in` if it does not come from
/// [`folder`].
fn own_script(file: &'static str, built_in: &'static str) -> &'static str {
    static READ: std::sync::Mutex<Vec<(&str, &str)>> = std::sync::Mutex::new(Vec::new());
    let Some(folder) = folder() else {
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

pub(crate) const PRIMORDIALS: &str = include_str!("primordials.js");

/// The names of all page chunks.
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

/// The prelude without its table of lazy globals.
fn without_lazy_globals(prelude: &str) -> String {
    match lazy_statement(prelude) {
        Some((from, to)) => [&prelude[..from], &prelude[to..]].concat(),
        None => prelude.to_owned(),
    }
}

pub(crate) fn lazy_statement(prelude: &str) -> Option<(usize, usize)> {
    let from = prelude.find(LAZY_START)?;
    // The statement's last line closes a string and ends it: `…;';`.
    let len = prelude[from..].find(";';")? + 3;
    Some((from, from + len))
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
