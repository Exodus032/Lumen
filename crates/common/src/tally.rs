//! `LUMEN_TRACE_IDLE=1`: what keeps a page busy. Every ten seconds each
//! thread prints what it did since, by kind and cause: how often and how long.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

static ON: LazyLock<bool> = LazyLock::new(|| std::env::var_os("LUMEN_TRACE_IDLE").is_some());

const EVERY: Duration = Duration::from_secs(10);
/// Kinds printed at most.
const LINES: usize = 40;

#[derive(Default)]
struct Tally {
    since: Option<Instant>,
    kinds: HashMap<String, (u64, Duration)>,
}

thread_local! {
    static TALLY: RefCell<Tally> = RefCell::default();
}

/// When something begins, if anybody counts it.
#[inline]
pub fn start() -> Option<Instant> {
    (*ON).then(Instant::now)
}

/// `count` of what `kind` names happened since `start`.
#[inline]
pub fn add(start: Option<Instant>, count: u64, kind: impl FnOnce() -> String) {
    if let Some(start) = start {
        note(count, start.elapsed(), kind());
    }
}

fn note(count: u64, spent: Duration, kind: String) {
    TALLY.with(|t| {
        let Ok(mut t) = t.try_borrow_mut() else {
            return;
        };
        let e = t.kinds.entry(kind).or_default();
        e.0 += count;
        e.1 += spent;
        let since = *t.since.get_or_insert_with(Instant::now);
        if since.elapsed() < EVERY {
            return;
        }
        let secs = since.elapsed().as_secs_f64();
        let mut kinds: Vec<_> = t.kinds.drain().collect();
        t.since = None;
        kinds.sort_by_key(|(_, (n, spent))| std::cmp::Reverse((*spent, *n)));
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("?");
        for (kind, (n, spent)) in kinds.into_iter().take(LINES) {
            eprintln!(
                "lumen-idle: [{name}] {:8.1}/s {:7.2} ms/s {kind}",
                n as f64 / secs,
                spent.as_secs_f64() * 1000.0 / secs
            );
        }
    });
}
