//! Which videos are decoded on the graphics card.
//!
//! It is for the few that keep the processor busy: small ones cost less than
//! the way to the card and back, and many at once would wait for each other.
//! The first one brings the driver along, some 70 MB whatever its size: it has
//! to be large, or to have played for a while where it is seen well; others may
//! join it. The short silent films that pages move with stay away, unless one
//! goes round and round and keeps the processor busy. While a game has the
//! screen the card is its alone. Whoever loses the card moves to an ordinary
//! decoder at the next keyframe, so that nobody sees it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

/// Videos on the card at the same time.
const MOST: usize = 4;
/// Pixels of the smallest one, also as it is shown unless it goes on.
const LEAST: u64 = 640 * 360;
/// Of the smallest one that starts the driver at once: without it such a film
/// takes two thirds of a processor core and more, with it a tenth.
const FIRST: u64 = 2560 * 1440;
/// The same if its decoder needs as much memory as the driver.
const HEAVY: u64 = 1920 * 1080;
/// Pixels of one on the screen that is worth the driver because it goes on.
const WATCHED: u64 = 426 * 240;
/// Pixels a second that are worth the driver, once the film goes on: 720p with
/// 30 pictures a second takes a quarter of a processor core, 1080p a half; on
/// the card it is 7 and 12 percent.
const BUSY: u64 = 1280 * 720 * 20;
/// So many times as many are worth it however small the film is shown.
const ANYWHERE: u64 = 4;
/// So many times as many are worth it from the first seconds on.
const AT_ONCE: u64 = 2;
/// `0`: never, `1`: always, whatever the settings say.
pub const SWITCH: &str = "LUMEN_VIDEO_HARDWARE";

static ENABLED: AtomicBool = AtomicBool::new(false);

/// For tests with small films: the card is worth it for every one from
/// [`LEAST`] pixels.
#[doc(hidden)]
pub static ANY_SIZE: AtomicBool = AtomicBool::new(false);

fn any_size() -> bool {
    switch() == Some(true) || ANY_SIZE.load(Ordering::Relaxed)
}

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
    switch().unwrap_or_else(|| ENABLED.load(Ordering::Relaxed)) && !lumen_gpu::game_runs()
}

/// A video that would like to use the card.
#[derive(Clone, Copy, Debug)]
pub struct Wish {
    pub size: (u32, u32),
    /// In device pixels on the screen, if that is known.
    pub shown: Option<(u32, u32)>,
    /// The processor does not keep up with it.
    pub late: bool,
    /// Pictures a second, once it has played for a few seconds; 0 = not yet.
    pub rate: u32,
    /// It has played for a while.
    pub lasting: bool,
    /// Short and not heard: part of the page rather than something to watch,
    /// as long as it does not go on ([`Self::rate`]).
    pub brief: bool,
    /// Its ordinary decoder needs as much memory as the driver (HEVC: 107 MB
    /// for 1080p, 146 MB with ten bits; H.264 and VP9: 30 to 40).
    pub heavy: bool,
}

impl Wish {
    /// Its pixels, if it is worth the card at all.
    fn pixels(self, others: bool) -> Option<u64> {
        let all = pixels(self.size);
        if any_size() {
            return (all >= LEAST).then_some(all);
        }
        let shown = self.shown.map_or(all, pixels);
        let busy = if self.lasting { BUSY } else { BUSY * AT_ONCE };
        let work = all * u64::from(self.rate);
        let lasting = work >= busy && (shown >= WATCHED || work >= BUSY * ANYWHERE);
        let least = if self.late || lasting || others && !self.brief {
            LEAST
        } else if self.heavy {
            HEAVY
        } else {
            FIRST
        };
        (all >= least && (lasting || shown >= LEAST)).then_some(all)
    }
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
        self.0.retain(|e| e.upgrade().as_ref().is_some_and(stays));
        self.0.iter().filter_map(Weak::upgrade).collect()
    }

    /// `Ok`: there is room, once the one inside has left.
    fn room(&mut self, wish: Wish) -> Result<(u64, Option<Arc<Entry>>), ()> {
        let holders = self.holders();
        let pixels = wish.pixels(!holders.is_empty()).ok_or(())?;
        if holders.len() < MOST {
            return Ok((pixels, None));
        }
        let smallest = holders.into_iter().min_by_key(|e| e.pixels);
        let smaller = smallest.filter(|e| e.pixels < pixels).ok_or(())?;
        Ok((pixels, Some(smaller)))
    }

    fn claim(&mut self, wish: Wish) -> Option<Claim> {
        let (pixels, smaller) = self.room(wish).ok()?;
        if let Some(smaller) = smaller {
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

/// Whether [`claim`] would give this video the card.
pub fn has_room(wish: Wish) -> bool {
    allowed() && {
        let mut places = PLACES.lock().unwrap_or_else(|e| e.into_inner());
        places.room(wish).is_ok()
    }
}

pub fn claim(wish: Wish) -> Option<Claim> {
    let mut places = PLACES.lock().unwrap_or_else(|e| e.into_inner());
    allowed().then(|| places.claim(wish)).flatten()
}

/// Whether a video has started the driver already. (The [`SWITCH`] says that
/// waiting for it is fine.)
pub fn is_awake() -> bool {
    any_size() || videos() > 0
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

    fn wish(height: u32) -> Wish {
        Wish {
            size: (height * 16 / 9, height),
            shown: None,
            late: false,
            rate: 0,
            lasting: true,
            brief: false,
            heavy: false,
        }
    }

    #[test]
    fn the_largest_videos_get_the_card() {
        let mut places = Places::default();
        let over = |c: &Claim| c.0.revoked.load(Ordering::Acquire);
        let mut held: Vec<Claim> = [2160, 1440, 1620, 2880]
            .map(|n| places.claim(wish(n)).unwrap())
            .into();
        // No larger than the smallest: it stays without.
        assert!(places.claim(wish(1440)).is_none());
        assert!(!held.iter().any(over));
        let larger = places.claim(wish(4320)).unwrap();
        assert_eq!(
            held.iter().map(over).collect::<Vec<_>>(),
            [false, true, false, false]
        );
        // Whoever ends makes room.
        drop(larger);
        drop(held.remove(0));
        assert!(places.claim(wish(1440)).is_some());
    }

    #[test]
    fn the_first_one_has_to_be_worth_the_driver() {
        let mut places = Places::default();
        assert!(places.claim(wish(1080)).is_none());
        assert!(places.claim(wish(1440)).is_some());
        let late = |height| Wish {
            late: true,
            ..wish(height)
        };
        assert!(places.claim(late(240)).is_none());
        let first = places.claim(late(720)).unwrap();
        // The driver is there: large ones join.
        assert!(places.claim(wish(1080)).is_some());
        assert!(places.claim(wish(360)).is_some());
        assert!(places.claim(wish(240)).is_none());
        // Shown as a stamp nobody needs it.
        let stamp = Wish {
            shown: Some((320, 180)),
            ..wish(2160)
        };
        assert!(places.claim(stamp).is_none());
        drop(first);
        assert!(places.claim(wish(1080)).is_none());
        let heavy = Wish {
            heavy: true,
            ..wish(1080)
        };
        assert!(places.claim(heavy).is_some());
        drop(places);
        // So is one that goes on and has many pixels a second.
        let mut places = Places::default();
        let fast = |height, rate| Wish {
            rate,
            ..wish(height)
        };
        // Not where it is small, nor what a page moves with for a moment,
        // which does not join others either.
        let small = Wish {
            shown: Some((400, 225)),
            ..fast(1080, 30)
        };
        assert!(places.claim(small).is_none());
        // (Unless it is a lot of work.)
        let huge = Wish {
            shown: small.shown,
            ..fast(2160, 30)
        };
        assert!(places.claim(huge).is_some());
        let brief = Wish {
            brief: true,
            ..fast(1080, 0)
        };
        assert!(places.claim(brief).is_none());
        // (One that goes round and round is no less work.)
        let round = Wish { rate: 30, ..brief };
        assert!(places.claim(round).is_some());
        let watched = places.claim(fast(1080, 30)).unwrap();
        assert!(places.claim(brief).is_none());
        assert!(places.claim(small).is_none());
        drop(watched);
        // Much of it need not last.
        let soon = |height, rate| Wish {
            lasting: false,
            ..fast(height, rate)
        };
        assert!(places.claim(soon(720, 30)).is_none());
        assert!(places.claim(soon(1080, 24)).is_some());
        for (height, rate, card) in [
            (1080, 0, false),
            (1080, 24, true),
            (720, 24, true),
            (720, 15, false),
            (480, 30, false),
            (480, 60, true),
        ] {
            assert_eq!(
                places.claim(fast(height, rate)).is_some(),
                card,
                "{height}p{rate}"
            );
        }
    }
}
