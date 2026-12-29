//! Source text of functions compiled without it.
//!
//! [`eval_stripped`](crate::context) drops the per-function source copies
//! QuickJS keeps (nested functions store their text again), but
//! `Function.prototype.toString` must still return the function's source:
//! MediaWiki's module store saves `String(declarator)` to `localStorage` and
//! evaluates it on the next load, AngularJS reads parameter names from it.
//! So the prelude's `toString` asks [`StrippedSources::function_source`]
//! for the text at the function's start position (QuickJS keeps
//! `fileName`, `lineNumber`, `columnNumber` in the debug info); the end is
//! found by a small JavaScript scanner (strings, templates, comments,
//! regular expressions, bracket nesting).
//!
//! The script text itself is not kept: only its length and a hash. The
//! first `toString` of an entry fetches the script again (normally a hit in
//! the fetcher's memory cache, which holds the response the page just ran),
//! checks length and hash, and keeps the text until the entry ends
//! ([`StrippedSources::release`]), so a batch of `toString` calls costs one
//! fetch per script. Text that cannot be fetched again or differs from what
//! ran is never returned (`toString` then reports native code); a failed
//! fetch is retried in a later entry, changed text never.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hasher};

use lumen_common::net::Credentials;

/// The stripped scripts of one context.
#[derive(Debug, Default)]
pub(crate) struct StrippedSources {
    scripts: Vec<Stripped>,
    known: Known,
}

/// By line and column.
type ByPlace = HashMap<(u32, u32), Box<str>>;

/// Texts asked for lately, by script and start: libraries ask for the same
/// ones in every frame (three.js tells programs apart by them), and finding
/// one takes a walk through the script.
#[derive(Debug, Default)]
struct Known {
    texts: HashMap<Box<str>, ByPlace>,
    bytes: usize,
}

/// Most of [`Known::bytes`].
const KNOWN: usize = 128 << 10;

impl Known {
    fn get(&self, file: &str, at: (u32, u32)) -> Option<&str> {
        self.texts.get(file)?.get(&at).map(|text| &**text)
    }

    fn keep(&mut self, file: &str, at: (u32, u32), text: &str) {
        let bytes = text.len() + 64;
        if bytes > KNOWN / 4 {
            return;
        }
        if self.bytes + bytes > KNOWN {
            *self = Known::default();
        }
        self.bytes += bytes;
        let texts = self.texts.entry(file.into()).or_default();
        texts.insert(at, text.into());
    }
}

#[derive(Debug)]
struct Stripped {
    url: Box<str>,
    len: usize,
    hash: u64,
    /// Fetched with CORS (`crossorigin`): asked for in the same way, the
    /// script comes from the memory cache.
    cors: Option<Credentials>,
    text: Text,
}

#[derive(Debug)]
enum Text {
    /// Not loaded in the running entry.
    Released,
    Loaded(Box<str>),
    /// Fetching it failed in the running entry.
    Failed,
    /// The text fetched again differs from what ran.
    Changed,
}

pub(crate) fn digest(text: &str) -> u64 {
    let mut h = DefaultHasher::new();
    h.write(text.as_bytes());
    h.finish()
}

impl StrippedSources {
    /// Remember `source` (evaluated as `url`); the same script twice is
    /// remembered once. The text stays loaded for the running entry (the
    /// script's own evaluation, where feature checks call `toString`), and
    /// a large one is also kept in the code cache directory, so later
    /// entries read it from disk instead of downloading it again. Returns
    /// the text's [`digest`].
    pub(crate) fn add(&mut self, url: &str, source: &str, cors: Option<Credentials>) -> u64 {
        let hash = digest(source);
        // (The same URL may have another text now.)
        self.known = Known::default();
        let index = self
            .scripts
            .iter()
            .position(|s| *s.url == *url && s.len == source.len() && s.hash == hash);
        let index = index.unwrap_or_else(|| {
            crate::code_cache::store_source(url, source.len(), hash, source);
            self.scripts.push(Stripped {
                url: url.into(),
                len: source.len(),
                hash,
                cors,
                text: Text::Released,
            });
            self.scripts.len() - 1
        });
        // The latest evaluation of a URL wins in `function_source`.
        let script = self.scripts.remove(index);
        self.scripts.push(Stripped {
            text: Text::Loaded(source.into()),
            ..script
        });
        hash
    }

    /// Source text of the function of script `file` that starts at
    /// `line`/`column` as QuickJS reports them. When a URL was evaluated
    /// several times with different text, the latest wins. `fetch` returns
    /// the script's text again (called at most once per script and entry).
    pub(crate) fn function_source(
        &mut self,
        file: &str,
        line: u32,
        column: u32,
        fetch: impl FnOnce(&str, Option<Credentials>) -> Option<String>,
    ) -> Option<&str> {
        let at = (line, column);
        if self.known.get(file, at).is_none() {
            let text = self.find(file, at, fetch)?.to_owned();
            if text.len() + 64 > KNOWN / 4 {
                return self.find(file, at, |_, _| None);
            }
            self.known.keep(file, at, &text);
        }
        self.known.get(file, at)
    }

    fn find(
        &mut self,
        file: &str,
        (line, column): (u32, u32),
        fetch: impl FnOnce(&str, Option<Credentials>) -> Option<String>,
    ) -> Option<&str> {
        let script = self.scripts.iter_mut().rev().find(|s| *s.url == *file)?;
        if matches!(script.text, Text::Released) {
            let kept = crate::code_cache::load_source(file, script.len, script.hash)
                .filter(|t| t.len() == script.len && digest(t) == script.hash);
            script.text = match kept.or_else(|| fetch(file, script.cors)) {
                Some(t) if t.len() == script.len && digest(&t) == script.hash => {
                    Text::Loaded(t.into_boxed_str())
                }
                Some(_) => Text::Changed,
                None => Text::Failed,
            };
        }
        let Text::Loaded(src) = &script.text else {
            return None;
        };
        let start = offset(src, line, column)?;
        let start = arrow_params(src, start).unwrap_or(start);
        let (start, end) = function_range(src, start)?;
        src.get(start..end)
    }

    /// Drop the texts loaded during the entry that ends.
    pub(crate) fn release(&mut self) {
        for s in &mut self.scripts {
            if matches!(s.text, Text::Loaded(_) | Text::Failed) {
                s.text = Text::Released;
            }
        }
    }
}

/// Byte offset of a QuickJS position in `src`. Lines are 1-based, columns
/// count bytes: 1-based from line 2 on, but 0-based on line 1 (clamped to
/// ≥ 1, so column 1 there is byte 0 or 1: byte 0 when a function can start
/// with it).
fn offset(src: &str, line: u32, column: u32) -> Option<usize> {
    let line = usize::try_from(line).ok()?.checked_sub(1)?;
    let column = usize::try_from(column).ok()?;
    let at = if line == 0 {
        match column {
            1 if src.bytes().next().is_some_and(is_ident) => 0,
            c => c,
        }
    } else {
        src.match_indices('\n').nth(line - 1)?.0 + column.checked_sub(1)? + 1
    };
    (at < src.len() && src.is_char_boundary(at)).then_some(at)
}

/// QuickJS places an arrow function with parenthesized parameters a few
/// tokens before them (`g=(()=>{…})` reports `g`): the first `(` within
/// reach whose matching `)` is followed by `=>`. `None` when `start` is
/// already a function's start.
fn arrow_params(src: &str, start: usize) -> Option<usize> {
    let b = src.as_bytes();
    if [&b"function"[..], b"async", b"class"]
        .iter()
        .any(|w| word_at(b, start, w))
    {
        return None;
    }
    // `a => …`: a single unparenthesized parameter.
    let ident_end = start + b[start..].iter().take_while(|&&c| is_ident(c)).count();
    if ident_end > start {
        let rest = src[ident_end..].trim_start();
        if rest.starts_with("=>") || rest.starts_with('(') {
            return None;
        }
    }
    let reach = (start + 32).min(b.len());
    (start..reach).filter(|&i| b[i] == b'(').find(|&i| {
        let mut lx = Lexer {
            b,
            pos: i,
            regex_ok: true,
        };
        let mut depth = 0usize;
        loop {
            match lx.next() {
                Some(Tok::Open(_)) => depth += 1,
                Some(Tok::Close(_)) => {
                    depth -= 1;
                    if depth == 0 {
                        return lx.next() == Some(Tok::Arrow);
                    }
                }
                Some(_) => {}
                None => return false,
            }
        }
    })
}

/// The range of the function (or class) whose text starts at `start`.
/// QuickJS places a class constructor at its `constructor` method, or at
/// the class body's closing `}` when it is implicit; its text is the whole
/// class.
fn function_range(src: &str, start: usize) -> Option<(usize, usize)> {
    let b = src.as_bytes();
    if (b[start] == b'}' || word_at(b, start, b"constructor"))
        && let Some(class) = enclosing_class(src, start)
    {
        return Some(class);
    }
    Some((start, function_end(src, start)?))
}

/// The innermost class whose text contains `at`.
fn enclosing_class(src: &str, at: usize) -> Option<(usize, usize)> {
    let b = src.as_bytes();
    let mut before = at;
    for _ in 0..64 {
        let start = src[..before].rfind("class")?;
        if (start == 0 || !is_ident(b[start - 1]))
            && word_at(b, start, b"class")
            && let Some(end) = function_end(src, start)
            && end > at
        {
            return Some((start, end));
        }
        before = start;
    }
    None
}

fn word_at(b: &[u8], at: usize, word: &[u8]) -> bool {
    b[at..].starts_with(word) && b.get(at + word.len()).is_none_or(|&c| !is_ident(c))
}

fn is_ident(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c == b'$' || c == b'\\' || c >= 0x80
}

/// End (exclusive byte offset) of the function, method, arrow function or
/// class whose text starts at `start`: the `}` closing the first `{` at
/// nesting depth 0 (the body), or for an arrow function with an expression
/// body the last token before a `,` `;` or closing bracket at depth 0.
fn function_end(src: &str, start: usize) -> Option<usize> {
    let mut lx = Lexer {
        b: src.as_bytes(),
        pos: start,
        regex_ok: true,
    };
    let mut depth = 0usize;
    loop {
        match lx.next()? {
            Tok::Open(b'{') if depth == 0 => return lx.block_end(),
            Tok::Open(_) => depth += 1,
            Tok::Close(_) => depth = depth.checked_sub(1)?,
            Tok::Arrow if depth == 0 => break,
            _ => {}
        }
    }
    // Arrow function: block or expression body.
    let mut end = lx.pos;
    let mut first = true;
    loop {
        let Some(tok) = lx.next() else {
            return Some(end);
        };
        match tok {
            Tok::Open(b'{') if first => return lx.block_end(),
            Tok::Open(_) => depth += 1,
            Tok::Close(_) if depth == 0 => return Some(end),
            Tok::Close(_) => depth -= 1,
            Tok::Separator if depth == 0 => return Some(end),
            _ => {}
        }
        first = false;
        end = lx.pos;
    }
}

#[derive(Debug, PartialEq)]
enum Tok {
    Open(u8),
    Close(u8),
    Arrow,
    /// `,` or `;`.
    Separator,
    Other,
}

struct Lexer<'a> {
    b: &'a [u8],
    pos: usize,
    /// A `/` here starts a regular expression (not a division).
    regex_ok: bool,
}

impl Lexer<'_> {
    /// Past the `}` matching an already consumed `{`.
    fn block_end(&mut self) -> Option<usize> {
        let mut depth = 1usize;
        loop {
            match self.next()? {
                Tok::Open(_) => depth += 1,
                Tok::Close(_) => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(self.pos);
                    }
                }
                _ => {}
            }
        }
    }

    fn peek(&self, ahead: usize) -> u8 {
        self.b.get(self.pos + ahead).copied().unwrap_or(0)
    }

    /// The next token; `None` at the end of the text or on a token that
    /// cannot be scanned (unterminated string, comment …).
    fn next(&mut self) -> Option<Tok> {
        // Whitespace and comments.
        loop {
            let c = *self.b.get(self.pos)?;
            if c.is_ascii_whitespace() {
                self.pos += 1;
            } else if c == b'/' && self.peek(1) == b'/' {
                let rest = &self.b[self.pos..];
                self.pos += rest.iter().position(|&c| c == b'\n').unwrap_or(rest.len());
            } else if c == b'/' && self.peek(1) == b'*' {
                let rest = &self.b[self.pos + 2..];
                self.pos += 2 + rest.windows(2).position(|w| w == b"*/")? + 2;
            } else {
                break;
            }
        }
        let c = self.b[self.pos];
        let regex_ok = std::mem::replace(&mut self.regex_ok, false);
        let tok = match c {
            b'(' | b'[' | b'{' => {
                self.pos += 1;
                self.regex_ok = true;
                Tok::Open(c)
            }
            b')' | b']' => {
                self.pos += 1;
                Tok::Close(c)
            }
            b'}' => {
                self.pos += 1;
                // Usually the end of a block: a statement may follow.
                self.regex_ok = true;
                Tok::Close(c)
            }
            b'\'' | b'"' => {
                self.string(c)?;
                Tok::Other
            }
            b'`' => {
                self.template()?;
                Tok::Other
            }
            b'/' if regex_ok => {
                self.regex()?;
                Tok::Other
            }
            b'=' if self.peek(1) == b'>' => {
                self.pos += 2;
                self.regex_ok = true;
                Tok::Arrow
            }
            b',' | b';' => {
                self.pos += 1;
                self.regex_ok = true;
                Tok::Separator
            }
            _ if is_ident(c) => {
                let start = self.pos;
                while self.pos < self.b.len() && is_ident(self.b[self.pos]) {
                    self.pos += if self.b[self.pos] == b'\\' { 2 } else { 1 };
                }
                let word = &self.b[start..self.pos.min(self.b.len())];
                self.regex_ok = matches!(
                    word,
                    b"return"
                        | b"typeof"
                        | b"instanceof"
                        | b"in"
                        | b"of"
                        | b"new"
                        | b"delete"
                        | b"void"
                        | b"throw"
                        | b"case"
                        | b"do"
                        | b"else"
                        | b"yield"
                        | b"await"
                );
                Tok::Other
            }
            _ => {
                // Other punctuators: an operand may follow.
                self.pos += 1;
                self.regex_ok = true;
                Tok::Other
            }
        };
        Some(tok)
    }

    fn string(&mut self, quote: u8) -> Option<()> {
        self.pos += 1;
        loop {
            match *self.b.get(self.pos)? {
                b'\\' => self.pos += 2,
                b'\n' => return None,
                c => {
                    self.pos += 1;
                    if c == quote {
                        return Some(());
                    }
                }
            }
        }
    }

    fn template(&mut self) -> Option<()> {
        self.pos += 1;
        loop {
            match *self.b.get(self.pos)? {
                b'\\' => self.pos += 2,
                b'`' => {
                    self.pos += 1;
                    return Some(());
                }
                b'$' if self.peek(1) == b'{' => {
                    self.pos += 2;
                    self.regex_ok = true;
                    self.block_end()?;
                }
                _ => self.pos += 1,
            }
        }
    }

    fn regex(&mut self) -> Option<()> {
        self.pos += 1;
        let mut class = false;
        loop {
            match *self.b.get(self.pos)? {
                b'\\' => self.pos += 2,
                b'\n' => return None,
                b'[' => {
                    class = true;
                    self.pos += 1;
                }
                b']' => {
                    class = false;
                    self.pos += 1;
                }
                b'/' if !class => {
                    self.pos += 1;
                    while self.pos < self.b.len() && is_ident(self.b[self.pos]) {
                        self.pos += 1;
                    }
                    return Some(());
                }
                _ => self.pos += 1,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(src: &str, start: &str) -> Option<String> {
        let at = src.find(start).unwrap();
        let (s, e) = function_range(src, at)?;
        Some(src[s..e].to_owned())
    }

    #[test]
    fn function_bodies_skip_strings_comments_templates_and_regexps() {
        let src = "x(function(a = {b: '}'}) { var s = \"}\", t = `${ {a: 1}.a } }`; // }\n /* } */ return /}/.test(s) ? a / 2 / 1 : [1]; }, 2);";
        assert_eq!(
            text(src, "function").unwrap(),
            &src[2..src.rfind(", 2)").unwrap()]
        );
    }

    #[test]
    fn arrows_methods_and_classes() {
        assert_eq!(text("f(x => x + 1, 2)", "x =>").unwrap(), "x => x + 1");
        assert_eq!(
            text("f((a, b) => ({a}), 2)", "(a,").unwrap(),
            "(a, b) => ({a})"
        );
        assert_eq!(
            text("f(async y => { return y; })", "async").unwrap(),
            "async y => { return y; }"
        );
        assert_eq!(
            text("o = { m(a) { return a; }, n: 1 }", "m(").unwrap(),
            "m(a) { return a; }"
        );
        assert_eq!(
            text("o = { get g() { return 2 } }", "get").unwrap(),
            "get g() { return 2 }"
        );
        assert_eq!(text("v = [z => z]", "z =>").unwrap(), "z => z");
        let class = "var C = class C { constructor() { this.x = '{'; } k() {} };";
        assert_eq!(
            text(class, "constructor").unwrap(),
            "class C { constructor() { this.x = '{'; } k() {} }"
        );
        let implicit = "f(class D extends C { m() { return `}`; } }, 1)";
        let close = implicit.rfind('}').unwrap();
        assert_eq!(
            function_range(implicit, close).map(|(s, e)| &implicit[s..e]),
            Some("class D extends C { m() { return `}`; } }")
        );
        // A method named `constructor` outside a class is just a method.
        assert_eq!(
            text("o = { constructor() {} }", "constructor").unwrap(),
            "constructor() {}"
        );
    }

    /// QuickJS reports `g=(()=>{…})` at `g`; parameters follow later.
    #[test]
    fn parenthesized_arrows_reported_before_their_parameters() {
        let src = "const g=(()=>{setTimeout(function(){},200)}),h=a=>a+1;o={get v(){return 1}}";
        let at = |needle: &str| src.find(needle).unwrap();
        let range = |start: usize| {
            let start = arrow_params(src, start).unwrap_or(start);
            function_range(src, start).map(|(s, e)| &src[s..e])
        };
        assert_eq!(range(at("g=")), Some("()=>{setTimeout(function(){},200)}"));
        assert_eq!(range(at("a=>")), Some("a=>a+1"));
        assert_eq!(range(at("function(){}")), Some("function(){}"));
        assert_eq!(range(at("get v")), Some("get v(){return 1}"));
    }

    const A: &str = "x;\n'é', f(function () { return 'é'; });\n";
    const B: &str = "!function () {}(), g(x => 1)";
    const C: &str = "function c() {}";

    fn serve(url: &str, _: Option<Credentials>) -> Option<String> {
        match url {
            "a.js" => Some(A.to_owned()),
            "b.js" => Some(B.to_owned()),
            "c.js" => Some(C.to_owned()),
            _ => None,
        }
    }

    fn source(s: &mut StrippedSources, file: &str, line: u32, column: u32) -> Option<String> {
        s.function_source(file, line, column, serve)
            .map(str::to_owned)
    }

    #[test]
    fn positions_are_quickjs_byte_columns() {
        let mut s = StrippedSources::default();
        s.add("a.js", A, None);
        assert_eq!(
            source(&mut s, "a.js", 2, 9).as_deref(),
            Some("function () { return 'é'; }")
        );
        assert_eq!(source(&mut s, "a.js", 9, 1), None);
        // Line 1: 0-based columns, clamped to 1.
        s.add("b.js", B, None);
        assert_eq!(
            source(&mut s, "b.js", 1, 1).as_deref(),
            Some("function () {}")
        );
        assert_eq!(source(&mut s, "b.js", 1, 21).as_deref(), Some("x => 1"));
        s.add("c.js", C, None);
        assert_eq!(
            source(&mut s, "c.js", 1, 1).as_deref(),
            Some("function c() {}")
        );
        assert_eq!(source(&mut s, "b.js", 2, 5), None);
        s.add("a.js", A, None);
        assert_eq!(s.scripts.len(), 3);
    }

    /// Only a hash is kept: the script's own entry reads the text it ran,
    /// later entries fetch it again once each, and text that differs from
    /// what ran is never returned.
    #[test]
    fn text_is_fetched_once_per_entry_and_verified() {
        let forget = |s: &mut StrippedSources| {
            s.release();
            s.known = Known::default();
        };
        let mut s = StrippedSources::default();
        s.add("a.js", A, None);
        let fetches = std::cell::Cell::new(0);
        let counted = |url: &str, cors: Option<Credentials>| {
            fetches.set(fetches.get() + 1);
            serve(url, cors)
        };
        assert!(s.function_source("a.js", 2, 9, counted).is_some());
        assert_eq!(fetches.get(), 0, "the evaluating entry has the text");
        forget(&mut s);
        assert!(matches!(s.scripts[0].text, Text::Released));
        assert!(s.function_source("a.js", 2, 9, counted).is_some());
        assert!(s.function_source("a.js", 2, 9, counted).is_some());
        assert_eq!(fetches.get(), 1, "kept until the entry ends");
        forget(&mut s);

        // A failed fetch is retried in the next entry.
        assert_eq!(s.function_source("a.js", 2, 9, |_, _| None), None);
        forget(&mut s);
        assert!(s.function_source("a.js", 2, 9, serve).is_some());
        forget(&mut s);

        // Changed text (same length too) is refused for good.
        let changed = A.replace("return", "RETURN");
        assert_eq!(
            s.function_source("a.js", 2, 9, |_, _| Some(changed.clone())),
            None
        );
        forget(&mut s);
        assert_eq!(s.function_source("a.js", 2, 9, serve), None);
    }

    /// What was asked for once needs neither the script nor a walk through
    /// it, until its URL has another text.
    #[test]
    fn sources_asked_for_again_are_known() {
        let mut s = StrippedSources::default();
        s.add("a.js", A, None);
        let first = source(&mut s, "a.js", 2, 9).unwrap();
        s.release();
        let again = s.function_source("a.js", 2, 9, |_, _| panic!("known"));
        assert_eq!(again, Some(&*first));
        let other = A.replace("return", "RETURN");
        s.add("a.js", &other, None);
        let now = source(&mut s, "a.js", 2, 9).unwrap();
        assert_eq!(now, first.replace("return", "RETURN"));
        // They stay few.
        for i in 0..5000 {
            s.known.keep("a.js", (i, 1), &first);
        }
        assert!(s.known.bytes <= KNOWN);
        assert!(s.known.texts["a.js"].len() * first.len() <= KNOWN);
    }
}
