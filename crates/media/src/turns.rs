//! How many videos may open a decoder for their first picture at once.
//!
//! A decoder of Windows takes 30 MB for a small video and 100 MB for a large
//! one. A page with thirty videos would open all of them together just to
//! show thirty still pictures; here they take turns, and those on the
//! screen never wait for the others. What shows or plays keeps its decoder
//! without counting.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Videos opening at once.
const MOST: usize = 4;
/// Pixels of the videos opening at once that are not on the screen (two in full
/// HD); a larger one opens alone.
const MOST_PIXELS: u64 = 4 << 20;
/// One that has no picture by then waits for the network, and does not hold
/// up the others.
const PATIENCE: Duration = Duration::from_secs(1);
/// Someone who asked this recently still waits.
const ASKED: Duration = Duration::from_millis(100);

struct Taken {
    id: u64,
    since: Instant,
    pixels: u64,
    shown: bool,
}

#[derive(Default)]
struct Turns {
    next: u64,
    taken: Vec<Taken>,
    refused: Option<Instant>,
}

static TURNS: Mutex<Option<Turns>> = Mutex::new(None);

fn turns() -> MutexGuard<'static, Option<Turns>> {
    TURNS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The right to open a decoder, until dropped.
pub struct Permit(u64);

impl Permit {
    /// For a video of so many `pixels`, `shown` on the screen or not. `None`:
    /// ask again in a moment.
    pub fn take(now: Instant, pixels: u64, shown: bool) -> Option<Permit> {
        let mut turns = turns();
        turns
            .get_or_insert_default()
            .take(now, pixels, shown)
            .map(Permit)
    }

    /// Whether another video waits for its turn.
    pub fn wanted(now: Instant) -> bool {
        turns().get_or_insert_default().wanted(now)
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        turns()
            .get_or_insert_default()
            .taken
            .retain(|taken| taken.id != self.0);
    }
}

impl Turns {
    fn take(&mut self, now: Instant, pixels: u64, shown: bool) -> Option<u64> {
        self.taken
            .retain(|taken| now.saturating_duration_since(taken.since) < PATIENCE);
        let full = if shown {
            self.taken.iter().filter(|taken| taken.shown).count() >= MOST
        } else {
            let opening: u64 = self.taken.iter().map(|taken| taken.pixels).sum();
            self.taken.len() >= MOST || (opening > 0 && opening + pixels > MOST_PIXELS)
        };
        if full {
            self.refused = Some(now);
            return None;
        }
        self.next += 1;
        self.taken.push(Taken {
            id: self.next,
            since: now,
            pixels,
            shown,
        });
        Some(self.next)
    }

    fn wanted(&self, now: Instant) -> bool {
        self.refused
            .is_some_and(|at| now.saturating_duration_since(at) < ASKED)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_few_at_a_time_and_nobody_blocks_the_rest() {
        let mut turns = Turns::default();
        let start = Instant::now();
        for _ in 0..MOST {
            assert!(turns.take(start, 1000, false).is_some());
        }
        assert!(!turns.wanted(start));
        assert!(turns.take(start, 1000, false).is_none());
        assert!(turns.wanted(start) && !turns.wanted(start + ASKED));
        assert!(turns.take(start + PATIENCE, 1000, false).is_some());
    }

    #[test]
    fn large_videos_open_alone_and_those_in_view_do_not_wait_for_them() {
        let mut turns = Turns::default();
        let start = Instant::now();
        assert!(turns.take(start, 2 * MOST_PIXELS, false).is_some());
        assert!(turns.take(start, 1000, false).is_none());
        for _ in 0..MOST {
            assert!(turns.take(start, 2 * MOST_PIXELS, true).is_some());
        }
        assert!(turns.take(start, 1000, true).is_none());
    }
}
