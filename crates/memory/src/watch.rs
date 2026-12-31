//! The thread that has memory given back.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use crate::sys::{self, Signals, now};
use crate::{GENERATION, LISTENERS, MODE, Mode, STRAITS, Straits};

/// Tabs are discarded when Windows can promise less than this.
const SHORT: u64 = 256 << 20;

/// In milliseconds. How often to look while allocations fail…
const FAILING: u32 = 200;
/// …and while little is left.
const LITTLE: u32 = 5_000;
/// How often pages are asked to give back, in the two cases.
const ASK_FAILING: u64 = 2_000;
const ASK_LITTLE: u64 = 60_000;
/// So long after a thread the browser needs began to wait pages end.
const HIDDEN_END: u64 = 1_500;
const ALL_END: u64 = 4_000;

/// Failed allocations.
static FAILED: AtomicU32 = AtomicU32::new(0);
/// Threads the browser needs that wait, and since when one does.
static WAITING: AtomicU32 = AtomicU32::new(0);
static WAITING_SINCE: AtomicU64 = AtomicU64::new(0);

/// An allocation failed; `waits`: on one more thread the browser needs, until
/// [`served`].
pub fn failed(waits: bool) {
    if waits && WAITING.fetch_add(1, Ordering::Relaxed) == 0 {
        WAITING_SINCE.store(now(), Ordering::Relaxed);
    }
    sys::free_reserve();
    FAILED.fetch_add(1, Ordering::Relaxed);
    sys::wake();
}

pub fn served() {
    WAITING.fetch_sub(1, Ordering::Relaxed);
}

pub fn wake() {
    sys::wake();
}

/// Stack of the watcher: it only makes calls and rings.
const STACK: usize = 64 << 10;

pub fn start(low: Box<dyn Fn() + Send>) {
    let Some(signals) = Signals::new() else {
        return;
    };
    sys::fill_reserve();
    sys::watch_stacks();
    let started = std::thread::Builder::new()
        .name("lumen-memory".to_owned())
        .stack_size(STACK)
        .spawn(move || run(&signals, &*low));
    if started.is_ok() {
        MODE.store(Mode::Browser as u8, Ordering::Relaxed);
    }
}

fn run(signals: &Signals, low: &dyn Fn()) {
    let mut seen = 0;
    let mut asked = 0;
    loop {
        let failures = FAILED.load(Ordering::Relaxed);
        let failing = failures != seen || WAITING.load(Ordering::Relaxed) > 0;
        seen = failures;
        let little = signals.low() || sys::commit_left() < SHORT;
        if !failing && !little {
            set_straits(Straits::None);
            // (Not while others still run after the last bytes.)
            let quiet = sys::fill_reserve();
            signals.sleep(true, (!quiet).then_some(LITTLE));
            continue;
        }
        let time = now();
        low();
        let waited = match WAITING.load(Ordering::Relaxed) {
            0 => 0,
            _ => time.saturating_sub(WAITING_SINCE.load(Ordering::Relaxed)),
        };
        set_straits(match waited {
            ALL_END.. => Straits::All,
            HIDDEN_END.. => Straits::Hidden,
            _ => Straits::None,
        });
        if time >= asked + if failing { ASK_FAILING } else { ASK_LITTLE } {
            asked = time;
            GENERATION.fetch_add(1, Ordering::Relaxed);
            ring();
            sys::compact_heaps();
        }
        match failing {
            true => sys::sleep(FAILING),
            false => signals.sleep(false, Some(LITTLE)),
        }
    }
}

fn set_straits(now: Straits) {
    if STRAITS.swap(now as u8, Ordering::Relaxed) != now as u8 && now != Straits::None {
        ring();
    }
}

fn ring() {
    // (Who holds the list may be waiting for memory. There is a next time.)
    if let Ok(all) = LISTENERS.try_lock() {
        for (_, wake) in &all.1 {
            wake();
        }
    }
}
