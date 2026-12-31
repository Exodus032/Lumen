//! The load in flight, between turns of the event loop. Nothing here waits:
//! helper threads fetch, wake the engine, and the turn continues the load
//! where it stopped, so the page that is on screen keeps handling input,
//! timers and frames.
//!
//! * [`Load::Document`]: the response is on its way; the old document lives.
//! * [`Load::Styles`]: the document is parsed and waits for its style
//!   sheets (nothing to show).
//! * [`Load::Scripts`]: the document is installed and runs its parser
//!   scripts in order (`scripts.rs`), at most [`SCRIPT_BUDGET`] per turn.

use std::any::Any;
use std::collections::VecDeque;
use std::panic::{self, AssertUnwindSafe};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use lumen_common::dom::NodeId;
use lumen_common::msg::EngineCommand;
use lumen_common::net::Initiator;
use lumen_common::style::Stylesheet;

use crate::engine::{Content, Engine, MAX_PARALLEL, Waker};
use crate::loader::FETCH_STACK_SIZE;
use crate::pipeline::{Fetched, Navigation, SheetJob, Unstyled};
use crate::scripts::ParserRun;

/// Parser scripts run back to back at most this long (a single one runs to
/// completion); then input, timers and frames get their turn.
pub(crate) const SCRIPT_BUDGET: Duration = Duration::from_millis(50);

/// While parser scripts are ready to run, a frame is emitted at most this
/// often (every one lays the page out again), but for the first
/// ([`ParserRun::shown`]); while they are being fetched, frames are free.
pub(crate) const FIRST_FRAME_DELAY: Duration = Duration::from_millis(200);

pub(crate) enum Load {
    Document(Jobs<(), Fetched>, Box<Navigation>),
    Styles(Jobs<SheetJob, Vec<Arc<dyn Stylesheet>>>, Box<Unstyled>),
    Scripts(Box<ParserRun>),
}

/// Fetches on up to [`MAX_PARALLEL`] helper threads, started in order. Each
/// finished one wakes the engine; dropping this drops the queued ones and
/// the results of the running ones.
pub(crate) struct Jobs<J, T> {
    shared: Arc<Mutex<Shared<J, T>>>,
    work: Arc<dyn Fn(J) -> T + Send + Sync>,
    wake: Waker,
}

struct Shared<J, T> {
    queue: VecDeque<(usize, J)>,
    /// In completion order; a job that panicked holds the payload.
    done: VecDeque<(usize, std::thread::Result<T>)>,
    workers: usize,
}

fn lock<T>(shared: &Mutex<T>) -> MutexGuard<'_, T> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

impl<J: Send + 'static, T: Send + 'static> Jobs<J, T> {
    pub fn new(wake: Waker, work: impl Fn(J) -> T + Send + Sync + 'static) -> Jobs<J, T> {
        Jobs {
            shared: Arc::new(Mutex::new(Shared {
                queue: VecDeque::new(),
                done: VecDeque::new(),
                workers: 0,
            })),
            work: Arc::new(work),
            wake,
        }
    }

    /// Queue `job`; its result comes out of [`Self::take`] with `index`.
    pub fn push(&self, index: usize, job: J) {
        let mut shared = lock(&self.shared);
        shared.queue.push_back((index, job));
        if shared.workers >= MAX_PARALLEL {
            return;
        }
        shared.workers += 1;
        drop(shared);
        let (shared, work, wake) = (self.shared.clone(), self.work.clone(), self.wake.clone());
        let run = move || {
            loop {
                let (index, job) = {
                    let mut shared = lock(&shared);
                    match shared.queue.pop_front() {
                        Some(next) => next,
                        None => {
                            shared.workers -= 1;
                            return;
                        }
                    }
                };
                let result = panic::catch_unwind(AssertUnwindSafe(|| work(job)));
                lock(&shared).done.push_back((index, result));
                wake.wake();
            }
        };
        std::thread::Builder::new()
            .name("lumen-fetch".to_owned())
            .stack_size(FETCH_STACK_SIZE)
            .spawn(run)
            .expect("failed to spawn a fetch thread");
    }

    /// The next finished job. A panic of the job goes on here.
    pub fn take(&self) -> Option<(usize, T)> {
        let (index, result) = lock(&self.shared).done.pop_front()?;
        match result {
            Ok(value) => Some((index, value)),
            Err(payload) => panic::resume_unwind(payload as Box<dyn Any + Send>),
        }
    }

    pub fn ready(&self) -> bool {
        !lock(&self.shared).done.is_empty()
    }
}

impl<J, T> Drop for Jobs<J, T> {
    fn drop(&mut self) {
        lock(&self.shared).queue.clear();
    }
}

impl Engine {
    /// Continue the load in flight as far as it goes without waiting, but
    /// let commands that arrived meanwhile (Stop, a new Navigate) go first.
    pub(crate) fn advance_load(&mut self) {
        while let Some(load) = self.load.take() {
            match load {
                Load::Document(jobs, nav) => match jobs.take() {
                    Some((_, response)) => self.document_arrived(*nav, response),
                    None => {
                        self.load = Some(Load::Document(jobs, nav));
                        return;
                    }
                },
                Load::Styles(jobs, mut page) => {
                    while let Some((slot, sheets)) = jobs.take() {
                        page.sheet_arrived(slot, sheets);
                    }
                    if page.waiting() {
                        self.load = Some(Load::Styles(jobs, page));
                        return;
                    }
                    self.styles_arrived(*page);
                }
                Load::Scripts(run) => {
                    if !self.advance_scripts(run) {
                        return;
                    }
                }
            }
            if self.cmds.queued() {
                return;
            }
        }
    }

    /// The load can go on right now.
    pub(crate) fn load_ready(&self) -> bool {
        match &self.load {
            None => false,
            Some(Load::Document(jobs, _)) => jobs.ready(),
            Some(Load::Styles(jobs, page)) => jobs.ready() || !page.waiting(),
            Some(Load::Scripts(run)) => run.ready(),
        }
    }

    /// The page is redirecting itself elsewhere: it stands still until the
    /// next document is here (or turns out not to be one).
    pub(crate) fn redirecting(&self) -> bool {
        matches!(&self.load, Some(Load::Document(_, nav)) if nav.redirect)
    }

    /// A browser that parses while it loads would not have `node` yet: it
    /// waits for a script before it. Nothing happens to `node` until then.
    pub(crate) fn unreached(&self, node: NodeId) -> bool {
        matches!(&self.load, Some(Load::Scripts(run)) if run.before(node))
    }

    /// The parser scripts tell about policy violations as they run.
    pub(crate) fn parser_blocked(&self) -> bool {
        matches!(&self.load, Some(Load::Scripts(run)) if run.blocked())
    }

    /// The document has scripts in `<head>` to run before anything of it
    /// may show (browsers parse the body only after them).
    pub(crate) fn render_blocked(&self) -> bool {
        matches!(&self.load, Some(Load::Scripts(run)) if run.blocks_rendering())
            || self.transition_holds()
    }

    /// A view transition has the old state and waits for the new one.
    pub(crate) fn transition_holds(&self) -> bool {
        let state = self.state();
        state.is_some_and(|s| {
            s.try_borrow()
                .is_ok_and(|s| s.transition.as_ref().is_some_and(|t| !t.is_active()))
        })
    }

    /// No frame now: the page must not show yet, or its scripts go first
    /// for a moment ([`FIRST_FRAME_DELAY`]).
    pub(crate) fn frame_held(&self) -> bool {
        match &self.load {
            Some(Load::Scripts(run)) => {
                let since = self.last_frame.map_or(run.started, |t| t.max(run.started));
                let first = !self.painted && run.shown;
                run.blocks_rendering()
                    || (!first && run.ready() && since.elapsed() <= FIRST_FRAME_DELAY)
            }
            _ => false,
        }
    }

    /// The document of the load in flight has not run its parser scripts:
    /// messages for it wait until its listeners are there.
    pub(crate) fn load_settling(&self) -> bool {
        match &self.load {
            None => false,
            Some(Load::Scripts(run)) => !run.content_loaded,
            Some(_) => true,
        }
    }

    /// Whether `cmd` is for the document that is loading and waits for it.
    pub(crate) fn holds(&self, cmd: &EngineCommand) -> bool {
        match cmd {
            EngineCommand::Eval { .. } => self.load_settling(),
            // Until the next document commits, they are for the one there is.
            EngineCommand::ContextMessage { .. } => {
                self.load_settling()
                    && !(matches!(self.load, Some(Load::Document(..)))
                        && matches!(self.content, Content::Page(_)))
            }
            // A `javascript:` URL replaces nothing: it runs in the document
            // there is then. One the user typed is for the page they see.
            EngineCommand::Navigate { url, initiator, .. } if url.scheme() == "javascript" => {
                let no_page = matches!(self.content, Content::Blank);
                (no_page || *initiator != Initiator::Browser) && self.load_settling()
            }
            // There is no document at all for a moment.
            EngineCommand::Find { .. } | EngineCommand::StopFind | EngineCommand::Print(_) => {
                self.load.is_some() && matches!(self.content, Content::Blank)
            }
            _ => false,
        }
    }

    /// Handle the commands that waited for the document.
    pub(crate) fn release_held(&mut self) {
        if self.held.is_empty() || self.load_settling() {
            return;
        }
        for cmd in std::mem::take(&mut self.held) {
            self.handle(cmd);
        }
    }
}
