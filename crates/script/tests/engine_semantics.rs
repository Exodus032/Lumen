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
