//! An allocator that knows how much each thread holds.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

/// What no reader may hold, whatever its own limit: beyond this the process
/// ends with a message instead of filling the computer's memory.
const STOP: isize = 6 << 30;

thread_local! {
    static HELD: Cell<isize> = const { Cell::new(0) };
    static PEAK: Cell<isize> = const { Cell::new(0) };
    static CASE: Cell<u64> = const { Cell::new(0) };
}

/// The global allocator of a test binary that checks readers. It counts the
/// bytes each thread allocates; blocks freed by another thread stay counted.
pub struct Meter;

fn add(size: usize) {
    HELD.with(|held| {
        let now = held.get() + size as isize;
        held.set(now);
        PEAK.with(|peak| peak.set(peak.get().max(now)));
        if now > STOP && now - size as isize <= STOP {
            let case = CASE.with(Cell::get);
            eprintln!("input {case}: more than {STOP} bytes held, giving up");
            std::process::abort();
        }
    });
}

fn sub(size: usize) {
    HELD.with(|held| held.set(held.get() - size as isize));
}

// SAFETY: every call is passed on to the system allocator unchanged; the
// counters are plain thread-local cells without destructors.
unsafe impl GlobalAlloc for Meter {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        add(layout.size());
        // SAFETY: the caller's contract is the system allocator's.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        add(layout.size());
        // SAFETY: as above.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        sub(layout.size());
        // SAFETY: as above.
        unsafe { System.dealloc(block, layout) }
    }

    unsafe fn realloc(&self, block: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        // The new block exists beside the old one while it is copied.
        add(size);
        sub(layout.size());
        // SAFETY: as above.
        unsafe { System.realloc(block, layout, size) }
    }
}

/// Starts measuring this thread for input `case`.
pub(crate) fn start(case: u64) -> isize {
    CASE.with(|c| c.set(case));
    let held = HELD.with(Cell::get);
    PEAK.with(|peak| peak.set(held));
    held
}

/// The most this thread held since [`start`] returned `before`, on top of it.
pub(crate) fn peak(before: isize) -> usize {
    (PEAK.with(Cell::get) - before).max(0) as usize
}
