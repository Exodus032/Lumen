//! The small blocks a thread freed last, for what it allocates next. Most
//! allocations of a browser are strings and lists that are gone a moment
//! later, and Windows' heap takes as long for one as the work they are made
//! for: a third of a write to `style` was spent there.
//!
//! A pocket belongs to its thread and holds a few blocks of each size, less
//! than 30 KB in all. All blocks up to [`LARGEST`] have one of its sizes,
//! whether a pocket is there or not.

use std::alloc::{GlobalAlloc, Layout, System};
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

use windows_sys::Win32::System::Threading::{FLS_OUT_OF_INDEXES, FlsAlloc, FlsSetValue, TlsAlloc};

/// 8, 24, 40, … bytes: what blocks of the heap hold (16 less 8 for its own).
const SIZES: usize = 16;
const LARGEST: usize = size(SIZES - 1);

const fn size(class: usize) -> usize {
    class * 16 + 8
}

/// How many of a size are kept.
const fn most(class: usize) -> u8 {
    if size(class) <= 72 { 32 } else { 12 }
}

/// The size of the block for `bytes`; `None`: no pocket takes it.
#[inline(always)]
pub fn class(bytes: usize, align: usize) -> Option<usize> {
    (bytes <= LARGEST && align <= 16).then(|| (bytes + 7) / 16)
}

/// The layout the heap is asked for.
#[inline(always)]
pub fn whole(class: usize) -> Layout {
    // SAFETY: small, and 8 is a power of two. (The heap aligns to 16.)
    unsafe { Layout::from_size_align_unchecked(size(class), 8) }
}

struct Free {
    next: *mut Free,
}

struct Pocket {
    blocks: [*mut Free; SIZES],
    counts: [u8; SIZES],
}

/// Where the thread's pocket is: a slot for thread-local values in the thread's
/// own block (`gs:[0x1480 + 8 * slot]`); 0: nobody has one. `thread_local!`
/// allocates on this target, and `TlsGetValue` clears the last error.
static PLACE: AtomicUsize = AtomicUsize::new(0);
/// Its value there tells Windows to call [`gone`] as the thread ends.
static ENDING: AtomicU32 = AtomicU32::new(FLS_OUT_OF_INDEXES);

/// The thread has given its pocket back.
const GONE: *mut Pocket = 1 as *mut Pocket;

#[inline(always)]
fn read(place: usize) -> *mut Pocket {
    let pocket;
    // SAFETY: a slot of this thread's environment block that is ours.
    unsafe {
        std::arch::asm!("mov {}, gs:[{}]", out(reg) pocket, in(reg) place,
            options(nostack, preserves_flags, readonly));
    }
    pocket
}

fn write(place: usize, pocket: *mut Pocket) {
    // SAFETY: as above.
    unsafe {
        std::arch::asm!("mov gs:[{}], {}", in(reg) place, in(reg) pocket,
            options(nostack, preserves_flags));
    }
}

/// From now on threads have pockets.
pub fn start() {
    if PLACE.load(Ordering::Relaxed) != 0 {
        return;
    }
    // SAFETY: two plain calls; `gone` has the signature asked for.
    let (slot, ending) = unsafe { (TlsAlloc(), FlsAlloc(Some(gone))) };
    // (The first 64 slots are in the block; nobody has taken them yet.)
    if slot < 64 && ending != FLS_OUT_OF_INDEXES {
        ENDING.store(ending, Ordering::Relaxed);
        PLACE.store(0x1480 + slot as usize * 8, Ordering::Release);
    }
}

/// A block of `class`, if the thread has one.
#[inline(always)]
pub fn take(class: usize) -> Option<*mut u8> {
    let place = PLACE.load(Ordering::Relaxed);
    if place == 0 {
        return None;
    }
    let pocket = read(place);
    if pocket <= GONE {
        return None;
    }
    // SAFETY: this thread's alone; `put` left whole blocks there.
    unsafe {
        let block = (*pocket).blocks[class];
        if block.is_null() {
            return None;
        }
        (*pocket).blocks[class] = (*block).next;
        (*pocket).counts[class] -= 1;
        Some(block.cast())
    }
}

/// Keep `block`, of `class` and nobody's any more; false: there is no room.
#[inline(always)]
pub fn put(class: usize, block: *mut u8) -> bool {
    let place = PLACE.load(Ordering::Acquire);
    if place == 0 {
        return false;
    }
    let mut pocket = read(place);
    if pocket <= GONE {
        pocket = match pocket {
            GONE => return false,
            _ => make(place),
        };
        if pocket.is_null() {
            return false;
        }
    }
    // SAFETY: this thread's alone; the block has room for a pointer.
    unsafe {
        if (*pocket).counts[class] >= most(class) {
            return false;
        }
        let block = block.cast::<Free>();
        (*block).next = (*pocket).blocks[class];
        (*pocket).blocks[class] = block;
        (*pocket).counts[class] += 1;
    }
    true
}

#[cold]
#[inline(never)]
fn make(place: usize) -> *mut Pocket {
    // SAFETY: the layout has a size; zeros are an empty pocket. The heap is
    // asked directly, not through this file.
    unsafe {
        let pocket = System
            .alloc_zeroed(Layout::new::<Pocket>())
            .cast::<Pocket>();
        if pocket.is_null() {
            return null_mut();
        }
        if FlsSetValue(ENDING.load(Ordering::Relaxed), pocket.cast::<c_void>()) == 0 {
            System.dealloc(pocket.cast(), Layout::new::<Pocket>());
            write(place, GONE);
            return null_mut();
        }
        write(place, pocket);
        pocket
    }
}

/// The thread ends. (It may still free what it has after this.)
unsafe extern "system" fn gone(pocket: *const c_void) {
    let pocket = pocket.cast_mut().cast::<Pocket>();
    if pocket.is_null() {
        return;
    }
    write(PLACE.load(Ordering::Relaxed), GONE);
    // SAFETY: from `make`, for this thread; nobody finds it any more.
    unsafe {
        for (class, &first) in (*pocket).blocks.iter().enumerate() {
            let mut block = first;
            while !block.is_null() {
                let next = (*block).next;
                System.dealloc(block.cast(), whole(class));
                block = next;
            }
        }
        System.dealloc(pocket.cast(), Layout::new::<Pocket>());
    }
}
