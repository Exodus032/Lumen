//! The one engine of the process, the threads that compile, and the clock
//! that lets running code be asked to stop.

use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::{Duration, Instant};

use rayon::ThreadPool;
use wasmtime::{Collector, Config, Engine, OptLevel, RegallocAlgorithm};

/// How often running code is looked after.
const TICK: Duration = Duration::from_millis(50);

/// Stack a chain of calls may take. Functions compiled in haste keep all
/// their values there: 1 MiB, as in Chromium, was not enough to start a game.
/// (The threads that run script have more than this and QuickJS's own limit.)
pub const MAX_STACK: usize = 8 << 20;

pub fn engine() -> &'static Engine {
    static ENGINE: OnceLock<Engine> = OnceLock::new();
    ENGINE.get_or_init(|| Engine::new(&config()).expect("options this build has"))
}

fn config() -> Config {
    let mut c = Config::new();
    c.epoch_interruption(true);
    c.max_wasm_stack(MAX_STACK);
    // (There are none of those, but one may not be larger than the other.)
    c.async_stack_size(2 * MAX_STACK);
    c.collector(Collector::Copying);
    c.wasm_backtrace_max_frames(std::num::NonZeroUsize::new(20));
    // What Chromium ships and the engine leaves off.
    c.wasm_function_references(true);
    c.wasm_gc(true);
    c.wasm_exceptions(true);
    c.wasm_memory64(true);
    c.wasm_threads(true);
    c.shared_memory(true);
    // (There are only small ones, and code for them is smaller this way.)
    c.table_lazy_init(false);
    c
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Run `work` after what was asked for before, on a thread that ends when
/// there is no more.
pub(crate) fn later(work: impl FnOnce() + Send + 'static) {
    type Work = Box<dyn FnOnce() + Send>;
    /// The work, while there is a thread for it.
    static QUEUE: Mutex<Option<VecDeque<Work>>> = Mutex::new(None);
    let mut queue = lock(&QUEUE);
    if let Some(queue) = &mut *queue {
        queue.push_back(Box::new(work));
        return;
    }
    let thread = std::thread::Builder::new()
        .name("lumen-wasm-better".to_owned())
        .stack_size(4 << 20);
    let started = thread.spawn(|| {
        loop {
            let next = {
                let mut queue = lock(&QUEUE);
                let next = queue.as_mut().and_then(VecDeque::pop_front);
                if next.is_none() {
                    *queue = None;
                }
                next
            };
            match next {
                Some(work) => {
                    let _ = catch_unwind(AssertUnwindSafe(work));
                }
                None => return,
            }
        }
    });
    if started.is_ok() {
        *queue = Some(VecDeque::from([Box::new(work) as Work]));
    }
}

/// What compiles. It takes much memory, so it goes soon after the last work.
struct Compilers {
    pool: ThreadPool,
    /// One for each [`How`].
    engines: [OnceLock<Engine>; 4],
}

fn compilers() -> Option<Arc<Compilers>> {
    static ALIVE: Mutex<Weak<Compilers>> = Mutex::new(Weak::new());
    let mut alive = lock(&ALIVE);
    if let Some(there) = alive.upgrade() {
        return Some(there);
    }
    let threads = std::thread::available_parallelism().map_or(2, |n| n.get());
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(threads.saturating_sub(1).clamp(1, 8))
        .thread_name(|_| "lumen-wasm".to_owned())
        .stack_size(4 << 20)
        .build()
        .ok()?;
    let made = Arc::new(Compilers {
        pool,
        engines: Default::default(),
    });
    *alive = Arc::downgrade(&made);
    Some(made)
}

/// They were used just now.
fn keep(used: Arc<Compilers>) {
    static LAST: Mutex<Option<(Arc<Compilers>, Instant)>> = Mutex::new(None);
    const IDLE: Duration = Duration::from_secs(5);
    let watched = lock(&LAST).replace((used, Instant::now())).is_some();
    if watched {
        return;
    }
    let wait = || {
        loop {
            std::thread::sleep(IDLE);
            let mut last = lock(&LAST);
            if last.as_ref().is_none_or(|l| l.1.elapsed() >= IDLE) {
                let done = last.take();
                drop(last);
                drop(done);
                crate::heap::give_back();
                return;
            }
        }
    };
    let small = std::thread::Builder::new().stack_size(64 << 10);
    if small.name("lumen-wasm-idle".into()).spawn(wait).is_err() {
        lock(&LAST).take();
    }
}

/// Run `work`, which may spread over several threads. They end soon after
/// the last work.
pub fn spread<R: Send>(work: impl FnOnce() -> R + Send) -> R {
    let Some(there) = compilers() else {
        return work();
    };
    let out = there.pool.install(work);
    keep(there);
    out
}

/// Do `work`, the last one first, on threads that are free. What was asked for
/// long ago may never be done.
pub(crate) fn ahead(work: Vec<Box<dyn FnOnce() + Send>>) {
    static STACK: Mutex<Vec<Box<dyn FnOnce() + Send>>> = Mutex::new(Vec::new());
    const MOST: usize = 256;
    let Some(there) = compilers() else { return };
    let count = work.len();
    {
        let mut stack = lock(&STACK);
        stack.extend(work);
        let old = stack.len().saturating_sub(MOST);
        stack.drain(..old);
    }
    for _ in 0..count {
        there.pool.spawn(|| {
            let next = lock(&STACK).pop();
            // (A failure is found again by who needs the outcome.)
            if let Some(next) = next {
                let _ = catch_unwind(AssertUnwindSafe(next));
            }
        });
    }
    keep(there);
}

#[derive(Clone, Copy)]
pub(crate) struct How {
    /// In a third of the time code that takes up to twice as long.
    pub hastily: bool,
    /// On several threads. (Not worth it for a few functions: most of it
    /// would be waiting for each other.)
    pub spread: bool,
}

/// The machine code of a valid module, for [`engine`].
pub(crate) fn compiled(bytes: &[u8], how: How) -> wasmtime::Result<Vec<u8>> {
    let Some(there) = compilers() else {
        return engine().precompile_module(bytes);
    };
    let which = usize::from(how.hastily) + 2 * usize::from(how.spread);
    let compiler = there.engines[which].get_or_init(|| {
        let mut c = config();
        c.parallel_compilation(how.spread);
        if how.hastily {
            c.cranelift_opt_level(OptLevel::None);
            c.cranelift_regalloc_algorithm(RegallocAlgorithm::SinglePass);
        }
        Engine::new(&c).expect("options this build has")
    });
    let code = match how.spread {
        true => there.pool.install(|| compiler.precompile_module(bytes)),
        false => compiler.precompile_module(bytes),
    };
    keep(there);
    code
}

static RUNNING: AtomicUsize = AtomicUsize::new(0);
/// The clock stands still until somebody rings.
static STILL: AtomicBool = AtomicBool::new(false);

/// Code runs: the clock ticks.
pub struct Running(());

impl Running {
    #[expect(clippy::new_without_default, reason = "it does something")]
    pub fn new() -> Running {
        static WAKE: OnceLock<(Mutex<()>, Condvar)> = OnceLock::new();
        let first = RUNNING.fetch_add(1, Ordering::SeqCst) == 0;
        if first {
            let mut started = false;
            let (gate, bell) = WAKE.get_or_init(|| {
                started = true;
                (Mutex::new(()), Condvar::new())
            });
            if started {
                let tick = || {
                    let (gate, bell) = WAKE.get().expect("set before the thread starts");
                    loop {
                        {
                            let mut held = lock(gate);
                            // (Said before it looks: who starts now sees it, or
                            // is seen.)
                            STILL.store(true, Ordering::SeqCst);
                            while RUNNING.load(Ordering::SeqCst) == 0 {
                                held = bell.wait(held).unwrap_or_else(PoisonError::into_inner);
                            }
                            STILL.store(false, Ordering::SeqCst);
                        }
                        std::thread::sleep(TICK);
                        engine().increment_epoch();
                    }
                };
                let small = std::thread::Builder::new().stack_size(64 << 10);
                let _ = small.name("lumen-wasm-clock".into()).spawn(tick);
            } else if STILL.load(Ordering::SeqCst) {
                drop(lock(gate));
                bell.notify_one();
            }
        }
        Running(())
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        RUNNING.fetch_sub(1, Ordering::SeqCst);
    }
}
