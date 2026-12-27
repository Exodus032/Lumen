//! Threads that wait for a place in shared memory, for wasm and for
//! `Atomics` alike. (The engine's own waiting cannot be interrupted.)

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use wasmtime::SharedMemory;

/// How often a waiting thread asks whether it is over.
const LOOK: Duration = Duration::from_millis(50);

#[derive(Default)]
struct Waiter {
    condition: Condvar,
    woken: AtomicBool,
}

/// Who waits, by address, in order.
type Lot = HashMap<usize, Vec<Arc<Waiter>>>;

fn lot() -> MutexGuard<'static, Lot> {
    static LOT: LazyLock<Mutex<Lot>> = LazyLock::new(Mutex::default);
    LOT.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Woken {
    Notified,
    /// It never slept: something else was there.
    OtherValue,
    TimedOut,
    Over,
}

/// The address of byte `at` of `memory`.
pub fn place(memory: &SharedMemory, at: usize) -> usize {
    memory.data().as_ptr() as usize + at
}

/// Wait at byte `at` of `memory`, which has to be inside and aligned, while
/// `value` is there; `wide`: in 64 bits instead of 32.
pub fn wait(
    memory: &SharedMemory,
    at: usize,
    wide: bool,
    value: i64,
    timeout: Option<Duration>,
    over: &dyn Fn() -> bool,
) -> Woken {
    let size = if wide { 8 } else { 4 };
    assert!(at.is_multiple_of(size) && at + size <= memory.data_size());
    // SAFETY: inside of the memory, which starts at a page, aligned (above);
    // a shared memory neither moves nor shrinks, and `memory` keeps it.
    unsafe { wait_at(place(memory, at) as *const u8, wide, value, timeout, over) }
}

/// The same at an address.
///
/// # Safety
///
/// `place` has to be aligned for the value and valid until this returns, and
/// other threads may only change it atomically.
pub unsafe fn wait_at(
    place: *const u8,
    wide: bool,
    value: i64,
    timeout: Option<Duration>,
    over: &dyn Fn() -> bool,
) -> Woken {
    let until = timeout.and_then(|t| Instant::now().checked_add(t));
    let mut held = lot();
    // SAFETY: as the caller promises.
    let now = unsafe {
        match wide {
            true => (*place.cast::<AtomicI64>()).load(Ordering::SeqCst),
            false => (*place.cast::<AtomicI32>()).load(Ordering::SeqCst).into(),
        }
    };
    if now != value {
        return Woken::OtherValue;
    }
    let own = Arc::new(Waiter::default());
    let address = place as usize;
    held.entry(address).or_default().push(Arc::clone(&own));
    let mut outcome = Woken::Notified;
    while !own.woken.load(Ordering::Relaxed) {
        let left = until.map_or(LOOK, |u| u.saturating_duration_since(Instant::now()));
        if left.is_zero() {
            outcome = Woken::TimedOut;
            break;
        }
        held = own
            .condition
            .wait_timeout(held, left.min(LOOK))
            .map_or_else(|e| e.into_inner().0, |(held, _)| held);
        if own.woken.load(Ordering::Relaxed) {
            break;
        }
        // (It may take its time, and wake others.)
        drop(held);
        let end = over();
        held = lot();
        if end && !own.woken.load(Ordering::Relaxed) {
            outcome = Woken::Over;
            break;
        }
    }
    if outcome != Woken::Notified
        && let Some(waiters) = held.get_mut(&address)
    {
        waiters.retain(|w| !Arc::ptr_eq(w, &own));
        if waiters.is_empty() {
            held.remove(&address);
        }
    }
    outcome
}

/// Wake up to `count` of those who wait at the address; how many.
pub fn notify(address: usize, count: u32) -> u32 {
    let mut held = lot();
    let Some(waiters) = held.get_mut(&address) else {
        return 0;
    };
    let n = waiters.len().min(count as usize);
    for waiter in waiters.drain(..n) {
        waiter.woken.store(true, Ordering::Relaxed);
        waiter.condition.notify_one();
    }
    if waiters.is_empty() {
        held.remove(&address);
    }
    n as u32
}
