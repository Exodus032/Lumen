//! How many videos may open a decoder for their first picture at once.
//!
//! A decoder of Windows takes 30 MB and more. A page with thirty videos
//! would open all of them together just to show thirty still pictures; here
//! they take turns. What shows or plays keeps its decoder without counting.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Videos opening at once.
const MOST: usize = 4;
/// One that has no picture by then waits for the network, and does not hold
/// up the others.
const PATIENCE: Duration = Duration::from_secs(1);
/// Someone who asked this recently still waits.
const ASKED: Duration = Duration::from_millis(100);

#[derive(Default)]
struct Turns {
    next: u64,
    taken: Vec<(u64, Instant)>,
    refused: Option<Instant>,
}

static TURNS: Mutex<Option<Turns>> = Mutex::new(None);

fn turns() -> MutexGuard<'static, Option<Turns>> {
    TURNS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The right to open a decoder, until dropped.
pub struct Permit(u64);

impl Permit {
    /// `None`: ask again in a moment.
    pub fn take(now: Instant) -> Option<Permit> {
        turns().get_or_insert_default().take(now).map(Permit)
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
            .retain(|(id, _)| *id != self.0);
    }
}

impl Turns {
    fn take(&mut self, now: Instant) -> Option<u64> {
        self.taken
            .retain(|(_, since)| now.saturating_duration_since(*since) < PATIENCE);
        if self.taken.len() >= MOST {
            self.refused = Some(now);
            return None;
        }
        self.next += 1;
        self.taken.push((self.next, now));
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
            assert!(turns.take(start).is_some());
        }
        assert!(!turns.wanted(start));
        assert!(turns.take(start).is_none());
        assert!(turns.wanted(start) && !turns.wanted(start + ASKED));
        assert!(turns.take(start + PATIENCE).is_some());
    }
}
