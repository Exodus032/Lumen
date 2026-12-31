//! JavaScript semantics behind the interpreter's fast paths: shape
//! transitions, inline property definition, ready-made function shapes,
//! direct native calls, inline equality and `for` loop scopes.
mod support;

use std::time::{Duration, Instant};

use lumen_common::fakes::{DocBuilder, MapFetcher};
use lumen_script::ScriptEngine;
use support::{DOC_URL, fixture, fixture_with};

const CASES: &str = include_str!("data/engine_semantics.js");
/// What V8 prints for them.
const EXPECTED: &str = include_str!("data/engine_semantics.txt");

fn compare(got: &str, when: &str) {
    let want: Vec<&str> = EXPECTED.lines().collect();
    let got: Vec<&str> = got.lines().collect();
    for (g, w) in got.iter().zip(&want) {
        assert_eq!(g, w, "{when}");
    }
    assert_eq!(got.len(), want.len(), "{when}");
}

/// The result of every case; the console, which `eval` reads, cuts long texts.
fn report(f: &mut support::Fixture) -> String {
    f.run("window.lines = report().split('\\n')");
    let count: usize = f.eval("lines.length").parse().unwrap();
    let lines: Vec<String> = (0..count).map(|i| f.eval(&format!("lines[{i}]"))).collect();
    lines.join("\n")
}

/// Every case matches V8 with cold caches, with warm ones, and after a
/// collection dropped them.
#[test]
fn fast_paths_match_v8() {
    // Script may use more stack than a test thread has (one case recurses
    // until its RangeError).
    std::thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(|| {
            let mut f = fixture();
            f.run(CASES);
            compare(&report(&mut f), "first run");
            compare(&report(&mut f), "warm");
            f.ctx.collect_garbage();
            compare(&report(&mut f), "after a collection");
        })
        .unwrap()
        .join()
        .unwrap();
}

/// Chrome's calls take about 124,000 arguments and throw a `RangeError`
/// beyond, whatever the callee and the way of calling (svelte.dev's playground
/// passes more than 65,535).
#[test]
fn calls_take_as_many_arguments_as_v8() {
    std::thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(|| {
            let mut f = fixture();
            f.run(
                "var calls = {
                   apply: a => Math.max.apply(null, a),
                   spread: a => Math.max(...a),
                   reflect: a => Reflect.apply(Math.max, null, a),
                   push: a => [].push(...a) - 1,
                   args: a => (function () { return arguments[arguments.length - 1]; })(...a),
                   strict: a => (function () { 'use strict'; return arguments[arguments.length - 1]; })(...a),
                   mapped: a => (function (x) { x = 0; return arguments[0] + arguments[arguments.length - 1]; })(...a),
                   rest: a => ((...r) => r.at(-1))(...a),
                   construct: a => new Array(...a).at(-1),
                   bound: a => (function () { return arguments[arguments.length - 1]; }).bind(null, 1)(...a),
                   generator: a => (function* () { yield arguments[arguments.length - 1]; })(...a).next().value,
                   text: a => String.fromCharCode(...a).length - 1,
                 };
                 function outcome(n) {
                   const a = Array.from({ length: n }, (_, i) => i);
                   return Object.keys(calls).map(k => { try { return k + ' ' + calls[k](a); } catch (e) { return k + ' ' + e; } }).join('\\n');
                 }",
            );
            let all = |f: &mut support::Fixture, n: u32, want: &str| {
                for line in f.eval(&format!("outcome({n})")).lines() {
                    let (call, got) = line.split_once(' ').unwrap();
                    assert_eq!(got, want, "{call} with {n} arguments");
                }
            };
            all(&mut f, 65_536, "65535");
            all(&mut f, 120_000, "119999");
            all(
                &mut f,
                130_000,
                "RangeError: Maximum call stack size exceeded",
            );
        })
        .unwrap()
        .join()
        .unwrap();
}

/// Cached shape transitions hold prototypes only until the next collection:
/// objects reachable from a dropped prototype go with it.
#[test]
fn cached_shapes_release_their_prototypes() {
    let mut f = fixture();
    f.run(
        "var refs = [];
         for (let i = 0; i < 20; i++) {
           class K { constructor() { this.a = 1; this.b = 2; } }
           K.prototype.payload = new Array(1000).fill(i);
           for (let j = 0; j < 3; j++) new K();
           refs.push(new WeakRef(K.prototype));
         }",
    );
    f.ctx.collect_garbage();
    assert_eq!(
        f.eval("refs.filter(r => r.deref() !== undefined).length"),
        "0"
    );
}

/// `RegExp.$1` and the like tell the last successful match (as V8 prints
/// them), and Lumen's own matching leaves them alone.
#[test]
fn regexp_remembers_its_last_match() {
    let mut f = fixture();
    f.run(
        r#"var seen = [];
           const look = () => seen.push([RegExp.$1, RegExp.$2, RegExp.$9, RegExp.lastMatch, RegExp['$&'],
             RegExp.lastParen, RegExp.leftContext, RegExp.rightContext, RegExp.input].join('|'));
           /(\d+)-(b)?/.test('xx12-yy'); look();
           /nope/.test('zz'); look();
           'k=v;a=b'.replace(/(\w)=(\w)/g, ''); look();
           'q1w2'.match(/[a-z](\d)/g); look();
           'a,b;c'.split(/([,;])/); look();
           /(\d+)-/.test('é✓12-'); look();
           document.querySelector('body').setAttribute('style', 'color: red');
           document.body.style.cssText; new URL('http://a.b/?q=1').searchParams.get('q');
           look();
           RegExp.input = 'zz'; RegExp.$1 = 'n'; look();"#,
    );
    let got = f.eval("seen.join('\\n')");
    let want = [
        "12|||12-|12-||xx|yy|xx12-yy",
        "12|||12-|12-||xx|yy|xx12-yy",
        "a|b||a=b|a=b|b|k=v;||k=v;a=b",
        "2|||w2|w2|2|q1||q1w2",
        ";|||;|;|;|a,b|c|a,b;c",
        "12|||12-|12-|12|é✓||é✓12-",
        "12|||12-|12-|12|é✓||é✓12-",
        "12|||12-|12-|12|é✓||zz",
    ];
    assert_eq!(got.lines().collect::<Vec<_>>(), want);
}

/// `Image`, `Audio` and `Option` make elements of their interface's
/// prototype: scripts extend it through either.
#[test]
fn named_constructors_share_the_interface_prototype() {
    let mut f = fixture();
    assert_eq!(
        f.eval(
            "[[Image, HTMLImageElement], [Audio, HTMLAudioElement], [Option, HTMLOptionElement]]
               .map(([a, b]) => a.prototype === b.prototype && new a() instanceof a && new a() instanceof b).join()"
        ),
        "true,true,true"
    );
}

/// Results, error messages and error positions of small programs are V8's.
#[test]
fn language_matches_v8() {
    std::thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(|| {
            // (Without elements, whose ids would be globals.)
            let doc = DocBuilder::new(DOC_URL)
                .open("html", &[])
                .open("body", &[])
                .close()
                .close()
                .finish();
            let mut f = fixture_with(&ScriptEngine::new(), doc, MapFetcher::new());
            f.run(include_str!("data/language.js"));
            f.run(
                "report(evals, results).then(a => report(throws, positions)\
                 .then(b => { window.out = a + '\\n' + b; }), e => { window.out = String(e); })",
            );
            // (some of them wait for timers)
            let end = Instant::now() + Duration::from_secs(60);
            while f.eval("window.out === undefined") == "true" && Instant::now() < end {
                f.ctx.run_pending(Instant::now());
            }
            let want = include_str!("data/language.txt").trim_end();
            let want = want
                .replace('\\', "\\\\")
                .replace('`', "\\`")
                .replace("${", "\\${");
            f.run(&format!(
                "{{ const want = `{want}`.split('\\n'), got = out.split('\\n');
                 window.differ = want.map((w, i) => w === got[i] ? '' : 'Lumen ' + got[i] + '\\n   V8 ' + w)
                   .filter(Boolean).slice(0, 20).join('\\n');
                 window.sizes = got.length === want.length; }}"
            ));
            assert_eq!(f.eval("differ"), "");
            assert_eq!(f.eval("sizes"), "true");
        })
        .unwrap()
        .join()
        .unwrap();
}

/// A function that does not fit on the stack is the first frame, where it
/// starts; a `WeakRef` keeps its target until the job ends.
#[test]
fn overflow_frames_and_weak_references() {
    std::thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(|| {
            let mut f = fixture();
            assert_eq!(
                f.eval(
                    "(0, eval)('function r(){r()}try{r()}catch(e){e.stack}')\
                     .split('\\n').slice(1, 3).map(l => l.match(/:(\\d+:\\d+)\\)$/)[1]).join()"
                ),
                "1:11,1:14"
            );
            f.run("window.ref = new WeakRef({ a: 1 }); window.first = ref.deref()?.a;");
            assert_eq!(f.eval("window.first"), "1");
            assert_eq!(f.eval("ref.deref() === undefined"), "true");
        })
        .unwrap()
        .join()
        .unwrap();
}

/// A slash after a variable called `of` or a keyword as a property name
/// divides, also where the parser looks ahead for an arrow function (tldraw).
#[test]
fn division_in_parentheses() {
    let mut f = fixture();
    assert_eq!(f.eval("((of, s) => (1, of/s) + (of/s))(6, 2)"), "6");
    assert_eq!(
        f.eval("(a => (a.in/2) + (a?.return/2/1))({ in: 4, return: 8 })"),
        "6"
    );
    assert_eq!(
        f.eval("(() => { let n = 0; for (const x of /a/g.exec('a')) n++; return n; })()"),
        "1"
    );
}
