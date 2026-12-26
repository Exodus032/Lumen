//! Compiling leaves the process heap with a lot of free memory between what
//! stays. Windows keeps that unless it is asked.

use std::ffi::c_void;

#[repr(C)]
struct OptimizeResources {
    version: u32,
    flags: u32,
}

const HEAP_OPTIMIZE_RESOURCES: i32 = 3;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetProcessHeap() -> *mut c_void;
    fn HeapSetInformation(
        heap: *mut c_void,
        class: i32,
        information: *const OptimizeResources,
        length: usize,
    ) -> i32;
    fn HeapCompact(heap: *mut c_void, flags: u32) -> usize;
}

/// Give free memory back to Windows.
pub fn give_back() {
    let all = OptimizeResources {
        version: 1,
        flags: 0,
    };
    // SAFETY: the process heap is always there; the first call takes a
    // structure of that length and version, both only touch free memory.
    unsafe {
        let heap = GetProcessHeap();
        HeapSetInformation(heap, HEAP_OPTIMIZE_RESOURCES, &all, size_of_val(&all));
        HeapCompact(heap, 0);
    }
}
