//! Script and the end of memory (`lumen_memory`): garbage is collected when
//! little is left, and script that finds none ends its page, as in Chrome.

#![allow(unsafe_code)]

use std::sync::Once;

use rquickjs::{Context, qjs};

unsafe extern "C" {
    // (Not in the generated bindings: `README-patch.md` of rquickjs-sys.)
    fn JS_NoteScarce();
    fn JS_EndOnOutOfMemory(rt: *mut qjs::JSRuntime);
    fn JS_TakeOutOfMemory(rt: *mut qjs::JSRuntime) -> bool;
}

/// Running script collects its garbage when memory is short. (Runtimes at
/// rest are asked by their engines.)
fn watch() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // SAFETY: the call only counts up an atomic number.
        std::mem::forget(lumen_memory::listen(|| unsafe { JS_NoteScarce() }));
    });
}

/// From now on script of `context`'s runtime that runs out of memory cannot
/// catch that, and [`ran_out`] tells.
pub(crate) fn end_when_out(context: &Context) {
    watch();
    // SAFETY: the context and its runtime are alive.
    unsafe { JS_EndOnOutOfMemory(qjs::JS_GetRuntime(context.as_raw().as_ptr())) }
}

/// Whether script ran out of memory since the last call.
pub(crate) fn ran_out(context: &Context) -> bool {
    // SAFETY: the context and its runtime are alive.
    unsafe { JS_TakeOutOfMemory(qjs::JS_GetRuntime(context.as_raw().as_ptr())) }
}
