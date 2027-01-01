# rquickjs-core 0.15.0, patched for Lumen

Vendored from crates.io (`[patch.crates-io]` in the workspace `Cargo.toml`).
Changes are marked `Lumen patch`.

- `src/context/owner.rs`, `src/context/opaque.rs`, `src/context/ctx.rs`,
  `src/class.rs`: the map of class prototypes a `Context` keeps in its
  `JSContext` was freed with the `Context`, while the `JSContext` lives on as
  long as script holds a function or a job of it (a frame that was removed or
  navigated). The next native call there that made a function read the freed
  map (airbnb.co.uk, nytimes.com). The pointer is null now once the `Context`
  is gone, and such a context makes prototypes as they are asked for, without
  keeping them: the map holds references the garbage collector cannot see.
  Pinned by `crates/shell/tests/dead_realms.rs`.
- `Class::instance()` keeps the prototype until the object is made. In a
  context without an owner that prototype is new and nothing else holds it: the
  object was made with a freed one. Found by a stress build ("Stress builds" in
  `rquickjs-sys/README-patch.md`) running `dead_realms.rs`.
- `src/value/string.rs`: `String::to_string` (and with it every string a native
  takes) turns lone surrogates into U+FFFD instead of failing: `'😀'.slice(0, 1)`
  as a node's text threw a `TypeError`. ASCII strings are copied from the
  engine's own characters, without a C string between.
- `src/allocator/rust.rs`: a request whose size overflows gets null; the panic
  could not leave the C code and ended the process.
- `src/context/ctx.rs`, `src/value.rs`, `src/class/ffi.rs`: cheaper calls of
  natives. Contexts and values are counted in place (`JS_DupValueInline` & co.
  in `rquickjs-sys/src/inlines/common.rs`), and a call does not look its class
  up. A small native took 120 ns, most of it in those calls into C.
- `src/value/array.rs`: an array of a `Vec` is made at once (`JS_NewArrayFrom`).
- `src/value/module.rs`: `Module::declare_without_source`, which passes the
  engine's `JS_EVAL_FLAG_STRIP_SOURCE`.
- `src/value/module.rs`: `Module::from_value` and `Module::as_raw`, for modules
  that share compiled code ("Compiled code belongs to no realm" in
  `rquickjs-sys/README-patch.md`).
