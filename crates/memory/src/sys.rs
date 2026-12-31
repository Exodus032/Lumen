//! The few calls into Windows. None of them allocates in this process.

use std::ffi::c_void;
use std::sync::atomic::{AtomicPtr, Ordering};

use windows_sys::Win32::Foundation::{
    CloseHandle, EXCEPTION_STACK_OVERFLOW, HANDLE, WAIT_OBJECT_0,
};
use windows_sys::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH,
    EXCEPTION_POINTERS,
};
use windows_sys::Win32::System::Memory::{
    CreateMemoryResourceNotification, GetProcessHeaps, HeapCompact, HeapOptimizeResources,
    HeapSetInformation, LowMemoryResourceNotification, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE,
    PAGE_GUARD, PAGE_READWRITE, QueryMemoryResourceNotification, VirtualAlloc, VirtualFree,
};
use windows_sys::Win32::System::SystemInformation::{
    GetTickCount64, GlobalMemoryStatusEx, MEMORYSTATUSEX,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentThreadId, INFINITE, SetEvent, Sleep, WaitForMultipleObjects,
};

/// Milliseconds since Windows started.
pub fn now() -> u64 {
    // SAFETY: a plain call.
    unsafe { GetTickCount64() }
}

pub fn thread() -> u32 {
    // SAFETY: a plain call.
    unsafe { GetCurrentThreadId() }
}

pub fn sleep(ms: u32) {
    // SAFETY: a plain call.
    unsafe { Sleep(ms) }
}

/// Whether Windows has `bytes` right now.
pub fn has(bytes: usize) -> bool {
    match commit(bytes.max(1)) {
        Some(p) => {
            release(p);
            true
        }
        None => false,
    }
}

fn commit(bytes: usize) -> Option<*mut c_void> {
    // SAFETY: new pages at a place Windows chooses.
    let p = unsafe {
        VirtualAlloc(
            std::ptr::null(),
            bytes,
            MEM_COMMIT | MEM_RESERVE,
            PAGE_READWRITE,
        )
    };
    (!p.is_null()).then_some(p)
}

fn release(p: *mut c_void) {
    // SAFETY: the start of pages from `commit`, which nobody uses.
    unsafe { VirtualFree(p, 0, MEM_RELEASE) };
}

/// Promised, never touched: it takes no physical memory.
static RESERVE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
/// Enough for the shell to hear of it and to discard a tab.
const RESERVE_BYTES: usize = 64 << 10;

/// Whether the reserve is there (again).
pub fn fill_reserve() -> bool {
    if !RESERVE.load(Ordering::Relaxed).is_null() {
        return true;
    }
    let Some(p) = commit(RESERVE_BYTES) else {
        return false;
    };
    let before = RESERVE.swap(p, Ordering::AcqRel);
    if !before.is_null() {
        release(before);
    }
    true
}

pub fn free_reserve() {
    let p = RESERVE.swap(std::ptr::null_mut(), Ordering::AcqRel);
    if !p.is_null() {
        release(p);
    }
}

/// Bytes Windows can still promise.
pub fn commit_left() -> u64 {
    let mut status = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: writes the live local, whose size `dwLength` gives.
    match unsafe { GlobalMemoryStatusEx(&raw mut status) } {
        0 => u64::MAX,
        _ => status.ullAvailPageFile,
    }
}

/// What the watcher sleeps on.
pub struct Signals {
    event: HANDLE,
    /// Null when there is no such object.
    low: HANDLE,
}

// SAFETY: handles belong to the process, not to a thread.
unsafe impl Send for Signals {}

/// The event of [`Signals`], for [`wake`].
static EVENT: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

impl Signals {
    pub fn new() -> Option<Signals> {
        // SAFETY: plain calls; the handles are never closed.
        let (event, low) = unsafe {
            (
                CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()),
                CreateMemoryResourceNotification(LowMemoryResourceNotification),
            )
        };
        if event.is_null() {
            if !low.is_null() {
                // SAFETY: made above, used by nobody.
                unsafe { CloseHandle(low) };
            }
            return None;
        }
        EVENT.store(event, Ordering::Release);
        Some(Signals { event, low })
    }

    /// Windows says that there is little physical memory.
    pub fn low(&self) -> bool {
        let mut low = 0;
        // SAFETY: a live handle (or null, which fails) and a live local.
        !self.low.is_null()
            && unsafe { QueryMemoryResourceNotification(self.low, &raw mut low) } != 0
            && low != 0
    }

    /// Sleep until [`wake`], until memory is low if that `counts`, or for `ms`.
    pub fn sleep(&self, counts: bool, ms: Option<u32>) {
        let both = [self.event, self.low];
        let count = if counts && !self.low.is_null() { 2 } else { 1 };
        // SAFETY: that many live handles.
        let woken =
            unsafe { WaitForMultipleObjects(count, both.as_ptr(), 0, ms.unwrap_or(INFINITE)) };
        debug_assert!(woken != WAIT_OBJECT_0 + count);
    }
}

pub fn wake() {
    let event = EVENT.load(Ordering::Acquire);
    if !event.is_null() {
        // SAFETY: a handle that is never closed.
        unsafe { SetEvent(event) };
    }
}

/// Return what the heaps have free to Windows.
pub fn compact_heaps() {
    let mut heaps = [std::ptr::null_mut(); 64];
    // SAFETY: `GetProcessHeaps` writes at most `heaps.len()` handles into the
    // live array and returns the total count (clamped below); `HeapCompact`
    // only coalesces free blocks of a valid heap handle of this process;
    // `HeapSetInformation` reads the live 8 bytes it is given.
    unsafe {
        let n = (GetProcessHeaps(heaps.len() as u32, heaps.as_mut_ptr()) as usize).min(heaps.len());
        for &heap in &heaps[..n] {
            HeapCompact(heap, 0);
        }
        // `HEAP_OPTIMIZE_RESOURCES_INFORMATION { Version: 1, Flags: 0 }`,
        // for all heaps of the process.
        let info = [1u32, 0];
        HeapSetInformation(
            std::ptr::null_mut(),
            HeapOptimizeResources,
            info.as_ptr().cast(),
            size_of_val(&info),
        );
    }
}

/// A stack grows page by page. When Windows has no page for it, that is a
/// "stack overflow" with most of the stack unused, and the process ends: wait
/// for memory there as well.
pub fn watch_stacks() {
    // SAFETY: the handler stays for the life of the process.
    unsafe { AddVectoredExceptionHandler(1, Some(stack_full)) };
}

/// A stack with less than this left is really full. (Windows calls one full
/// that has 32 KB left.)
const FULL: usize = 48 << 10;
/// What a stack grows by here.
const STEP: usize = 8 << 10;
/// Below that: pages that raise the next exception. (More than std's
/// `SetThreadStackGuarantee`, which Windows keeps as such pages.)
const GUARD: usize = 32 << 10;

#[cfg(target_arch = "x86_64")]
unsafe extern "system" fn stack_full(info: *mut EXCEPTION_POINTERS) -> i32 {
    // SAFETY: Windows passes a live record.
    if unsafe { (*(*info).ExceptionRecord).ExceptionCode } != EXCEPTION_STACK_OVERFLOW {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let (limit, bottom): (usize, usize);
    // SAFETY: `NT_TIB::StackLimit` (the lowest page in use) and
    // `TEB::DeallocationStack` (the lowest that is reserved) of this thread.
    unsafe {
        std::arch::asm!(
            "mov {}, gs:[0x10]",
            "mov {}, gs:[0x1478]",
            out(reg) limit,
            out(reg) bottom,
            options(nostack, readonly, preserves_flags)
        );
    }
    if limit < bottom + FULL {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let low = limit - STEP;
    let get = |at: usize, bytes, protection| {
        // SAFETY: pages of this thread's reserved stack below what it uses.
        !unsafe { VirtualAlloc(at as *const c_void, bytes, MEM_COMMIT, protection) }.is_null()
    };
    // (Giving up is the end of the process.)
    let mut wait = crate::alloc::Wait::insistent(STEP + GUARD);
    while !(get(low, STEP, PAGE_READWRITE) && get(low - GUARD, GUARD, PAGE_READWRITE | PAGE_GUARD))
    {
        if !wait.again() {
            return EXCEPTION_CONTINUE_SEARCH;
        }
    }
    // SAFETY: the stack is that long now.
    unsafe {
        std::arch::asm!("mov gs:[0x10], {}", in(reg) low, options(nostack, preserves_flags));
    }
    EXCEPTION_CONTINUE_EXECUTION
}

#[cfg(not(target_arch = "x86_64"))]
unsafe extern "system" fn stack_full(_: *mut EXCEPTION_POINTERS) -> i32 {
    EXCEPTION_CONTINUE_SEARCH
}
