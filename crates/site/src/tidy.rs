//! Memory that pages let go of goes back to Windows a moment later, as the
//! window has it done for the engines of the browser's own process.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// From the end of a load to when its garbage was collected and pictures out
/// of sight let go of their pixels, …
pub const LOADED: Duration = Duration::from_secs(7);
/// … the same for a page that was hidden, …
pub const HIDDEN: Duration = Duration::from_secs(9);
/// … and for one that is gone.
pub const GONE: Duration = Duration::from_secs(2);

/// Gives memory back; also the caches that only pages in sight need, with
/// `true`: there are none.
pub type Clean = Arc<dyn Fn(bool) + Send + Sync>;

#[derive(Clone)]
pub struct Tidy {
    clean: Clean,
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    /// When to clean up; there is a thread for that while this is set.
    at: Option<Instant>,
    /// The pages in sight.
    seen: HashSet<u64>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Tidy {
    pub fn new(clean: Clean) -> Tidy {
        Tidy {
            clean,
            state: Arc::default(),
        }
    }

    pub fn visible(&self, tab: u64, visible: bool) {
        let mut state = lock(&self.state);
        match visible {
            true => drop(state.seen.insert(tab)),
            false => {
                state.seen.remove(&tab);
                drop(state);
                self.after(HIDDEN);
            }
        }
    }

    pub fn gone(&self, tab: u64) {
        lock(&self.state).seen.remove(&tab);
        self.after(GONE);
    }

    /// Clean up in `time`, and not before what was wished for earlier.
    pub fn after(&self, time: Duration) {
        let at = Instant::now() + time;
        let mut state = lock(&self.state);
        if let Some(before) = &mut state.at {
            *before = at.max(*before);
            return;
        }
        let own = self.clone();
        let started = std::thread::Builder::new()
            .name("lumen-tidy".to_owned())
            .stack_size(128 << 10)
            .spawn(move || own.wait());
        state.at = started.is_ok().then_some(at);
    }

    fn wait(&self) {
        loop {
            let left = {
                let mut state = lock(&self.state);
                let left = (state.at).map_or(Duration::ZERO, |at| {
                    at.saturating_duration_since(Instant::now())
                });
                if left.is_zero() {
                    state.at = None;
                    let nobody = state.seen.is_empty();
                    drop(state);
                    return (self.clean)(nobody);
                }
                left
            };
            std::thread::sleep(left);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;

    use super::*;

    #[test]
    fn many_wishes_are_one_cleanup() {
        let (told, cleaned) = channel();
        let told = Mutex::new(told);
        let tidy = Tidy::new(Arc::new(move |nobody| {
            let _ = lock(&told).send(nobody);
        }));
        tidy.visible(1, true);
        tidy.visible(2, true);
        let start = Instant::now();
        for ms in [1, 80, 20] {
            tidy.after(Duration::from_millis(ms));
        }
        let first = cleaned.recv_timeout(Duration::from_secs(20));
        assert_eq!(first, Ok(false), "pages are in sight");
        assert!(start.elapsed() >= Duration::from_millis(80));
        assert!(cleaned.try_recv().is_err());
        lock(&tidy.state).seen.clear();
        tidy.after(Duration::ZERO);
        assert_eq!(cleaned.recv_timeout(Duration::from_secs(20)), Ok(true));
    }
}
