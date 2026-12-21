//! The WebAssembly implementation's one unsafe island (`PLAN.md` §5): an
//! `ArrayBuffer` aliasing wasmi's linear-memory bytes, raw re-entry from a
//! host callback into the executing `Store`, and rebuilding the `Ctx` of a
//! host callback.
//!
//! # Invariants
//!
//! * [`AlienBuffer`] points at a wasmi `Memory`'s bytes. The `Memory` entity
//!   is owned by [`WasmRt`](crate::wasm::WasmRt) and stays alive because the
//!   buffer keeps a reference to that state; between `Memory::grow` calls the
//!   pointer is stable (wasmi's linear memory only reallocates on grow).
//!   `wasm::sync_memories` checks every memory's base pointer and size at
//!   each point where JavaScript can run (before host callbacks, after
//!   exports and start functions, and in the memory natives); when they
//!   moved, it detaches every `AlienBuffer` aliasing that memory before JS
//!   can touch it. The next `buffer` read creates a new one, and views over
//!   the old buffer throw as the spec requires.
//! * [`caller_mut`] receives the `Caller` of a host function whose JS
//!   callback is currently running. The host trampoline installs the pointer
//!   immediately around the JS call and clears it afterwards, saving and
//!   restoring any outer pointer for re-entrant wasm→JS→wasm calls. The
//!   `Caller` outlives every use.
//! * [`js_ctx`] rebuilds a `Ctx` from the context pointer the natives were
//!   installed in; the runtime lock is held for the whole host callback.
//!
//! Nothing else in the crate is unsafe (`lib.rs` keeps `deny(unsafe_code)`
//! with an `allow` on this module).

use std::cell::RefCell;
use std::ptr::NonNull;
use std::rc::Rc;

use rquickjs::{ArrayBuffer, ArrayBufferSource, Ctx, Result};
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
    ArrayBuffer::from_source(
        ctx.clone(),
        AlienBuffer {
            ptr,
            len,
            _keep: state,
        },
    )
}

/// A `JSContext*` of one realm, safe to carry in the wasmi `Store`.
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
