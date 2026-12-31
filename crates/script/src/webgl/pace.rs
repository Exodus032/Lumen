//! How often animation frame loops that draw WebGL run. Drawing takes the
//! processor here, not a GPU, so a page nobody touches must not keep whole
//! cores busy:
//!
//! - Loops whose canvases are all out of view (or in a hidden tab) get one
//!   frame per second.
//! - Loops with expensive frames get about half a core while the user does
//!   nothing, and a quarter once that has been so for a while.
//!
//! Everything else runs at full speed. Callbacks that draw no WebGL are
//! never held back, and the time callbacks see is the real one.
//!
//! On the graphics card (`super::card`) drawing costs next to nothing; a loop
//! there stands back only while a game has the screen.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use super::tabs::Tab;

/// Frames below this cost (summed over threads) run at full speed.
const CHEAP: Duration = Duration::from_millis(8);
/// The user counts as interacting for this long after an input event.
const ACTIVE: Duration = Duration::from_secs(2);
/// Without input for this long, nobody seems to be looking closely.
const AWAY: Duration = Duration::from_secs(30);
/// Time between frames nobody sees, and the longest pause after any frame.
const SLOW: Duration = Duration::from_secs(1);

pub(crate) type Notify = Box<dyn Fn() + Send>;

/// What decides about the speed of a tab's loops, in all of its realms.
#[derive(Default)]
pub(crate) struct Watch(Mutex<Facts>);

#[derive(Default)]
struct Facts {
    /// The last input event of the tab.
    input: Option<Instant>,
    /// The documents (by realm) with something that needs every frame: a
    /// captured canvas, a fullscreen element.
    held: Vec<u64>,
    hidden: bool,
    /// Which surfaces of canvas elements are in view.
    views: HashMap<u32, bool>,
    /// Tell realms that hold a loop back that it may run now.
    asleep: Vec<Notify>,
}

impl Watch {
    fn facts(&self) -> MutexGuard<'_, Facts> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The user did something in the tab.
    pub fn input(&self, now: Instant) {
        let mut facts = self.facts();
        facts.input = Some(now);
        facts.wake();
    }

    /// The state of document `realm` of the tab; `views` are the canvases it
    /// shows, by surface.
    pub fn set(&self, realm: u64, hidden: bool, held: bool, views: &[(u32, bool)]) {
        let mut facts = self.facts();
        let mut wake = facts.hidden && !hidden;
        facts.hidden = hidden;
        if facts.held.contains(&realm) != held {
            if held {
                facts.held.push(realm);
                wake = true;
            } else {
                facts.held.retain(|r| *r != realm);
            }
        }
        for &(surface, view) in views {
            let before = facts.views.insert(surface, view);
            wake |= view && before == Some(false);
        }
        if wake {
            facts.wake();
        }
    }

    /// The document is gone.
    pub fn leave(&self, realm: u64) {
        self.facts().held.retain(|r| *r != realm);
    }

    /// The canvas is gone or no longer in the document.
    pub fn forget(&self, surface: u32) {
        self.facts().views.remove(&surface);
    }
}

impl Facts {
    /// Somebody is at it, or takes the pictures.
    fn active(&self, now: Instant) -> bool {
        !self.held.is_empty() || self.input.is_some_and(|t| now < t + ACTIVE)
    }

    fn wake(&mut self) {
        for notify in self.asleep.drain(..) {
            notify();
        }
    }
}

/// The loops of one realm. A loop is a callback that drew WebGL and the ones
/// it asks for in turn; it exists while one of them waits for a frame.
#[derive(Default)]
pub(crate) struct Loops {
    /// Known once the realm has a context.
    tab: Option<Arc<Tab>>,
    /// Since when.
    joined: Option<Instant>,
    /// Makes what wakes the realm from another thread.
    notice: Option<Box<dyn Fn() -> Notify>>,
    /// [`Facts::asleep`] has the realm's notice.
    asleep: bool,
    /// The last frame of each loop, by id.
    last: HashMap<u32, Frame>,
    next: u32,
    /// Surfaces whose picture script took, and when: who sees that cannot be
    /// known.
    read: HashMap<u32, Instant>,
    /// The running callback.
    now: Option<Frame>,
    /// The realm draws with the graphics card.
    card: bool,
}

/// One run of a loop's callback.
struct Frame {
    start: Instant,
    /// Processor time its rendering took.
    cost: Duration,
    /// What the loop's frames cost, at least.
    usual: Duration,
    /// Surfaces it drew to (0: the canvas is no element's).
    surfaces: Vec<u32>,
}

pub(crate) type Pace = Rc<RefCell<Loops>>;

impl Loops {
    pub fn join(&mut self, tab: &Arc<Tab>, notice: Box<dyn Fn() -> Notify>) {
        self.tab = Some(tab.clone());
        self.joined.get_or_insert_with(Instant::now);
        self.notice = Some(notice);
    }

    /// A context of the realm is on the graphics card.
    pub fn on_card(&mut self) {
        self.card = true;
    }

    /// An animation frame callback runs.
    pub fn start(&mut self, now: Instant) {
        super::raster::draw_alone(
            self.tab
                .as_ref()
                .is_some_and(|t| !t.watch.facts().active(now)),
        );
        self.now = Some(Frame {
            start: now,
            cost: Duration::ZERO,
            usual: Duration::ZERO,
            surfaces: Vec::new(),
        });
    }

    /// Rendering took this much processor time.
    pub fn spend(&mut self, cost: Duration) {
        if let Some(frame) = &mut self.now {
            frame.cost += cost;
        }
    }

    /// A context drew to `surface`.
    pub fn draw(&mut self, surface: u32) {
        if let Some(frame) = &mut self.now
            && !frame.surfaces.contains(&surface)
        {
            frame.surfaces.push(surface);
        }
    }

    /// Script reads the picture of the canvas with `surface`.
    pub fn read(&mut self, surface: u32, now: Instant) {
        self.read.insert(surface, now);
    }

    /// The callback of loop `id` (0: of none yet) is done. Returns the loop
    /// that what it asked for belongs to, 0 when it drew nothing.
    pub fn finish(&mut self, id: u32) -> u32 {
        super::raster::draw_alone(false);
        let before = self.last.remove(&id);
        let Some(mut frame) = self.now.take() else {
            return 0;
        };
        if frame.surfaces.is_empty() {
            // (Many draw every other time only.)
            return match before.filter(|b| frame.start < b.start + SLOW) {
                Some(before) => {
                    self.last.insert(id, before);
                    id
                }
                None => 0,
            };
        }
        // One expensive frame (compiling, uploading) says nothing yet.
        frame.usual = before.map_or(Duration::ZERO, |b| b.cost).min(frame.cost);
        let id = if id == 0 {
            self.next = self.next.wrapping_add(1).max(1);
            self.next
        } else {
            id
        };
        self.last.insert(id, frame);
        id
    }

    /// No callback of loop `id` waits any more.
    pub fn end(&mut self, id: u32) {
        self.last.remove(&id);
    }

    /// When the next callback of loop `id`, or of any, may run (`None`: there
    /// is no such loop). The realm is told if that changes.
    pub fn due(&mut self, id: Option<u32>, now: Instant) -> Option<Instant> {
        let yields = self.card && lumen_gpu::game_runs();
        let mut facts = self.tab.as_ref()?.watch.facts();
        let held = !facts.held.is_empty();
        let active = facts.active(now);
        let away = facts.input.max(self.joined).is_some_and(|t| now > t + AWAY);
        let seen = |surface: &u32| {
            held || facts.views.get(surface) != Some(&false)
                || self.read.get(surface).is_some_and(|t| now < *t + SLOW)
        };
        let due = |frame: &Frame| {
            if yields || facts.hidden || !frame.surfaces.iter().any(seen) {
                frame.start + SLOW
            } else if active {
                frame.start
            } else if away {
                frame.start + (frame.usual * 4).min(SLOW)
            } else if frame.usual > CHEAP {
                frame.start + (frame.usual * 2).min(SLOW)
            } else {
                frame.start
            }
        };
        let due = match id {
            Some(id) => self.last.get(&id).map(due),
            None => self.last.values().map(due).min(),
        }?;
        if due > now
            && !self.asleep
            && let Some(notice) = &self.notice
        {
            facts.asleep.push(notice());
            self.asleep = true;
        }
        Some(due)
    }

    /// The notice arrived.
    pub fn woken(&mut self) {
        self.asleep = false;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    const MS: Duration = Duration::from_millis(1);

    /// A page with a clock of its own.
    struct Test {
        now: Instant,
        tab: Arc<Tab>,
        loops: Loops,
        notices: Arc<AtomicU32>,
    }

    impl Test {
        fn new() -> Test {
            let (tab, notices) = (Arc::<Tab>::default(), Arc::<AtomicU32>::default());
            let mut loops = Loops::default();
            let count = notices.clone();
            let notice = move || -> Notify {
                let count = count.clone();
                Box::new(move || {
                    count.fetch_add(1, Ordering::Relaxed);
                })
            };
            loops.join(&tab, Box::new(notice));
            Test {
                now: Instant::now(),
                tab,
                loops,
                notices,
            }
        }

        fn frame(&mut self, id: u32, surface: u32, cost: Duration) -> u32 {
            self.loops.start(self.now);
            self.loops.draw(surface);
            self.loops.spend(cost);
            self.loops.finish(id)
        }

        /// A loop that has run for a while.
        fn running(&mut self, surface: u32, cost: Duration) -> u32 {
            let id = self.frame(0, surface, cost);
            assert_eq!(self.frame(id, surface, cost), id);
            id
        }

        fn waits(&mut self, id: u32) -> bool {
            self.loops.due(Some(id), self.now).unwrap() > self.now
        }

        /// Frames per second when each costs `cost` and the screen shows
        /// one every 16 ms.
        fn rate(&mut self, surface: u32, cost: Duration) -> u32 {
            let id = self.running(surface, cost);
            let (end, mut frames) = (self.now + 4 * SLOW, 0u32);
            while self.now < end {
                if !self.waits(id) {
                    self.frame(id, surface, cost);
                    frames += 1;
                }
                self.now += 16 * MS;
            }
            self.loops.end(id);
            frames.div_ceil(4)
        }
    }

    #[test]
    fn idle_loops_get_half_a_core() {
        let mut t = Test::new();
        assert_eq!(t.rate(1, 8 * MS), 63, "cheap frames are not held back");
        assert_eq!(t.rate(1, 12 * MS), 31);
        assert_eq!(t.rate(1, 30 * MS), 16);
        assert_eq!(t.rate(1, 100 * MS), 5);
        // However expensive, some frames come.
        assert_eq!(t.rate(1, 3 * SLOW), 1);
        // Later they get less of it, until somebody comes back.
        t.now += AWAY;
        assert_eq!(t.rate(1, 4 * MS), 63);
        assert_eq!(t.rate(1, 8 * MS), 31);
        assert_eq!(t.rate(1, 30 * MS), 8);
        t.tab.watch.input(t.now);
        t.now += ACTIVE;
        assert_eq!(t.rate(1, 30 * MS), 16);
        // One expensive frame does not hold the next one back.
        let id = t.frame(0, 1, 5 * MS);
        t.frame(id, 1, 900 * MS);
        assert!(!t.waits(id));
    }

    #[test]
    fn frames_that_draw_nothing_keep_the_loop() {
        let mut t = Test::new();
        let id = t.running(1, 100 * MS);
        let idle = |t: &mut Test| {
            t.loops.start(t.now);
            t.loops.finish(id)
        };
        assert_eq!(idle(&mut t), id);
        assert!(t.waits(id), "still pays for the one before");
        t.now += 200 * MS;
        assert!(!t.waits(id));
        assert_eq!(idle(&mut t), id);
        assert!(!t.waits(id));
        t.now += SLOW;
        assert_eq!(idle(&mut t), 0, "no longer one that draws");
    }

    #[test]
    fn input_and_capture_bring_full_speed() {
        let mut t = Test::new();
        let id = t.running(1, 100 * MS);
        assert!(t.waits(id) && t.waits(id));
        t.tab.watch.input(t.now);
        assert_eq!(t.notices.load(Ordering::Relaxed), 1, "told once");
        t.loops.woken();
        assert!(!t.waits(id), "right away");
        t.now += ACTIVE - MS;
        t.frame(id, 1, 100 * MS);
        assert!(!t.waits(id));
        t.now += MS;
        assert!(t.waits(id), "two seconds later");
        t.tab.watch.set(1, false, true, &[]);
        t.tab.watch.set(2, false, false, &[]);
        assert_eq!(t.notices.load(Ordering::Relaxed), 2);
        assert_eq!(t.rate(1, 100 * MS), 63, "captured");
        t.tab.watch.leave(1);
        assert_eq!(t.rate(1, 100 * MS), 5);
    }

    #[test]
    fn loops_nobody_sees_tick_once_a_second() {
        let mut t = Test::new();
        let views = |t: &Test, hidden, one| {
            t.tab.watch.set(1, hidden, false, &[(1, one), (2, true)]);
        };
        views(&t, false, false);
        assert_eq!(t.rate(2, MS), 63, "in view");
        assert_eq!(t.rate(0, MS), 63, "on no element");
        assert_eq!(t.rate(1, MS), 1, "out of view");
        // Input elsewhere on the page changes nothing.
        t.tab.watch.input(t.now);
        assert_eq!(t.rate(1, MS), 1);
        // Each loop has its own pace; the page waits for the first.
        let (one, two) = (t.running(1, MS), t.running(2, MS));
        assert!(t.waits(one) && !t.waits(two));
        assert_eq!(t.loops.due(None, t.now), Some(t.now));
        t.loops.end(two);
        assert_eq!(t.loops.due(None, t.now), Some(t.now + SLOW));
        t.loops.woken();
        assert!(t.waits(one));
        let before = t.notices.load(Ordering::Relaxed);
        views(&t, false, true);
        assert_eq!(t.notices.load(Ordering::Relaxed), before + 1);
        assert!(!t.waits(one), "catches up in view");
        // Drawing to a canvas in view as well, or script taking the picture.
        views(&t, false, false);
        assert!(t.waits(one));
        t.loops.start(t.now);
        t.loops.draw(1);
        t.loops.draw(2);
        t.loops.finish(one);
        assert!(!t.waits(one));
        t.frame(one, 1, MS);
        assert!(t.waits(one));
        t.loops.read(1, t.now);
        assert!(!t.waits(one));
        t.loops.end(one);
        views(&t, true, false);
        assert_eq!(t.rate(2, MS), 1, "hidden tab");
        views(&t, false, false);
        t.now += 2 * SLOW;
        assert_eq!(t.rate(1, MS), 1);
        t.tab.watch.forget(1);
        assert_eq!(t.rate(1, MS), 63, "no longer in the document");
    }

    #[test]
    fn callbacks_that_draw_nothing_belong_to_no_loop() {
        let mut t = Test::new();
        assert_eq!(t.loops.due(None, t.now), None);
        t.loops.start(t.now);
        assert_eq!(t.loops.finish(0), 0);
        let id = t.running(1, 100 * MS);
        t.now += SLOW;
        t.loops.start(t.now);
        assert_eq!(t.loops.finish(id), 0, "it stopped drawing");
        assert_eq!(t.loops.due(None, t.now), None);
    }
}
