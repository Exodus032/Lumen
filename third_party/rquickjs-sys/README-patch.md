# rquickjs-sys 0.15.0 (QuickJS-NG 0.18.0) — local patch

Vendored from the crates.io package (upstream commit `65683b3`, rquickjs
`0.15.0`) and wired through `[patch.crates-io]` in the root `Cargo.toml`.
Only `quickjs/quickjs.c` differs, plus a `rerun-if-changed` for it in
`build.rs` (the build script otherwise reruns only on environment changes,
so edits to the C source were not rebuilt).

## Async module evaluation: hanging `import()` of an async cycle

`js_set_module_evaluated()` marks a module `EVALUATED` but used to keep
`async_evaluation = true` for modules that were executed by
`gather_available_ancestors()` (i.e. every non-TLA module of a cycle whose
root evaluation is asynchronous). QuickJS only creates a module's evaluation
promise in `js_evaluate_module()`; if the cycle is evaluated as part of a
larger graph (the cycle root is not the entry module), no promise exists
while the cycle finishes, so `js_set_module_evaluated()` has nothing to
resolve. A later `import()` of any module of that cycle then creates the
promise after the fact and `js_evaluate_module()` skips the resolve branch
because `async_evaluation` is still set — the import stays pending forever.

Fix: clear `async_evaluation` in `js_set_module_evaluated()` (the flag means
"async evaluation outstanding", which is false once evaluated). `js_evaluate_module()`
then resolves the freshly created capability as usual.

Reproduced in `crates/script/tests/script.rs::dynamic_import_of_evaluated_async_cycle_root`,
and by windows93 (`import('/42/api/keep.js')` / `os.js` hanging once
`desktop.js` had evaluated the same cycles asynchronously).

## `Function.prototype.toString` of native functions

QuickJS prints `function eval() {\n    [native code]\n}` (SpiderMonkey's
layout) and names bound functions `bound f`. Lumen presents itself as
Chrome, and V8 prints `function eval() { [native code] }` and
`function () { [native code] }` for bound functions; Cloudflare's managed
challenge compares `eval.toString()` with V8's text and otherwise spins in
its VM until the script is aborted (apnews.com, letterboxd.com, fandom.com,
britannica.com, allrecipes.com stayed on "Just a moment..."). Fix: the V8
layout in `js_function_toString()`, an empty name for `JS_CLASS_BOUND_FUNCTION`.
Pinned by `crates/script/tests/script.rs` (large scripts / toString).

## Proxy `getOwnPropertyDescriptor` traps returning accessors

`js_proxy_get_own_property()` hands the trap's descriptor, converted by
`js_obj_to_desc()`, straight to its callers. That conversion only sets the
`JS_PROP_HAS_*` bits, while callers (`Object.getOwnPropertyDescriptor`,
`hasOwnProperty`, …) test `JS_PROP_GETSET`, so an accessor descriptor from
the trap came back as `{value: undefined, writable: false}`. Lumen serves
`on<type>` handler attributes through a proxy whose trap reports Chrome's
accessor pairs, and allrecipes.com's anti-adblock loader reads
`Object.getOwnPropertyDescriptor(proto, 'onerror').get` (it failed and put
up an error dialog over the page). Fix: set `JS_PROP_GETSET` after the
conversion when `get` or `set` is present (CompletePropertyDescriptor).
Pinned by `crates/script/tests/script.rs::handler_attributes_are_prototype_accessors`.

## Local time zone through the embedder (`JS_SetTimeZoneHook`)

`getTimezoneOffset()` asks the C runtime (`localtime`), which on mingw
ignores the Windows time-zone database for historical dates, and
`Date.prototype.toString()` printed no zone name. Chrome prints
`GMT+0100 (Central European Standard Time)` from ICU. Fix: an optional
hook `(ctx-free) ms -> (offset minutes, long name)` set with
`JS_SetTimeZoneHook()`, used by `getTimezoneOffset()` and by
`get_date_string()` for the ` (Name)` suffix; Lumen installs one backed by
ICU's `ucal_*` (`crates/script/src/intl.rs::install_time_zone_hook`).

## V8's RangeError messages

`toFixed`/`toExponential`/`toPrecision` ("invalid number of digits"),
`String.prototype.repeat` ("invalid repeat count") and `BigInt(1.5)`
("cannot convert to BigInt: not an integer") now throw V8's texts
(`toFixed() digits argument must be between 0 and 100`,
`Invalid count value: -1`, `The number 1.5 cannot be converted to a BigInt
because it is not an integer`); fingerprinting scripts compare them.

## Proxies print unnamed in `Function.prototype.toString`

`js_function_toString()` read `name` through a callable proxy's `get` trap
(running page code) and printed it. V8 prints `function () { [native code] }`
without touching the proxy. Fix: empty name for `JS_CLASS_PROXY`, except a
proxy around `Function.prototype.toString` itself (Lumen's
toString-masking proxy), which keeps `toString`.

## `Math` through the `libm` crate, V8's `Math.hypot`

The Math functions called the C runtime's libm; mingw's x87 `sin`/`cos`
reduce large arguments wrongly (`Math.sin(1e10)` was off in the 11th digit,
`Math.sin(-1e300)` entirely) and other functions differ from V8 in the last
bit. Fix: `js_math_*` call `lumen_libm_*` (defined in `src/lib.rs` on the
`libm` crate, FreeBSD msun = fdlibm like V8's ieee754, with V8's
`exp(1) == Math.E` special case), and `Math.hypot` uses V8's algorithm
(scale by the largest magnitude, compensated sum; any infinity wins over
NaN). Pinned by `crates/script/tests/script.rs::math_matches_v8`.

## V8's stack frames in `Error.stack`

QuickJS printed every frame as `at name (file:line:col)` with
`<anonymous>`/`<eval>` names, native frames as `at map (native)`, a
trailing newline, and the browser's own JavaScript (`lumen:prelude`,
`lumen:win`, …) under page callbacks: an event listener's stack showed
`invoke`/`dispatch`/`dispatchEvent` frames of the platform, which Chrome
implements in C++. Challenge scripts (Cloudflare Turnstile) read stacks.
Fix: frames remember their receiver (`JSStackFrame.this_obj`, not owned);
`build_backtrace()` hides `lumen:` frames, `Function.prototype.call`/
`apply`, `Reflect.apply` and built-ins not called by page code, and prints
V8's forms: `Type.name (loc)` for method calls (V8's constructor-name
rules: the constructor's name unless `Object`, else `Symbol.toStringTag`,
read without running code), `new Name (loc)`, `name (loc)`, bare `loc` for
anonymous top-level code, `Type.name (<anonymous>)` for built-ins; frames
are joined without a trailing newline. `Error.prepareStackTrace` gets the
same visible frames. `LUMEN_JS_PLATFORM_FRAMES=1` keeps the hidden frames
for debugging. Pinned by `crates/script/tests/script.rs::error_stacks_have_v8_frames`.

## Adaptive `Array.prototype.sort`

`js_array_sort()` sorted with `rqsort` (an introsort), which costs about
n log n comparator calls even when the array is already sorted. V8's
TimSort finds presorted runs: CNN's charts sort ~2400 mostly sorted
arrays (up to 5k entries) with a `localeCompare` comparator, 2.1 M
comparator calls in Chrome but 18.5 M in Lumen, which kept the page's
engine busy past the 15 s script limit. Fix: `js_array_merge_sort()`, a
natural merge sort over the same `ValueSlot`s and comparator (ties broken
by original position, so the result is the same stable order): ascending
and strictly descending runs are detected first (a sorted or reversed
array costs n - 1 calls, as in V8), then neighbouring runs are merged,
skipping pairs already in order. Typed arrays and internal sorts still use
`rqsort`. Pinned by `crates/script/tests/script.rs::array_sort_is_adaptive_and_stable`.

## Unresolvable references through an exotic prototype

`JS_GetPropertyInternal()` hands the rest of a lookup to a proxy met in the
prototype chain (`get_property`), losing `throw_ref_error`: a global
identifier that resolved through the lazy-globals proxy below
`Window.prototype` (`prelude.js`, which saves ≈60 KB of heap per context
over a getter per global) read as `undefined` instead of throwing a
`ReferenceError`. Fix: with `throw_ref_error`, the proxy's `has` is asked
first and a miss throws as before. Pinned by
`crates/script/tests/script.rs::undeclared_globals_throw_reference_errors`.

## `DOMException` in every realm

`JS_AddIntrinsicAToB()` installed `DOMException` only while its class was
still unregistered in the runtime: the first context got it, later
contexts of the same runtime (every frame's realm) had no `DOMException`
global, so frame scripts (IMDb's jwplayer in an ad frame) threw
`ReferenceError: DOMException is not defined`. Fix: install it whenever
this context has no `DOMException` prototype yet (the class itself is
still registered once). Pinned by
`crates/shell/tests/blank_frames.rs::blank_frames_have_dom_exception`.
