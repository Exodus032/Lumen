//! `LUMEN_TRACE_ENGINE=1` profiling of slow script work: time spent in
//! each native (`N.*`) function, reported with the script or timer batch
//! that ran it, so headless runs show whether a long task is interpreter
//! time or DOM/style/layout work behind natives.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

pub(crate) static TRACE: LazyLock<bool> =
    LazyLock::new(|| std::env::var_os("LUMEN_TRACE_ENGINE").is_some());

thread_local! {
    static NATIVES: RefCell<HashMap<&'static str, (u32, Duration)>> = RefCell::new(HashMap::new());
    /// Callbacks run in the measured span: kind → (count, longest).
    static CALLBACKS: RefCell<HashMap<&'static str, (u32, Duration)>> = RefCell::new(HashMap::new());
}

/// One callback of `kind` (timer, event …) ran for `spent`.
pub(crate) fn callback(kind: &'static str, spent: Duration) {
    if *TRACE {
        CALLBACKS.with(|m| {
            let mut m = m.borrow_mut();
            let e = m.entry(kind).or_default();
            e.0 += 1;
            e.1 = e.1.max(spent);
        });
    }
}

/// Times one native call (a no-op unless tracing).
pub(crate) struct NativeTimer {
    name: &'static str,
    start: Option<Instant>,
}

impl NativeTimer {
    #[inline]
    pub(crate) fn new(name: &'static str) -> NativeTimer {
        NativeTimer {
            name,
            start: (*TRACE).then(Instant::now),
        }
    }
}

impl Drop for NativeTimer {
    fn drop(&mut self) {
        if let Some(start) = self.start {
            let spent = start.elapsed();
            NATIVES.with(|m| {
                let mut m = m.borrow_mut();
                let e = m.entry(self.name).or_default();
                e.0 += 1;
                e.1 += spent;
            });
        }
    }
}

/// Clear the native totals (start of a measured span).
pub(crate) fn reset() {
    if *TRACE {
        NATIVES.with(|m| m.borrow_mut().clear());
        CALLBACKS.with(|m| m.borrow_mut().clear());
    }
}

/// Report `what` if it took at least 50 ms: its time and the natives that
/// ran inside it, slowest first; then clear the totals.
pub(crate) fn report(what: &str, spent: Duration) {
    if !*TRACE {
        return;
    }
    let top = NATIVES.with(|m| {
        let mut v: Vec<_> = m.borrow_mut().drain().collect();
        v.sort_by_key(|e| std::cmp::Reverse(e.1.1));
        v.truncate(8);
        v
    });
    let callbacks: Vec<String> = CALLBACKS.with(|m| {
        m.borrow_mut()
            .drain()
            .map(|(k, (c, d))| format!("{k}×{c} longest {:.0}", d.as_secs_f64() * 1000.0))
            .collect()
    });
    if spent < Duration::from_millis(50) {
        return;
    }
    let natives: Vec<String> = top
        .iter()
        .filter(|(_, (_, d))| *d >= Duration::from_millis(2))
        .map(|(n, (c, d))| format!("{n}×{c} {:.0}", d.as_secs_f64() * 1000.0))
        .collect();
    eprintln!(
        "lumen-engine: js {what} {:.0} ms; {}; natives: {} [{}]",
        spent.as_secs_f64() * 1000.0,
        callbacks.join(", "),
        natives.join(", "),
        std::thread::current().name().unwrap_or("?")
    );
}
