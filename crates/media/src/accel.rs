//! Which videos are decoded on the graphics card.
//!
//! It is for the few largest ones: small ones cost less than the way to the
//! card and back, and many at once would wait for each other. While a game
//! has the screen the card is its alone. Whoever loses the card moves to an
//! ordinary decoder at the next keyframe, so that nobody sees it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

/// Videos on the card at the same time.
const MOST: usize = 4;
/// Pixels of the smallest one.
const LEAST: u64 = 640 * 360;
/// How often to look whether a game runs.
const LOOK: Duration = Duration::from_secs(2);

/// `0`: never, `1`: always, whatever the settings say.
pub const SWITCH: &str = "LUMEN_VIDEO_HARDWARE";

static ENABLED: AtomicBool = AtomicBool::new(false);

/// The user's setting.
pub fn enable(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
}

fn switch() -> Option<bool> {
    static SWITCHED: OnceLock<Option<bool>> = OnceLock::new();
    *SWITCHED.get_or_init(|| match std::env::var(SWITCH).as_deref() {
        Ok("0") => Some(false),
        Ok("1") => Some(true),
        _ => None,
    })
}

fn allowed() -> bool {
    switch().unwrap_or_else(|| ENABLED.load(Ordering::Relaxed)) && !game_runs()
}

/// Whether a program has the whole screen to itself. (Asking costs a few
/// microseconds, but some hundred times a second would be too much.)
#[cfg(windows)]
fn game_runs() -> bool {
    static SEEN: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    match *seen {
        Some((when, runs)) if when.elapsed() < LOOK => runs,
        _ => {
            let runs = crate::sys::full_screen_game();
            *seen = Some((Instant::now(), runs));
            runs
        }
    }
}

#[cfg(not(windows))]
fn game_runs() -> bool {
    let _ = (LOOK, Instant::now, None::<Mutex<()>>);
    false
}

#[derive(Debug)]
struct Entry {
    pixels: u64,
    revoked: AtomicBool,
}

/// The right of one video to use the card.
#[derive(Debug)]
pub struct Claim(Arc<Entry>);

impl Claim {
    /// The video has to leave the card, when it can.
    pub fn is_over(&self) -> bool {
        self.0.revoked.load(Ordering::Acquire) || !allowed()
    }
}

#[derive(Default)]
struct Places(Vec<Weak<Entry>>);

impl Places {
    /// The videos on the card that stay there.
    fn holders(&mut self) -> Vec<Arc<Entry>> {
        let stays = |e: &Arc<Entry>| !e.revoked.load(Ordering::Acquire);
        self.0
            .retain(|e| e.upgrade().as_ref().is_some_and(stays));
        self.0.iter().filter_map(Weak::upgrade).collect()
    }

    /// `Ok`: there is room, once the one inside has left.
    fn room(&mut self, pixels: u64) -> Result<Option<Arc<Entry>>, ()> {
        let holders = self.holders();
        if pixels < LEAST {
            return Err(());
        }
        if holders.len() < MOST {
            return Ok(None);
        }
        let smallest = holders.into_iter().min_by_key(|e| e.pixels);
        smallest.filter(|e| e.pixels < pixels).map(Some).ok_or(())
    }

    fn claim(&mut self, pixels: u64) -> Option<Claim> {
        if let Some(smaller) = self.room(pixels).ok()? {
            smaller.revoked.store(true, Ordering::Release);
        }
        let entry = Arc::new(Entry {
            pixels,
            revoked: AtomicBool::new(false),
        });
        self.0.push(Arc::downgrade(&entry));
        Some(Claim(entry))
    }
}

static PLACES: Mutex<Places> = Mutex::new(Places(Vec::new()));

fn pixels((width, height): (u32, u32)) -> u64 {
    u64::from(width) * u64::from(height)
}

/// Whether [`claim`] would give a video of this size the card.
pub fn has_room(size: (u32, u32)) -> bool {
    allowed() && {
        let mut places = PLACES.lock().unwrap_or_else(|e| e.into_inner());
        places.room(pixels(size)).is_ok()
    }
}

pub fn claim(size: (u32, u32)) -> Option<Claim> {
    let mut places = PLACES.lock().unwrap_or_else(|e| e.into_inner());
    allowed().then(|| places.claim(pixels(size))).flatten()
}

/// Videos on the card now.
pub fn videos() -> usize {
    let places = PLACES.lock().unwrap_or_else(|e| e.into_inner());
    places.0.iter().filter(|e| e.strong_count() > 0).count()
}

/// For tests: what goes wrong on the card of this process from now on.
#[cfg(windows)]
#[doc(hidden)]
pub use crate::sys::card::{FAULT, fault};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_largest_videos_get_the_card() {
        let mut places = Places::default();
        let over = |c: &Claim| c.0.revoked.load(Ordering::Acquire);
        assert!(places.claim(LEAST - 1).is_none());
        let mut held: Vec<Claim> = [4, 2, 3, 5]
            .map(|n| places.claim(LEAST * n).unwrap())
            .into();
        // No larger than the smallest: it stays without.
        assert!(places.claim(LEAST * 2).is_none());
        assert!(!held.iter().any(over));
        let larger = places.claim(LEAST * 6).unwrap();
        assert_eq!(held.iter().map(over).collect::<Vec<_>>(), [
            false, true, false, false
        ]);
        // Whoever ends makes room.
        drop(larger);
        drop(held.remove(0));
        assert!(places.claim(LEAST).is_some());
    }
}
