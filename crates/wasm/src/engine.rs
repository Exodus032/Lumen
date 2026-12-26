//! The one engine of the process, the threads that compile, and the clock
//! that lets running code be asked to stop.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::Duration;

use rayon::ThreadPool;
use wasmtime::{Collector, Config, Engine};

/// How often running code is looked after.
const TICK: Duration = Duration::from_millis(50);

/// Stack a chain of calls may take. (The threads that run pages have more,
/// see lumen-page.)
pub const MAX_STACK: usize = 1 << 20;

pub fn engine() -> &'static Engine {
    static ENGINE: OnceLock<Engine> = OnceLock::new();
    ENGINE.get_or_init(|| {
        let mut c = Config::new();
        c.epoch_interruption(true);
        c.max_wasm_stack(MAX_STACK);
        c.collector(Collector::Copying);
        c.wasm_backtrace_max_frames(std::num::NonZeroUsize::new(20));
        // What Chromium ships and the engine leaves off.
        c.wasm_function_references(true);
        c.wasm_gc(true);
        c.wasm_exceptions(true);
        c.wasm_memory64(true);
        c.wasm_threads(true);
        c.shared_memory(true);
        Engine::new(&c).expect("options this build has")
    })
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Run `work`, which may spread over several threads. They end soon after
/// the last work.
pub fn spread<R: Send>(work: impl FnOnce() -> R + Send) -> R {
    static POOL: Mutex<Weak<ThreadPool>> = Mutex::new(Weak::new());
    static LAST: Mutex<Option<(Arc<ThreadPool>, std::time::Instant)>> = Mutex::new(None);
    let pool = {
        let mut kept = lock(&POOL);
        match kept.upgrade() {
            Some(pool) => pool,
            None => {
                let threads = std::thread::available_parallelism().map_or(2, |n| n.get());
                let made = rayon::ThreadPoolBuilder::new()
                    .num_threads(threads.saturating_sub(1).clamp(1, 8))
                    .thread_name(|_| "lumen-wasm".to_owned())
                    .stack_size(4 << 20)
                    .build();
                let Ok(pool) = made else { return work() };
                let pool = Arc::new(pool);
                *kept = Arc::downgrade(&pool);
                pool
            }
        }
    };
    let out = pool.install(work);
    let idle = Duration::from_secs(5);
    let running = lock(&LAST)
        .replace((pool, std::time::Instant::now()))
        .is_some();
    if !running {
        let wait = move || {
            loop {
                std::thread::sleep(idle);
                let mut last = lock(&LAST);
                if last.as_ref().is_none_or(|l| l.1.elapsed() >= idle) {
                    let done = last.take();
                    drop(last);
                    drop(done);
                    return;
                }
            }
        };
        let small = std::thread::Builder::new().stack_size(64 << 10);
        if small.name("lumen-wasm-idle".into()).spawn(wait).is_err() {
            lock(&LAST).take();
        }
    }
    out
}

static RUNNING: AtomicUsize = AtomicUsize::new(0);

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
                            while RUNNING.load(Ordering::SeqCst) == 0 {
                                held = bell.wait(held).unwrap_or_else(PoisonError::into_inner);
                            }
                        }
                        std::thread::sleep(TICK);
                        engine().increment_epoch();
                    }
                };
                let small = std::thread::Builder::new().stack_size(64 << 10);
                let _ = small.name("lumen-wasm-clock".into()).spawn(tick);
            } else {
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
