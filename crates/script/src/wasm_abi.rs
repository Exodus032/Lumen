//! The WebAssembly implementation's one unsafe island (`PLAN.md` §5): an
//! `ArrayBuffer` aliasing linear-memory bytes, raw re-entry from a
//! host callback into the executing `Store`, and rebuilding the `Ctx` of a
//! host callback.
//!
//! # Invariants
//!
//! * [`AlienBuffer`] points at a `Memory`'s bytes. The `Memory` entity
//!   is owned by the store in [`WasmRt`](crate::wasm::WasmRt), which the
//!   buffer keeps a reference to. The store ends before that when the realm
//!   does (`release` in `wasm.rs`): it detaches every `AlienBuffer` first, as
//!   other realms of the runtime may hold them. Between `Memory::grow` calls
//!   the pointer is stable (linear memory only moves when it grows).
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
//! * Bytes several realms share are in [`shared`] for as long as a buffer or
//!   a message has them, wherever that is.
//!
//! Nothing else in the crate is unsafe (`lib.rs` keeps `deny(unsafe_code)`
//! with an `allow` on this module).

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{c_int, c_void};
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::atomic::AtomicU64;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use lumen_wasm::park::{self, Woken};
use lumen_wasm::wasmtime::{Caller, SharedMemory};
use rquickjs::{ArrayBuffer, ArrayBufferSource, Ctx, Exception, Result};

use crate::wasm::{Host, WasmRt};

/// A fixed-size `ArrayBuffer` view over a linear memory.
pub(crate) struct AlienBuffer {
    ptr: *mut u8,
    len: usize,
    /// Keeps the owning [`WasmRt`] (and thus the `Memory`) alive for as
    /// long as JavaScript can reach these bytes.
    _keep: Rc<RefCell<WasmRt>>,
}

// SAFETY: the buffer is only ever handed to the (single-threaded) QuickJS
// runtime that also owns `WasmRt`; the runtime lives on the thread that
// created it and no other thread touches these bytes.
unsafe impl Send for AlienBuffer {}

// SAFETY: `as_ptr` returns a pointer valid for `self.len` bytes until the
// buffer is detached or dropped; `WasmRt` (kept alive by `_keep`) owns the
// the `Memory` backing it.
unsafe impl ArrayBufferSource for AlienBuffer {
    fn as_ptr(&self) -> *mut u8 {
        self.ptr
    }

    fn len(&self) -> usize {
        self.len
    }
}

/// Creates a JavaScript `ArrayBuffer` over `ptr`/`len`, keeping `state` alive.
/// Callers must pass a pointer to `len` writable bytes owned by a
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

/// Bytes that several realms share.
#[expect(dead_code, reason = "it only keeps them")]
enum Shared {
    /// Of a `SharedArrayBuffer` script made.
    Bytes(Box<[AtomicU64]>),
    Memory(SharedMemory),
}

/// All of them, by address, with how many buffers and messages have each.
fn shared() -> MutexGuard<'static, HashMap<usize, (usize, Shared)>> {
    static SHARED: LazyLock<Mutex<HashMap<usize, (usize, Shared)>>> = LazyLock::new(Mutex::default);
    SHARED.lock().unwrap_or_else(PoisonError::into_inner)
}

extern "C" fn shared_new(_: *mut c_void, size: u64) -> *mut c_void {
    let mut bytes = Vec::new();
    let words = (size as usize).div_ceil(8).max(1);
    if bytes.try_reserve_exact(words).is_err() {
        return std::ptr::null_mut();
    }
    bytes.resize_with(words, AtomicU64::default);
    let bytes = bytes.into_boxed_slice();
    let place = bytes.as_ptr().cast_mut();
    shared().insert(place as usize, (1, Shared::Bytes(bytes)));
    place.cast()
}

extern "C" fn shared_again(_: *mut c_void, place: *mut c_void) {
    if let Some(entry) = shared().get_mut(&(place as usize)) {
        entry.0 += 1;
    }
}

extern "C" fn shared_gone(_: *mut c_void, place: *mut c_void) {
    release_shared(place as usize);
}

fn release_shared(place: usize) {
    let mut all = shared();
    if let Some(entry) = all.get_mut(&place) {
        entry.0 = entry.0.saturating_sub(1);
        if entry.0 == 0 {
            // (Freed without the lock.)
            let last = all.remove(&place);
            drop(all);
            drop(last);
        }
    }
}

unsafe extern "C" fn atomics_wait(
    ctx: *mut rquickjs::qjs::JSContext,
    place: *const c_void,
    wide: bool,
    value: i64,
    timeout: i64,
) -> c_int {
    let timeout = u64::try_from(timeout).ok().map(Duration::from_millis);
    // SAFETY: the context whose `Atomics.wait` this is.
    let over = || unsafe { JS_IsInterrupted(ctx) };
    // SAFETY: the engine checked that the element is inside of the shared
    // buffer, which holds its bytes; those are aligned to 8 and script
    // elsewhere changes them in single accesses.
    match unsafe { park::wait_at(place.cast(), wide, value, timeout, &over) } {
        Woken::Notified => 0,
        Woken::OtherValue => 1,
        Woken::TimedOut => 2,
        Woken::Over => 3,
    }
}

unsafe extern "C" fn atomics_notify(place: *const c_void, count: c_int) -> c_int {
    park::notify(place as usize, count.max(0) as u32) as c_int
}

/// From now on `SharedArrayBuffer`s of the context's runtime can go to other
/// realms. (There are none before.)
pub(crate) fn share_buffers(ctx: &Ctx<'_>) {
    let functions = rquickjs::qjs::JSSharedArrayBufferFunctions {
        sab_alloc: Some(shared_new),
        sab_free: Some(shared_gone),
        sab_dup: Some(shared_again),
        sab_opaque: std::ptr::null_mut(),
    };
    // SAFETY: a live runtime, which copies the functions.
    unsafe {
        let rt = rquickjs::qjs::JS_GetRuntime(ctx.as_raw().as_ptr());
        rquickjs::qjs::JS_SetSharedArrayBufferFunctions(rt, &functions);
        JS_SetAtomicsHooks(atomics_wait, atomics_notify);
    }
}

/// Whether `Atomics.wait` may block the thread of the context.
pub(crate) fn let_wait(ctx: &Ctx<'_>) {
    // SAFETY: a live runtime; the call only sets a flag.
    unsafe {
        let rt = rquickjs::qjs::JS_GetRuntime(ctx.as_raw().as_ptr());
        rquickjs::qjs::JS_SetCanBlock(rt, true);
    }
}

fn buffer_at<'js>(
    ctx: &Ctx<'js>,
    place: usize,
    len: usize,
    max: usize,
) -> Result<rquickjs::Value<'js>> {
    // SAFETY: `place` is in `shared()` with at least `len` and `max` bytes,
    // and the caller has a share of it; the buffer takes one of its own
    // (`shared_again`), which it gives back when it goes (`shared_gone`).
    unsafe {
        let value = rquickjs::qjs::JS_NewArrayBuffer(
            ctx.as_raw().as_ptr(),
            place as *mut u8,
            len as _,
            max as _,
            None,
            std::ptr::null_mut(),
            true,
        );
        if rquickjs::qjs::JS_IsException(value) {
            return Err(rquickjs::Error::Exception);
        }
        Ok(rquickjs::Value::from_raw(ctx.clone(), value))
    }
}

/// A `SharedArrayBuffer` over all of `memory`.
pub(crate) fn shared_buffer<'js>(
    ctx: &Ctx<'js>,
    memory: SharedMemory,
) -> Result<rquickjs::Value<'js>> {
    share_buffers(ctx);
    let (place, len) = (memory.data().as_ptr() as usize, memory.data_size());
    // (A memory never moves.)
    let entry = || (0, Shared::Memory(memory));
    shared().entry(place).or_insert_with(entry).0 += 1;
    let made = buffer_at(ctx, place, len, 0);
    release_shared(place);
    made
}

/// The realm's `SharedArrayBuffer`.
pub(crate) fn shared_class<'js>(ctx: &Ctx<'js>) -> Result<rquickjs::Value<'js>> {
    let place = shared_new(std::ptr::null_mut(), 0) as usize;
    let buffer = buffer_at(ctx, place, 0, 0);
    release_shared(place);
    let prototype = buffer?.as_object().and_then(|b| b.get_prototype());
    prototype
        .ok_or(rquickjs::Error::Unknown)?
        .get("constructor")
}

/// `SharedArrayBuffer`s in messages, by ticket: where, how long, how long
/// they may become (0: no longer).
type Sent = HashMap<String, (usize, usize, usize)>;

fn buffers_sent() -> MutexGuard<'static, Sent> {
    static SENT: LazyLock<Mutex<Sent>> = LazyLock::new(Mutex::default);
    SENT.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether the shared buffer `value` waits under `ticket` now.
pub(crate) fn send_shared(
    ctx: &Ctx<'_>,
    value: &rquickjs::Value<'_>,
    ticket: String,
) -> bool {
    let mut len = 0;
    // SAFETY: a live value; the call only reads a number.
    let max = unsafe { JS_GetSharedArrayBufferLimit(value.as_raw()) };
    let max = usize::try_from(max).unwrap_or(0);
    // SAFETY: a live value; not a buffer: null and an exception.
    let place = unsafe {
        rquickjs::qjs::JS_GetArrayBuffer(ctx.as_raw().as_ptr(), &mut len, value.as_raw())
    };
    if place.is_null() {
        ctx.catch();
        return false;
    }
    let place = place as usize;
    match shared().get_mut(&place) {
        Some(entry) => entry.0 += 1,
        None => return false,
    }
    buffers_sent().insert(ticket, (place, len as usize, max));
    true
}

pub(crate) fn take_shared<'js>(ctx: &Ctx<'js>, ticket: &str) -> Result<rquickjs::Value<'js>> {
    share_buffers(ctx);
    let sent = buffers_sent().remove(ticket);
    let (place, len, max) = sent.ok_or(rquickjs::Error::Unknown)?;
    let made = buffer_at(ctx, place, len, max);
    release_shared(place);
    made
}

/// Nobody will receive what was sent under `ticket`.
pub(crate) fn discard_shared(ticket: &str) {
    let sent = buffers_sent().remove(ticket);
    if let Some((place, ..)) = sent {
        release_shared(place);
    }
}

/// What tells objects apart; 0 for other values.
pub(crate) fn address(value: &rquickjs::Value<'_>) -> usize {
    if !value.is_object() {
        return 0;
    }
    // SAFETY: an object's value holds a pointer, which is only compared.
    unsafe { rquickjs::qjs::JS_VALUE_GET_PTR(value.as_raw()) as usize }
}

/// The lowest 64 bits of a BigInt.
pub(crate) fn low_bits(ctx: &Ctx<'_>, value: &rquickjs::BigInt<'_>) -> Result<i64> {
    let mut out = 0i64;
    // SAFETY: a live BigInt of this context, for which the conversion runs
    // no script; `out` is written before it is read.
    let failed = unsafe {
        rquickjs::qjs::JS_ToBigInt64(ctx.as_raw().as_ptr(), &mut out, value.as_value().as_raw())
    };
    match failed {
        0 => Ok(out),
        _ => Err(rquickjs::Error::Exception),
    }
}

/// Whether `value` is an error no `catch` sees.
pub(crate) fn is_uncatchable(_: &Ctx<'_>, value: &rquickjs::Value<'_>) -> bool {
    // SAFETY: a live value; the call only reads a flag.
    unsafe { rquickjs::qjs::JS_IsUncatchableError(value.as_raw()) }
}

unsafe extern "C" {
    // The vendored QuickJS (`quickjs.c`, lumen patch).
    fn JS_PinArrayBuffer(buffer: rquickjs::qjs::JSValueConst);
    fn JS_IsInterrupted(ctx: *mut rquickjs::qjs::JSContext) -> bool;
    fn JS_SetAtomicsHooks(
        wait: unsafe extern "C" fn(
            *mut rquickjs::qjs::JSContext,
            *const c_void,
            bool,
            i64,
            i64,
        ) -> c_int,
        notify: unsafe extern "C" fn(*const c_void, c_int) -> c_int,
    );
    fn JS_SetArrayBufferBytes(
        buffer: rquickjs::qjs::JSValueConst,
        data: *mut u8,
        len: c_int,
        max: c_int,
    );
    fn JS_IsPinnedArrayBuffer(buffer: rquickjs::qjs::JSValueConst) -> bool;
    fn JS_GetSharedArrayBufferLimit(buffer: rquickjs::qjs::JSValueConst) -> c_int;
}

/// Makes `buffer`, one of [`alias_buffer`], show other bytes of its memory
/// (the same demands) and resizable up to `max` bytes.
pub(crate) fn set_bytes(buffer: &rquickjs::Value<'_>, ptr: *mut u8, len: usize, max: usize) {
    let max = i32::try_from(max).unwrap_or(i32::MAX);
    let len = i32::try_from(len).unwrap_or(i32::MAX).min(max);
    // SAFETY: a live value; the call only changes pinned buffers, and those
    // are over memories, for whose bytes the caller stands.
    unsafe { JS_SetArrayBufferBytes(buffer.as_raw(), ptr, len, max) };
}

/// Whether `value` is a buffer of [`alias_buffer`], which script cannot
/// transfer: the new object would alias the bytes unknown to
/// `wasm::sync_memories`.
pub(crate) fn is_pinned(value: &rquickjs::Value<'_>) -> bool {
    // SAFETY: a live value; the call only reads a flag.
    unsafe { JS_IsPinnedArrayBuffer(value.as_raw()) }
}

/// The `JSContext*` that runs wasm, safe to carry in the engine's `Store`: only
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
