//! A process in which pages run may make no code pages. A thread that turns
//! a compiled module into code is let off for just that.

use std::ffi::c_void;

/// `ThreadDynamicCodePolicy`
const DYNAMIC_CODE: i32 = 2;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentThread() -> *mut c_void;
    fn SetThreadInformation(
        thread: *mut c_void,
        class: i32,
        information: *const u32,
        length: u32,
    ) -> i32;
}

/// (Fails where nothing is forbidden: nothing has to be allowed there.)
fn allow(code: bool) -> bool {
    let flags = u32::from(code);
    // SAFETY: the handle is that of the calling thread, the class takes a
    // `u32`.
    unsafe { SetThreadInformation(GetCurrentThread(), DYNAMIC_CODE, &flags, 4) != 0 }
}

struct Allowed;

impl Drop for Allowed {
    fn drop(&mut self) {
        allow(false);
    }
}

/// `make` may make memory with code in it. (Such memory is never writable at
/// the same time: wasmtime writes it, then changes it for good.)
pub fn making<R>(make: impl FnOnce() -> R) -> R {
    let _allowed = allow(true).then_some(Allowed);
    make()
}
