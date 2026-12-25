//! What a page still does as the browser quits: its last event handlers run
//! and its last requests (`sendBeacon`, `keepalive`) go out while the
//! process waits, a short while.

use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

static HELD: Mutex<usize> = Mutex::new(0);
static FREE: Condvar = Condvar::new();

fn held() -> MutexGuard<'static, usize> {
    HELD.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Keeps the process in [`wait`].
#[derive(Debug)]
pub struct Hold(());

impl Hold {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Hold {
        *held() += 1;
        Hold(())
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        let mut held = held();
        *held -= 1;
        if *held == 0 {
            FREE.notify_all();
        }
    }
}

/// Wait until nobody holds the process, but not longer than `limit`.
pub fn wait(limit: Duration) {
    let _ = FREE.wait_timeout_while(held(), limit, |held| *held > 0);
}
