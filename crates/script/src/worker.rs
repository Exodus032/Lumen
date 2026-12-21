//! Dedicated Web Workers: each worker is its own QuickJS runtime + context on
//! its own thread (PLAN.md §8.2). The page realm gets `Worker` from the
//! `worker` chunk (`lazy.js`): that chunk serializes a message into a compact
//! tagged-JSON wire form and hands it to the natives built here
//! ([`install_page`]); the worker thread deserializes it into its own realm
//! and dispatches `message`. Replies travel the other way.
//!
//! Wire format: arrays tagged by kind (`['a', …]` Array, `['o', …]` object,
//! `['m', …]` Map, `['s', …]` Set, `['b', base64]` ArrayBuffer, …); object
//! containers are indexed in pre-order so cycles and shared references
//! survive. `postMessage`'s transfer list is detached in the sender realm
//! after its bytes were copied (`ArrayBuffer::detach`).
//!
//! Workers respect the per-context heap limits ([`ScriptLimits`]); their
//! runtime is created lazily on their thread and dropped when the worker
//! exits (or with the document: [`crate::context::JsContext`] terminates
//! every worker it started). Worker messages are delivered by the page's
//! `run_pending` as tasks, and `next_wakeup` polls briefly while workers
//! exist (there is no wake channel from the worker thread to the tab
//! thread's command wait).
//!
//! Import maps and `SharedWorker`/`ServiceWorker` are not provided; nested
//! workers are not supported (`Worker` in a worker realm throws).

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError, channel};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use lumen_common::Url;
use lumen_common::net::{Destination, Request};
use rquickjs::allocator::RustAllocator;
use rquickjs::context::EvalOptions;
use rquickjs::function::IntoArgs;
use rquickjs::loader::{ImportAttributes, Loader, Resolver};
use rquickjs::module::Declared;
use rquickjs::{
    Array, ArrayBuffer, Context, Ctx, Exception, FromJs, Function, Module, Object, Persistent,
    Result, Runtime, Value,
};

use crate::ScriptLimits;
use crate::natives::{self, Nullable, chunk_source, minify, percent_decode, url_parts, url_set};
use crate::net::{self, ScriptRequest, ScriptResponse};
use crate::shared::{MAX_PARALLEL_FETCHES, NetDone, NetState, Timers};

/// The dedicated-worker global prelude (`worker.js`).
const WORKER_PRELUDE: &str = include_str!("worker.js");
static WORKER_PRELUDE_MIN: LazyLock<String> = LazyLock::new(|| minify(WORKER_PRELUDE));

/// A worker runs its own QuickJS context; like tab threads (`TAB_STACK_SIZE`),
/// reserve enough native stack for [`ScriptLimits::max_stack`] plus Rust
/// frames (Windows reserves, it does not commit).
pub(crate) const WORKER_STACK_SIZE: usize = 16 * 1024 * 1024;

// ---------------------------------------------------------------------------
// Page side: Worker objects owned by one document's context.
// ---------------------------------------------------------------------------

/// Commands sent to a worker thread.
pub(crate) enum ToWorker {
    Message(String),
    Terminate,
    /// A helper thread queued an event; the worker loop should drain it.
    Wake,
    /// A `SharedWorker` connection: the transferred worker-side port.
    Connect(u64),
    /// A service worker `fetch` event; the answer goes through `reply`.
    Fetch {
        id: u32,
        request: crate::sw::SwRequestDesc,
        reply: Sender<Option<crate::sw::SwReply>>,
    },
    /// A page message for a service worker (`event.source` is the client).
    ClientMessage {
        client: u32,
        wire: String,
    },
    /// An `AudioWorkletGlobalScope` command (`worklet.rs`).
    Worklet(crate::worklet::WorkletCommand),
}

/// Events sent from a worker thread to its document.
pub(crate) enum FromWorker {
    /// A `postMessage` payload (wire format).
    Message(String),
    /// An uncaught error (`ErrorEvent`).
    Error {
        message: String,
        filename: String,
        line: u32,
        col: u32,
        /// The thrown value, serialized (`ErrorEvent.error`).
        wire: Option<String>,
    },
    /// `console.*` output; level as in [`console_level`].
    Console(u8, String),
    /// The worker ended (script failure, `close()`, terminate or panic).
    Closed,
    /// A service worker finished installing and activating.
    SwActivated,
    /// A service worker's `install`/`activate` failed.
    SwFailed(String),
    /// A service worker stopped after being idle; the registration stays.
    Idle,
    /// An `AudioWorkletGlobalScope` event (`worklet.rs`).
    Worklet(crate::worklet::WorkletEvent),
}

pub(crate) struct PageWorker {
    pub(crate) tx: Sender<ToWorker>,
    rx: Receiver<FromWorker>,
    pub(crate) terminate: Arc<AtomicBool>,
    /// JS heap bytes of the worker runtime (updated by its thread).
    heap: Arc<AtomicUsize>,
}

/// Workers of one document. Lives in [`crate::shared::Shared`].
#[derive(Default)]
pub(crate) struct PageWorkers {
    pub map: HashMap<u32, PageWorker>,
    next_id: u32,
}

impl PageWorkers {
    fn create(
        &mut self,
        options: WorkerOptions,
        services: lumen_common::EngineServices,
    ) -> std::result::Result<u32, String> {
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let id = self.next_id;
        let (tx, rx) = channel();
        let (worker_tx, worker_rx) = channel();
        let terminate = Arc::new(AtomicBool::new(false));
        let flag = terminate.clone();
        let wake_tx = tx.clone();
        let heap = Arc::new(AtomicUsize::new(0));
        let worker_heap = heap.clone();
        let spawned = std::thread::Builder::new()
            .name(format!("lumen-worker-{id}"))
            .stack_size(WORKER_STACK_SIZE)
            .spawn(move || {
                worker_main(options, services, worker_tx, rx, flag, wake_tx, worker_heap)
            });
        if let Err(e) = spawned {
            return Err(format!("cannot start the worker: {e}"));
        }
        self.map.insert(
            id,
            PageWorker {
                tx,
                rx: worker_rx,
                terminate,
                heap,
            },
        );
        Ok(id)
    }

    fn post(&self, id: u32, wire: String) {
        if let Some(w) = self.map.get(&id) {
            let _ = w.tx.send(ToWorker::Message(wire));
        }
    }

    fn terminate(&mut self, id: u32) {
        if let Some(w) = self.map.remove(&id) {
            w.terminate.store(true, Ordering::Relaxed);
            let _ = w.tx.send(ToWorker::Terminate);
        }
    }

    /// JS heap of all workers of this document, in bytes.
    pub fn heap_bytes(&self) -> usize {
        self.map
            .values()
            .map(|w| w.heap.load(Ordering::Relaxed))
            .sum()
    }

    /// The next event of any worker; `Closed` removes the worker.
    pub fn next_event(&mut self) -> Option<(u32, FromWorker)> {
        let mut found = None;
        for (&id, w) in self.map.iter() {
            match w.rx.try_recv() {
                Ok(event) => {
                    found = Some((id, event));
                    break;
                }
                Err(TryRecvError::Disconnected) => {
                    found = Some((id, FromWorker::Closed));
                    break;
                }
                Err(TryRecvError::Empty) => {}
            }
        }
        if let Some((id, FromWorker::Closed)) = &found {
            self.map.remove(id);
        }
        found
    }
}

impl Drop for PageWorkers {
    fn drop(&mut self) {
        for (_, w) in self.map.drain() {
            w.terminate.store(true, Ordering::Relaxed);
            let _ = w.tx.send(ToWorker::Terminate);
        }
    }
}

/// Process-wide `SharedWorker` registry: one runtime per
/// (origin, script URL, name), shared by every connecting document.
#[derive(Default)]
pub(crate) struct SharedWorkers {
    map: HashMap<(String, String, String), SharedWorkerEntry>,
}

struct SharedWorkerEntry {
    tx: Sender<ToWorker>,
    terminate: Arc<AtomicBool>,
    _rx: Receiver<FromWorker>,
}

impl std::fmt::Debug for SharedWorkers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SharedWorkers { .. }")
    }
}

impl SharedWorkers {
    /// Connect to the shared worker at `key`, spawning its runtime on first
    /// use; `worker_port` is the worker-side port endpoint (moved here).
    pub(crate) fn connect(
        &mut self,
        key: (String, String, String),
        options: WorkerOptions,
        services: lumen_common::EngineServices,
        worker_port: u64,
    ) -> std::result::Result<(), String> {
        if !self.map.contains_key(&key) {
            let (tx, rx) = channel();
            let (worker_tx, worker_rx) = channel();
            let terminate = Arc::new(AtomicBool::new(false));
            let flag = terminate.clone();
            let wake_tx = tx.clone();
            // Shared runtimes are process-wide: not counted in a document's
            // heap.
            let worker_heap = Arc::new(AtomicUsize::new(0));
            let spawned = std::thread::Builder::new()
                .name("lumen-shared-worker".into())
                .stack_size(WORKER_STACK_SIZE)
                .spawn(move || {
                    worker_main(options, services, worker_tx, rx, flag, wake_tx, worker_heap)
                });
            if let Err(e) = spawned {
                return Err(format!("cannot start the shared worker: {e}"));
            }
            self.map.insert(
                key.clone(),
                SharedWorkerEntry {
                    tx,
                    terminate,
                    _rx: worker_rx,
                },
            );
        }
        let entry = self.map.get(&key).expect("inserted above");
        let _ = entry.tx.send(ToWorker::Connect(worker_port));
        Ok(())
    }
}

impl Drop for SharedWorkers {
    fn drop(&mut self) {
        for (_, e) in self.map.drain() {
            e.terminate.store(true, Ordering::Relaxed);
            let _ = e.tx.send(ToWorker::Terminate);
        }
    }
}

/// The page-side worker natives (`N.worker()` in the `worker` chunk).
pub(crate) fn install_page<'js>(
    ctx: &Ctx<'js>,
    s: &Rc<crate::shared::Shared>,
) -> Result<Object<'js>> {
    let n = Object::new(ctx.clone())?;
    {
        let sh = s.clone();
        n.set(
            "create",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, input: String, module: bool, name: String| -> Result<u32> {
                    let Some(url) = sh.with_doc(|d| d.resolve_url(&input)) else {
                        return Err(Exception::throw_dom(
                            &ctx,
                            "SyntaxError",
                            &format!("Failed to construct 'Worker': The URL '{input}' is invalid."),
                        ));
                    };
                    let top_level = sh.with_doc(|d| Some(d.url.clone()));
                    // Worker scripts are same-origin (or `data:`); anything
                    // else throws at construction, as in Chrome (LinkedIn
                    // probes `chrome://juggler/content` this way).
                    if let Some(doc_url) = &top_level
                        && url.scheme() != "data"
                    {
                        let doc_origin = doc_url.origin();
                        if doc_origin.is_tuple() && url.origin() != doc_origin {
                            return Err(Exception::throw_dom(
                                &ctx,
                                "SecurityError",
                                &format!(
                                    "Failed to construct 'Worker': Script at '{url}' cannot be accessed from origin '{}'.",
                                    doc_origin.ascii_serialization()
                                ),
                            ));
                        }
                    }
                    let options = WorkerOptions {
                        source: preload_blob(&sh.services, &url),
                        url,
                        module,
                        name,
                        top_level,
                        limits: sh.limits,
                        waker: sh.waker.borrow().clone(),
                        hub: sh.hub.clone(),
                        storage: sh.storage().clone(),
                        shared: false,
                        sw: None,
                    };
                    match sh.workers.borrow_mut().create(options, sh.services.clone()) {
                        Ok(id) => Ok(id),
                        Err(e) => Err(Exception::throw_dom(&ctx, "NetworkError", &e)),
                    }
                },
            )?,
        )?;
    }
    {
        let sh = s.clone();
        n.set(
            "post",
            Function::new(ctx.clone(), move |id: u32, wire: String| {
                sh.workers.borrow().post(id, wire);
            })?,
        )?;
    }
    {
        let sh = s.clone();
        n.set(
            "terminate",
            Function::new(ctx.clone(), move |id: u32| {
                sh.workers.borrow_mut().terminate(id);
            })?,
        )?;
    }
    n.set(
        "detach",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, value: Value<'js>| -> Result<()> {
                let mut buffer = ArrayBuffer::from_value(value).ok_or_else(|| {
                    Exception::throw_dom(
                        &ctx,
                        "DataCloneError",
                        "The provided value is not transferable.",
                    )
                })?;
                buffer.detach();
                Ok(())
            },
        )?,
    )?;
    {
        let sh = s.clone();
        n.set(
            "sharedWorkerConnect",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, input: String, module: bool, name: String| -> Result<u64> {
                    let Some(url) = sh.with_doc(|d| d.resolve_url(&input)) else {
                        return Err(Exception::throw_dom(
                            &ctx,
                            "SyntaxError",
                            &format!(
                                "Failed to construct 'SharedWorker': The URL '{input}' is invalid."
                            ),
                        ));
                    };
                    let top_level = sh.with_doc(|d| Some(d.url.clone()));
                    let origin = url.origin().ascii_serialization();
                    let key = (origin, url.as_str().to_owned(), name.clone());
                    let realm = sh.hub_realm();
                    let (page_port, worker_port) = sh.hub.pair(realm);
                    if !sh.hub.move_port(realm, worker_port) {
                        return Err(Exception::throw_dom(
                            &ctx,
                            "NetworkError",
                            "cannot transfer the shared worker port",
                        ));
                    }
                    let options = WorkerOptions {
                        source: preload_blob(&sh.services, &url),
                        url,
                        module,
                        name,
                        top_level,
                        limits: sh.limits,
                        waker: None,
                        hub: sh.hub.clone(),
                        storage: sh.storage().clone(),
                        shared: true,
                        sw: None,
                    };
                    match sh
                        .shared_workers
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .connect(key, options, sh.services.clone(), worker_port)
                    {
                        Ok(()) => Ok(page_port),
                        Err(e) => Err(Exception::throw_dom(&ctx, "NetworkError", &e)),
                    }
                },
            )?,
        )?;
    }
    let realm = {
        let sh = s.clone();
        Rc::new(move || sh.hub_realm()) as Rc<dyn Fn() -> u64>
    };
    let origin = {
        let sh = s.clone();
        Rc::new(move || sh.doc_url().origin().ascii_serialization()) as Rc<dyn Fn() -> String>
    };
    install_messaging(ctx, &n, s.hub.clone(), realm, origin)?;
    Ok(n)
}

// ---------------------------------------------------------------------------
// Worker thread.
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub(crate) struct WorkerOptions {
    pub(crate) url: Url,
    pub(crate) module: bool,
    pub(crate) name: String,
    pub(crate) top_level: Option<Url>,
    pub(crate) limits: ScriptLimits,
    /// Wakes the tab thread (or, for a nested worker, the parent worker
    /// thread) when this worker queues an event.
    pub(crate) waker: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Process-wide cross-realm port/broadcast hub.
    pub(crate) hub: Arc<crate::hub::Hub>,
    /// The profile's site storage (IndexedDB files).
    pub(crate) storage: Arc<crate::storage::SiteStorage>,
    /// This is a `SharedWorker` runtime (no `message` event; `connect`).
    pub(crate) shared: bool,
    /// This is a service worker runtime (`swglobal` prelude, lifecycle).
    pub(crate) sw: Option<crate::sw::SwInit>,
    /// The script of a `blob:` URL, read at construction (see
    /// [`preload_blob`]).
    pub(crate) source: Option<String>,
}

/// A `blob:` worker script is read when the worker is constructed: pages
/// revoke the URL right after `new Worker(url)` (Adobe, Dropbox), and the
/// worker thread would fetch it too late.
pub(crate) fn preload_blob(services: &lumen_common::EngineServices, url: &Url) -> Option<String> {
    if url.scheme() != "blob" {
        return None;
    }
    let response = services
        .fetcher
        .fetch(&Request::get(url.clone(), Destination::Script))
        .ok()?;
    Some(String::from_utf8_lossy(strip_bom(&response.body)).into_owned())
}

pub(crate) struct WorkerShared {
    pub(crate) url: Url,
    module: bool,
    name: String,
    user_agent: String,
    top_level: Option<Url>,
    services: lumen_common::EngineServices,
    limits: ScriptLimits,
    tx: Sender<FromWorker>,
    waker: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Wakes this worker's own loop (helper threads).
    local_wake: Arc<dyn Fn() + Send + Sync>,
    terminate: Arc<AtomicBool>,
    timers: RefCell<Timers>,
    net: RefCell<NetState>,
    bodies: RefCell<HashMap<u32, Vec<u8>>>,
    next_body: Cell<u32>,
    /// Canvas surfaces this realm's script created (`OffscreenCanvas`,
    /// `ImageBitmap`); released when the worker stops. Transferred element
    /// placeholders belong to the page and are not in here.
    canvas_handles: Rc<RefCell<HashSet<u32>>>,
    deadline: Rc<Cell<Option<Instant>>>,
    interrupted: Rc<Cell<bool>>,
    time_origin: Instant,
    close_requested: Cell<bool>,
    rejections: Rc<RefCell<crate::shared::Rejections>>,
    /// Workers started by this worker (`new Worker` inside a worker).
    children: RefCell<PageWorkers>,
    shared: bool,
    /// Cross-realm port/broadcast routing.
    pub hub: Arc<crate::hub::Hub>,
    storage: Arc<crate::storage::SiteStorage>,
    hub_realm: Cell<Option<u64>>,
    hub_rx: RefCell<Option<Receiver<crate::hub::HubEvent>>>,
    /// Service worker runtime state (`None` for ordinary workers).
    pub(crate) sw: Option<crate::sw::SwWorker>,
    /// Audio worklet scope state (`None` for ordinary workers).
    pub(crate) worklet: Option<crate::worklet::WorkletState>,
}

impl WorkerShared {
    pub(crate) fn send(&self, event: FromWorker) {
        let _ = self.tx.send(event);
        if let Some(wake) = &self.waker {
            wake();
        }
    }

    fn console(&self, level: u8, text: String) {
        self.send(FromWorker::Console(level, text));
    }

    fn error(&self, message: String, filename: String, line: u32, col: u32, wire: Option<String>) {
        self.send(FromWorker::Error {
            message,
            filename,
            line,
            col,
            wire,
        });
    }

    /// This worker realm's hub id, registering it on first use.
    fn hub_realm(&self) -> u64 {
        if let Some(id) = self.hub_realm.get() {
            return id;
        }
        let (id, rx) = self.hub.register(Some(self.local_wake.clone()));
        self.hub_realm.set(Some(id));
        *self.hub_rx.borrow_mut() = Some(rx);
        id
    }

    fn next_hub_event(&self) -> Option<crate::hub::HubEvent> {
        let rx = self.hub_rx.borrow_mut();
        rx.as_ref()?.try_recv().ok()
    }

    fn store_body(&self, body: Vec<u8>) -> u32 {
        let id = self.next_body.get();
        self.next_body.set(id.wrapping_add(1).max(1));
        self.bodies.borrow_mut().insert(id, body);
        id
    }
}

pub(crate) fn worker_main(
    options: WorkerOptions,
    services: lumen_common::EngineServices,
    tx: Sender<FromWorker>,
    rx: Receiver<ToWorker>,
    terminate: Arc<AtomicBool>,
    wake_tx: Sender<ToWorker>,
    heap: Arc<AtomicUsize>,
) {
    worker_main_with(options, services, tx, rx, terminate, wake_tx, heap, None);
}

/// [`worker_main`]; `worklet` makes the realm an `AudioWorkletGlobalScope`
/// (no script of its own: modules arrive through `addModule`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn worker_main_with(
    mut options: WorkerOptions,
    services: lumen_common::EngineServices,
    tx: Sender<FromWorker>,
    rx: Receiver<ToWorker>,
    terminate: Arc<AtomicBool>,
    wake_tx: Sender<ToWorker>,
    heap: Arc<AtomicUsize>,
    worklet: Option<crate::worklet::WorkletInit>,
) {
    let local_wake: Arc<dyn Fn() + Send + Sync> = {
        let tx = wake_tx;
        Arc::new(move || {
            let _ = tx.send(ToWorker::Wake);
        })
    };
    let shared = Rc::new(WorkerShared {
        user_agent: lumen_common::net::user_agent_for(&options.url).to_owned(),
        url: options.url.clone(),
        module: options.module,
        name: options.name.clone(),
        top_level: options.top_level.clone(),
        services,
        limits: options.limits,
        tx,
        waker: options.waker.clone(),
        local_wake: local_wake.clone(),
        terminate: terminate.clone(),
        timers: RefCell::new(Timers::default()),
        net: RefCell::new(NetState::new()),
        bodies: RefCell::new(HashMap::new()),
        next_body: Cell::new(1),
        canvas_handles: Rc::new(RefCell::new(HashSet::new())),
        deadline: Rc::new(Cell::new(None)),
        interrupted: Rc::new(Cell::new(false)),
        time_origin: Instant::now(),
        close_requested: Cell::new(false),
        rejections: Rc::new(RefCell::new(Vec::new())),
        children: RefCell::new(PageWorkers::default()),
        shared: options.shared,
        hub: options.hub.clone(),
        storage: options.storage.clone(),
        hub_realm: Cell::new(None),
        hub_rx: RefCell::new(None),
        sw: options.sw.as_ref().map(|sw| crate::sw::SwWorker {
            manager: sw.manager.clone(),
            reg: sw.reg,
            origin: sw.origin.clone(),
            scope: sw.scope.as_str().to_owned(),
            script_url: options.url.as_str().to_owned(),
            resume: sw.resume,
            start: RefCell::new(Some(sw.start.clone())),
            pending: RefCell::new(HashMap::new()),
        }),
        worklet: worklet.map(crate::worklet::WorkletState::new),
    });

    // Fetch the worker script first: no runtime is needed to fail cleanly.
    let source = match &options.sw {
        _ if shared.worklet.is_some() => String::new(),
        Some(sw) => match crate::sw::fetch_script(&shared.services, &options.url) {
            Ok((source, headers)) => {
                if !crate::sw::scope_allowed(&headers, &sw.script_dir, &sw.scope) {
                    let message = format!(
                        "The scope '{}' is not allowed by the script's Service-Worker-Allowed header",
                        sw.scope.as_str()
                    );
                    if let Some(tx) = shared.sw.as_ref().and_then(|w| w.start.borrow_mut().take()) {
                        let _ = tx.send(Err(message.clone()));
                    }
                    shared.error(message, options.url.as_str().to_owned(), 0, 0, None);
                    shared.send(FromWorker::Closed);
                    return;
                }
                source
            }
            Err(e) => {
                let message = format!(
                    "Failed to load service worker script '{}': {e}",
                    options.url
                );
                if let Some(tx) = shared.sw.as_ref().and_then(|w| w.start.borrow_mut().take()) {
                    let _ = tx.send(Err(message.clone()));
                }
                shared.error(message, options.url.as_str().to_owned(), 0, 0, None);
                shared.send(FromWorker::Closed);
                return;
            }
        },
        None => match options
            .source
            .take()
            .map_or_else(|| fetch_script(&shared, &options.url), Ok)
        {
            Ok(source) => source,
            Err(e) => {
                shared.error(
                    format!("Failed to load worker script '{}': {e}", options.url),
                    options.url.as_str().to_owned(),
                    0,
                    0,
                    None,
                );
                shared.send(FromWorker::Closed);
                return;
            }
        },
    };

    let runtime =
        Runtime::new_with_alloc(RustAllocator).expect("cannot allocate a QuickJS runtime");
    runtime.set_memory_limit(shared.limits.memory_limit);
    runtime.set_gc_threshold(shared.limits.gc_threshold);
    runtime.set_max_stack_size(shared.limits.max_stack);
    {
        let deadline = shared.deadline.clone();
        let interrupted = shared.interrupted.clone();
        let terminate = terminate.clone();
        runtime.set_interrupt_handler(Some(Box::new(move || {
            if terminate.load(Ordering::Relaxed) {
                return true;
            }
            match deadline.get() {
                Some(d) if Instant::now() >= d => {
                    interrupted.set(true);
                    true
                }
                _ => false,
            }
        })));
    }
    {
        let rejections = shared.rejections.clone();
        runtime.set_host_promise_rejection_tracker(Some(Box::new(
            move |ctx, promise, reason, handled| {
                let mut list = rejections.borrow_mut();
                if handled {
                    list.retain(|(p, _)| {
                        p.clone().restore(&ctx).is_ok_and(|v: Value| v != promise)
                    });
                } else if list.len() < 64 {
                    list.push((
                        Persistent::save(&ctx, promise),
                        Persistent::save(&ctx, reason),
                    ));
                }
            },
        )));
    }
    runtime.set_loader(
        WorkerResolver {
            base: shared.url.clone(),
        },
        WorkerLoader {
            shared: shared.clone(),
        },
    );
    let context = Context::full(&runtime).expect("cannot allocate a QuickJS context");
    let internals = context.with(|ctx| {
        let built = (|| {
            let n = install_worker(&ctx, &shared)?;
            ctx.globals().set("__lumenWorker", n)?;
            let mut opts = EvalOptions::default();
            opts.filename = Some("lumen:worker".to_owned());
            let i: Object = ctx.eval_with_options(WORKER_PRELUDE_MIN.as_str(), opts)?;
            Ok::<_, rquickjs::Error>(Persistent::save(&ctx, i))
        })();
        match built {
            Ok(p) => Some(p),
            Err(e) => {
                let msg = match e {
                    rquickjs::Error::Exception => describe(&ctx.catch()),
                    other => other.to_string(),
                };
                shared.error(
                    format!("JavaScript unavailable: worker prelude failed: {msg}"),
                    String::new(),
                    0,
                    0,
                    None,
                );
                None
            }
        }
    });
    let Some(internals) = internals else {
        if let Some(tx) = shared.sw.as_ref().and_then(|w| w.start.borrow_mut().take()) {
            let _ = tx.send(Err("the service worker prelude failed".to_owned()));
        }
        shared.send(FromWorker::Closed);
        return;
    };
    let mut worker = WorkerThread {
        shared,
        rx,
        context,
        _runtime: runtime,
        internals: Some(internals),
        timeout_reported: Cell::new(false),
        heap,
    };
    let started = worker.shared.worklet.is_some() || worker.start(&source);
    if worker.shared.sw.is_some() {
        if started {
            worker.start_service_worker();
        } else {
            if let Some(tx) = worker
                .shared
                .sw
                .as_ref()
                .and_then(|w| w.start.borrow_mut().take())
            {
                let _ = tx.send(Err(
                    "the service worker script failed to evaluate".to_owned()
                ));
            }
            worker.finish();
            return;
        }
    }
    worker.run();
}

struct WorkerThread {
    shared: Rc<WorkerShared>,
    rx: Receiver<ToWorker>,
    // Field order matters: `internals` is released in `Drop`, then the
    // context before the runtime it belongs to.
    context: Context,
    _runtime: Runtime,
    internals: Option<Persistent<Object<'static>>>,
    timeout_reported: Cell<bool>,
    heap: Arc<AtomicUsize>,
}

impl WorkerThread {
    /// Run the worker's script (classic or module) as the first task.
    /// Returns `false` when the script could not be evaluated.
    fn start(&mut self, source: &str) -> bool {
        let module = self.shared.module;
        let url = self.shared.url.as_str().to_owned();
        self.entry(|ctx, i| {
            let result = if module {
                run_module(ctx, i, source, &url)
            } else {
                let mut opts = EvalOptions::default();
                opts.strict = false;
                opts.filename = Some(url.clone());
                ctx.eval_with_options::<Value, _>(source, opts).map(drop)
            };
            if let Err(e) = result {
                self.report_error(ctx, i, e);
                false
            } else {
                true
            }
        })
        .unwrap_or(false)
    }

    /// Dispatch the service worker `install` event (or signal a resumed
    /// script) through the `swglobal` prelude.
    fn start_service_worker(&self) {
        let resume = self.shared.sw.as_ref().is_some_and(|sw| sw.resume);
        self.entry(|ctx, i| {
            if let Err(e) = i
                .get::<_, Function>("startServiceWorker")
                .and_then(|f| f.call::<_, ()>((resume,)))
            {
                self.report_error(ctx, i, e);
            }
        });
    }

    fn stop_requested(&self) -> bool {
        self.shared.terminate.load(Ordering::Relaxed) || self.shared.close_requested.get()
    }

    fn run(&mut self) {
        loop {
            if self.stop_requested() {
                self.finish();
                return;
            }
            let wait = self.wait_duration();
            // A service worker without events stops after an idle period.
            // A pending timer is not idleness: the receive timeout is the
            // timer's due time and must fall through to `run_timers`.
            let idle = wait.is_none() && self.shared.sw.is_some();
            let wait = match wait {
                None if idle => Some(crate::sw::IDLE),
                other => other,
            };
            let received = match wait {
                None => self.rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
                Some(d) => self.rx.recv_timeout(d),
            };
            let mut message = None;
            match received {
                Ok(ToWorker::Message(wire)) => message = Some(wire),
                Ok(ToWorker::Wake) => {}
                Ok(ToWorker::Fetch { id, request, reply }) => {
                    if let Some(sw) = &self.shared.sw {
                        sw.pending.borrow_mut().insert(id, reply);
                    }
                    self.entry(|ctx, i| {
                        let built = (|| {
                            let desc = Object::new(ctx.clone())?;
                            desc.set("url", request.url.clone())?;
                            desc.set("method", request.method.clone())?;
                            desc.set("headers", request.headers.clone())?;
                            if let Some(body) = &request.body {
                                desc.set("body", ArrayBuffer::new(ctx.clone(), body.clone())?)?;
                            }
                            desc.set("destination", request.destination.clone())?;
                            desc.set("clientUrl", request.client_url.clone())?;
                            Ok(desc)
                        })();
                        let result = built.and_then(|desc| {
                            i.get::<_, Function>("fetchEvent")
                                .and_then(|f| f.call::<_, ()>((id, desc)))
                        });
                        if let Err(e) = result {
                            if let Some(sw) = &self.shared.sw
                                && let Some(reply) = sw.pending.borrow_mut().remove(&id)
                            {
                                let _ = reply.send(None);
                            }
                            self.report_error(ctx, i, e);
                        }
                    });
                }
                Ok(ToWorker::ClientMessage { client, wire }) => {
                    self.entry(|ctx, i| {
                        if let Err(e) = i
                            .get::<_, Function>("clientMessage")
                            .and_then(|f| f.call::<_, ()>((client, wire)))
                        {
                            self.report_error(ctx, i, e);
                        }
                    });
                }
                Ok(ToWorker::Worklet(command)) => {
                    self.entry(|ctx, i| {
                        if let Err(e) = crate::worklet::command(ctx, i, &self.shared, command) {
                            self.report_error(ctx, i, e);
                        }
                    });
                }
                Ok(ToWorker::Connect(port)) => {
                    self.entry(|ctx, i| {
                        if let Err(e) = i
                            .get::<_, Function>("connect")
                            .and_then(|f| f.call::<_, ()>((port,)))
                        {
                            self.report_error(ctx, i, e);
                        }
                    });
                }
                Ok(ToWorker::Terminate) | Err(RecvTimeoutError::Disconnected) => {
                    self.finish();
                    return;
                }
                Err(RecvTimeoutError::Timeout) => {
                    if idle {
                        self.shared.send(FromWorker::Idle);
                        self.finish();
                        return;
                    }
                }
            }
            if let Some(wire) = message {
                self.entry(|ctx, i| {
                    if let Err(e) = i
                        .get::<_, Function>("message")
                        .and_then(|f| f.call::<_, ()>((wire,)))
                    {
                        self.report_error(ctx, i, e);
                    }
                });
            }
            if self.shared.net.borrow().in_flight() {
                self.entry(|ctx, i| self.deliver_network(ctx, i));
            }
            let now = Instant::now();
            if self
                .shared
                .timers
                .borrow()
                .next_due(true)
                .is_some_and(|due| due <= now)
            {
                self.entry(|ctx, i| self.run_timers(ctx, i, now));
            }
            self.entry_deliver_hub();
            self.entry_deliver_children();
            if crate::worklet::collect(&self.shared) {
                self.entry(|ctx, i| crate::worklet::render(ctx, i, &self.shared));
            }
            if self.stop_requested() {
                self.finish();
                return;
            }
        }
    }

    /// Deliver cross-realm MessagePort/BroadcastChannel events.
    fn entry_deliver_hub(&self) {
        if self.shared.hub_realm.get().is_none() {
            return;
        }
        self.entry(|ctx, i| {
            while let Some(event) = self.shared.next_hub_event() {
                match event {
                    crate::hub::HubEvent::PortMessage { port, wire } => {
                        self.call::<_, ()>(ctx, i, "portMessage", (port, wire));
                    }
                    crate::hub::HubEvent::PortClosed { port } => {
                        self.call::<_, ()>(ctx, i, "portClosed", (port,));
                    }
                    crate::hub::HubEvent::Broadcast { sub, wire, origin } => {
                        self.call::<_, ()>(ctx, i, "broadcastMessage", (sub, wire, origin));
                    }
                    // Workers have no `localStorage` and never subscribe to
                    // permission changes or ask the platform.
                    crate::hub::HubEvent::Storage { .. }
                    | crate::hub::HubEvent::Permission { .. }
                    | crate::hub::HubEvent::NotificationEvent { .. }
                    | crate::hub::HubEvent::Platform { .. } => {}
                }
                self.drain(ctx, i);
            }
        });
    }

    /// Deliver nested workers' events (they wake this loop through
    /// `local_wake`).
    fn entry_deliver_children(&self) {
        if self.shared.children.borrow().map.is_empty() {
            return;
        }
        self.entry(|ctx, i| {
            loop {
                let Some((id, event)) = self.shared.children.borrow_mut().next_event() else {
                    break;
                };
                match event {
                    FromWorker::Message(wire) => {
                        self.call::<_, ()>(ctx, i, "workerMessage", (id, wire));
                    }
                    FromWorker::Error {
                        message,
                        filename,
                        line,
                        col,
                        wire,
                    } => {
                        self.call::<_, ()>(
                            ctx,
                            i,
                            "workerError",
                            (id, message, filename, line, col, wire),
                        );
                    }
                    FromWorker::Console(level, text) => self.shared.console(level, text),
                    FromWorker::Closed => {
                        self.call::<_, ()>(ctx, i, "workerClosed", (id,));
                    }
                    _ => {}
                }
                self.drain(ctx, i);
            }
        });
    }

    fn finish(&self) {
        self.shared.send(FromWorker::Closed);
    }

    /// Time until the next timer; `None` = wait for a message or a wake
    /// from a helper thread.
    fn wait_duration(&self) -> Option<Duration> {
        let now = Instant::now();
        let at = self.shared.timers.borrow().next_due(true)?;
        Some(at.saturating_duration_since(now))
    }
}

impl Drop for WorkerThread {
    fn drop(&mut self) {
        if let Some(id) = self.shared.hub_realm.take() {
            self.shared.hub.unregister(id);
        }
        // WebAssembly state holds strong JS references (imported functions,
        // externrefs, cached wrappers): break those cycles while the context
        // is alive, or QuickJS's GC object list is non-empty when the
        // runtime is freed (same release as the document context).
        if let Some(internals) = self.internals.as_ref() {
            self.context.with(|ctx| {
                if let Ok(i) = internals.clone().restore(&ctx)
                    && let Ok(release) = i.get::<_, Function>("__lumenWasmRelease")
                {
                    let _ = release.call::<_, ()>(());
                }
            });
        }
        self.shared.rejections.borrow_mut().clear();
        // Surfaces this realm created (`OffscreenCanvas`, `ImageBitmap`):
        // transferred element placeholders were disowned at transfer time.
        for handle in self.shared.canvas_handles.borrow_mut().drain() {
            self.shared.services.canvas.release(handle);
        }
        self.internals = None;
        self.heap.store(0, Ordering::Relaxed);
    }
}

impl WorkerThread {
    /// Run `f` as one entry with the interrupt deadline armed, then drain
    /// microtasks and report unhandled rejections.
    fn entry<R>(&self, f: impl for<'js> FnOnce(&Ctx<'js>, &Object<'js>) -> R) -> Option<R> {
        let internals = self.internals.as_ref()?;
        if self.stop_requested() {
            return None;
        }
        let s = &self.shared;
        s.deadline
            .set(Some(Instant::now() + s.limits.entry_timeout));
        s.interrupted.set(false);
        self.timeout_reported.set(false);
        let out = self.context.with(|ctx| {
            let i = internals.clone().restore(&ctx).ok()?;
            let r = f(&ctx, &i);
            self.settle(&ctx, &i);
            Some(r)
        });
        s.deadline.set(None);
        s.interrupted.set(false);
        self.heap.store(
            usize::try_from(self._runtime.memory_usage().malloc_size).unwrap_or(0)
                + self.shared.children.borrow().heap_bytes(),
            Ordering::Relaxed,
        );
        out
    }

    fn call<'js, A: IntoArgs<'js>, R: FromJs<'js>>(
        &self,
        ctx: &Ctx<'js>,
        i: &Object<'js>,
        name: &str,
        args: A,
    ) -> Option<R> {
        match i.get::<_, Function>(name).and_then(|f| f.call(args)) {
            Ok(v) => Some(v),
            Err(e) => {
                self.report_error(ctx, i, e);
                None
            }
        }
    }

    fn report_error<'js>(&self, ctx: &Ctx<'js>, i: &Object<'js>, e: rquickjs::Error) {
        match e {
            rquickjs::Error::Exception => {
                let v = ctx.catch();
                self.report_value(ctx, i, v);
            }
            other => self
                .shared
                .error(format!("Uncaught {other}"), String::new(), 0, 0, None),
        }
    }

    fn report_value<'js>(&self, ctx: &Ctx<'js>, i: &Object<'js>, v: Value<'js>) {
        let s = &self.shared;
        if s.interrupted.get() {
            if !self.timeout_reported.replace(true) {
                let secs = s.limits.entry_timeout.as_secs_f64();
                s.error(
                    format!("Script ran longer than {secs} s and was aborted"),
                    s.url.as_str().to_owned(),
                    0,
                    0,
                    None,
                );
            }
            return;
        }
        if self
            .call::<_, ()>(ctx, i, "reportValue", (v.clone(),))
            .is_none()
        {
            let _ = ctx.catch();
            s.error(
                format!("Uncaught {}", describe(&v)),
                String::new(),
                0,
                0,
                None,
            );
        }
    }

    fn drain<'js>(&self, ctx: &Ctx<'js>, i: &Object<'js>) {
        loop {
            match ctx.drain_jobs() {
                Ok(()) => break,
                Err(job) => match job.into_value(ctx) {
                    Ok(v) => self.report_value(ctx, i, v),
                    Err(_) => {
                        let _ = ctx.catch();
                    }
                },
            }
        }
    }

    fn settle<'js>(&self, ctx: &Ctx<'js>, i: &Object<'js>) {
        let s = &self.shared;
        self.drain(ctx, i);
        if s.interrupted.get() {
            s.interrupted.set(false);
            s.deadline
                .set(Some(Instant::now() + s.limits.entry_timeout));
        }
        for _ in 0..8 {
            let list = std::mem::take(&mut *s.rejections.borrow_mut());
            if list.is_empty() {
                break;
            }
            for (p, r) in list {
                if let (Ok(p), Ok(r)) = (p.restore(ctx), r.restore(ctx)) {
                    self.call::<_, ()>(ctx, i, "reportRejection", (p, r));
                }
            }
            self.drain(ctx, i);
        }
    }

    /// Deliver finished network requests (worker-internal fetches).
    fn deliver_network<'js>(&self, ctx: &Ctx<'js>, i: &Object<'js>) {
        let s = &self.shared;
        loop {
            let Ok(done) = s.net.borrow().rx.try_recv() else {
                break;
            };
            let mut start = Vec::new();
            {
                let mut net = s.net.borrow_mut();
                net.outstanding = net.outstanding.saturating_sub(1);
                if done.from_thread {
                    net.threads = net.threads.saturating_sub(1);
                    while net.threads < MAX_PARALLEL_FETCHES
                        && let Some(job) = net.queue.pop_front()
                    {
                        net.threads += 1;
                        start.push(job);
                    }
                }
            }
            for (id, plan) in start {
                spawn_fetch(s, id, plan);
            }
            if done.finished {
                continue;
            }
            if s.net.borrow_mut().cancelled.remove(&done.id) {
                continue;
            }
            if let Err(e) = &done.result {
                s.console(4, e.clone());
            }
            match net_result(ctx, s, done.result) {
                Ok(obj) => {
                    self.call::<_, ()>(ctx, i, "netDone", (done.id, obj));
                }
                Err(e) => self.report_error(ctx, i, e),
            }
            self.drain(ctx, i);
            if s.interrupted.get() {
                break;
            }
        }
    }

    fn run_timers<'js>(&self, ctx: &Ctx<'js>, i: &Object<'js>, now: Instant) {
        let s = &self.shared;
        let limit = s.timers.borrow().seq();
        loop {
            if s.interrupted.get() {
                break;
            }
            let Some(timer) = s.timers.borrow_mut().pop_due(now, limit, true) else {
                break;
            };
            {
                let mut t = s.timers.borrow_mut();
                t.current_nesting = timer.nesting;
                t.running = Some((timer.id, false));
            }
            self.call::<_, ()>(ctx, i, "runTimer", (timer.id,));
            let cleared = {
                let mut t = s.timers.borrow_mut();
                t.current_nesting = 0;
                t.running.take().is_some_and(|(_, cleared)| cleared)
            };
            if timer.interval.is_some() && !cleared {
                s.timers.borrow_mut().rearm(now, timer);
            }
            self.drain(ctx, i);
        }
    }
}

/// Evaluate a worker module script and watch its evaluation promise.
fn run_module<'js>(
    ctx: &Ctx<'js>,
    i: &Object<'js>,
    source: &str,
    url: &str,
) -> rquickjs::Result<()> {
    let m = Module::declare(ctx.clone(), url.to_owned(), source)?;
    let meta = m.meta()?;
    meta.set("url", url)?;
    let base = url.to_owned();
    meta.set(
        "resolve",
        Function::new(ctx.clone(), move |spec: String| -> String {
            Url::parse(&base)
                .ok()
                .and_then(|b| b.join(&spec).ok())
                .map_or(spec.clone(), |u| u.as_str().to_owned())
        })?,
    )?;
    let (_, promise) = m.eval()?;
    i.get::<_, Function>("watch")?.call::<_, ()>((promise,))
}

fn describe(v: &Value<'_>) -> String {
    if let Some(e) = v.as_exception() {
        return e.message().unwrap_or_else(|| "error".to_owned());
    }
    rquickjs::Coerced::<String>::from_js(v.ctx(), v.clone())
        .map_or_else(|_| "exception".to_owned(), |c| c.0)
}

// ---------------------------------------------------------------------------
// Worker-side natives (`W`).
// ---------------------------------------------------------------------------

fn latin1(s: &str) -> Vec<u8> {
    s.chars().map(|c| c as u32 as u8).collect()
}

fn latin1_string(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| b as char).collect()
}

fn strip_bom(body: &[u8]) -> &[u8] {
    body.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(body)
}

/// `data:` URL text (blob URLs are `data:` URLs in this engine: see
/// `URL.createObjectURL` in the `url` chunk).
fn data_url_text(url: &Url) -> Option<String> {
    let rest = url.as_str().strip_prefix("data:")?;
    let (meta, data) = rest.split_once(',')?;
    let bytes = if meta.rsplit(';').next() == Some("base64") {
        crate::base64::decode(data)?
    } else {
        percent_decode(data).into_bytes()
    };
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// Fetch a worker/importScripts/module source synchronously on the worker
/// thread.
pub(crate) fn fetch_script(
    shared: &WorkerShared,
    url: &Url,
) -> std::result::Result<String, String> {
    if url.scheme() == "data" {
        return data_url_text(url).ok_or_else(|| "invalid data: URL".to_owned());
    }
    let mut request = Request::get(url.clone(), Destination::Script);
    request.referrer = shared.top_level.clone();
    request.top_level = shared.top_level.clone();
    let fetcher = shared.services.fetcher.clone();
    let response = fetcher.fetch(&request).map_err(|e| e.to_string())?;
    if !response.is_success() {
        return Err(format!("HTTP status {}", response.status));
    }
    Ok(String::from_utf8_lossy(strip_bom(&response.body)).into_owned())
}

/// The result object for `I.netDone` / `W.netSync`.
fn net_result<'js>(
    ctx: &Ctx<'js>,
    s: &WorkerShared,
    result: std::result::Result<ScriptResponse, String>,
) -> Result<Object<'js>> {
    let o = Object::new(ctx.clone())?;
    match result {
        Err(e) => o.set("error", e)?,
        Ok(r) => {
            o.set("status", r.status)?;
            o.set("statusText", net::status_text(r.status))?;
            o.set("url", r.url.as_str())?;
            let flat: Vec<String> = r.headers.into_iter().flat_map(|(k, v)| [k, v]).collect();
            o.set("headers", flat)?;
            o.set("type", r.kind.as_str())?;
            o.set("redirected", r.redirected)?;
            let body = if r.kind == net::RespType::Opaque {
                None
            } else {
                Some(s.store_body(r.body))
            };
            o.set("body", body)?;
        }
    }
    Ok(o)
}

fn net_start(s: &Rc<WorkerShared>, req: ScriptRequest) -> u32 {
    let base = s.url.clone();
    let mut net = s.net.borrow_mut();
    let id = net.next_id;
    net.next_id = net.next_id.wrapping_add(1).max(1);
    net.outstanding += 1;
    match net::plan(&base, &base, req) {
        Err(e) => {
            let _ = net.tx.send(NetDone {
                id,
                result: Err(e),
                from_thread: false,
                finished: false,
            });
        }
        Ok(plan) => {
            if net.threads < MAX_PARALLEL_FETCHES {
                net.threads += 1;
                drop(net);
                spawn_fetch(s, id, plan);
            } else {
                net.queue.push_back((id, plan));
            }
        }
    }
    id
}

fn spawn_fetch(s: &Rc<WorkerShared>, id: u32, plan: net::Plan) {
    let fetcher = s.services.fetcher.clone();
    let tx = s.net.borrow().tx.clone();
    let fallback = tx.clone();
    let wake = s.local_wake.clone();
    let spawned = std::thread::Builder::new()
        .name("lumen-worker-fetch".into())
        .spawn(move || {
            let result = net::execute(&*fetcher, &plan);
            let _ = tx.send(NetDone {
                id,
                result,
                from_thread: true,
                finished: false,
            });
            wake();
        });
    if let Err(e) = spawned {
        let _ = fallback.send(NetDone {
            id,
            result: Err(format!("cannot start request: {e}")),
            from_thread: true,
            finished: false,
        });
        (s.local_wake)();
    }
}

/// Build the worker-native object `W`.
fn install_worker<'js>(ctx: &Ctx<'js>, s: &Rc<WorkerShared>) -> Result<Object<'js>> {
    let n = Object::new(ctx.clone())?;
    macro_rules! def {
        ($name:literal, |$sh:ident $(, $arg:ident : $ty:ty)*| -> $ret:ty $body:block) => {{
            let $sh = s.clone();
            n.set($name, Function::new(ctx.clone(), move |$($arg: $ty),*| -> $ret { $body })?)?;
        }};
        ($name:literal, |$sh:ident $(, $arg:ident : $ty:ty)*| $body:expr) => {{
            let $sh = s.clone();
            n.set($name, Function::new(ctx.clone(), move |$($arg: $ty),*| $body)?)?;
        }};
    }
    def!("postMessage", |sh, wire: String| {
        sh.send(FromWorker::Message(wire));
    });
    if s.worklet.is_some() {
        crate::worklet::install(ctx, &n, s)?;
    }
    def!("close", |sh| {
        sh.close_requested.set(true);
    });
    def!("console", |sh, level: u8, text: String| {
        sh.console(level, text);
    });
    def!("error", |sh,
                   message: String,
                   filename: String,
                   line: u32,
                   col: u32,
                   wire: Option<String>| {
        sh.error(message, filename, line, col, wire);
    });
    // WebAssembly in the worker realm: same wasmi natives as the document,
    // sharing only this worker's entry deadline.
    {
        let sh = s.clone();
        n.set(
            "wasm",
            Function::new(ctx.clone(), move |ctx: Ctx<'js>| -> Result<Object<'js>> {
                crate::wasm::install_with_deadline(&ctx, sh.deadline.clone())
            })?,
        )?;
    }
    // Canvas 2D for `OffscreenCanvas`/`ImageBitmap` (the `canvas` chunk):
    // surfaces are the process-wide canvas store, so a canvas transferred
    // from the page keeps painting into the element's placeholder bitmap;
    // every draw wakes the page to repaint.
    {
        let sh = s.clone();
        n.set(
            "canvas",
            Function::new(ctx.clone(), move |ctx: Ctx<'js>| -> Result<Object<'js>> {
                let page = sh.waker.clone();
                let local = sh.local_wake.clone();
                crate::canvas::install_worker(
                    &ctx,
                    &sh.services,
                    sh.canvas_handles.clone(),
                    Arc::new(move || match &page {
                        Some(wake) => wake(),
                        None => local(),
                    }),
                )
            })?,
        )?;
    }
    def!("setTimer", |sh, delay: f64, repeat: bool| -> u32 {
        sh.timers.borrow_mut().add(Instant::now(), delay, repeat)
    });
    def!("clearTimer", |sh, id: u32| {
        sh.timers.borrow_mut().clear(id);
    });
    def!("now", |sh| sh.time_origin.elapsed().as_secs_f64() * 1000.0);
    def!("random", |sh,
                    ctx: Ctx<'js>,
                    len: u32|
     -> Result<ArrayBuffer<'js>> {
        let _ = &sh;
        ArrayBuffer::new(ctx, natives::random_bytes(len.min(65536) as usize))
    });
    def!("btoa", |sh,
                  ctx: Ctx<'js>,
                  input: String|
     -> Result<String> {
        let _ = &sh;
        if input.chars().any(|c| c as u32 > 0xFF) {
            return Err(Exception::throw_dom(
                &ctx,
                "InvalidCharacterError",
                "The string to be encoded contains characters outside of the Latin1 range.",
            ));
        }
        Ok(crate::base64::encode(&latin1(&input)))
    });
    def!("atob", |sh,
                  ctx: Ctx<'js>,
                  input: String|
     -> Result<String> {
        let _ = &sh;
        crate::base64::decode(&input)
            .map(|b| latin1_string(&b))
            .ok_or_else(|| {
                Exception::throw_dom(
                    &ctx,
                    "InvalidCharacterError",
                    "The string to be decoded is not correctly encoded.",
                )
            })
    });
    def!("utf8Encode", |sh,
                        ctx: Ctx<'js>,
                        text: String|
     -> Result<ArrayBuffer<'js>> {
        let _ = &sh;
        ArrayBuffer::new(ctx, text.into_bytes())
    });
    def!("utf8Decode", |sh,
                        bytes: String,
                        fatal: bool,
                        keep_bom: bool|
     -> Nullable<String> {
        let _ = &sh;
        let raw = latin1(&bytes);
        let raw = if !keep_bom && raw.starts_with(&[0xEF, 0xBB, 0xBF]) {
            &raw[3..]
        } else {
            &raw[..]
        };
        Nullable(match std::str::from_utf8(raw) {
            Ok(s) => Some(s.to_owned()),
            Err(_) if fatal => None,
            Err(_) => Some(String::from_utf8_lossy(raw).into_owned()),
        })
    });
    def!("urlParse", |sh,
                      input: String,
                      base: Option<String>|
     -> Nullable<Vec<String>> {
        let _ = &sh;
        let url = match base {
            Some(b) => Url::parse(&b).ok().and_then(|b| b.join(&input).ok()),
            None => Url::parse(&input).ok(),
        };
        Nullable(url.map(|u| url_parts(&u)))
    });
    def!("urlSet", |sh, href: String, part: String, value: String| {
        let _ = &sh;
        Nullable(url_set(&href, &part, &value))
    });
    def!("formDecode", |sh, query: String| {
        let _ = &sh;
        let mut u = Url::parse("http://x/").expect("static URL");
        u.set_query(Some(&query));
        u.query_pairs()
            .flat_map(|(k, v)| [k.into_owned(), v.into_owned()])
            .collect::<Vec<String>>()
    });
    def!("formEncode", |sh, flat: Vec<String>| {
        let _ = &sh;
        let mut u = Url::parse("http://x/").expect("static URL");
        u.query_pairs_mut().extend_pairs(
            flat.chunks(2)
                .filter(|c| c.len() == 2)
                .map(|c| (c[0].as_str(), c[1].as_str())),
        );
        u.query().unwrap_or("").to_owned()
    });
    def!("resolve", |sh, href: String| {
        sh.url.join(&href).ok().map(|u| u.as_str().to_owned())
    });
    def!("detach", |sh,
                    ctx: Ctx<'js>,
                    value: Value<'js>|
     -> Result<()> {
        let _ = &sh;
        let mut buffer = ArrayBuffer::from_value(value).ok_or_else(|| {
            Exception::throw_dom(
                &ctx,
                "DataCloneError",
                "The provided value is not transferable.",
            )
        })?;
        buffer.detach();
        Ok(())
    });
    {
        let sh = s.clone();
        n.set(
            "importScript",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, href: String| -> Result<()> {
                    let url = sh.url.join(&href).map_err(|_| {
                        Exception::throw_dom(
                            &ctx,
                            "SyntaxError",
                            &format!("Failed to execute 'importScripts': Invalid URL '{href}'."),
                        )
                    })?;
                    let source = fetch_script(&sh, &url).map_err(|e| {
                        Exception::throw_dom(
                            &ctx,
                            "NetworkError",
                            &format!("Failed to execute 'importScripts': {e}"),
                        )
                    })?;
                    let mut opts = EvalOptions::default();
                    opts.strict = false;
                    opts.filename = Some(url.as_str().to_owned());
                    ctx.eval_with_options::<Value, _>(source, opts).map(drop)
                },
            )?,
        )?;
    }
    n.set(
        "intl",
        Function::new(ctx.clone(), |ctx: Ctx<'js>| crate::intl::install(&ctx))?,
    )?;
    {
        let sh = s.clone();
        n.set(
            "isTypeSupported",
            Function::new(ctx.clone(), move |mime: String| -> bool {
                sh.services.media.is_type_supported(&mime)
            })?,
        )?;
    }
    {
        let sh = s.clone();
        n.set(
            "chunk",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, name: String| -> Result<Object<'js>> {
                    let _ = &sh;
                    let src = chunk_source(&name).ok_or_else(|| {
                        Exception::throw_type(&ctx, &format!("unknown chunk {name}"))
                    })?;
                    let mut opts = EvalOptions::default();
                    opts.filename = Some(format!("lumen:{name}"));
                    ctx.eval_with_options(minify(src), opts)
                },
            )?,
        )?;
    }
    {
        let sh = s.clone();
        n.set(
            "meta",
            Function::new(ctx.clone(), move |ctx: Ctx<'js>| -> Result<Array<'js>> {
                let a = Array::new(ctx.clone())?;
                a.set(0, sh.url.as_str().to_owned())?;
                a.set(1, sh.url.origin().ascii_serialization())?;
                a.set(2, sh.name.clone())?;
                a.set(3, sh.user_agent.clone())?;
                a.set(
                    4,
                    std::thread::available_parallelism().map_or(4, |n| n.get() as u32),
                )?;
                a.set(5, sh.module)?;
                a.set(6, sh.shared)?;
                Ok(a)
            })?,
        )?;
    }
    // --- network -----------------------------------------------------------------
    def!("netStart", |sh, desc: Object<'js>| -> Result<u32> {
        let req = natives::script_request(&desc, Destination::Other)?;
        Ok(net_start(&sh, req))
    });
    def!("netSync", |sh,
                     ctx: Ctx<'js>,
                     desc: Object<'js>|
     -> Result<Object<'js>> {
        let req = natives::script_request(&desc, Destination::Other)?;
        let base = sh.url.clone();
        let result = net::plan(&base, &base, req).and_then(|plan| {
            let fetcher = sh.services.fetcher.clone();
            net::execute(&*fetcher, &plan)
        });
        if let Err(e) = &result {
            sh.console(4, e.clone());
        }
        net_result(&ctx, &sh, result)
    });
    def!("netCancel", |sh, id: u32| {
        let mut net = sh.net.borrow_mut();
        if let Some(pos) = net.queue.iter().position(|(q, _)| *q == id) {
            net.queue.remove(pos);
            net.outstanding -= 1;
        } else {
            net.cancelled.insert(id);
        }
    });
    def!("bodyText", |sh, id: u32| {
        let body = sh.bodies.borrow_mut().remove(&id).unwrap_or_default();
        match String::from_utf8(body) {
            Ok(s) => s.strip_prefix('\u{feff}').map(str::to_owned).unwrap_or(s),
            Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
        }
    });
    def!("bodyBytes", |sh,
                       ctx: Ctx<'js>,
                       id: u32|
     -> Result<ArrayBuffer<'js>> {
        let body = sh.bodies.borrow_mut().remove(&id).unwrap_or_default();
        ArrayBuffer::new(ctx, body)
    });
    def!("bodyFree", |sh, id: u32| {
        sh.bodies.borrow_mut().remove(&id);
    });
    def!("bodyClone", |sh, id: u32| {
        let copy = sh.bodies.borrow().get(&id).cloned().unwrap_or_default();
        sh.store_body(copy)
    });
    def!("consoleError", |sh,
                          message: String,
                          filename: String,
                          line: u32| {
        let where_ = if filename.is_empty() {
            String::new()
        } else {
            format!(" ({filename}:{line})")
        };
        sh.console(4, format!("{message}{where_}"));
    });
    // Service worker surface (`swglobal` chunk) and the shared CacheStorage
    // natives (also used by plain workers, with empty caches).
    crate::sw::install_worker(ctx, &n, s)?;
    // Nested workers: the same page-side surface, backed by the parent
    // worker's own worker table; their events wake this loop.
    n.set("worker", install_child_workers(ctx, s)?)?;
    let realm = {
        let sh = s.clone();
        Rc::new(move || sh.hub_realm()) as Rc<dyn Fn() -> u64>
    };
    let origin = {
        let sh = s.clone();
        Rc::new(move || sh.url.origin().ascii_serialization()) as Rc<dyn Fn() -> String>
    };
    crate::storage::install_natives(ctx, &n, &s.storage, origin.clone())?;
    install_messaging(ctx, &n, s.hub.clone(), realm, origin)?;
    Ok(n)
}

/// Cross-realm `MessagePort`/`BroadcastChannel` natives shared by the page
/// and worker realms.
fn install_messaging<'js>(
    ctx: &Ctx<'js>,
    n: &Object<'js>,
    hub: Arc<crate::hub::Hub>,
    realm: Rc<dyn Fn() -> u64>,
    origin: Rc<dyn Fn() -> String>,
) -> Result<()> {
    {
        let (hub, realm) = (hub.clone(), realm.clone());
        n.set(
            "portPair",
            Function::new(ctx.clone(), move |ctx: Ctx<'js>| -> Result<Array<'js>> {
                let (a, b) = hub.pair(realm());
                let out = Array::new(ctx.clone())?;
                out.set(0, a)?;
                out.set(1, b)?;
                Ok(out)
            })?,
        )?;
    }
    {
        let (hub, realm) = (hub.clone(), realm.clone());
        n.set(
            "portPost",
            Function::new(ctx.clone(), move |port: u64, wire: String| {
                hub.post(realm(), port, wire);
            })?,
        )?;
    }
    {
        let (hub, realm) = (hub.clone(), realm.clone());
        n.set(
            "portMove",
            Function::new(ctx.clone(), move |port: u64| hub.move_port(realm(), port))?,
        )?;
    }
    {
        let (hub, realm) = (hub.clone(), realm.clone());
        n.set(
            "portBind",
            Function::new(ctx.clone(), move |port: u64| hub.bind_port(realm(), port))?,
        )?;
    }
    {
        let (hub, realm) = (hub.clone(), realm.clone());
        n.set(
            "portClose",
            Function::new(ctx.clone(), move |port: u64| hub.close_port(realm(), port))?,
        )?;
    }
    {
        let (hub, realm, origin2) = (hub.clone(), realm.clone(), origin.clone());
        n.set(
            "broadcastCreate",
            Function::new(ctx.clone(), move |name: String| {
                hub.subscribe(realm(), origin2(), name)
            })?,
        )?;
    }
    {
        let hub = hub.clone();
        n.set(
            "broadcastPost",
            Function::new(ctx.clone(), move |sub: u64, wire: String| {
                hub.broadcast(sub, wire);
            })?,
        )?;
    }
    {
        let hub = hub.clone();
        n.set(
            "broadcastClose",
            Function::new(ctx.clone(), move |sub: u64| hub.unsubscribe(sub))?,
        )?;
    }
    let _ = origin;
    Ok(())
}

/// The `Worker` natives available inside a worker realm (nested workers).
fn install_child_workers<'js>(ctx: &Ctx<'js>, s: &Rc<WorkerShared>) -> Result<Object<'js>> {
    let n = Object::new(ctx.clone())?;
    {
        let sh = s.clone();
        n.set(
            "create",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, input: String, module: bool, name: String| -> Result<u32> {
                    let url = sh
                        .url
                        .join(&input)
                        .or_else(|_| Url::parse(&input))
                        .map_err(|_| {
                            Exception::throw_dom(
                                &ctx,
                                "SyntaxError",
                                &format!(
                                    "Failed to construct 'Worker': The URL '{input}' is invalid."
                                ),
                            )
                        })?;
                    let options = WorkerOptions {
                        source: preload_blob(&sh.services, &url),
                        url,
                        module,
                        name,
                        top_level: sh.top_level.clone(),
                        limits: sh.limits,
                        waker: Some(sh.local_wake.clone()),
                        hub: sh.hub.clone(),
                        storage: sh.storage.clone(),
                        shared: false,
                        sw: None,
                    };
                    match sh
                        .children
                        .borrow_mut()
                        .create(options, sh.services.clone())
                    {
                        Ok(id) => Ok(id),
                        Err(e) => Err(Exception::throw_dom(&ctx, "NetworkError", &e)),
                    }
                },
            )?,
        )?;
    }
    {
        let sh = s.clone();
        n.set(
            "post",
            Function::new(ctx.clone(), move |id: u32, wire: String| {
                sh.children.borrow().post(id, wire);
            })?,
        )?;
    }
    {
        let sh = s.clone();
        n.set(
            "terminate",
            Function::new(ctx.clone(), move |id: u32| {
                sh.children.borrow_mut().terminate(id);
            })?,
        )?;
    }
    n.set(
        "detach",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, value: Value<'js>| -> Result<()> {
                let mut buffer = ArrayBuffer::from_value(value).ok_or_else(|| {
                    Exception::throw_dom(
                        &ctx,
                        "DataCloneError",
                        "The provided value is not transferable.",
                    )
                })?;
                buffer.detach();
                Ok(())
            },
        )?,
    )?;
    let realm = {
        let sh = s.clone();
        Rc::new(move || sh.hub_realm()) as Rc<dyn Fn() -> u64>
    };
    let origin = {
        let sh = s.clone();
        Rc::new(move || sh.url.origin().ascii_serialization()) as Rc<dyn Fn() -> String>
    };
    install_messaging(ctx, &n, s.hub.clone(), realm, origin)?;
    Ok(n)
}

// ---------------------------------------------------------------------------
// Module loading (static imports of a worker module).
// ---------------------------------------------------------------------------

struct WorkerResolver {
    base: Url,
}

impl Resolver for WorkerResolver {
    fn resolve<'js>(
        &mut self,
        _ctx: &Ctx<'js>,
        base: &str,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<String> {
        let base_url = Url::parse(base).unwrap_or_else(|_| self.base.clone());
        match base_url.join(name) {
            Ok(url) => Ok(url.into()),
            Err(_) => {
                let msg = format!(
                    "Failed to resolve module specifier \"{name}\". Relative references must start with either \"/\", \"./\", or \"../\"."
                );
                Err(rquickjs::Error::new_resolving_message(base, name, msg))
            }
        }
    }
}

struct WorkerLoader {
    shared: Rc<WorkerShared>,
}

impl Loader for WorkerLoader {
    fn load<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        name: &str,
        attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<Module<'js, Declared>> {
        let json = attributes
            .and_then(|a| a.get_type().ok().flatten())
            .is_some_and(|t| t == "json");
        let url = Url::parse(name).map_err(|_| {
            self.shared.console(
                4,
                format!("Failed to load module script '{name}': invalid URL"),
            );
            rquickjs::Error::new_loading_message(name, "invalid URL")
        })?;
        let source = fetch_script(&self.shared, &url).map_err(|e| {
            self.shared
                .console(4, format!("Failed to load module script '{name}': {e}"));
            rquickjs::Error::new_loading_message(name, e)
        })?;
        let source = if json {
            format!("export default ({source}\n);")
        } else {
            source
        };
        let m = Module::declare(ctx.clone(), name.to_owned(), source)?;
        let meta = m.meta()?;
        meta.set("url", name)?;
        let base = name.to_owned();
        meta.set(
            "resolve",
            Function::new(ctx.clone(), move |spec: String| -> String {
                Url::parse(&base)
                    .ok()
                    .and_then(|b| b.join(&spec).ok())
                    .map_or(spec.clone(), |u| u.as_str().to_owned())
            })?,
        )?;
        Ok(m)
    }
}
