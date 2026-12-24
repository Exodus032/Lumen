# rquickjs-sys 0.15.0 (QuickJS-NG 0.18.0) — local patch

Vendored from the crates.io package (upstream commit `65683b3`, rquickjs
`0.15.0`) and wired through `[patch.crates-io]` in the root `Cargo.toml`.
Only `quickjs/quickjs.c` differs, plus two lines in `build.rs`: a
`rerun-if-changed` for it (the build script otherwise reruns only on
environment changes, so edits to the C source were not rebuilt) and
`-mno-red-zone` on Windows (see "Interpreter speed").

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

## Muted errors

`JS_MuteScript(ctx, file)` mutes the errors of a script (HTML's "muted
errors"): `build_backtrace()` marks an error object made while its code runs
(or by its syntax) before anything of the page sees it, and leaves out
`Error.prepareStackTrace`, which V8 runs only when the stack is read.
The heading of such an error's stack (`lumen_muted_error_head`) reads plain
properties only: `toString`, getters and proxies of the page would receive the
error. `JS_IsMutedError(value)` reads the mark and `JS_GetMutedErrorStack`
that stack for the console. Pinned by
`crates/shell/tests/origin_policy.rs::errors_of_other_origins_scripts_are_muted`.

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

## `var` of a lazily defined global

`JS_DefineGlobalVar()` looked for an own property of the global object
only: `var IntersectionObserver = typeof IntersectionObserver ===
"function" ? … : fake` (Carbon Ads) shadowed the lazily defined global with
`undefined`, and the page then used the fake. Fix: when the prototype chain
has the name, read it (which defines a lazy global on the window) and look
again. Pinned by `crates/script/tests/script.rs::var_keeps_lazy_globals`.

## `DOMException` in every realm

`JS_AddIntrinsicAToB()` installed `DOMException` only while its class was
still unregistered in the runtime: the first context got it, later
contexts of the same runtime (every frame's realm) had no `DOMException`
global, so frame scripts (IMDb's jwplayer in an ad frame) threw
`ReferenceError: DOMException is not defined`. Fix: install it whenever
this context has no `DOMException` prototype yet (the class itself is
still registered once). Pinned by
`crates/shell/tests/blank_frames.rs::blank_frames_have_dom_exception`.

## Code objects and checked strings in `eval` (`JS_SetEvalHook`)

`eval(x)` returned every non-string unchanged. With Trusted Types an
`eval(trustedScript)` runs the script's text, in the caller's scope when the
call is a direct eval, and a document whose CSP says
`require-trusted-types-for 'script'` checks every string (`eval("…")` and
the source the Function constructors assemble). Neither can be done by
wrapping `window.eval`, which would make each direct eval an indirect one.
Fix: an optional hook per context, set with `JS_SetEvalHook()` and asked by
`JS_EvalObject()` for objects, and for strings only when the context asked
for it; it returns the source to evaluate, the argument itself, or an
exception. Without a hook nothing changes. The context is the realm of the
eval that was called. Lumen sets it when a realm first uses Trusted Types
(`crates/script/src/trusted.rs`). Pinned by
`crates/script/tests/trusted_types.rs`.

## Interpreter speed

Profiles of heavy sites (BBC, YouTube, IMDb) spend their script time in the
interpreter loop, property creation and calls. Changes, each marked
`Lumen patch` in `quickjs.c`:

- `ENABLE_DUMPS` is opt-in. Upstream enables it in every build with
  assertions: a flag test before each bytecode instruction and a list link
  (16 bytes) in each string. The assertions stay.
- `JS_CallInternal()` uses the System V calling convention
  (`JS_CALL_ABI`): the Windows one passes its three 16-byte `JSValue`s by
  pointer to copies. The function is static and its address is not taken, so
  no Rust or C caller outside the file sees it. GCC would use a red zone in
  such functions, which Windows does not have, hence `-mno-red-zone`.
- Reference drops, strict equality and calls of native functions run inline
  in the loop (`js_free_value_inline()`, `js_strict_eq_fast()`,
  `js_call_bytecode()`); only the last reference, character comparisons and
  bytecode callees leave it.
- Shape transitions "shape + (atom, flags) -> shape" are cached
  (`js_shape_transition_add()`, 256 entries per runtime, allocated on first
  use). Objects built the same way no longer compare all earlier properties
  for each one added, nor create and destroy the intermediate shapes. The
  table owns its shapes and is dropped at the start of each collection, so it
  keeps nothing alive past one.
- `OP_define_field` adds a new property of an ordinary extensible object
  directly; everything else (exotic, frozen, existing key) goes through
  `JS_DefinePropertyValue()` as before.
- Ordinary functions start from a ready shape (`function_shape`,
  `constructor_shape`) instead of defining `length`, `name` and `prototype`
  one by one.
- Lookups of names on arrays (`array.push`) go on to the prototype without
  the exotic slow path.
- The allocator keeps the last arena of a size class instead of unmapping
  and mapping it again for each object of a loop.

Pinned by `crates/script/tests/engine_semantics.rs`, whose expected output
is V8's.

## `continue` in `for (let ...)` loops

`continue` jumped to the increment without closing the iteration's scope, so
closures created before it saw the next iteration's variables:
`for (let i = 0; i < 2; i++) { fns.push(() => i); if (i == 0) continue; }`
gave `1, 1`. Fix: it jumps to the end of the body (`label_iter_end`), where
the scope is closed. Pinned by `engine_semantics.rs`
(`continue_gets_a_new_binding`).

## Calls with more than 65,535 arguments

`build_arg_list()` refused argument arrays longer than `JS_MAX_LOCAL_VARS`,
the limit of the 16-bit operands of local variables. V8's limit is its stack:
about 124,000 arguments, and svelte.dev's playground passes that many. The
array is on the heap and its length a `uint32_t`, so `apply()`,
`Reflect.apply()`/`construct()` and spread calls now take
`JS_MAX_CALL_ARGS` (124,108, Chrome 159's limit for `Math.max.apply`) and
throw V8's `RangeError: Maximum call stack size exceeded` beyond it. Callees
that copy arguments to the C stack (bound functions, built-ins called with too
few) check the stack limit before they do. Pinned by
`crates/script/tests/engine_semantics.rs::calls_take_as_many_arguments_as_v8`.

## Nodes of another realm (`JS_SetRealmHook`)

A node moved from one same-origin realm's document to another's keeps the
prototypes of the realm that made it, as in V8. The browser's functions on
them (compiled from `lumen:` files) work on their own realm's document,
though. `JS_MarkAdopted()` flags such an object; when `JS_CallInternal()`
enters a function of a `lumen:` file (`JSFunctionBytecode.is_platform`) with
a flagged `this` whose owner property names another realm, that realm's hook
(`JS_SetRealmHook()`) supplies the function to run instead. Other calls pay
one bit test. `JS_CallRealmHook()` lets a realm ask another one's hook; the
call holds the hook and its realm. (Pinned by a test in
`crates/script/src/realm.rs`.)
Pinned by `crates/shell/tests/realms.rs`.

## Pinned array buffers

`JS_PinArrayBuffer()` marks a buffer script cannot transfer
(`JS_IsPinnedArrayBuffer()` tells): `ArrayBuffer.prototype.transfer()` and its
variants throw. They moved the data pointer to a new object, so the memory of
a WebAssembly instance stayed reachable after it had grown and moved. Pinned
by `crates/script/tests/wasm.rs` (`memory_buffers_cannot_be_transferred`).

## RegExp legacy static properties

`RegExp.$1` to `$9`, `lastMatch`, `lastParen`, `leftContext`, `rightContext`
and `input` (and their short names) tell the realm's last match, as in V8.
`js_regexp_record_match()` keeps the string and the positions; matches of
`lumen:` files do not count. Pinned by
`crates/script/tests/engine_semantics.rs` (`regexp_remembers_its_last_match`).

## Own properties defined late

`JS_MarkLateOwn()` marks an object (a prototype, the window) some of whose
properties are defined when first needed. Lookups through it reach a proxy;
reflection on the object itself (`getOwnPropertyDescriptor(s)`,
`getOwnPropertyNames`, `hasOwn`, `defineProperty`, `for…in` …)
calls the realm's `JS_SetLateOwnHook()` function first, unless the browser
itself asks. Pinned by `crates/script/tests/interfaces.rs`
(`members_show_when_an_object_is_inspected`).

## Links: helper proxies in prototype chains

`JS_MarkLink()` marks a proxy the browser put into a prototype chain (handler
attributes, members and globals that load on first use, named access). Lookups
go through it as ever, and `lumen:` files see it; script's `getPrototypeOf`,
`__proto__`, `isPrototypeOf`, `instanceof` and `for…in` see its target
(`lumen_shown_proto()`). A prototype script sets goes behind the link: the
object gets a new one with the same handler. Marking an ordinary object fixes
its prototype, as Web IDL asks for the window's chain. Pinned by
`crates/script/tests/interfaces.rs` (`prototype_chains_are_those_of_web_idl`).

## Symbols of the browser

`Symbol()` called by a `lumen:` file, and `Symbol.for('lumen.…')`, which its
realms share, make private names: `Reflect.ownKeys`, `getOwnPropertySymbols`,
`Object.assign` and `Object.freeze` pass them by, and they can be added to
objects script has frozen. Script gets a symbol of its own from
`Symbol.for('lumen.…')`. Pinned by `crates/script/tests/interfaces.rs`
(`platform_objects_have_no_foreign_properties`).

## Members of interfaces check their calls (`JS_FixInterface`, `JS_MarkMember`)

Web IDL refuses a call on an object that does not implement the interface, one
with too few arguments, a constructor called without `new` and an interface
without a constructor. The functions of `lumen:` files that
`JS_FixInterface()` finds on an interface object or its prototype are marked as
members (`is_member`; `home_object` is the prototype), and `JS_CallInternal()`
checks calls of marked functions unless the browser's own script makes them:
V8's messages, as a rejected promise for members marked `returns_promise`. The
number of required arguments is the function's `length`. A function several
interfaces share (a mixin's) becomes one function per interface; members have
no `prototype` and are no constructors. `JS_IllegalConstructor()` gives
`illegal()` (prelude.js) the start of its message.

The members of an interface are also brought into Blink's order: attributes as
defined, constants, operations by name, `constructor`, symbols, with the
exceptions of `crates/script/src/order.txt`. A page-made proxy has none of the
browser's private symbols, so it is no platform object as an argument either.
Pinned by `crates/script/tests/interfaces.rs` (`calls_are_checked_like_web_idl`,
`members_come_in_chromes_order`).

## Prefetching in the cycle collector

Marking follows references to objects all over the heap, so nearly every one
is a cache miss. `gc_defer()` prefetches the object a reference leads to and
hands back the one found `GC_QUEUE_SIZE` references earlier, whose reference
count is changed then; `gc_flush()` empties the queue before each phase ends.
`gc_prefetch()` does the same for the next objects of the lists walked. The
phases are order-independent within themselves, so the collected set is the
same; a collection of a large heap takes about 9% less time.
