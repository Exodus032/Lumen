# rquickjs-sys 0.15.0 (QuickJS-NG 0.18.0) — local patch

Vendored from the crates.io package (upstream commit `65683b3`, rquickjs
`0.15.0`) and wired through `[patch.crates-io]` in the root `Cargo.toml`.
Changed: `quickjs/quickjs.c`, messages and speed of `quickjs/libregexp.c`, and
`build.rs`, which reruns when `quickjs/` changes, compiles the added files and
passes `-mno-red-zone` on Windows (see "Interpreter speed"). Added in
`quickjs/`: `stack-guard.c`, `quickjs-stress.h`, `callsite.h`, `v8-date.h`, `v8-math.c/.h`, `llvm-atan2.c` and
`core-math/`; their licences are in the files.

Do not add atoms to `quickjs-atom.h` or change opcodes: the bytecode in
`builtin-*.h` and Lumen's code cache number them.
The three `builtin-*.h` are made by `qjsc -C -ss` built from this directory; they
have to be made again when `BC_VERSION` changes.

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

## Proxies print unnamed in `Function.prototype.toString`

`js_function_toString()` read `name` through a callable proxy's `get` trap
(running page code) and printed it. V8 prints `function () { [native code] }`
without touching the proxy. Fix: empty name for `JS_CLASS_PROXY`, except a
proxy around `Function.prototype.toString` itself (Lumen's
toString-masking proxy), which keeps `toString`.

## `Math` and `Number.prototype.toString(radix)` as V8

V8 uses LLVM's libc and fdlibm; the C runtime's results differ in the last
bits. `v8-math.c` has V8's fdlibm functions, `llvm-atan2.c` LLVM's `atan2`
(whose underflow gave `0` for `-0` before), and `core-math/` the correctly
rounded functions of CORE-MATH (MIT). `pow` is CORE-MATH's: V8's comes from the
C runtime and differs in the last digit for about 1 of 2,700 arguments.
`Math.hypot` is V8's algorithm. `js_double_to_radix()` prints fractions with
V8's digits. Pinned by `crates/script/tests/script.rs::math_matches_v8` and
`engine_semantics.rs::language_matches_v8`.

## `stack`, its frames and positions as V8

`stack` is an own accessor of each error (V8's getter and setter pair).
`build_backtrace()` only collects frames (`JSStackTrace`); the text, and
`Error.prepareStackTrace` with its CallSite objects, are made when `stack` is
first read, and the CallSite class with the first call site. Reads by `lumen:`
files run nothing of the page. `Error.captureStackTrace` and
`Error.stackTraceLimit` work as in V8, async frames follow the awaiting
functions, and code from `eval` names where it was called.

Frames remember their receiver (`JSStackFrame.this_obj`, not owned). Frames of
`lumen:` files, `call`/`apply` and built-ins not called by page code are left
out; `LUMEN_JS_PLATFORM_FRAMES=1` keeps them for debugging. A function that
does not fit on the stack is the first frame.

Positions are V8's: columns count UTF-16 units and name the operator, property
or call an error is about. Functions without a name get the one of what they
are assigned to (`o.a = function () {}` is `o.a`), as V8 infers it; `name` does
not show it. Neither is done for `lumen:` files, which keeps their bytecode
small. `col_num` of a function stays in bytes (`fnsource.rs` needs it). Pinned
by `script.rs::error_stacks_have_v8_frames` and
`engine_semantics.rs::language_matches_v8`.

The browser never reads `stack`, `name` or `message` of an error of the page,
which could run its getters or `Error.prepareStackTrace`: `JS_GetErrorInfo()`
gives the text, place, frames and message from the engine's own data. An error
keeps its place when `stack` was read or replaced; for other values
`js_note_throw()` remembers where they were thrown. The place of a syntax error
is only there, not in `stack`, as in V8. Pinned by
`crates/script/tests/page_errors.rs`.

## V8's error messages

`js_throw_msg()` formats V8's texts. The expression in
`a.b.c is not a function` is rebuilt from the bytecode before the call
(`callsite.h`, V8's CallPrinter rules), since the source is not always kept.
`(void 0)()` and `(a, b)()` compile to the same code as other expressions
and print differently. Syntax errors, regular expressions and JSON have V8's
texts too. Pinned by `engine_semantics.rs::language_matches_v8`.

## Order of properties, `caller` and `arguments`

`length`, `name` and `prototype` of functions and classes, and the members of
built-ins, are defined in V8's order. `caller` and `arguments` are accessors of
`Function.prototype`: `null` for sloppy functions, a `TypeError` for others.
`Iterator.prototype.chunks()`/`windows()` and the `InternalError` global, which
V8 does not have, are gone.

## JSON without recursion

`JSON.parse` and `JSON.stringify` keep the open objects on the heap, so
nesting of 100,000 levels works as in V8 and cannot reach the end of the native
stack. Where V8 recurses (a replacer, `toJSON`, indentation) stringify throws
V8's `RangeError` at 5,000 levels. `JSObject.is_in_json` marks objects being
written, which makes the search for cycles free for all others.

## Strict assignment to a named element

`js_is_assignable_global()`: V8 does not count the properties of
WindowProperties, so `'use strict'; id = 1` throws a `ReferenceError`. The link
below `Window.prototype` gets a third argument in its `has` trap for this.

## `Date.parse`

`v8-date.h` is a port of V8's date parser (BSD), which decides what every
format that ECMA-262 leaves open means.

## `WeakRef` and the running job

`new WeakRef()` and `deref()` keep the target until the job queue is empty
(KeepDuringJob), so `new WeakRef({}).deref()` gives the object. References
made by `lumen:` files keep nothing.

## `for…in` over proxies

The enumeration asks a proxy for `ownKeys` and `getPrototypeOf` first, and for
`getOwnPropertyDescriptor` when the loop reaches the key, as V8 does.

## Functions without their source text

`JS_EVAL_FLAG_STRIP_SOURCE` compiles without a copy of the text in every
function (nested ones have theirs again: more than half of a module's memory).
Lumen finds the text of such functions itself (`crates/script/src/fnsource.rs`).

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

## Running out of memory

A page that reaches its memory limit gets a failed allocation somewhere.
Everything that runs script cleans up after one; the compiler and the setup of
a context cannot (half-written bytecode, dozens of unchecked calls). They run
with `JSRuntime.no_fail`: allocations pass the limit, and `js_over_limit()` is
asked at each token and function, where the error can be thrown. If the system
itself has no memory then, the process ends, as it does when Rust code asks.
Pinned by `crates/script/tests/engine_memory.rs`.

## Stress builds

`LUMEN_JS_STRESS=1 cargo test …` builds the engine with `quickjs-stress.h`, for
tests only. Freed blocks are filled and kept, so that a use of one is noticed;
reference counts are only touched in live blocks; blocks have a guard at their
end; whatever is left when a runtime ends is an error. A finding prints the
place and ends the process with status 99; `addr2line -f -e <exe>` reads the
addresses. The header lists the environment variables, among them
`LUMEN_JS_STRESS_GC=N`, a full collection at every Nth new object (1 for small
programs, 100 and more for pages: tests with a time limit fail below that).
`engine_memory.rs` then also makes every single allocation of its programs
fail. `crates/script/tests/misuse.rs` and `crates/shell/tests/dead_realms.rs`
are the tests most worth running this way.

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
- The check that a member is called on an object of its interface
  (`lumen_implements()`) walks many prototypes; a small cache per runtime
  keeps which prototype leads to which. Changing, swapping or freeing an
  object on such a way (`is_prototype`) starts a new epoch, which voids it.
- The allocator keeps the last arena of a size class instead of unmapping
  and mapping it again for each object of a loop.
- Handlers look at the next opcode and do its work too where a pair is common
  (`JS_FUSE_*`): comparison and jump, `x === constant`, `x == null`,
  `typeof x === "…"`, `a && b`, `variable.name`. No opcode is new. Only jumps
  back poll for interrupts.
- Values of the interpreter's stack are copied in two halves (`js_regs()`):
  they were stored so, and a 16-byte load would have to wait for both.
- `find_own_property_at()`: an instruction tries the place where it found its
  property last time before the shape's hash table. The table of places only
  holds guesses that the shape confirms, so nothing ever has to clear it.
- The compiler leaves out the check of a `let`, `const` or `class` variable
  (and of `this` in derived constructors) where it is initialized for sure:
  see `js_var_ready()`. `set_loc_uninitialized` goes with the last check.
  That also makes the short forms (`inc_loc`, `add_loc`) apply to `let`.
- Ordinary arrays, whose iterator, `constructor` and `Symbol.species` nobody
  changed (looked up each time), are iterated, spread, sliced, spliced and
  concatenated without calls or property definitions. `{...o}` of an ordinary
  object takes over its shape; `for…in` goes through the names of the shape.
- Code without a tagged template (`JSFunctionBytecode.is_acyclic`) is not in
  the collector's list but in `JSRuntime.code_list`: no cycle goes through it.
  Each pass of the collector has its own copy of `mark_children()`.
- Regular expressions: the compiler puts the characters a match can start with
  into the header (`re_first_chars()`), and the search only starts there. A
  branch whose first character cannot match (`re_fails_at()`) is not pushed.

Pinned by `crates/script/tests/engine_semantics.rs`, whose expected output
is V8's: `cat engine_semantics.js; echo 'report()'` in Chromium gives it.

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
object gets a new one with the same handler. The second argument says what the
traps only pass on to the target (1: symbols and names that start with neither
`on` nor a digit; 2: symbols and what is found behind the link; 0: nothing):
`lumen_through_link()` goes on there without a call, which every `document.x`
and every missing property of an element took before. Marking an ordinary object fixes
its prototype, as Web IDL asks for the window's chain. Pinned by
`crates/script/tests/interfaces.rs` (`prototype_chains_are_those_of_web_idl`).

## Members borrowed from another realm

A member called on an object of another realm that implements the interface
(`frame.History.prototype.replaceState.call(history)`) is replaced by that
realm's own (`lumen_member_twin()`): the browser's functions work on their
realm's document. If script replaced that one, the original is found among
those `lumen_keep_member()` remembers; so that this costs nothing elsewhere,
methods of interfaces carry `JS_PROP_LENGTH`, which sends writes the slow way.
Pinned by `crates/shell/tests/realms.rs`
(`borrowed_members_work_for_the_document_of_their_object`).

## Contexts end after everything that uses them

A queued job and a `FinalizationRegistry` kept a plain pointer to their
context, which could be freed before the job ran (a frame that is gone, its
`then` called with the page's promise and function). Both hold a reference
now; the context of the last job is let go at the next
`JS_ExecutePendingJob()`, whose caller looks at it for the exception. A freed
context is overwritten so that a pointer to it fails at once. Pinned by
`crates/shell/tests/dead_realms.rs`.

## Windows that outlive their documents

`JS_SwapObjects()` exchanges the contents of two objects, which keep their
identity. The global object of a frame's next document becomes what stood for
the frame before (the last document's global, or the proxy of a cross-origin
window), so `iframe.contentWindow` is one object for as long as the frame is
there and whoever kept it reaches what is there now, as through a
`WindowProxy`. The last document's functions have its old contents as their
global. It runs before any script of the new realm. Pinned by
`crates/shell/tests/site_isolation.rs` (`same_origin_frames_…`).

`JS_GetRealmOf()` names the realm a function was made in: an error that leaves
a callback of another window is that window's to report (`reportIn`). Pinned by
`crates/shell/tests/windows.rs` (`errors_stay_in_their_window`).

## Symbols of the browser

`Symbol()` called by a `lumen:` file, and `Symbol.for('lumen.…')`, which its
realms share, make private names: `Reflect.ownKeys`, `getOwnPropertySymbols`,
`Object.assign` and `Object.freeze` pass them by, and they can be added to
objects script has frozen. Script gets a symbol of its own from
`Symbol.for('lumen.…')`.

"Called by a `lumen:` file" means by its own code, without a function in
between that the page bound (`lumen_called_directly()`): script can have the
browser, or a job, call a native function for it, as in
`Promise.resolve(x).then(Object.assign.bind(null, {}))`. Where the symbols
themselves would be the result (`Symbol.for`, `getOwnPropertySymbols`), the
browser's own files ask for them with a second argument, `'lumen.own'`: a
page's callback, which may be the native function itself, gets other arguments.
Pinned by `crates/script/tests/interfaces.rs`
(`platform_objects_have_no_foreign_properties`, `callbacks_get_no_hidden_symbols`).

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
Whose proxy it is stands in the proxy (`JSProxyData.is_platform`); its handler
may be anything a page likes.
Pinned by `crates/script/tests/interfaces.rs` (`calls_are_checked_like_web_idl`,
`members_come_in_chromes_order`).

## Division after `of` and property names

`js_parse_skip_parens_token()` looks ahead for arrow functions and guesses
whether a slash starts a regular expression. It took one after a variable
named `of` (`(a, of/s)`, common in minified code) and after a keyword that is
a property name (`a.in / 2`), and the script did not parse (tldraw).

## Compiled code belongs to no realm

`JSFunctionBytecode` had a pointer to the realm that compiled it, so every
frame needed its own copy of a library's functions. The realm is now with each
closure, in front of its variable references (`js_new_func_env()`,
`js_func_realm()`); bytecode never changes after it was made. The size is the
same: 8 bytes less for a function, 8 more for a closure. New calls:

- `JS_IsShareableCode()`: false for code with a tagged template, whose object
  belongs to a realm.
- `JS_EvalFunctionThis()`: `JS_EvalFunction()` with a `this`.
- `JS_GlobalNames()`: the global variables compiled code uses. Only the test
  `crates/script/tests/own_globals.rs` asks: a name none of the browser's own
  files declares is a mistake that shows when that line first runs.
- `JS_GetModuleCode()`, `JS_FreeModuleCode()`, `JS_NewModuleOfCode()`: a module
  of its own, with its own bindings, from another realm's compiled module.

`crates/script/src/code.rs` uses them. Pinned by
`crates/shell/tests/shared_code.rs`.

## Functions are read when they are called

`JS_ReadObjectLazy()` reads bytecode like `JS_ReadObject()`, but of a function
inside another only what a closure needs: its flags, name, arguments and
captured variables. Constants, variables, code and positions stay in the
buffer until the first call (`js_load_code()`), which most functions of a
library never see. The buffer is the embedder's, does not change and is given
back when no function waits for it any more. For that the format (`BC_VERSION`
30) has the position of each atom, and the body of a function comes last, after
its length. Functions with a tagged template are read at once: the collector
and `JS_IsShareableCode()` have to know the template's object.

`JS_ReadModuleCode()` does this to a whole module, without looking for its
imports (`JS_ReadObject()` would load them while it reads).
`JS_NewModuleOfCode()` makes a module of it, and `JS_SetModuleCode()` gives its
functions to the module it was written from.

## The wrappers of a document's nodes

`node-table.h` has a class of its own for the objects script sees for nodes, by
the node's number: an entry holds its object (a node of the document) or goes
with it. `JS_NewNodeTable()` makes one; its functions are for the prelude only.
`free_object()` tells the table (`JSObject.is_node`), which queues one job for
all that die until it runs. This replaces a `Map`, `WeakRef`s and a
`FinalizationRegistry` made by script: a quarter of the time per element.

A computed member whose name is a symbol has a cached place like a named one
(`find_own_symbol_at()`): the browser's scripts keep their state there.
`JS_GetString8()` lends the characters of a flat 8-bit string.

## Functions without property values

`js_closure()` gives an ordinary function the shape with `length`, `name` and
maybe `prototype`, but no values (`JSObject.prop` is NULL): pages keep hundreds
of thousands of functions nobody asks for these, and they were two fifths of
each. `js_make_props()` makes the values when somebody finds, adds or deletes a
property; whoever reads `prop[i]` of an object that may be a function calls
`js_has_props()` first. `js_infer_name()` names methods and assigned functions
by their bytecode's name. Pinned by
`crates/script/tests/script.rs::functions_nobody_asks_are_small`.

## When to collect

`JS_RunGC()` lowers the threshold of the next automatic collection to 1.5
times what is left: after a large load it stayed where the largest heap had
put it. `JS_GetHeapGrowth()` returns what came since the last collection.

`JS_NewArrayBuffer()` takes bytes that the embedder allocated: the body of a
response, a piece of a video. Upstream counts only the small header, so a page
that streams video held hundreds of megabytes before it was collected. They
now count (`JSRuntime.outside`) for as long as the buffer has them; the memory
limit does not include them. Pinned by `crates/script/tests/engine_memory.rs`.

## Prefetching in the cycle collector

Marking follows references to objects all over the heap, so nearly every one
is a cache miss. `gc_defer()` prefetches the object a reference leads to and
hands back the one found `GC_QUEUE_SIZE` references earlier, whose reference
count is changed then; `gc_flush()` empties the queue before each phase ends.
`gc_prefetch()` does the same for the next objects of the lists walked. The
phases are order-independent within themselves, so the collected set is the
same; a collection of a large heap takes about 9% less time.

## Hardening

With GCC on Windows the engine is built with `-fstack-protector` (functions
with byte buffers or `alloca`; the guard and what happens when it was changed
are in `quickjs/stack-guard.c`, so no libssp DLL is needed),
`_FORTIFY_SOURCE=2`, local variables that start as
zero, and without the optimizations that assume there is no signed overflow,
no access through another type and no null pointer where one was used. The
stress builds (above) still find what these only make harmless.

Measured in processor cycles over eleven script pieces, in pairs: all of it
together costs 0.5 %. `-fstack-protector-strong` would cost 4 % more,
`_FORTIFY_SOURCE=3` 2 %, a guard and zeroing in `JS_CallInternal()` up to 10 %
of a call-heavy script; that function is exempt.

## No memory left

A failed allocation does one of these (`crates/memory` waits before one fails):

- Something large that script asked for at once is a `RangeError` with V8's
  text: "Array buffer allocation failed", "Invalid string length" (from 1 MB),
  "Invalid array length" (other requests from 64 MB).
- Anything else is `out of memory`. After `JS_EndOnOutOfMemory(rt)` no `catch`
  sees it (not even if there was no memory for the error object), script stops,
  and `JS_TakeOutOfMemory(rt)` tells the embedder, who ends the page, as V8 does.
- The parser and `JS_NewContext()` cannot deal with it (`rt->no_fail`; upstream
  aborts). They are left by a jump (`js_escape_begin()`); what they had made
  is lost and unlinked from the collector's lists. Sources from 256 KB are
  only parsed when 16 bytes for each of theirs could be allocated, so that the
  jump is rare. Pinned by `crates/script/tests/engine_memory.rs`.

`JS_NoteScarce()` (any thread) makes running script collect its garbage soon.
The collector also runs before the heap reaches its limit: its threshold could
lie above that.

## Shared memory

`JS_SetAtomicsHooks()` hands `Atomics.wait` and `Atomics.notify` to the
embedder: threads that wait in WebAssembly wait in the same place, and one
that waits asks now and then whether its script is to end
(`JS_IsInterrupted()`). `JS_SetArrayBufferBytes()` lets the resizable buffer
of a WebAssembly memory grow with it.
