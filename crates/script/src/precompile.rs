//! Off-thread compilation of classic scripts (Chrome's background script
//! compilation): as soon as a script body arrives on a fetch helper, it is
//! queued here and compiled to bytecode on one of a few compile threads,
//! each with a QuickJS runtime of its own. Bytecode is runtime-independent
//! (the format the disk code cache already stores), so the tab thread only
//! reads it back and runs it: YouTube's 9 MiB `kevlar_base`, different on
//! every load, cost the tab thread ≈ 0.5 s of compilation each time.
//!
//! Entries are keyed by the script's URL, exact text and whether its
//! function sources are stripped (the bytecode differs), so a script whose
//! text or URL changed before it ran is simply a miss and compiles on the
//! tab thread as before. Memory stays bounded: at most [`MAX_QUEUED`] bytes
//! of source wait for a compiler (more is not queued), at most
//! [`MAX_READY`] bytes of finished bytecode wait to be run (the oldest go
//! first), unclaimed entries expire after [`TTL`], and a compile thread
//! (with its runtime) exits as soon as the queue is empty.

use std::collections::VecDeque;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Smaller scripts compile in about a millisecond; not worth a hand-off.
pub(crate) const MIN_SOURCE: usize = 16 << 10;

/// Source bytes queued or being compiled; scripts beyond it are left to
/// the tab thread.
const MAX_QUEUED: usize = 64 << 20;

/// Compiled bytecode waiting for its script to run.
const MAX_READY: usize = 64 << 20;

/// A compiled script not run by then (its page went away) is dropped.
const TTL: Duration = Duration::from_secs(30);

/// Native stack of a compile thread (address space; only touched pages are
/// committed). QuickJS's own limit (the page's `max_stack`) stays below it.
const STACK_SIZE: usize = 16 << 20;

/// Stack left for Rust and C frames above QuickJS's limit.
const STACK_MARGIN: usize = 2 << 20;

enum State {
    Queued,
    Compiling,
    Ready(Vec<u8>),
    Failed,
}

struct Entry {
    key: u64,
    state: State,
    born: Instant,
}

struct Job {
    key: u64,
    url: String,
    source: String,
    strip: bool,
    /// Disk code cache key (stripped scripts with the cache on).
    disk: Option<u64>,
    max_stack: usize,
    memory_limit: usize,
}

#[derive(Default)]
struct Pool {
    entries: Vec<Entry>,
    jobs: VecDeque<Job>,
    threads: usize,
    queued_bytes: usize,
    ready_bytes: usize,
}

impl Pool {
    fn position(&self, key: u64) -> Option<usize> {
        self.entries.iter().position(|e| e.key == key)
    }

    fn remove(&mut self, index: usize) -> Entry {
        let entry = self.entries.remove(index);
        if let State::Ready(bytes) = &entry.state {
            self.ready_bytes -= bytes.len();
        }
        ENTRIES.store(self.entries.len(), Ordering::Relaxed);
        entry
    }

    /// Drop finished entries nobody claimed within [`TTL`].
    fn expire(&mut self) {
        let now = Instant::now();
        let mut i = 0;
        while i < self.entries.len() {
            let e = &self.entries[i];
            if matches!(e.state, State::Ready(_) | State::Failed) && now - e.born > TTL {
                self.remove(i);
            } else {
                i += 1;
            }
        }
    }

    /// Keep finished bytecode within [`MAX_READY`], oldest dropped first.
    fn trim_ready(&mut self) {
        while self.ready_bytes > MAX_READY {
            let Some(i) = self
                .entries
                .iter()
                .position(|e| matches!(e.state, State::Ready(_)))
            else {
                break;
            };
            self.remove(i);
        }
    }

    fn busy(&self, key: u64) -> bool {
        self.position(key)
            .is_some_and(|i| matches!(self.entries[i].state, State::Queued | State::Compiling))
    }
}

static POOL: LazyLock<(Mutex<Pool>, Condvar)> = LazyLock::new(Default::default);

/// Entries in the pool (lets the tab thread skip hashing when it is empty).
static ENTRIES: AtomicUsize = AtomicUsize::new(0);

fn pool() -> MutexGuard<'static, Pool> {
    POOL.0.lock().unwrap_or_else(|e| e.into_inner())
}

/// Compile threads at a time: compiling is CPU- and allocation-heavy, and
/// each running compiler holds its parse state.
fn max_threads() -> usize {
    static N: LazyLock<usize> = LazyLock::new(|| {
        std::thread::available_parallelism()
            .map_or(1, |n| n.get().saturating_sub(1))
            .clamp(1, 2)
    });
    *N
}

/// The pool key of `source` (whose [`crate::fnsource::digest`] is `digest`)
/// evaluated as `url`, with or without function sources.
pub(crate) fn key(url: &str, len: usize, digest: u64, strip: bool) -> u64 {
    let mut h = DefaultHasher::new();
    url.hash(&mut h);
    len.hash(&mut h);
    digest.hash(&mut h);
    strip.hash(&mut h);
    h.finish()
}

/// Limits a compile runs under (the page runtime's).
#[derive(Clone, Copy)]
pub(crate) struct Limits {
    pub max_stack: usize,
    pub memory_limit: usize,
}

/// Queue `source` (fetched for `url`) for compilation. `strip`: compile it
/// as an external script ≥ 16 KiB runs (`eval_stripped`). `wait`: return
/// only once it is compiled (or was not queued), so the caller hands the
/// script to the tab thread ready to run.
pub(crate) fn submit(source: &str, url: &str, strip: bool, wait: bool, limits: Limits) {
    if source.len() < MIN_SOURCE {
        return;
    }
    let digest = crate::fnsource::digest(source);
    let key = key(url, source.len(), digest, strip);
    let disk = if strip {
        crate::code_cache::key(url, source.len(), digest)
    } else {
        None
    };
    let mut pool = pool();
    pool.expire();
    if pool.position(key).is_none() {
        if pool.queued_bytes + source.len() > MAX_QUEUED {
            return;
        }
        pool.entries.push(Entry {
            key,
            state: State::Queued,
            born: Instant::now(),
        });
        ENTRIES.store(pool.entries.len(), Ordering::Relaxed);
        pool.queued_bytes += source.len();
        pool.jobs.push_back(Job {
            key,
            url: url.to_owned(),
            source: source.to_owned(),
            strip,
            disk,
            max_stack: limits.max_stack,
            memory_limit: limits.memory_limit,
        });
        if pool.threads < max_threads() {
            let spawned = std::thread::Builder::new()
                .name("lumen-compile".into())
                .stack_size(STACK_SIZE)
                .spawn(worker);
            if spawned.is_ok() {
                pool.threads += 1;
            } else if pool.threads == 0 {
                // No compiler at all: leave the script to the tab thread.
                let job = pool.jobs.pop_back().expect("just queued");
                pool.queued_bytes -= job.source.len();
                let i = pool.position(key).expect("just added");
                pool.remove(i);
                return;
            }
        }
    }
    if wait {
        let _pool = POOL
            .1
            .wait_while(pool, |p| p.busy(key))
            .unwrap_or_else(|e| e.into_inner());
    }
}

/// The compiled bytecode for `key`, waiting while it is being compiled.
/// A script still queued is withdrawn (the tab thread compiles it now
/// rather than wait behind other scripts); `None` also when it failed to
/// compile (the tab thread reports the error).
pub(crate) fn take(key: u64) -> Option<Vec<u8>> {
    let mut pool = pool();
    loop {
        let i = pool.position(key)?;
        match pool.entries[i].state {
            State::Compiling => {
                pool = POOL.1.wait(pool).unwrap_or_else(|e| e.into_inner());
            }
            State::Queued => {
                pool.remove(i);
                if let Some(j) = pool.jobs.iter().position(|j| j.key == key) {
                    let job = pool.jobs.remove(j).expect("found");
                    pool.queued_bytes -= job.source.len();
                }
                POOL.1.notify_all();
                return None;
            }
            State::Ready(_) | State::Failed => {
                return match pool.remove(i).state {
                    State::Ready(bytes) => Some(bytes),
                    _ => None,
                };
            }
        }
    }
}

/// Anything compiled or compiling (cheap check before hashing a script).
pub(crate) fn any() -> bool {
    ENTRIES.load(Ordering::Relaxed) > 0
}

/// A compile thread: runs queued jobs until the queue is empty, then exits
/// (dropping its runtime).
fn worker() {
    let _expendable = lumen_memory::expendable();
    // `pool.threads` was counted by the spawner while holding the lock.
    let mut compiler: Option<Compiler> = None;
    loop {
        let job = {
            let mut pool = pool();
            let Some(job) = pool.jobs.pop_front() else {
                pool.threads -= 1;
                break;
            };
            if let Some(i) = pool.position(job.key) {
                pool.entries[i].state = State::Compiling;
            }
            job
        };
        let mut made = || {
            #[cfg(test)]
            assert!(
                !job.source.contains(tests::FAULT),
                "a fault of the compiler"
            );
            if let Some(disk) = job.disk
                && let Some(cached) = crate::code_cache::load(disk)
            {
                crate::code_cache::touch(disk);
                return Some(cached);
            }
            if compiler.is_none() {
                compiler = Compiler::new();
            }
            let bytes = compiler.as_ref()?.compile(&job)?;
            if let Some(disk) = job.disk {
                crate::code_cache::store(disk, bytes.clone());
            }
            Some(bytes)
        };
        // (Without memory it fails; somebody waits for an answer.)
        let result = panic::catch_unwind(AssertUnwindSafe(&mut made)).unwrap_or_else(|_| {
            compiler = None;
            None
        });
        let mut pool = pool();
        pool.queued_bytes -= job.source.len();
        if let Some(i) = pool.position(job.key) {
            let n = result.as_ref().map_or(0, Vec::len);
            let entry = &mut pool.entries[i];
            entry.born = Instant::now();
            entry.state = result.map_or(State::Failed, State::Ready);
            pool.ready_bytes += n;
            pool.trim_ready();
        }
        POOL.1.notify_all();
    }
}

/// A QuickJS runtime + context used only to compile.
struct Compiler {
    rt: *mut rquickjs::qjs::JSRuntime,
    ctx: *mut rquickjs::qjs::JSContext,
}

impl Compiler {
    #[allow(unsafe_code)]
    fn new() -> Option<Compiler> {
        use rquickjs::qjs;
        // SAFETY: plain QuickJS constructors; a null runtime/context is
        // checked, and a runtime whose context failed is freed here.
        unsafe {
            let rt = qjs::JS_NewRuntime();
            if rt.is_null() {
                return None;
            }
            let ctx = qjs::JS_NewContext(rt);
            if ctx.is_null() {
                qjs::JS_FreeRuntime(rt);
                return None;
            }
            Some(Compiler { rt, ctx })
        }
    }

    /// Bytecode of `job`'s script as `eval_stripped` (or, unstripped, a
    /// plain global eval) would compile it; `None` on a syntax error or
    /// exhausted limits (the tab thread compiles it again and reports).
    #[allow(unsafe_code)]
    fn compile(&self, job: &Job) -> Option<Vec<u8>> {
        use rquickjs::qjs;
        let file = std::ffi::CString::new(job.url.replace('\0', "")).unwrap_or_default();
        let mut input = Vec::with_capacity(job.source.len() + 1);
        input.extend_from_slice(job.source.as_bytes());
        input.push(0);
        let mut flags = qjs::JS_EVAL_TYPE_GLOBAL | qjs::JS_EVAL_FLAG_COMPILE_ONLY;
        if job.strip {
            flags |= crate::own_files::JS_EVAL_FLAG_STRIP_SOURCE;
        }
        // SAFETY: `self.rt`/`self.ctx` are live and owned by this thread
        // (created by it, freed only in `Drop`). `input` is NUL-terminated
        // as `JS_Eval` requires and outlives the call. `fun` is consumed
        // once by `JS_FreeValue`; a pending exception is fetched and freed;
        // the buffer from `JS_WriteObject` is copied, then freed with the
        // context's allocator.
        unsafe {
            qjs::JS_SetMaxStackSize(self.rt, job.max_stack.min(STACK_SIZE - STACK_MARGIN) as _);
            qjs::JS_SetMemoryLimit(self.rt, job.memory_limit as _);
            let fun = qjs::JS_Eval(
                self.ctx,
                input.as_ptr().cast(),
                job.source.len() as _,
                file.as_ptr(),
                flags as i32,
            );
            drop(input);
            if qjs::JS_IsException(fun) {
                qjs::JS_FreeValue(self.ctx, qjs::JS_GetException(self.ctx));
                return None;
            }
            let mut size = 0;
            let buf =
                qjs::JS_WriteObject(self.ctx, &mut size, fun, qjs::JS_WRITE_OBJ_BYTECODE as i32);
            qjs::JS_FreeValue(self.ctx, fun);
            if buf.is_null() {
                qjs::JS_FreeValue(self.ctx, qjs::JS_GetException(self.ctx));
                return None;
            }
            let bytes = std::slice::from_raw_parts(buf, size as usize).to_vec();
            qjs::js_free(self.ctx, buf.cast());
            Some(bytes)
        }
    }
}

impl Drop for Compiler {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        // SAFETY: both were created by `Compiler::new` on this thread and
        // no value of them is alive (`compile` frees everything it makes).
        unsafe {
            rquickjs::qjs::JS_FreeContext(self.ctx);
            rquickjs::qjs::JS_FreeRuntime(self.rt);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The compiler panics over a script with this.
    pub(super) const FAULT: &str = "/* a fault of the compiler */";

    /// Then the tab thread gets to compile the script itself, and the next one
    /// is compiled here as ever.
    #[test]
    fn a_panic_keeps_nobody_waiting() {
        let url = "https://precompile.test/fault.js";
        let source = script("f") + FAULT;
        submit(&source, url, true, true, LIMITS);
        assert_eq!(take(key_of(&source, url, true)), None);
        // (Without waiting for it first.)
        submit(&source, url, true, false, LIMITS);
        assert_eq!(take(key_of(&source, url, true)), None);
        let next = script("g");
        submit(&next, url, true, true, LIMITS);
        assert!(take(key_of(&next, url, true)).is_some());
    }

    const LIMITS: Limits = Limits {
        max_stack: 10 << 20,
        memory_limit: 512 << 20,
    };

    fn script(tag: &str) -> String {
        let mut s = format!("var {tag} = [];\n");
        while s.len() < MIN_SOURCE {
            s.push_str(&format!(
                "{tag}.push(function () {{ return {}; }});\n",
                s.len()
            ));
        }
        s
    }

    fn key_of(source: &str, url: &str, strip: bool) -> u64 {
        key(url, source.len(), crate::fnsource::digest(source), strip)
    }

    /// A submitted script is compiled once and handed out once; small
    /// scripts and syntax errors leave nothing behind.
    #[test]
    fn compiled_scripts_are_taken_once() {
        let url = "https://precompile.test/a.js";
        let source = script("a");
        submit(&source, url, true, true, LIMITS);
        let k = key_of(&source, url, true);
        assert_ne!(k, key_of(&source, url, false));
        let bytes = take(k).expect("compiled");
        assert!(!bytes.is_empty());
        assert_eq!(take(k), None);

        let small = "var x = 1;";
        submit(small, url, true, true, LIMITS);
        assert_eq!(take(key_of(small, url, true)), None);

        let broken = format!("{} ){{", script("b"));
        submit(&broken, url, true, true, LIMITS);
        assert_eq!(take(key_of(&broken, url, true)), None);
    }
}
