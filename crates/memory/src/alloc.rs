//! The allocator, and how long who waits.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

#[cfg(all(windows, target_arch = "x86_64"))]
use crate::pocket;
use crate::{MODE, Mode, Slot, now, slot};

/// Script asks for this much at once, and again when it is refused.
const BLOCK: usize = 1 << 20;
/// Requests from here on may be more than could ever come back.
const LARGE: usize = 16 << 20;
/// Nobody waits long for this much.
const HUGE: usize = 64 << 20;

/// In milliseconds. A page's thread waits this long…
const PAGE: u64 = 3_000;
/// …or this long for something large;
const PAGE_LARGE: u64 = 700;
/// or this long when it gave up a moment ago (what fails next is the report
/// of that);
const PAGE_AGAIN: u64 = 200;
/// a helper process;
const HELPER: u64 = 1_500;
/// everybody else. (Pages end long before: `Straits`.)
const LONG: u64 = 30_000;
/// So long after a [`BLOCK`] was refused the same or more fails at once, and
/// others wait for [`PAGE_AGAIN`] only: script that tries again in a loop
/// would hang otherwise.
const AGAIN: u64 = 2_000;
/// What a thread that gave up may need until its page is gone.
pub(crate) const GRACE: u64 = 20_000;

/// The pocket's part on other systems: no block is small.
#[cfg(not(all(windows, target_arch = "x86_64")))]
mod pocket {
    use std::alloc::Layout;
    pub fn class(_: usize, _: usize) -> Option<usize> {
        None
    }
    pub fn whole(_: usize) -> Layout {
        unreachable!("there are no classes")
    }
    pub fn take(_: usize) -> Option<*mut u8> {
        None
    }
    pub fn put(_: usize, _: *mut u8) -> bool {
        false
    }
}

/// The system's allocator. When it has nothing, see the crate; small blocks
/// see `pocket`.
pub struct Allocator;

// SAFETY: every pointer comes from `System` and goes back to it, with a layout
// it was made with: the caller's, or for small blocks the whole one of their
// class, which has room for the caller's. Between two owners a small block may
// be in a pocket. `retry` returns what its closure got from `System`, or null.
unsafe impl GlobalAlloc for Allocator {
    #[inline]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let layout = match pocket::class(layout.size(), layout.align()) {
            Some(class) => match pocket::take(class) {
                Some(p) => return p,
                None => pocket::whole(class),
            },
            None => layout,
        };
        // SAFETY: the caller's promises, handed on.
        let p = unsafe { System.alloc(layout) };
        if p.is_null() {
            // SAFETY: the same.
            return retry(layout.size(), || unsafe { System.alloc(layout) });
        }
        p
    }

    #[inline]
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let layout = match pocket::class(layout.size(), layout.align()) {
            Some(class) => match pocket::take(class) {
                Some(p) => {
                    // SAFETY: a block of the class has room for them.
                    unsafe { p.write_bytes(0, layout.size()) };
                    return p;
                }
                None => pocket::whole(class),
            },
            None => layout,
        };
        // SAFETY: the caller's promises, handed on.
        let p = unsafe { System.alloc_zeroed(layout) };
        if p.is_null() {
            // SAFETY: the same.
            return retry(layout.size(), || unsafe { System.alloc_zeroed(layout) });
        }
        p
    }

    #[inline]
    unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
        let layout = match pocket::class(layout.size(), layout.align()) {
            Some(class) if pocket::put(class, p) => return,
            Some(class) => pocket::whole(class),
            None => layout,
        };
        // SAFETY: the caller's promises, handed on.
        unsafe { System.dealloc(p, layout) }
    }

    #[inline]
    unsafe fn realloc(&self, p: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let (old, new) = (
            pocket::class(layout.size(), layout.align()),
            pocket::class(size, layout.align()),
        );
        if let (Some(old), Some(new)) = (old, new) {
            if old == new {
                return p;
            }
            // SAFETY: the caller's promises; the new block is another one, and
            // both have room for the smaller size.
            unsafe {
                let to = self.alloc(Layout::from_size_align_unchecked(size, layout.align()));
                if !to.is_null() {
                    to.copy_from_nonoverlapping(p, size.min(layout.size()));
                    self.dealloc(p, layout);
                }
                return to;
            }
        }
        let layout = old.map_or(layout, pocket::whole);
        let size = new.map_or(size, |class| pocket::whole(class).size());
        // SAFETY: the caller's promises, handed on.
        let new = unsafe { System.realloc(p, layout, size) };
        if new.is_null() {
            // SAFETY: the same: a block that could not grow is unchanged.
            return retry(size, || unsafe { System.realloc(p, layout, size) });
        }
        new
    }
}

#[cold]
#[inline(never)]
fn retry(size: usize, get: impl Fn() -> *mut u8) -> *mut u8 {
    let mut wait = Wait::new(size);
    while wait.again() {
        let p = get();
        if !p.is_null() {
            return p;
        }
    }
    std::ptr::null_mut()
}

/// When the last [`BLOCK`] was refused, and how large it was.
static LAST_AT: AtomicU64 = AtomicU64::new(0);
static LAST_SIZE: AtomicUsize = AtomicUsize::new(0);

/// Waiting for `size` bytes.
pub(crate) struct Wait {
    size: usize,
    /// Since when, and until when; nothing before the first failure.
    time: Option<(u64, u64)>,
    insists: bool,
    /// The browser needs this thread.
    needed: bool,
    slot: Option<&'static Slot>,
}

impl Wait {
    pub fn new(size: usize) -> Wait {
        Wait {
            size,
            time: None,
            insists: false,
            needed: false,
            slot: None,
        }
    }

    /// Whoever's thread this is: the browser needs that it goes on.
    pub fn insistent(size: usize) -> Wait {
        Wait {
            insists: true,
            ..Wait::new(size)
        }
    }

    /// It failed: whether to try again (after a while).
    pub fn again(&mut self) -> bool {
        let mode = MODE.load(Ordering::Relaxed);
        if mode == Mode::Off as u8 {
            return false;
        }
        let now = now();
        let Some((since, until)) = self.time else {
            let slot = slot();
            self.slot = slot;
            let until = |at: fn(&Slot) -> &AtomicU64| {
                slot.is_some_and(|s| at(s).load(Ordering::Relaxed) > now)
            };
            let (clearing, spent) = (until(|s| &s.grace), until(|s| &s.spent));
            let patience = if mode == Mode::Helper as u8 {
                HELPER
            } else if self.size >= HUGE {
                PAGE_LARGE
            } else if slot.is_none() || self.insists {
                self.needed = true;
                LONG
            } else if clearing && self.size < BLOCK {
                LONG
            } else if spent {
                PAGE_AGAIN
            } else if self.size >= LARGE {
                PAGE_LARGE
            } else {
                PAGE
            };
            if self.size >= BLOCK
                && !self.needed
                && now < LAST_AT.load(Ordering::Relaxed) + AGAIN
                && self.size >= LAST_SIZE.load(Ordering::Relaxed)
            {
                kick(false);
                LAST_AT.store(now, Ordering::Relaxed);
                return false;
            }
            self.time = Some((now, now + patience));
            // (At once: the reserve is free now.)
            kick(self.needed);
            return true;
        };
        if now >= until {
            if self.size >= BLOCK {
                LAST_SIZE.store(self.size, Ordering::Relaxed);
                LAST_AT.store(now, Ordering::Relaxed);
            } else if let Some(slot) = self.slot {
                slot.spent.store(now + AGAIN, Ordering::Relaxed);
            }
            return false;
        }
        kick(false);
        pause(if now - since < 200 { 10 } else { 40 });
        true
    }
}

impl Drop for Wait {
    fn drop(&mut self) {
        if self.needed {
            #[cfg(windows)]
            crate::watch::served();
        }
    }
}

/// Tell the watcher; `waits`: of one more thread the browser needs.
fn kick(waits: bool) {
    #[cfg(windows)]
    crate::watch::failed(waits);
    #[cfg(not(windows))]
    let _ = waits;
}

fn pause(ms: u32) {
    #[cfg(windows)]
    crate::sys::sleep(ms);
    #[cfg(not(windows))]
    std::thread::sleep(std::time::Duration::from_millis(ms.into()));
}

/// An allocation that cannot fail did: a panic, which ends what the thread
/// was doing and frees its memory, instead of the end of the process.
pub(crate) fn set_hook() {
    #[cfg(alloc_error_hook)]
    std::alloc::set_alloc_error_hook(|layout| {
        eprintln!("lumen: no memory for {} bytes", layout.size());
        crate::give_up();
    });
}

/// A copy; `None` when there is no memory for it.
pub fn copied(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut copy = Vec::new();
    copy.try_reserve_exact(bytes.len()).ok()?;
    copy.extend_from_slice(bytes);
    Some(copy)
}

/// `len` zeros, whose pages Windows makes when they are touched; `None` when
/// there is no memory for them.
pub fn zeroed(len: usize) -> Option<Vec<u8>> {
    if len == 0 {
        return Some(Vec::new());
    }
    let layout = Layout::array::<u8>(len).ok()?;
    // SAFETY: the layout has a size.
    let p = unsafe { std::alloc::alloc_zeroed(layout) };
    // SAFETY: `len` initialised bytes of the global allocator with the layout
    // of a `Vec<u8>` of that capacity.
    (!p.is_null()).then(|| unsafe { Vec::from_raw_parts(p, len, len) })
}
