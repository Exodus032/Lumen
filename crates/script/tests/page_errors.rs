//! What the browser reads of the page's errors, and named elements on the
//! window: both compared with Chromium.
mod support;

use lumen_common::fakes::MapFetcher;
use lumen_script::ScriptEngine;
use support::{DOC_URL, Fixture, doc, fixture, fixture_with, set_csp};

/// `error` events tell what V8 tells. Reading an error runs nothing of the
/// page: no getter, `toString()` or `Error.prepareStackTrace`.
#[test]
fn uncaught_errors_read_like_in_v8() {
    let mut f = fixture();
    f.run(&format!(
        "window.table = {}; window.got = []; window.hits = []; window.hit = k => hits.push(k);
         addEventListener('error', e => {{ got.push([e.message, e.lineno, e.colno]); e.preventDefault(); }});",
        include_str!("data/uncaught.json")
    ));
    // (Few console messages: they are limited.)
    let codes = f.eval("table.map(r => r[0]).join('\\x01')");
    for code in codes.split('\x01') {
        f.run(&format!("(() => {{\n  {code}\n}})()"));
    }
    assert_eq!(
        f.eval(
            "table.map(([code, message, column], i) => {
               const want = JSON.stringify([message, 2, column]), is = JSON.stringify(got[i]);
               return want === is ? '' : code + ': ' + is + ', V8: ' + want;
             }).filter(Boolean).join('\\n')"
        ),
        ""
    );
    assert_eq!(f.eval("got.length === table.length"), "true");
    assert_eq!(f.eval("hits.join()"), "");
}

/// The place of a syntax error is in the event, not in `stack`.
#[test]
fn syntax_errors_have_no_frame_of_their_own() {
    let mut f = fixture();
    f.run(
        "window.got = []; addEventListener('error', e => { got.push([e.message, e.filename, e.lineno, e.colno, e.error.stack].join('|')); e.preventDefault(); });",
    );
    for (code, message, line, column) in [
        ("a b", "Unexpected identifier 'b'", 1, 3),
        ("let 1", "Unexpected number", 1, 5),
        ("\n  }", "Unexpected token '}'", 2, 3),
        ("var x=;", "Unexpected token ';'", 1, 7),
        ("x=>{}}", "Unexpected token '}'", 1, 6),
    ] {
        f.run(code);
        assert_eq!(
            f.eval("got.pop()"),
            format!(
                "Uncaught SyntaxError: {message}|{DOC_URL}|{line}|{column}|SyntaxError: {message}"
            )
        );
    }
}

/// Finding the place of a policy violation runs no code of the page.
#[test]
fn violations_do_not_run_page_code() {
    let mut document = doc();
    set_csp(&mut document, "script-src 'self' 'unsafe-inline'");
    let mut f: Fixture = fixture_with(&ScriptEngine::new(), document, MapFetcher::new());
    f.run(
        "window.hits = 0; window.V = [];
         document.addEventListener('securitypolicyviolation', e => V.push([e.sourceFile, e.lineNumber].join(' ')));
         Error.prepareStackTrace = () => { hits++; return 'at https://evil.test/x.js:9:9'; };
         for (const k of ['name', 'message', 'stack', 'toString']) Object.defineProperty(Error.prototype, k, { get() { hits++; return ''; }, configurable: true });
         const NativeError = Error; Error = function () { hits++; }; Error.prototype = NativeError.prototype;\n\
         try { eval('1'); } catch (e) {}",
    );
    f.report_violations();
    assert_eq!(f.eval("V.join()"), format!("{DOC_URL} 6"));
    assert_eq!(f.eval("hits"), "0");
}

/// Elements are on the window while they have a name, whenever they got it.
#[test]
fn named_elements_are_found_as_they_are_now() {
    let mut f = fixture();
    f.run("document.body.replaceChildren()");
    f.run(include_str!("data/named_access.js"));
    f.run("globalThis.lines = out");
    let want = include_str!("data/named_access.txt");
    for (i, line) in want.lines().enumerate() {
        assert_eq!(f.eval(&format!("lines[{i}]")), line);
    }
    assert_eq!(f.eval("lines.length"), want.lines().count().to_string());
}
