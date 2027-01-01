//! Engine threads. Documents of one origin that can reach each other (a page
//! and its popups, frames of one site in another's) share a thread and a
//! JavaScript runtime, wherever they are on the screen; everybody else has a
//! thread alone. Which thread has an origin is written down with the browsing
//! contexts ([`crate::group`]); an engine for it is built there on request
//! ([`Reservation`]).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::panic::{self, AssertUnwindSafe};
use std::rc::{Rc, Weak};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use lumen_common::Origin;
use lumen_common::farewell::Hold;
use lumen_common::msg::{EngineEvent, SleepingWindow};
use lumen_common::script::ChildRealms;
use lumen_memory::Straits;

use crate::engine::{Content, End, Engine};

/// An engine nobody can see gets a turn this often while others are busy.
const UNSEEN_PATIENCE: Duration = Duration::from_millis(200);

/// An engine and what keeps the browser, as it quits, from ending before its
/// page's last events.
pub(crate) type Lodger = (Engine, Hold);

type Arrival = Box<dyn FnOnce(&Rc<Host>) -> Lodger + Send>;

#[derive(Default)]
struct Desk {
    /// The thread runs; it starts with the first engine for it.
    started: bool,
    /// The thread has ended.
    closed: bool,
    /// Reservations not used yet.
    coming: usize,
    arrivals: Vec<Arrival>,
    rung: bool,
}

/// An engine thread as the others know it.
#[derive(Clone)]
pub(crate) struct HostLink(Arc<(Mutex<Desk>, Condvar)>);

impl PartialEq for HostLink {
    fn eq(&self, other: &HostLink) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl HostLink {
    /// Of an engine in another process: no other goes there.
    pub fn nowhere() -> HostLink {
        let desk = Desk {
            closed: true,
            ..Desk::default()
        };
        HostLink(Arc::new((Mutex::new(desk), Condvar::new())))
    }

    /// Of a new thread.
    pub fn fresh() -> Reservation {
        let desk = Desk {
            coming: 1,
            ..Desk::default()
        };
        Reservation(HostLink(Arc::new((Mutex::new(desk), Condvar::new()))))
    }

    fn desk(&self) -> MutexGuard<'_, Desk> {
        self.0.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Something was sent to an engine there.
    pub fn ring(&self) {
        lumen_common::jitter::point();
        self.desk().rung = true;
        self.0.1.notify_one();
    }

    /// [`Self::ring`] of somebody who must not wait. (Whoever has the desk is
    /// awake.)
    fn nudge(&self) {
        if let Ok(mut desk) = self.0.0.try_lock() {
            desk.rung = true;
        }
        self.0.1.notify_one();
    }

    /// Room for an engine; `None` if the thread has ended.
    pub fn reserve(&self) -> Option<Reservation> {
        let mut desk = self.desk();
        if desk.closed {
            return None;
        }
        desk.coming += 1;
        Some(Reservation(self.clone()))
    }

    /// Sleep until the next [`Self::ring`] or `due`.
    fn sleep(&self, due: Option<Instant>) {
        lumen_memory::rest();
        lumen_common::jitter::point();
        let mut desk = self.desk();
        while !desk.rung && desk.arrivals.is_empty() {
            desk = match due {
                None => self.0.1.wait(desk).unwrap_or_else(PoisonError::into_inner),
                Some(at) => {
                    let left = at.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        break;
                    }
                    let slept = self.0.1.wait_timeout(desk, left);
                    slept.unwrap_or_else(PoisonError::into_inner).0
                }
            };
        }
        desk.rung = false;
    }

    /// Nobody lives there any more: whether nobody will.
    fn close(&self) -> bool {
        let mut desk = self.desk();
        desk.closed = desk.coming == 0 && desk.arrivals.is_empty();
        desk.closed
    }
}

/// A place for one engine on a thread, which does not end meanwhile.
pub(crate) struct Reservation(HostLink);

impl Reservation {
    pub fn link(&self) -> &HostLink {
        &self.0
    }

    /// Have the thread build an engine (a new thread gets the name `name`).
    pub fn take(self, name: &str, build: impl FnOnce(&Rc<Host>) -> Lodger + Send + 'static) {
        let running = {
            let mut desk = self.0.desk();
            desk.arrivals.push(Box::new(build));
            std::mem::replace(&mut desk.started, true)
        };
        if running {
            self.0.ring();
        } else {
            let link = self.0.clone();
            // The engines hold `Rc`s and script contexts: built and dropped
            // on their own thread.
            let run = move || Rc::new(Host::new(link)).run();
            lumen_memory::spawn(name, Some(crate::TAB_STACK_SIZE), run)
                .expect("failed to spawn engine thread");
        }
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.0.desk().coming -= 1;
        self.0.ring();
    }
}

/// An engine thread from the inside.
pub(crate) struct Host {
    link: HostLink,
    /// The engines that stand on their own: tabs, and frames of an origin
    /// other than their parent's. (Those of its origin are run by it.)
    lodgers: RefCell<Vec<(Rc<RefCell<Engine>>, Hold)>>,
    /// Every engine here, by its browsing context.
    engines: RefCell<HashMap<u32, Weak<RefCell<Engine>>>>,
    /// See [`Self::arriving`].
    arriving: Cell<bool>,
    /// The realms here: a document finds the runtime of its origin by them.
    realms: RefCell<Vec<(Origin, Rc<dyn ChildRealms>)>>,
}

impl Host {
    fn new(link: HostLink) -> Host {
        Host {
            link,
            lodgers: RefCell::default(),
            engines: RefCell::default(),
            arriving: Cell::default(),
            realms: RefCell::default(),
        }
    }

    pub fn link(&self) -> &HostLink {
        &self.link
    }

    /// More than one engine stands on its own here, or will.
    pub fn crowded(&self) -> bool {
        self.lodgers.borrow().len() > 1 || self.link.desk().coming > 0
    }

    /// `engine` lives here from now on.
    pub fn admit(&self, (engine, hold): Lodger) -> Rc<RefCell<Engine>> {
        let engine = Rc::new(RefCell::new(engine));
        self.enlist(&engine);
        self.lodgers.borrow_mut().push((Rc::clone(&engine), hold));
        engine
    }

    /// `engine` can be found by its browsing context.
    pub fn enlist(&self, engine: &Rc<RefCell<Engine>>) {
        let id = engine.borrow().place.id();
        let mut engines = self.engines.borrow_mut();
        engines.retain(|_, engine| engine.strong_count() > 0);
        engines.insert(id, Rc::downgrade(engine));
    }

    pub fn engine(&self, context: u32) -> Option<Rc<RefCell<Engine>>> {
        self.engines.borrow().get(&context)?.upgrade()
    }

    /// A document of `origin` has a realm.
    pub fn add_realm(&self, origin: Origin, realms: Rc<dyn ChildRealms>) {
        let mut known = self.realms.borrow_mut();
        known.retain(|(_, realms)| realms.alive());
        known.push((origin, realms));
    }

    /// A realm of `origin`, if a document here has one.
    pub fn realm(&self, origin: &Origin) -> Option<Rc<dyn ChildRealms>> {
        let known = self.realms.borrow();
        let found = known.iter().find(|(o, r)| o == origin && r.alive());
        found.map(|(_, realms)| Rc::clone(realms))
    }

    /// The browsing context `id` does not show a document of `origin` here any
    /// more.
    pub fn left(&self, origin: &Origin, id: u32) {
        if let Some(realms) = self.realm(origin) {
            realms.leave(id);
        }
    }

    /// The browsing context `id` is gone.
    pub fn forget(&self, id: u32) {
        let known: Vec<_> = {
            let known = self.realms.borrow();
            known.iter().map(|(_, realms)| Rc::clone(realms)).collect()
        };
        for realms in known {
            realms.remove(id);
        }
    }

    /// Whether the engine `n` has a document that can be seen; `None` if there
    /// is no such engine.
    fn seen(&self, n: usize) -> Option<bool> {
        let lodgers = self.lodgers.borrow();
        lodgers.get(n).map(|(e, _)| e.borrow().seen())
    }

    /// Whether one of those that can be seen has work now, and whether one
    /// still arrives ([`Engine::awaited`]).
    fn look(&self) -> bool {
        let now = Instant::now();
        let (mut waits, mut arriving) = (false, false);
        for (engine, _) in &*self.lodgers.borrow() {
            let mut engine = engine.borrow_mut();
            if engine.seen() {
                waits |= engine.wanted().is_some_and(|at| at <= now);
                arriving |= engine.awaited(now);
            }
        }
        self.arriving.set(arriving);
        waits
    }

    /// Whether somebody waits for a document here to appear: what can be done
    /// later is.
    pub fn arriving(&self) -> bool {
        self.arriving.get()
    }

    /// Whether the engine `n` has work now.
    fn waits(&self, n: usize) -> bool {
        let lodgers = self.lodgers.borrow();
        let due = lodgers.get(n).and_then(|(e, _)| e.borrow_mut().wanted());
        due.is_some_and(|at| at <= Instant::now())
    }

    /// Give the engine `n` its turn. Whether it stays.
    fn visit(&self, n: usize) -> bool {
        let engine = Rc::clone(&self.lodgers.borrow()[n].0);
        let end = engine.borrow_mut().visit();
        let Some(end) = end else { return true };
        let (_, hold) = self.lodgers.borrow_mut().remove(n);
        self.finish(&engine, end, hold);
        false
    }

    /// Memory is short: the engines let go of what they can do without.
    fn relieve(&self) {
        let engines: Vec<_> = {
            let engines = self.engines.borrow();
            engines.values().filter_map(Weak::upgrade).collect()
        };
        for engine in engines {
            engine.borrow_mut().relieve();
        }
    }

    /// The browser itself finds no memory: pages end, those that can be seen
    /// last.
    fn end_pages(&self, straits: Straits) {
        for (engine, _) in &*self.lodgers.borrow() {
            let mut engine = engine.borrow_mut();
            if straits == Straits::All || !engine.seen() {
                engine.run_out();
            }
        }
    }

    /// Run the engines until the last one ends.
    fn run(self: Rc<Self>) {
        // (Its panics are caught: `Engine::visit`.)
        let _expendable = lumen_memory::expendable();
        let link = self.link.clone();
        let _listening = lumen_memory::listen(move || link.nudge());
        let mut relieved = lumen_memory::generation();
        // Whose turn is next of those that cannot be seen, and when one of
        // them had the last.
        let (mut unseen, mut unseen_at) = (0, Instant::now());
        loop {
            let asked = lumen_memory::generation();
            if asked != relieved {
                relieved = asked;
                self.relieve();
            }
            let straits = lumen_memory::straits();
            if straits != Straits::None {
                self.end_pages(straits);
            }
            let arrivals = std::mem::take(&mut self.link.desk().arrivals);
            for build in arrivals {
                let lodger = build(&self);
                self.admit(lodger);
            }
            let mut n = 0;
            while let Some(seen) = self.seen(n) {
                n += usize::from(!seen || self.visit(n));
            }
            // What nobody can see comes after what somebody waits for: a page's
            // players off the screen load when those on it are there. (Their
            // turns take long; one between two answers of the network would
            // hold up a visible player at each of its requests.)
            let mut waits = self.look();
            if !(waits || self.arriving()) || unseen_at.elapsed() >= UNSEEN_PATIENCE {
                // (Not in the loop's head: the list would stay borrowed, and
                // an engine that ends leaves it.)
                let all = self.lodgers.borrow().len();
                for _ in 0..all {
                    if self.seen(unseen).is_none() {
                        unseen = 0;
                    }
                    let turn = self.seen(unseen) == Some(false);
                    let worked = turn && self.waits(unseen);
                    unseen += usize::from(!turn || self.visit(unseen));
                    waits = self.look();
                    if worked && (waits || self.arriving()) {
                        break;
                    }
                }
                unseen_at = Instant::now();
            }
            if waits {
                continue;
            }
            if self.lodgers.borrow().is_empty() {
                if self.link.close() {
                    return;
                }
                self.link.sleep(None);
                continue;
            }
            let due = {
                let lodgers = self.lodgers.borrow();
                let due = |(e, _): &(Rc<RefCell<Engine>>, Hold)| {
                    let mut engine = e.borrow_mut();
                    let at = engine.wanted()?;
                    let held = self.arriving() && !engine.seen();
                    Some(if held {
                        at.max(unseen_at + UNSEEN_PATIENCE)
                    } else {
                        at
                    })
                };
                lodgers.iter().filter_map(due).min()
            };
            self.link.sleep(due);
        }
    }

    /// The engine has done its last turn.
    fn finish(&self, engine: &Rc<RefCell<Engine>>, end: End, hold: Hold) {
        let last = {
            let engine = engine.borrow();
            let state = engine.state();
            state.map(|s| (s.borrow().doc.origin(), engine.place.id()))
        };
        finish(engine, end, hold);
        // (Script here that has the window sees that its document is one
        // elsewhere now.)
        if let Some((origin, id)) = last
            && engine.borrow().place.left()
            && !self.engine(id).is_some_and(|e| !Rc::ptr_eq(&e, engine))
        {
            self.left(&origin, id);
            engine.borrow().place.tell_windows();
        }
    }
}

/// See [`Host::finish`].
fn finish(engine: &Rc<RefCell<Engine>>, end: End, hold: Hold) {
    let mut engine = engine.borrow_mut();
    match end {
        // (Another engine goes on with the window and its next document.)
        End::Moved => return,
        End::Discarded => {
            engine.discard_frames();
            if let Some(sleeper) = engine.place.sleep() {
                let window = SleepingWindow(Arc::new(sleeper));
                engine.emit(EngineEvent::Asleep(window));
            }
        }
        // (A crash here changes nothing any more.)
        End::Dropped | End::Closed => {
            let _ = panic::catch_unwind(AssertUnwindSafe(|| engine.leave()));
            engine.pass_on();
        }
    }
    drop(hold);
    if end != End::Dropped {
        // Free the page's memory (whole JS heap included) before telling the
        // shell we are gone.
        engine.drop_frames();
        engine.content = Content::Blank;
        engine.emit(EngineEvent::Exited);
    }
}
