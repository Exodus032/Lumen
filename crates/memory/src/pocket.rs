//! The small blocks a thread freed last, for what it allocates next. Most
//! allocations of a browser are strings and lists that are gone a moment
//! later, and Windows' heap takes as long for one as the work they are made
//! for: a third of a write to `style` was spent there.
//!
//! Threads that work for a page have a pocket. It holds a few blocks of each
//! size, less than 30 KB in all, until the thread rests. All blocks up to
//! [`LARGEST`] have one of its sizes, whether a pocket is there or not.

use std::alloc::{GlobalAlloc, Layout, System};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicUsize, Ordering};

use windows_sys::Win32::System::Threading::TlsAlloc;

/// 16, 32, 48, … bytes: what blocks of the segment heap hold, which the
/// browser's manifest asks for. (Other sizes, as the older heap has them, made
/// a page 6 MB larger.)
const SIZES: usize = 16;
const LARGEST: usize = size(SIZES - 1);

const fn size(class: usize) -> usize {
    class * 16 + 16
}

/// How many of a size are kept.
const fn most(class: usize) -> u8 {
    if size(class) <= 64 { 32 } else { 12 }
}

/// The size of the block for `bytes`; `None`: no pocket takes it.
#[inline(always)]
pub fn class(bytes: usize, align: usize) -> Option<usize> {
    (bytes <= LARGEST && align <= 16).then(|| bytes.saturating_sub(1) / 16)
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

/// Debug builds look whether a block in a pocket stays as it was, and hands
/// out no zeros that nobody promised.
#[cfg(debug_assertions)]
mod check {
    use super::Free;
    use std::io::Write;

    const FREED: u8 = 0xd5;

    /// (A panic would allocate.)
    fn end(what: &[u8]) -> ! {
        let _ = std::io::stderr().write_all(what);
        std::process::abort()
    }

    /// `block` is about to join the list from `first`.
    pub unsafe fn put(block: *mut u8, size: usize, mut first: *mut Free) {
        while !first.is_null() {
            if first.cast() == block {
                end(b"lumen: a block was freed twice\n");
            }
            // SAFETY: in the pocket.
            first = unsafe { (*first).next };
        }
        // SAFETY: nobody's any more.
        unsafe { block.write_bytes(FREED, size) };
    }

    /// `block` leaves the pocket.
    pub unsafe fn take(block: *mut u8, size: usize) {
        let link = size_of::<Free>();
        // SAFETY: filled by `put`.
        let rest = unsafe { std::slice::from_raw_parts(block.add(link), size - link) };
        if rest.iter().any(|&b| b != FREED) {
            end(b"lumen: a block was written to after it was freed\n");
        }
        // SAFETY: as above.
        unsafe { block.write_bytes(FREED, link) };
    }
}
#[cfg(not(debug_assertions))]
mod check {
    #[inline(always)]
    pub unsafe fn put(_: *mut u8, _: usize, _: *mut super::Free) {}
    #[inline(always)]
    pub unsafe fn take(_: *mut u8, _: usize) {}
}

struct Pocket {
    blocks: [*mut Free; SIZES],
    counts: [u8; SIZES],
}

/// Where a thread's pocket is: a slot for thread-local values in the thread's
/// own block (`gs:[0x1480 + 8 * slot]`); 0: nobody has one. `thread_local!`
/// allocates on this target, and `TlsGetValue` clears the last error.
static PLACE: AtomicUsize = AtomicUsize::new(0);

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

/// From now on threads can [`open`] one.
pub fn start() {
    if PLACE.load(Ordering::Relaxed) != 0 {
        return;
    }
    // SAFETY: a plain call.
    let slot = unsafe { TlsAlloc() };
    // (The first 64 slots are in the block; nobody has taken them yet.)
    if slot < 64 {
        PLACE.store(0x1480 + slot as usize * 8, Ordering::Release);
    }
}

/// The thread's pocket, if it has one.
#[inline(always)]
fn mine() -> Option<*mut Pocket> {
    let place = PLACE.load(Ordering::Relaxed);
    if place == 0 {
        return None;
    }
    let pocket = read(place);
    (!pocket.is_null()).then_some(pocket)
}

/// Give this thread a pocket until [`close`]; whether it got one.
pub fn open() -> bool {
    let place = PLACE.load(Ordering::Acquire);
    if place == 0 || mine().is_some() {
        return false;
    }
    // SAFETY: the layout has a size; zeros are an empty pocket. The heap is
    // asked directly, not through this file.
    let pocket = unsafe { System.alloc_zeroed(Layout::new::<Pocket>()) };
    write(place, pocket.cast());
    !pocket.is_null()
}

/// The thread has no pocket any more.
pub fn close() {
    empty();
    if let Some(pocket) = mine() {
        write(PLACE.load(Ordering::Relaxed), null_mut());
        // SAFETY: from `open`, and nobody finds it any more.
        unsafe { System.dealloc(pocket.cast(), Layout::new::<Pocket>()) };
    }
}

/// Give back what is in the pocket. (A block that a resting thread keeps also
/// keeps its surroundings.)
pub fn empty() {
    let Some(pocket) = mine() else { return };
    // SAFETY: this thread's alone; `put` left whole blocks there.
    unsafe {
        for class in 0..SIZES {
            let mut block = std::mem::replace(&mut (*pocket).blocks[class], null_mut());
            (*pocket).counts[class] = 0;
            while !block.is_null() {
                let next = (*block).next;
                check::take(block.cast(), size(class));
                System.dealloc(block.cast(), whole(class));
                block = next;
            }
        }
    }
}

/// A block of `class`, if the thread has one.
#[inline(always)]
pub fn take(class: usize) -> Option<*mut u8> {
    let pocket = mine()?;
    // SAFETY: this thread's alone; `put` left whole blocks there.
    unsafe {
        let block = (*pocket).blocks[class];
        if block.is_null() {
            return None;
        }
        (*pocket).blocks[class] = (*block).next;
        (*pocket).counts[class] -= 1;
        check::take(block.cast(), size(class));
        Some(block.cast())
    }
}

/// Keep `block`, of `class` and nobody's any more; false: there is no room.
#[inline(always)]
pub fn put(class: usize, block: *mut u8) -> bool {
    let Some(pocket) = mine() else { return false };
    // SAFETY: this thread's alone; the block has room for a pointer.
    unsafe {
        if (*pocket).counts[class] >= most(class) {
            return false;
        }
        check::put(block, size(class), (*pocket).blocks[class]);
        let block = block.cast::<Free>();
        (*block).next = (*pocket).blocks[class];
        (*pocket).blocks[class] = block;
        (*pocket).counts[class] += 1;
    }
    true
}
