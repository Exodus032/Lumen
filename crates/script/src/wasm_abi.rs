//! The WebAssembly implementation's one unsafe island (`PLAN.md` §5): an
//! `ArrayBuffer` aliasing wasmi's linear-memory bytes, raw re-entry from a
//! host callback into the executing `Store`, and rebuilding the `Ctx` of a
//! host callback.
//!
//! # Invariants
//!
//! * [`AlienBuffer`] points at a wasmi `Memory`'s bytes. The `Memory` entity
//!   is owned by the store in [`WasmRt`](crate::wasm::WasmRt), which the
//!   buffer keeps a reference to. The store ends before that when the realm
//!   does (`release` in `wasm.rs`): it detaches every `AlienBuffer` first, as
//!   other realms of the runtime may hold them. Between `Memory::grow` calls
//!   the pointer is stable (wasmi's linear memory only reallocates on grow).
//!   `wasm::sync_memories` checks every memory's base pointer and size at
//!   each point where JavaScript can run (before host callbacks, after
//!   exports and start functions, failed ones too, and in the memory
//!   natives); when they
//!   moved, it detaches every `AlienBuffer` aliasing that memory before JS
//!   can touch it. The next `buffer` read creates a new one, and views over
//!   the old buffer throw as the spec requires. Script cannot move the bytes
//!   to another object (`JS_PinArrayBuffer`).
//! * [`caller_mut`] receives the `Caller` of a host function whose JS
//!   callback is currently running. The host trampoline installs the pointer
//!   immediately around the JS call and clears it afterwards, saving and
//!   restoring any outer pointer for re-entrant wasm→JS→wasm calls. The
//!   `Caller` outlives every use, and `wasm::with_store` takes the pointer
//!   away while it uses it, so there is one reference at a time.
//! * [`js_ctx`] rebuilds a `Ctx` from the context pointer of whoever runs
//!   wasm (`wasm::with_store` sets it), who lives until the host callback is
//!   over; the runtime lock is held for all of it.
//!
//! Nothing else in the crate is unsafe (`lib.rs` keeps `deny(unsafe_code)`
//! with an `allow` on this module).

use std::cell::RefCell;
use std::ptr::NonNull;
use std::rc::Rc;

use rquickjs::{ArrayBuffer, ArrayBufferSource, Ctx, Exception, Result};
use wasmi::Caller;

use crate::wasm::{Host, WasmRt};

/// A fixed-size `ArrayBuffer` view over a wasmi linear memory.
pub(crate) struct AlienBuffer {
    ptr: *mut u8,
    len: usize,
    /// Keeps the owning [`WasmRt`] (and thus the wasmi `Memory`) alive for as
    /// long as JavaScript can reach these bytes.
    _keep: Rc<RefCell<WasmRt>>,
}

// SAFETY: the buffer is only ever handed to the (single-threaded) QuickJS
// runtime that also owns `WasmRt`; the runtime lives on the thread that
// created it and no other thread touches these bytes.
unsafe impl Send for AlienBuffer {}

// SAFETY: `as_ptr` returns a pointer valid for `self.len` bytes until the
// buffer is detached or dropped; `WasmRt` (kept alive by `_keep`) owns the
// wasmi `Memory` backing it.
unsafe impl ArrayBufferSource for AlienBuffer {
    fn as_ptr(&self) -> *mut u8 {
        self.ptr
    }

    fn len(&self) -> usize {
        self.len
    }
}

/// Creates a JavaScript `ArrayBuffer` over `ptr`/`len`, keeping `state` alive.
/// Callers must pass a pointer to `len` writable bytes owned by a wasmi
/// `Memory` in `state`, stable until the buffer is detached or dropped (the
/// only caller in `wasm.rs` does).
pub(crate) fn alias_buffer<'js>(
    ctx: &Ctx<'js>,
    ptr: *mut u8,
    len: usize,
    state: Rc<RefCell<WasmRt>>,
) -> Result<ArrayBuffer<'js>> {
    let buffer = ArrayBuffer::from_source(
        ctx.clone(),
        AlienBuffer {
            ptr,
            len,
            _keep: state,
        },
    )?;
    // SAFETY: a live value; the call only sets a flag.
    unsafe { JS_PinArrayBuffer(buffer.as_value().as_raw()) };
    Ok(buffer)
}

unsafe extern "C" {
    // The vendored QuickJS (`quickjs.c`, lumen patch).
    fn JS_PinArrayBuffer(buffer: rquickjs::qjs::JSValueConst);
    fn JS_IsPinnedArrayBuffer(buffer: rquickjs::qjs::JSValueConst) -> bool;
}

/// Whether `value` is a buffer of [`alias_buffer`], which script cannot
/// transfer: the new object would alias the bytes unknown to
/// `wasm::sync_memories`.
pub(crate) fn is_pinned(value: &rquickjs::Value<'_>) -> bool {
    // SAFETY: a live value; the call only reads a flag.
    unsafe { JS_IsPinnedArrayBuffer(value.as_raw()) }
}

/// The `JSContext*` that runs wasm, safe to carry in the wasmi `Store`: only
/// valid while it does.
#[derive(Clone, Copy)]
pub(crate) struct JsCtxPtr(pub(crate) *mut rquickjs::qjs::JSContext);

// SAFETY: the store and the context live on the same thread; the pointer is
// only dereferenced in a host callback of that same realm.
unsafe impl Send for JsCtxPtr {}
unsafe impl Sync for JsCtxPtr {}

/// The context behind a host callback's [`Host`]. The runtime lock is held
/// for the whole host callback and the pointer is the one the natives were
/// installed in.
pub(crate) fn js_ctx(ptr: JsCtxPtr) -> Ctx<'static> {
    // SAFETY: see the type's invariants; `Ctx` duplicates the context and is
    // dropped at the end of the host callback.
    unsafe { Ctx::from_raw(NonNull::new_unchecked(ptr.0)) }
}

/// The `Caller` of the host function whose JS callback is running. The
/// trampoline stores the pointer immediately around the JS call and clears
/// (or restores an outer) pointer afterwards; the caller is alive and not
/// otherwise borrowed for that window.
pub(crate) fn caller_mut<'a>(ptr: *mut ()) -> &'a mut Caller<'a, Host> {
    // SAFETY: see above; the pointer was produced from a live `Caller`.
    unsafe { &mut *(ptr as *mut Caller<'a, Host>) }
}

/// Throws an error that no `catch` sees, as when QuickJS is interrupted.
pub(crate) fn throw_uncatchable(ctx: &Ctx<'_>, message: &str) -> rquickjs::Error {
    match Exception::from_message(ctx.clone(), message) {
        Ok(exception) => {
            // SAFETY: a live error object of this context.
            unsafe {
                rquickjs::qjs::JS_SetUncatchableError(
                    ctx.as_raw().as_ptr(),
                    exception.as_object().as_raw(),
                );
            }
            exception.throw()
        }
        Err(e) => e,
    }
}
