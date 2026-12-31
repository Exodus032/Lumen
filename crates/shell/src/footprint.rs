//! How much memory hidden tabs may take together ([`crate::discard::Live::Memory`]):
//! of all windows, and less when Windows is short of it.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Hidden tabs may have this much…
const BUDGET: u64 = 600 << 20;
/// …or this part of the computer's memory, if that is less.
const SHARE: u64 = 20;
/// A tab that has not told what it needs.
const UNKNOWN: u64 = 50 << 20;
/// What the browser needs without any page.
const EMPTY: u64 = 25 << 20;
/// How often to look while there are more tabs than the fewest.
pub const LOOK: Duration = Duration::from_secs(10);
/// How often the tabs are asked what they need.
pub const ASK: Duration = Duration::from_secs(60);

/// The computer's memory, in bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Memory {
    pub total: u64,
    /// Physical memory nobody uses.
    pub free: u64,
    /// What may still be promised to programs (with the page file).
    pub commit_left: u64,
    /// Windows says that memory is low.
    pub low: bool,
}

impl Memory {
    pub fn budget(&self) -> u64 {
        match self.total {
            0 => BUDGET,
            total => BUDGET.min(total / SHARE),
        }
    }

    /// Tabs should go now. (Windows' own signal comes when 64 MB are left:
    /// then everything is slow already.)
    pub fn is_short(&self) -> bool {
        let least = (self.total / 32).min(1 << 30);
        self.low || self.total > 0 && (self.free < least || self.commit_left < least)
    }
}

/// What one window's hidden tabs take: bytes and how many.
type Share = (u64, usize);

static WINDOWS: Mutex<Option<HashMap<u64, Share>>> = Mutex::new(None);

fn windows() -> MutexGuard<'static, Option<HashMap<u64, Share>>> {
    WINDOWS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One window's part in the budget all windows share.
#[derive(Debug)]
pub struct Footprint {
    window: u64,
    looked: Option<(Instant, Memory)>,
    asked: Option<Instant>,
    /// Tests put theirs here.
    look: fn() -> Memory,
    /// Private bytes of the browser, and of the processes with its pages.
    used: fn() -> Option<u64>,
}

impl Footprint {
    pub fn new(window: u64) -> Footprint {
        Footprint {
            window,
            looked: None,
            asked: None,
            look: crate::sys::memory,
            used: crate::sys::pages_private_bytes,
        }
    }

    #[cfg(test)]
    pub fn with(window: u64, look: fn() -> Memory) -> Footprint {
        Footprint {
            look,
            used: || None,
            ..Footprint::new(window)
        }
    }

    /// The computer's memory, looked at every [`LOOK`].
    pub fn memory(&mut self, now: Instant) -> Memory {
        match self.looked {
            Some((when, memory)) if now.saturating_duration_since(when) < LOOK => memory,
            _ => {
                let memory = (self.look)();
                self.looked = Some((now, memory));
                if memory.is_short() {
                    lumen_memory::press();
                }
                memory
            }
        }
    }

    /// Whether it is time to ask the tabs.
    pub fn asks(&mut self, now: Instant) -> bool {
        let due = (self.asked).is_none_or(|asked| now.saturating_duration_since(asked) >= ASK);
        if due {
            self.asked = Some(now);
        }
        due
    }

    /// Ask at the next look: a tab was hidden.
    pub fn ask_soon(&mut self) {
        self.asked = None;
    }

    /// What tabs take that say they need `told` bytes each: they do not count
    /// everything, the difference is shared out.
    pub fn real(&self, told: &[Option<u64>]) -> Vec<u64> {
        let sum: u64 = told.iter().flatten().sum();
        let all = (self.used)().map_or(0, |all| all.saturating_sub(EMPTY));
        let unknown = told.iter().filter(|t| t.is_none()).count() as u64 * UNKNOWN;
        let factor = if sum == 0 {
            1.0
        } else {
            (all.saturating_sub(unknown) as f64 / sum as f64).clamp(1.0, 3.0)
        };
        let real = |t: &Option<u64>| t.map_or(UNKNOWN, |t| (t as f64 * factor) as u64);
        told.iter().map(real).collect()
    }

    /// Say what this window's hidden tabs take; what those of the others do.
    pub fn share(&self, mine: Share) -> Share {
        let mut windows = windows();
        let all = windows.get_or_insert_default();
        all.insert(self.window, mine);
        let others = all.iter().filter(|(window, _)| **window != self.window);
        others.fold((0, 0), |sum, (_, share)| (sum.0 + share.0, sum.1 + share.1))
    }
}

impl Drop for Footprint {
    fn drop(&mut self) {
        if let Some(all) = windows().as_mut() {
            all.remove(&self.window);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1 << 30;

    #[test]
    fn small_computers_give_less() {
        let memory = |total| Memory {
            total,
            free: total / 2,
            commit_left: total,
            low: false,
        };
        assert_eq!(memory(32 * GB).budget(), 600 << 20);
        assert_eq!(memory(8 * GB).budget(), 8 * GB / 20);
        assert!(!memory(8 * GB).is_short());
        let short = |free, commit_left, low| Memory {
            free,
            commit_left,
            low,
            ..memory(16 * GB)
        };
        assert!(short(GB / 4, 8 * GB, false).is_short());
        assert!(short(8 * GB, GB / 4, false).is_short());
        assert!(short(8 * GB, 8 * GB, true).is_short());
        assert!(!short(GB, GB, false).is_short());
    }

    #[test]
    fn what_tabs_do_not_count_is_shared_out() {
        let mut footprint = Footprint::with(u64::MAX, Memory::default);
        assert_eq!(footprint.real(&[None, Some(7)]), [UNKNOWN, 7]);
        footprint.used = || Some(EMPTY + UNKNOWN + (300 << 20));
        let real = footprint.real(&[Some(100 << 20), None, Some(50 << 20)]);
        assert_eq!(real, [200 << 20, UNKNOWN, 100 << 20]);
    }

    #[test]
    fn windows_share() {
        let one = Footprint::with(u64::MAX - 1, Memory::default);
        let two = Footprint::with(u64::MAX - 2, Memory::default);
        let before = one.share((5, 1));
        assert_eq!(two.share((7, 2)), (before.0 + 5, before.1 + 1));
        assert_eq!(one.share((5, 1)), (before.0 + 7, before.1 + 2));
        drop(two);
        assert_eq!(one.share((5, 1)), before);
    }
}
