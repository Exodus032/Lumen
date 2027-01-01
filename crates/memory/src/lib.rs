//! What happens when Windows has no memory left to promise.
//!
//! Rust ends the process then. A browser has a lot to give back first, and
//! the page file may grow within a second, so [`Allocator`] waits: a failed
//! allocation frees a small reserve and wakes the watcher ([`start`]), which
//! has pages let go of what they can do without ([`listen`], [`generation`])
//! and the shell discard tabs. Everything here costs nothing while memory is
//! there: the watcher sleeps until an allocation fails or Windows says that
//! memory is low.
//!
//! What still finds no memory gives up. Threads that work for one page
//! ([`expendable`]) do so after a few seconds: the allocation fails for those
//! that can deal with it (`try_reserve`, QuickJS), for others it is a panic,
//! which ends that page and frees its memory. All other threads wait much
//! longer; while they do, pages are told to end ([`straits`]).
//!
//! No thread-local variables here: some targets allocate them.

#![cfg_attr(alloc_error_hook, feature(alloc_error_hook))]

mod alloc;
#[cfg_attr(not(all(windows, target_arch = "x86_64")), path = "no_pocket.rs")]
mod pocket;
#[cfg(windows)]
mod sys;
#[cfg(windows)]
mod watch;

use std::io;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;

pub use alloc::{Allocator, copied, zeroed};

/// The panic of a page that found no memory, and what it is told.
pub const MESSAGE: &str = "out of memory";

/// Who waits when an allocation fails.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Mode {
    /// Nobody: tests, tools.
    Off,
    /// A process that others can do without: shortly.
    Helper,
    /// With a watcher.
    Browser,
}

static MODE: AtomicU8 = AtomicU8::new(Mode::Off as u8);

/// Changes whenever pages should give back what they can do without.
static GENERATION: AtomicU32 = AtomicU32::new(0);

pub fn generation() -> u32 {
    GENERATION.load(Ordering::Relaxed)
}

/// A thread the browser needs still finds no memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum Straits {
    None,
    /// Pages nobody sees end.
    Hidden,
    /// Every page ends.
    All,
}

static STRAITS: AtomicU8 = AtomicU8::new(Straits::None as u8);

pub fn straits() -> Straits {
    match STRAITS.load(Ordering::Relaxed) {
        0 => Straits::None,
        1 => Straits::Hidden,
        _ => Straits::All,
    }
}

/// The browser process: allocations wait, and `low` runs on the watcher's
/// thread while memory is short, up to five times a second (it must not
/// block). Call it once.
pub fn start(low: impl Fn() + Send + 'static) {
    pocket::start();
    #[cfg(windows)]
    watch::start(Box::new(low));
    #[cfg(not(windows))]
    drop(low);
    alloc::set_hook();
}

/// Threads that are [`expendable`] get pockets, as in the browser, but nobody
/// waits for memory: for tests. (Nothing without [`Allocator`].)
pub fn start_pockets() {
    pocket::start();
}

/// A process that can be replaced: allocations wait a moment.
pub fn start_helper() {
    MODE.store(Mode::Helper as u8, Ordering::Relaxed);
    alloc::set_hook();
}

/// Somebody saw that little is left.
pub fn press() {
    #[cfg(windows)]
    watch::wake();
}

/// Return what the heaps have free to Windows. (It goes through all of them.)
pub fn compact_heaps() {
    #[cfg(windows)]
    sys::compact_heaps();
}

type Listener = Arc<dyn Fn() + Send + Sync>;

static LISTENERS: Mutex<(u64, Vec<(u64, Listener)>)> = Mutex::new((0, Vec::new()));

fn listeners() -> MutexGuard<'static, (u64, Vec<(u64, Listener)>)> {
    LISTENERS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `wake` runs on the watcher's thread when [`generation`] or [`straits`]
/// changed, until the answer is dropped. It must not block or allocate.
#[must_use]
pub fn listen(wake: impl Fn() + Send + Sync + 'static) -> Listening {
    let wake: Listener = Arc::new(wake);
    let mut all = listeners();
    all.0 += 1;
    let id = all.0;
    all.1.push((id, wake));
    Listening(id)
}

/// See [`listen`].
pub struct Listening(u64);

impl Drop for Listening {
    fn drop(&mut self) {
        let mut all = listeners();
        if let Some(at) = all.1.iter().position(|(id, _)| *id == self.0) {
            let gone = all.1.swap_remove(at);
            drop(all);
            drop(gone);
        }
    }
}

/// A thread that works for one page.
struct Slot {
    /// 0: free.
    thread: AtomicU32,
    /// It is unwinding (or clearing up) until then: its last allocations must
    /// not fail as well.
    grace: AtomicU64,
    /// It was refused something small a moment ago, until then.
    spent: AtomicU64,
}

static SLOTS: [Slot; 256] = [const {
    Slot {
        thread: AtomicU32::new(0),
        grace: AtomicU64::new(0),
        spent: AtomicU64::new(0),
    }
}; 256];

#[cfg(windows)]
use sys::{now, thread};
#[cfg(not(windows))]
fn now() -> u64 {
    0
}
#[cfg(not(windows))]
fn thread() -> u32 {
    0
}

fn slot() -> Option<&'static Slot> {
    let me = thread();
    SLOTS
        .iter()
        .find(|s| s.thread.load(Ordering::Relaxed) == me)
}

/// From now on this thread ends its page: what it needs for that it gets.
pub fn clear_up() {
    if let Some(slot) = slot() {
        slot.grace.store(now() + alloc::GRACE, Ordering::Relaxed);
    }
}

/// End what this thread does for a page, because there is no memory for it.
pub fn give_up() -> ! {
    clear_up();
    // (`MESSAGE`; not formatted, which would allocate.)
    panic!("out of memory");
}

/// This thread works for one page, and whoever runs it catches a panic: until
/// the answer is dropped it gives up after a few seconds without memory, and
/// keeps small blocks for itself (`pocket`).
#[must_use]
pub fn expendable() -> Expendable {
    let me = thread();
    let free = SLOTS.iter().find(|s| {
        (s.thread)
            .compare_exchange(0, me, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
    });
    if let Some(slot) = free {
        slot.grace.store(0, Ordering::Relaxed);
        slot.spent.store(0, Ordering::Relaxed);
    }
    Expendable {
        slot: free,
        pocket: pocket::open(),
        here: std::marker::PhantomData,
    }
}

/// This thread waits for work: nothing of its pocket is needed soon.
pub fn rest() {
    pocket::empty();
}

/// See [`expendable`]. (Without a free place the thread waits like others.)
pub struct Expendable {
    slot: Option<&'static Slot>,
    /// The thread's pocket is from here.
    pocket: bool,
    here: std::marker::PhantomData<*const ()>,
}

impl Drop for Expendable {
    fn drop(&mut self) {
        if self.pocket {
            pocket::close();
        }
        if let Some(slot) = self.slot {
            slot.thread.store(0, Ordering::Relaxed);
        }
    }
}

/// Start a thread. Without memory for its stack that is tried for as long as
/// an allocation would be.
pub fn spawn<T: Send + 'static>(
    name: impl Into<String>,
    stack: Option<usize>,
    work: impl FnOnce() -> T + Send + 'static,
) -> io::Result<JoinHandle<T>> {
    let name = name.into();
    // (A failed `spawn` drops what it was given.)
    let work = Arc::new(Mutex::new(Some(work)));
    let mut wait = alloc::Wait::new(0);
    loop {
        let mut builder = std::thread::Builder::new().name(name.clone());
        if let Some(stack) = stack {
            builder = builder.stack_size(stack);
        }
        let work = Arc::clone(&work);
        let started = builder.spawn(move || {
            let work = work.lock().unwrap_or_else(PoisonError::into_inner).take();
            work.expect("one thread was started")()
        });
        match started {
            Err(e) if e.kind() != io::ErrorKind::InvalidInput && wait.again() => {}
            done => return done,
        }
    }
}

/// Wait until `bytes` could be allocated: for system calls that must not
/// fail. Whether they could.
pub fn room(bytes: usize) -> bool {
    #[cfg(windows)]
    {
        let mut wait = alloc::Wait::new(bytes);
        while !sys::has(bytes) {
            if !wait.again() {
                return false;
            }
        }
    }
    let _ = bytes;
    true
}
