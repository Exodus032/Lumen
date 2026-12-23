//! JavaScript semantics behind the interpreter's fast paths: shape
//! transitions, inline property definition, ready-made function shapes,
//! direct native calls, inline equality and `for` loop scopes.
mod support;

use support::fixture;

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
            compare(&f.eval("report()"), "first run");
            compare(&f.eval("report()"), "warm");
            f.ctx.collect_garbage();
            compare(&f.eval("report()"), "after a collection");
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
