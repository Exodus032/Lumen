//! Helper processes: started when first needed, ended when idle, started
//! again after a crash.
//!
//! What a helper has: its own code, Windows' libraries, the pipes and memory
//! blocks the browser put into it, and what Windows shows every app (System32,
//! general settings in the registry). What it does not have: the network, the
//! user's files, windows of others, the clipboard, child processes, code made
//! at run time, libraries of others than Microsoft, more memory than its
//! limit, the environment of the browser.

use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock, Weak};
use std::time::{Duration, Instant};

use crate::channel::{Answer, Answerer, Asker, MAX_QUESTION, MAX_ROOM};
use crate::sys::{self, Contained, Limits, Section};
use crate::{Failure, HELPER_ARG, Role};

/// An idle helper stays this long.
const IDLE: Duration = Duration::from_secs(20);

/// With a graphics driver in it (80 MB) it goes sooner. (It starts beside the
/// video while that plays without; WebGL contexts live longer than that.)
const IDLE_DRIVER: Duration = Duration::from_secs(4);

/// A question without an answer after [`keep`] looked this often (a minute):
/// the helper hangs. Not a time: the computer may have slept meanwhile.
const PATIENCE: u64 = 30;

/// How often [`keep`] looks.
const LOOK: Duration = Duration::from_secs(2);

/// Idle conversations kept for the next pictures: as many as are decoded at
/// a time.
const KEPT_SESSIONS: usize = 8;

/// The shared memory they may hold together. (New memory costs more than the
/// picture's way through it.)
const KEPT_MEMORY: usize = 32 << 20;

/// They stay only this long.
const KEPT_FOR: Duration = Duration::from_secs(3);

/// Every helper starts with these: `PROCESS_CREATION_MITIGATION_POLICY_*`,
/// `..._ALWAYS_ON` each.
///
/// (Not `WIN32K_SYSTEM_CALL_DISABLE`: `lumen.exe` is linked with user32.dll,
/// which does not load without them.)
const MITIGATIONS: u64 = 1 // data is not run
    | 3 << 8 // libraries are relocated, or not loaded
    | 1 << 12 // the heap ends the process on corruption
    | 1 << 16 // bottom-up random addresses
    | 1 << 20 // with high entropy
    | 1 << 24 // strict handle checks
    | 1 << 32 // no extension points
    | 1 << 36 // no code made at run time
    | 1 << 44 // libraries from Microsoft only,
    | 1 << 48 // (no fonts but the system's in GDI)
    | 1 << 52 // none from the network,
    | 1 << 56 // none written by low-integrity programs,
    | 1 << 60; // System32's first

/// A site's process compiles WebAssembly: a thread there may let itself off
/// the rule about code made at run time (`..._ALWAYS_ON_ALLOW_OPT_OUT`).
const THREADS_MAY_MAKE_CODE: u64 = 3 << 36;

/// `PROCESS_CREATION_MITIGATION_POLICY2_*`: shadow stacks, also for modules
/// that do not say they are ready for them (as `lumen.exe`, whose linker
/// cannot).
const MITIGATIONS_2: u64 = 3 << 28;

/// Most memory (commit) a helper gets. The largest picture takes 128 MiB
/// twice; the largest video frames 20 MB each.
const MEMORY: usize = 3 << 30;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One running helper process.
pub(crate) struct Helper {
    pub(crate) process: Contained,
    control: Mutex<File>,
    /// The questions under way, and at which look they were asked.
    asked: Mutex<Vec<(u64, u64)>>,
    looks: AtomicU64,
    /// A conversation broke off. The process may take a moment to end after
    /// that; nobody starts something new with it meanwhile.
    broken: AtomicBool,
}

impl Helper {
    /// `memory`: the most it gets.
    pub(crate) fn start(program: &Path, role: Role, memory: usize) -> io::Result<Helper> {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let (theirs, ours) = sys::pipe()?;
        // One container per process: they have nothing in common.
        let container = format!(
            "Lumen.{}.{}.{}",
            role.name(),
            std::process::id(),
            COUNT.fetch_add(1, Ordering::Relaxed)
        );
        let process = Contained::start(
            program,
            |control| format!("{HELPER_ARG}{}:{control}", role.name()),
            theirs,
            &container,
            &Limits {
                mitigations: match role {
                    // (WebAssembly leaves many calls at once when something
                    // is thrown, which shadow stacks take for an attack.)
                    Role::Site => [MITIGATIONS | THREADS_MAY_MAKE_CODE, 0],
                    _ => [MITIGATIONS, MITIGATIONS_2],
                },
                memory,
            },
        )?;
        Ok(Helper {
            process,
            control: Mutex::new(ours),
            asked: Mutex::default(),
            looks: AtomicU64::new(0),
            broken: AtomicBool::new(false),
        })
    }

    fn is_usable(&self) -> bool {
        !self.broken.load(Ordering::Acquire) && !self.process.ended()
    }

    /// Start a thread over there that answers.
    fn converse(&self) -> io::Result<Asker> {
        let (rx, tx) = self.pipes()?;
        Ok(Asker::new(rx, tx))
    }

    /// Start a thread over there with the other ends of these.
    pub(crate) fn pipes(&self) -> io::Result<(File, File)> {
        let (their_rx, tx) = sys::pipe()?;
        let (rx, their_tx) = sys::pipe()?;
        let mut order = [0; 16];
        let process = &self.process.process;
        order[..8].copy_from_slice(&sys::give_pipe(their_rx, process)?.to_le_bytes());
        order[8..].copy_from_slice(&sys::give_pipe(their_tx, process)?.to_le_bytes());
        lock(&self.control).write_all(&order)?;
        Ok((rx, tx))
    }
}

/// Gives a process without rights conversations with helpers that the browser
/// started ([`Broker::lent`]).
pub trait Lender: Send + Sync {
    /// A new one: its number, and both pipes.
    fn converse(&self, role: Role) -> Option<(u64, [u64; 2])>;
    /// Memory for it: its name here, and in the helper.
    fn memory(&self, number: u64, len: usize) -> Option<(u64, u64)>;
    /// It is over.
    fn close(&self, number: u64);
}

/// A conversation that somebody else holds the helper of.
struct Loan {
    lender: Arc<dyn Lender>,
    number: u64,
}

impl Drop for Loan {
    fn drop(&mut self) {
        self.lender.close(self.number);
    }
}

/// Who is at the other end.
enum Partner {
    Own(Arc<Helper>),
    Lent(Loan),
}

impl Partner {
    /// Memory for both sides, and its name over there.
    fn window(&self, len: usize) -> io::Result<(Section, u64)> {
        match self {
            Partner::Own(helper) => {
                let section = Section::new(len)?;
                let there = section.give(Some(&helper.process.process))?;
                Ok((section, there))
            }
            Partner::Lent(loan) => {
                let made = loan.lender.memory(loan.number, len);
                let (here, there) = made.ok_or(io::ErrorKind::OutOfMemory)?;
                Ok((sys::given_section(here, len)?, there))
            }
        }
    }

    fn is_usable(&self) -> bool {
        match self {
            Partner::Own(helper) => helper.is_usable(),
            Partner::Lent(_) => true,
        }
    }

    fn end(&self) {
        // (A process without rights ends nobody: the browser looks itself.)
        if let Partner::Own(helper) = self {
            helper.process.end();
        }
    }
}

/// One conversation. Dropping it ends the thread at the other end.
pub struct Session {
    asker: Asker,
    partner: Partner,
    id: u64,
    guilty: bool,
}

impl Session {
    fn timed<T>(
        &mut self,
        run: impl FnOnce(&mut Asker, &Partner) -> io::Result<T>,
    ) -> Result<T, Failure> {
        if let Partner::Own(helper) = &self.partner {
            if helper.process.ended() {
                return Err(Failure::Lost);
            }
            lock(&helper.asked).push((self.id, helper.looks.load(Ordering::Relaxed)));
        }
        let result = run(&mut self.asker, &self.partner);
        if let Partner::Own(helper) = &self.partner {
            lock(&helper.asked).retain(|(id, _)| *id != self.id);
            if result.is_err() {
                helper.broken.store(true, Ordering::Release);
            }
        }
        result.map_err(|e| {
            let lent = matches!(self.partner, Partner::Lent(_));
            self.guilty = !lent || e.kind() != io::ErrorKind::NotConnected;
            if e.kind() == io::ErrorKind::InvalidData {
                self.partner.end();
            }
            Failure::Lost
        })
    }

    /// The question is `fields`, then `data`.
    pub fn ask(&mut self, tag: u8, fields: &[u8], data: &[u8]) -> Result<Answer, Failure> {
        if fields.len().saturating_add(data.len()) > MAX_QUESTION {
            return Err(Failure::Unavailable);
        }
        self.timed(|asker, partner| asker.ask(tag, fields, data, |len| partner.window(len)))
    }

    /// The next `len` bytes of the last answer's pixels, into `out`. All of
    /// them have to be fetched before the next question; the caller has
    /// checked [`Answer::pixels`] against what the answer's fields say.
    pub fn pixels(&mut self, len: usize, out: &mut Vec<u8>) -> Result<(), Failure> {
        self.timed(|asker, partner| asker.pixels(len, out, |len| partner.window(len)))
    }

    /// The next pixels of the last answer: as many as `out` has room for.
    pub fn pixels_to(&mut self, out: &mut [u8]) -> Result<(), Failure> {
        self.timed(|asker, partner| asker.pixels_to(out, |len| partner.window(len)))
    }

    /// The helper sent something that makes no sense: end it.
    pub fn distrust(&mut self) -> Failure {
        self.guilty = true;
        self.partner.end();
        Failure::Lost
    }

    /// After [`Failure::Lost`]: the helper died over a question of this
    /// conversation (or at the same moment), not before it.
    pub fn guilty(&self) -> bool {
        self.guilty
    }
}

/// A conversation that a process for a site has with a helper; the helper is
/// in use as long as this is there.
pub struct Lending(Arc<Helper>);

impl Lending {
    /// Memory for both: its name in the process of `to`, and in the helper.
    pub fn memory(&self, to: &crate::partner::Partner, len: usize) -> io::Result<(u64, u64)> {
        if len > MAX_ROOM {
            return Err(io::ErrorKind::OutOfMemory.into());
        }
        let section = Section::new(len)?;
        let here = section.give(Some(to.process()))?;
        Ok((here, section.give(Some(&self.0.process.process))?))
    }
}

#[derive(Default)]
struct State {
    helper: Option<Arc<Helper>>,
    idle: Vec<Session>,
    /// When the helper was last found in use.
    used: Option<Instant>,
}

impl State {
    /// Shared memory of the idle conversations.
    fn memory(&self) -> usize {
        self.idle.iter().map(|s| s.asker.window_len()).sum()
    }
}

/// What to do when the first helper of a role does not start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fallback {
    /// Decode in the browser process: [`Broker::given_up`]. Only when none
    /// ever started, which is up to the computer (a policy, a security
    /// program), not to a page: once a helper has run, no page can bring its
    /// data into the browser process by ending helpers.
    Here,
    /// Decode nothing.
    Never,
}

/// Told when no helper starts: the role, whether its work is done in the
/// browser process instead, and why.
pub type OnFailure = fn(Role, bool, &io::Error);

/// Keeps one role's helper process.
pub struct Broker {
    program: PathBuf,
    role: Role,
    fallback: Fallback,
    on_failure: OnFailure,
    given_up: AtomicBool,
    state: Mutex<State>,
    /// Held by everyone who asks something that can be asked again; alone by
    /// who asks again after a crash. So a crash counts against what caused it.
    turn: RwLock<()>,
    starts: AtomicU64,
    /// The browser has the helpers, not this process.
    lender: Option<Arc<dyn Lender>>,
}

impl Broker {
    /// `program` is Lumen's own executable.
    pub fn new(
        program: PathBuf,
        role: Role,
        fallback: Fallback,
        on_failure: OnFailure,
    ) -> Arc<Broker> {
        Arc::new(Broker {
            program,
            role,
            fallback,
            on_failure,
            given_up: AtomicBool::new(false),
            state: Mutex::default(),
            turn: RwLock::default(),
            starts: AtomicU64::new(0),
            lender: None,
        })
    }

    /// For a process that starts none itself: `lender` has them.
    pub fn lent(role: Role, lender: Arc<dyn Lender>) -> Arc<Broker> {
        Arc::new(Broker {
            program: PathBuf::new(),
            role,
            fallback: Fallback::Never,
            on_failure: |_, _, _| {},
            given_up: AtomicBool::new(false),
            state: Mutex::default(),
            turn: RwLock::default(),
            starts: AtomicU64::new(0),
            lender: Some(lender),
        })
    }

    /// The helper, a new one if there is none.
    fn helper(self: &Arc<Broker>, state: &mut State) -> Result<Arc<Helper>, Failure> {
        if let Some(helper) = &state.helper
            && helper.is_usable()
        {
            return Ok(helper.clone());
        }
        state.idle.clear();
        let program = sys::where_now(&self.program);
        let helper = Helper::start(&program, self.role, MEMORY).map_err(|e| {
            let here = self.fallback == Fallback::Here && self.starts() == 0;
            self.given_up.store(here, Ordering::Release);
            (self.on_failure)(self.role, here, &e);
            Failure::Unavailable
        })?;
        let helper = Arc::new(helper);
        self.starts.fetch_add(1, Ordering::Relaxed);
        if state.helper.replace(helper.clone()).is_none() {
            keep(Arc::downgrade(self));
        }
        Ok(helper)
    }

    /// A new conversation for the process `to`, and the names of its pipes
    /// there.
    pub fn lend(
        self: &Arc<Broker>,
        to: &crate::partner::Partner,
    ) -> Result<(Lending, [u64; 2]), Failure> {
        let mut state = lock(&self.state);
        state.used = Some(Instant::now());
        for _ in 0..2 {
            let helper = self.helper(&mut state)?;
            let given = helper.pipes().and_then(|(rx, tx)| {
                let rx = sys::give_pipe(rx, to.process())?;
                Ok([rx, sys::give_pipe(tx, to.process())?])
            });
            if let Ok(pipes) = given {
                return Ok((Lending(helper), pipes));
            }
            helper.process.end();
            state.helper = None;
        }
        Err(Failure::Unavailable)
    }

    /// A new conversation, in a new helper if there is none.
    pub fn session(self: &Arc<Broker>) -> Result<Session, Failure> {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let session = |asker, partner| Session {
            asker,
            partner,
            guilty: false,
            id: COUNT.fetch_add(1, Ordering::Relaxed),
        };
        if let Some(lender) = &self.lender {
            let lent = lender.converse(self.role);
            let (number, [rx, tx]) = lent.ok_or(Failure::Unavailable)?;
            let asker = Asker::new(sys::given_pipe(rx), sys::given_pipe(tx));
            let lender = Arc::clone(lender);
            return Ok(session(asker, Partner::Lent(Loan { lender, number })));
        }
        let mut state = lock(&self.state);
        if self.given_up() {
            return Err(Failure::Unavailable);
        }
        state.used = Some(Instant::now());
        // (Twice: the helper may have ended a moment ago.)
        for _ in 0..2 {
            let helper = self.helper(&mut state)?;
            if let Ok(asker) = helper.converse() {
                return Ok(session(asker, Partner::Own(helper)));
            }
            helper.process.end();
            state.helper = None;
        }
        Err(Failure::Unavailable)
    }

    fn attempt<T>(
        self: &Arc<Broker>,
        run: &impl Fn(&mut Session) -> Result<T, Failure>,
    ) -> Result<T, Failure> {
        let kept = lock(&self.state).idle.pop();
        let mut session = match kept {
            Some(session) if session.partner.is_usable() => session,
            _ => self.session()?,
        };
        let result = run(&mut session)?;
        let mut state = lock(&self.state);
        state.used = Some(Instant::now());
        if state.idle.len() < KEPT_SESSIONS
            && state.memory() + session.asker.window_len() <= KEPT_MEMORY
            && state.helper.as_ref().is_some_and(
                |h| matches!(&session.partner, Partner::Own(own) if Arc::ptr_eq(h, own)),
            )
        {
            state.idle.push(session);
        }
        Ok(result)
    }

    /// Ask something that needs no memory of earlier questions. When the
    /// helper dies on the way, someone else's question may have been the
    /// reason: this one is asked once more, alone.
    pub fn ask<T>(
        self: &Arc<Broker>,
        run: impl Fn(&mut Session) -> Result<T, Failure>,
    ) -> Result<T, Failure> {
        {
            let _with_others = self.turn.read().unwrap_or_else(PoisonError::into_inner);
            match self.attempt(&run) {
                Err(Failure::Lost) => {}
                result => return result,
            }
        }
        let _alone = self.turn.write().unwrap_or_else(PoisonError::into_inner);
        self.attempt(&run)
    }

    /// There will be no helper: the caller decodes in its own process.
    pub fn given_up(&self) -> bool {
        self.given_up.load(Ordering::Acquire)
    }

    /// Process id of the running helper.
    pub fn process_id(&self) -> Option<u32> {
        let state = lock(&self.state);
        let helper = state.helper.as_ref()?;
        (!helper.process.ended()).then(|| helper.process.id())
    }

    /// Helpers started so far.
    pub fn starts(&self) -> u64 {
        self.starts.load(Ordering::Relaxed)
    }

    /// Look after the helper; `false` when there is none any more.
    fn look(&self) -> bool {
        let mut state = lock(&self.state);
        let Some(helper) = &state.helper else {
            return false;
        };
        let look = helper.looks.fetch_add(1, Ordering::Relaxed) + 1;
        let hangs = lock(&helper.asked)
            .iter()
            .any(|(_, asked)| look - asked > PATIENCE);
        if hangs {
            helper.process.end();
        }
        // The state's own reference and those of its idle sessions.
        let busy = Arc::strong_count(helper) > 1 + state.idle.len();
        if busy {
            state.used = Some(Instant::now());
        }
        let idle = match self.role {
            Role::Video | Role::Webgl => IDLE_DRIVER,
            _ => IDLE,
        };
        let unused = state.used.map_or(idle, |used| used.elapsed());
        if unused >= KEPT_FOR {
            state.idle.clear();
        }
        if unused >= idle {
            *state = State::default();
        }
        state.helper.is_some()
    }
}

/// A thread that lives as long as the helper.
fn keep(broker: Weak<Broker>) {
    let _ = std::thread::Builder::new()
        .name("lumen-helpers".to_owned())
        .stack_size(64 << 10)
        .spawn(move || {
            loop {
                std::thread::sleep(LOOK);
                if !broker.upgrade().is_some_and(|b| b.look()) {
                    return;
                }
            }
        });
}

/// If `args` start this process as a helper: answer until the browser is
/// gone, then say so with `true`. `serve` runs once per conversation, on a
/// thread of its own.
pub fn run_helper(args: &[String], serve: fn(Role, Answerer)) -> bool {
    let Some(order) = args.first().and_then(|a| a.strip_prefix(HELPER_ARG)) else {
        return false;
    };
    let order = order
        .split_once(':')
        .and_then(|(role, control)| Some((Role::from_name(role)?, control.parse::<u64>().ok()?)));
    let Some((role, control)) = order else {
        return true;
    };
    sys::faults_are_silent();
    let _ = sys::libraries_from_system32();
    let mut control = sys::given_pipe(control);
    let mut order = [0; 16];
    while io::Read::read_exact(&mut control, &mut order).is_ok() {
        let handle = |at: usize| {
            let mut bytes = [0; 8];
            bytes.copy_from_slice(&order[at..at + 8]);
            sys::given_pipe(u64::from_le_bytes(bytes))
        };
        let answerer = Answerer::new(handle(0), handle(8));
        // (Without a thread the pipes close, and the browser sees that.)
        let _ = std::thread::Builder::new()
            .name(role.name().to_owned())
            .spawn(move || serve(role, answerer));
    }
    true
}
