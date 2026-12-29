//! Web Workers: each dedicated or shared worker is its own QuickJS runtime +
//! context on its own thread (PLAN.md §8.2). The page realm gets `Worker`,
//! `SharedWorker`, `MessagePort` and `BroadcastChannel` from the `worker`
//! chunk (`messaging.js`): that chunk serializes a message into a compact
//! tagged-JSON wire form and hands it to the natives built here
//! ([`install_page`]); the receiving realm deserializes it and dispatches
//! `message`. A worker realm loads the same chunk, so workers nest.
//!
//! Every realm has one event queue: worker events, port messages and
//! broadcasts arrive in the order they were sent, whatever they were sent
//! through. A worker's thread waits on its queue ([`ToWorker`]) and runs one
//! event per turn, then due timers; the page's `run_pending` drains its
//! queue ([`PageEvent`]) and is woken for new events by the host's waker
//! (hosts without one poll).
//!
//! Workers respect the per-context heap limits ([`ScriptLimits`]); their
//! runtime is created lazily on their thread and dropped when the worker
//! exits (or with the document: [`crate::context::JsContext`] terminates
//! every worker it started). A shared worker runs until the last document
//! connected to it is gone.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use lumen_common::Origin;
use lumen_common::Url;
use lumen_common::csp::{Csp, Directive};
use lumen_common::msg::TabId;
use lumen_common::net::POLICY_REFUSAL;
use lumen_common::net::{Client, Destination, Initiator, Mode, Redirect, Request};
use lumen_common::text::FontScope;
use rquickjs::allocator::RustAllocator;
use rquickjs::context::EvalOptions;
use rquickjs::function::{IntoArgs, Rest};
use rquickjs::loader::{ImportAttributes, Loader, Resolver};
use rquickjs::module::Declared;
use rquickjs::{
    Array, ArrayBuffer, Context, Ctx, Exception, FromJs, Function, Module, Object, Persistent,
    Result, Runtime, Value, object::Property,
};

use crate::ScriptLimits;
use crate::hub::{HubEvent, OriginKey, Parcel};
use crate::natives::{
    self, Nullable, minify, net_result, percent_decode, spawn_fetch, spawn_stream,
    stream_head_result, url_parts, url_set,
};
use crate::net::{self, ScriptRequest, ScriptResponse};
use crate::shared::{NetRealm, NetState, Pace, SocketState, Timers};

/// The dedicated-worker global prelude (`worker.js`).
static WORKER_PRELUDE_MIN: LazyLock<String> = LazyLock::new(|| {
    let own = crate::natives::own_script;
    minify(own("worker.js", include_str!("worker.js")))
});

#[cfg(debug_assertions)]
pub(crate) fn prelude_text() -> &'static str {
    &WORKER_PRELUDE_MIN
}

/// A worker runs its own QuickJS context; like tab threads (`TAB_STACK_SIZE`),
/// reserve enough native stack for [`ScriptLimits::max_stack`] plus Rust
/// frames (Windows reserves, it does not commit).
pub(crate) const WORKER_STACK_SIZE: usize = 32 * 1024 * 1024;

// ---------------------------------------------------------------------------
// Page side: Worker objects owned by one document's context.
// ---------------------------------------------------------------------------

/// Commands sent to a worker thread.
pub(crate) enum ToWorker {
    Message(Parcel),
    Terminate,
    /// A port message or broadcast for this realm.
    Hub(HubEvent),
    /// An event of a nested worker.
    Child(u32, FromWorker),
    /// A helper thread queued an event; the worker loop should drain it.
    Wake,
    /// A `SharedWorker` connection: the transferred worker-side port.
    Connect(Parcel),
    /// A service worker `fetch` event; the answer goes through `reply`.
    Fetch {
        id: u32,
        request: crate::sw::SwRequestDesc,
        reply: Sender<Option<crate::sw::SwReply>>,
    },
    /// A page message for a service worker (`event.source` is the client).
    ClientMessage {
        client: u32,
        wire: Parcel,
    },
    /// Call the service worker internal of that name (`sw.js`).
    Event(&'static str, Vec<String>),
    /// What the navigation of fetch event `id` was answered with (`None`: a
    /// network error).
    Preload {
        id: u32,
        response: Option<crate::sw::SwReply>,
    },
    /// An `AudioWorkletGlobalScope` command (`worklet.rs`).
    Worklet(crate::worklet::WorkletCommand),
}

/// Events sent from a worker thread to its document.
pub(crate) enum FromWorker {
    /// A `postMessage` payload (wire format).
    Message(Parcel),
    /// An uncaught error (`ErrorEvent`; the thrown value stays in the
    /// worker, as in browsers).
    Error {
        message: String,
        filename: String,
        line: u32,
        col: u32,
        /// Its stack frames, for the console.
        stack: String,
    },
    /// The worker's script (or a module it imports) could not be loaded: a
    /// plain `error` event.
    /// Why, for the console (empty: it was told already).
    LoadFailed(String),
    /// `console.*` output; level as in [`console_level`].
    Console(u8, String),
    /// The worker ended (script failure, `close()`, terminate or panic).
    Closed,
    /// A service worker's lifecycle.
    Sw(crate::sw::SwEvent),
    /// A service worker stopped after being idle; the registration stays.
    Idle,
    /// An `AudioWorkletGlobalScope` event (`worklet.rs`).
    Worklet(crate::worklet::WorkletEvent),
}

/// Where a worker's events go: the queue of the realm that owns it.
pub(crate) type EventSink = Arc<dyn Fn(FromWorker) + Send + Sync>;

/// An event in a document's queue (`Shared::next_event`).
pub(crate) enum PageEvent {
    Hub(HubEvent),
    Worker(u32, FromWorker),
}

pub(crate) struct PageWorker {
    tx: Sender<ToWorker>,
    terminate: Arc<AtomicBool>,
    /// JS heap bytes of the worker runtime (updated by its thread).
    heap: Arc<AtomicUsize>,
}

impl Drop for PageWorker {
    fn drop(&mut self) {
        // The flag also interrupts a running script.
        self.terminate.store(true, Ordering::Relaxed);
        let _ = self.tx.send(ToWorker::Terminate);
    }
}

/// Start a worker thread; its events go to `sink`, `Closed` last.
fn spawn_worker(
    name: String,
    options: WorkerOptions,
    services: lumen_common::EngineServices,
    sink: EventSink,
) -> std::result::Result<PageWorker, String> {
    let (tx, rx) = channel();
    let terminate = Arc::new(AtomicBool::new(false));
    let heap = Arc::new(AtomicUsize::new(0));
    let (flag, own_tx, own_heap) = (terminate.clone(), tx.clone(), heap.clone());
    std::thread::Builder::new()
        .name(name)
        .stack_size(WORKER_STACK_SIZE)
        .spawn(move || worker_main(options, services, sink, rx, flag, own_tx, own_heap))
        .map_err(|e| format!("cannot start the worker: {e}"))?;
    Ok(PageWorker {
        tx,
        terminate,
        heap,
    })
}

/// Workers of one document (or, nested, of one worker).
#[derive(Default)]
pub(crate) struct PageWorkers {
    map: HashMap<u32, PageWorker>,
    /// Shared workers this document is connected to.
    shared: Vec<SharedLink>,
    next_id: u32,
}

impl PageWorkers {
    fn next_id(&mut self) -> u32 {
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.next_id
    }

    /// Start a worker; `sink` makes the event sink for its id.
    fn create(
        &mut self,
        options: WorkerOptions,
        services: lumen_common::EngineServices,
        sink: impl FnOnce(u32) -> EventSink,
    ) -> std::result::Result<u32, String> {
        let id = self.next_id();
        let worker = spawn_worker(format!("lumen-worker-{id}"), options, services, sink(id))?;
        self.map.insert(id, worker);
        Ok(id)
    }

    fn post(&self, id: u32, wire: Parcel) {
        if let Some(w) = self.map.get(&id) {
            let _ = w.tx.send(ToWorker::Message(wire));
        }
    }

    /// Forget worker `id` (`terminate()`, or its thread ended).
    pub(crate) fn remove(&mut self, id: u32) {
        self.map.remove(&id);
    }

    /// Terminate every worker and leave the shared ones.
    pub(crate) fn clear(&mut self) {
        self.map.clear();
        self.shared.clear();
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.map.is_empty() && self.shared.is_empty()
    }

    /// JS heap of all workers of this document, in bytes.
    pub fn heap_bytes(&self) -> usize {
        self.map
            .values()
            .map(|w| w.heap.load(Ordering::Relaxed))
            .sum()
    }
}

/// (document origin, script URL, name).
type SharedKey = (String, String, String);

/// Process-wide `SharedWorker` registry: one runtime per [`SharedKey`],
/// shared by every connecting document.
#[derive(Default)]
pub(crate) struct SharedWorkers {
    map: HashMap<SharedKey, SharedWorkerEntry>,
    /// Client and instance ids.
    next_id: u64,
}

struct SharedWorkerEntry {
    /// Tells this runtime's events from those of a stopped predecessor.
    instance: u64,
    worker: PageWorker,
    module: bool,
    /// The connected documents' sinks, in connection order.
    clients: Vec<(u64, EventSink)>,
}

impl std::fmt::Debug for SharedWorkers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SharedWorkers { .. }")
    }
}

/// A document's connection to a shared worker; the worker ends with the
/// last one.
struct SharedLink {
    workers: Arc<Mutex<SharedWorkers>>,
    key: SharedKey,
    client: u64,
}

impl Drop for SharedLink {
    fn drop(&mut self) {
        let mut workers = lock_shared(&self.workers);
        if let Some(entry) = workers.map.get_mut(&self.key) {
            entry.clients.retain(|(id, _)| *id != self.client);
            if entry.clients.is_empty() {
                workers.map.remove(&self.key);
            }
        }
    }
}

fn lock_shared(workers: &Mutex<SharedWorkers>) -> std::sync::MutexGuard<'_, SharedWorkers> {
    workers.lock().unwrap_or_else(|e| e.into_inner())
}

/// Connect to the shared worker at `key`, starting it on first use.
/// `worker_port` is the worker-side port (in transit); a failed load reaches
/// `client`.
fn connect_shared(
    workers: &Arc<Mutex<SharedWorkers>>,
    key: SharedKey,
    options: WorkerOptions,
    services: lumen_common::EngineServices,
    worker_port: Parcel,
    client: EventSink,
) -> std::result::Result<SharedLink, String> {
    let mut locked = lock_shared(workers);
    locked.next_id += 1;
    let id = locked.next_id;
    let link = |key| SharedLink {
        workers: workers.clone(),
        key,
        client: id,
    };
    if let Some(entry) = locked.map.get_mut(&key) {
        if entry.module != options.module {
            client(FromWorker::LoadFailed(
                "the running shared worker has another type".to_owned(),
            ));
        } else {
            entry.clients.push((id, client));
            let _ = entry.worker.tx.send(ToWorker::Connect(worker_port));
        }
        return Ok(link(key));
    }
    let module = options.module;
    let sink: EventSink = {
        let (workers, key) = (Arc::downgrade(workers), key.clone());
        Arc::new(move |event| {
            if let Some(workers) = workers.upgrade() {
                shared_worker_event(&workers, &key, id, event);
            }
        })
    };
    let worker = spawn_worker("lumen-shared-worker".to_owned(), options, services, sink)?;
    let _ = worker.tx.send(ToWorker::Connect(worker_port));
    locked.map.insert(
        key.clone(),
        SharedWorkerEntry {
            instance: id,
            worker,
            module,
            clients: vec![(id, client)],
        },
    );
    Ok(link(key))
}

/// An event of the shared worker runtime `instance`: every client hears of a
/// failed load, the console output goes to the first one.
fn shared_worker_event(
    workers: &Mutex<SharedWorkers>,
    key: &SharedKey,
    instance: u64,
    event: FromWorker,
) {
    let mut workers = lock_shared(workers);
    let Some(entry) = workers.map.get(key).filter(|e| e.instance == instance) else {
        return;
    };
    match event {
        FromWorker::LoadFailed(message) => {
            for (_, client) in &entry.clients {
                client(FromWorker::LoadFailed(message.clone()));
            }
            workers.map.remove(key);
        }
        FromWorker::Closed => {
            workers.map.remove(key);
        }
        // Uncaught errors stay in the worker, as in browsers.
        FromWorker::Error { message, stack, .. } => {
            if let Some((_, client)) = entry.clients.first() {
                client(FromWorker::Console(4, format!("{message}{stack}")));
            }
        }
        FromWorker::Console(level, text) => {
            if let Some((_, client)) = entry.clients.first() {
                client(FromWorker::Console(level, text));
            }
        }
        _ => {}
    }
}

/// The page-side worker natives (`N.worker()` in the `worker` chunk).
pub(crate) fn install_page<'js>(
    ctx: &Ctx<'js>,
    s: &Rc<crate::shared::Shared>,
) -> Result<Object<'js>> {
    let n = crate::natives::private_object(ctx)?;
    {
        let sh = s.clone();
        n.set(
            "create",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, input: String, module: bool, name: String| -> Result<u32> {
                    let url = script_url(
                        &ctx,
                        "Worker",
                        sh.with_doc(|d| d.resolve_url(&input)),
                        &input,
                        &sh.origin(),
                    )?;
                    let client = sh.client();
                    let options = WorkerOptions {
                        source: preload_blob(&sh.services, &client, &url, module),
                        origin: worker_origin(&url, sh.origin_key()),
                        url,
                        module,
                        name,
                        client,
                        secure: is_secure(&sh.client().url),
                        isolated: sh.isolated(),
                        user_agent: sh.user_agent().to_owned(),
                        caches: Some(Arc::downgrade(&sh.sw)),
                        limits: sh.limits,
                        waker: sh.waker.borrow().clone(),
                        tab: sh.host.borrow().tab(),
                        hub: sh.hub.clone(),
                        storage: sh.storage().clone(),
                        shared: false,
                        sw: None,
                    };
                    sh.workers
                        .borrow_mut()
                        .create(options, sh.services.clone(), |id| sh.worker_sink(id))
                        .map_err(|e| Exception::throw_dom(&ctx, "NetworkError", &e))
                },
            )?,
        )?;
    }
    {
        let sh = s.clone();
        n.set(
            "post",
            Function::new(ctx.clone(), move |id: u32, wire: String| {
                sh.workers.borrow().post(id, Parcel::new(&sh.hub, wire));
            })?,
        )?;
    }
    {
        let sh = s.clone();
        n.set(
            "terminate",
            Function::new(ctx.clone(), move |id: u32| {
                sh.workers.borrow_mut().remove(id);
            })?,
        )?;
    }
    {
        let sh = s.clone();
        n.set(
            "sharedWorkerConnect",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>,
                      input: String,
                      module: bool,
                      name: String|
                      -> Result<Vec<u64>> {
                    let origin = sh.origin_key();
                    if origin.storage().is_none() {
                        return Err(Exception::throw_dom(
                            &ctx,
                            "SecurityError",
                            "Failed to construct 'SharedWorker': Access to shared workers is denied to origin 'null'.",
                        ));
                    }
                    let url = script_url(
                        &ctx,
                        "SharedWorker",
                        sh.with_doc(|d| d.resolve_url(&input)),
                        &input,
                        &sh.origin(),
                    )?;
                    // By the creator's origin: a `data:` script's own is
                    // opaque.
                    let key = (
                        origin.as_str().to_owned(),
                        url.as_str().to_owned(),
                        name.clone(),
                    );
                    let realm = sh.hub_realm();
                    let (page_port, worker_port) = sh.hub.pair(realm);
                    let worker_port = Parcel::port(&sh.hub, realm, worker_port);
                    let client = sh.client();
                    let options = WorkerOptions {
                        source: preload_blob(&sh.services, &client, &url, module),
                        origin: worker_origin(&url, origin),
                        url,
                        module,
                        name,
                        client,
                        secure: is_secure(&sh.client().url),
                        isolated: sh.isolated(),
                        user_agent: sh.user_agent().to_owned(),
                        caches: Some(Arc::downgrade(&sh.sw)),
                        limits: sh.limits,
                        waker: sh.waker.borrow().clone(),
                        tab: None,
                        hub: sh.hub.clone(),
                        storage: sh.storage().clone(),
                        shared: true,
                        sw: None,
                    };
                    let mut workers = sh.workers.borrow_mut();
                    let id = workers.next_id();
                    let link = connect_shared(
                        &sh.shared_workers,
                        key,
                        options,
                        sh.services.clone(),
                        worker_port,
                        sh.worker_sink(id),
                    )
                    .map_err(|e| Exception::throw_dom(&ctx, "NetworkError", &e))?;
                    workers.shared.push(link);
                    Ok(vec![u64::from(id), page_port])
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
        Rc::new(move || sh.origin_key()) as Rc<dyn Fn() -> OriginKey>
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
    /// The document or worker that started it.
    pub(crate) client: Client,
    pub(crate) limits: ScriptLimits,
    /// Wakes the tab thread to repaint after canvas draws.
    pub(crate) waker: Option<Arc<dyn Fn() + Send + Sync>>,
    /// The tab a dedicated worker belongs to.
    pub(crate) tab: Option<TabId>,
    /// Process-wide cross-realm port/broadcast hub.
    pub(crate) hub: Arc<crate::hub::Hub>,
    /// The profile's site storage (IndexedDB files).
    pub(crate) storage: Arc<crate::storage::SiteStorage>,
    /// This is a `SharedWorker` runtime (no `message` event; `connect`).
    pub(crate) shared: bool,
    /// This is a service worker runtime (`swglobal` prelude, lifecycle).
    pub(crate) sw: Option<crate::sw::SwInit>,
    /// The realm's origin (see [`worker_origin`]).
    pub(crate) origin: OriginKey,
    /// `isSecureContext`, from the creator.
    pub(crate) secure: bool,
    /// `crossOriginIsolated`, from the creator.
    pub(crate) isolated: bool,
    /// The creator's user agent string (a host can have its own).
    pub(crate) user_agent: String,
    /// CacheStorage (`None`: an audio worklet).
    pub(crate) caches: Option<std::sync::Weak<crate::sw::ServiceWorkers>>,
    /// The script of a `blob:` URL, read at construction (see
    /// [`preload_blob`]).
    pub(crate) source: Option<std::result::Result<TopScript, String>>,
}

/// A worker's own script: its source and the URL that answered (after
/// redirects), which becomes the realm's `location`.
#[derive(Clone)]
pub(crate) struct TopScript {
    source: String,
    url: Url,
    /// The worker's content security policies: its response's, or its
    /// creator's for a script without an address.
    csp: Option<Arc<Csp>>,
}

impl TopScript {
    pub(crate) fn new(source: String, url: Url, csp: Option<Arc<Csp>>) -> TopScript {
        TopScript { source, url, csp }
    }
}

/// A `blob:` worker script is read when the worker is constructed: pages
/// revoke the URL right after `new Worker(url)` (Adobe, Dropbox), and the
/// worker thread would fetch it too late.
fn preload_blob(
    services: &lumen_common::EngineServices,
    client: &Client,
    url: &Url,
    module: bool,
) -> Option<std::result::Result<TopScript, String>> {
    (url.scheme() == "blob").then(|| fetch_top_script(services, client, url, module))
}

/// The one origin check of `Worker` and `SharedWorker` (and nested workers):
/// `url` is the resolved script URL of a constructor called by the document
/// or worker of `origin`. A script has that origin or is a `data:`
/// URL (which runs in an opaque origin of its own); anything else throws, as
/// in Chrome (LinkedIn probes `chrome://juggler/content` this way).
fn script_url(
    ctx: &Ctx<'_>,
    interface: &str,
    url: Option<Url>,
    input: &str,
    origin: &Origin,
) -> Result<Url> {
    let Some(url) = url else {
        return Err(Exception::throw_dom(
            ctx,
            "SyntaxError",
            &format!("Failed to construct '{interface}': '{input}' is not a valid URL."),
        ));
    };
    let same = if origin.is_tuple() {
        url.origin() == *origin
    } else {
        // An opaque client can only name its own `blob:null/…` URLs.
        url.scheme() == "blob" && !url.origin().is_tuple()
    };
    if same || url.scheme() == "data" {
        return Ok(url);
    }
    Err(Exception::throw_dom(
        ctx,
        "SecurityError",
        &format!(
            "Failed to construct '{interface}': Script at '{url}' cannot be accessed from origin '{}'.",
            origin.ascii_serialization()
        ),
    ))
}

/// A client URL whose document or worker is a secure context.
pub(crate) fn is_secure(url: &Url) -> bool {
    let inner = match url.scheme() {
        "blob" => Url::parse(&url.origin().ascii_serialization()).ok(),
        _ => None,
    };
    let url = inner.as_ref().unwrap_or(url);
    matches!(url.scheme(), "https" | "file") || lumen_common::net::on_this_computer(url)
}

/// The origin of a worker running `url` for a client of origin `client`: a
/// `data:` worker gets a new opaque one, any other script passed
/// [`script_url`] and shares the client's.
fn worker_origin(url: &Url, client: OriginKey) -> OriginKey {
    if url.scheme() == "data" {
        OriginKey::opaque()
    } else {
        client
    }
}

/// What a worker running `url` makes its requests as: its own URL, the origin
/// [`worker_origin`] gives it, and its creator's place on the page.
fn worker_client(url: &Url, creator: Client) -> Client {
    Client {
        url: url.clone(),
        initiator: if url.scheme() == "data" {
            Initiator::Origin(Origin::new_opaque().into())
        } else {
            creator.initiator
        },
        ..creator
    }
}

pub(crate) struct WorkerShared {
    pub(crate) url: Url,
    pub(crate) origin: OriginKey,
    pub(crate) caches: Option<std::sync::Weak<crate::sw::ServiceWorkers>>,
    secure: bool,
    isolated: bool,
    module: bool,
    name: String,
    user_agent: String,
    /// What this worker's requests are made as.
    client: Client,
    /// What `eval` asks before it evaluates a string.
    gate: Rc<crate::csp::Gate>,
    services: lumen_common::EngineServices,
    limits: ScriptLimits,
    sink: EventSink,
    waker: Option<Arc<dyn Fn() + Send + Sync>>,
    tab: Option<TabId>,
    /// This worker's own queue.
    queue: Sender<ToWorker>,
    /// Wakes this worker's own loop (helper threads).
    local_wake: Arc<dyn Fn() + Send + Sync>,
    terminate: Arc<AtomicBool>,
    timers: RefCell<Timers>,
    net: RefCell<NetState>,
    /// WebSockets and EventSources (one thread each, closed with the realm).
    sockets: RefCell<SocketState>,
    bodies: RefCell<HashMap<u32, Vec<u8>>>,
    next_body: Cell<u32>,
    /// Canvas surfaces this realm may name: those its script created
    /// (`OffscreenCanvas`, `ImageBitmap`; released when the worker stops) and
    /// transferred element placeholders, which belong to the page.
    canvas_handles: Rc<RefCell<crate::canvas::Handles>>,
    /// Whose fonts `self.fonts` holds, once it has any.
    fonts: Cell<FontScope>,
    deadline: Rc<Cell<Option<Instant>>>,
    interrupted: Rc<Cell<bool>>,
    /// See `Shared::over` of a document.
    over: Rc<dyn Fn() -> bool>,
    time_origin: Instant,
    close_requested: Cell<bool>,
    /// A module of the worker's own graph could not be fetched.
    load_failed: RefCell<Option<String>>,
    /// Module sources fetched ahead of the loader.
    module_prefetch: Arc<crate::modprefetch::ModulePrefetch>,
    rejections: Rc<RefCell<crate::shared::Rejections>>,
    /// Promises handled after they were rejected without a handler.
    handled: Rc<RefCell<Vec<Persistent<Value<'static>>>>>,
    /// Workers started by this worker (`new Worker` inside a worker).
    children: RefCell<PageWorkers>,
    shared: bool,
    /// Cross-realm port/broadcast routing.
    pub hub: Arc<crate::hub::Hub>,
    storage: Arc<crate::storage::SiteStorage>,
    hub_realm: Cell<Option<u64>>,
    /// Service worker runtime state (`None` for ordinary workers).
    pub(crate) sw: Option<crate::sw::SwWorker>,
    /// Audio worklet scope state (`None` for ordinary workers).
    pub(crate) worklet: Option<crate::worklet::WorkletState>,
}

impl WorkerShared {
    /// Whether its thread may sleep in `Atomics.wait`.
    fn may_wait(&self) -> bool {
        self.sw.is_none() && self.worklet.is_none()
    }

    /// When a script that starts now has to have ended. A page's workers may
    /// compute for as long as they like (nobody waits for them, and they end
    /// with the page).
    fn due(&self) -> Option<Instant> {
        let limited = self.sw.is_some() || self.worklet.is_some();
        limited.then(|| Instant::now() + self.limits.entry_timeout)
    }

    fn trusted_policy(&self) -> crate::trusted::Policy {
        crate::trusted::Policy::of_csp(self.client.csp.as_deref())
    }

    pub(crate) fn send(&self, event: FromWorker) {
        (self.sink)(event);
    }

    /// A message this realm posts to itself (a service worker's own object).
    pub(crate) fn post_to_self(&self, wire: String) {
        let wire = Parcel::new(&self.hub, wire);
        let _ = self.queue.send(ToWorker::Message(wire));
    }

    fn console(&self, level: u8, text: String) {
        self.send(FromWorker::Console(level, text));
    }

    /// The page has something new to paint.
    fn wake_page(&self) {
        self.waker.as_ref().unwrap_or(&self.local_wake)();
    }

    /// An uncaught error without a location in the script.
    fn error(&self, message: String, filename: String) {
        self.send(FromWorker::Error {
            message,
            filename,
            line: 0,
            col: 0,
            stack: String::new(),
        });
    }

    /// This worker realm's hub id, registering it on first use.
    fn hub_realm(&self) -> u64 {
        if let Some(id) = self.hub_realm.get() {
            return id;
        }
        let queue = self.queue.clone();
        let id = self.hub.register(Arc::new(move |event| {
            let _ = queue.send(ToWorker::Hub(event));
        }));
        self.hub_realm.set(Some(id));
        id
    }
}

impl crate::webgl::Host for Rc<WorkerShared> {
    fn tab(&self) -> Arc<crate::webgl::tabs::Tab> {
        self.hub.gl_tabs.get(self.tab)
    }

    fn eviction_notice(&self) -> Box<dyn Fn() + Send> {
        self.hub.eviction_notice(self.hub_realm())
    }

    fn pace_notice(&self) -> Box<dyn Fn() -> crate::webgl::pace::Notify> {
        let (hub, realm) = (self.hub.clone(), self.hub_realm());
        Box::new(move || hub.pace_notice(realm))
    }

    fn warn(&self, text: &str) {
        self.console(3, text.to_owned());
    }

    fn painted(&self) {
        self.wake_page();
    }

    fn arrival_notice(&self) -> crate::webgl::Notices {
        let (hub, realm) = (self.hub.clone(), self.hub_realm());
        Box::new(move || hub.arrival_notice(realm))
    }
}

pub(crate) fn worker_main(
    options: WorkerOptions,
    services: lumen_common::EngineServices,
    sink: EventSink,
    rx: Receiver<ToWorker>,
    terminate: Arc<AtomicBool>,
    queue: Sender<ToWorker>,
    heap: Arc<AtomicUsize>,
) {
    worker_main_with(options, services, sink, rx, terminate, queue, heap, None);
}

/// Tells the owner of a worker whose thread panics that it is gone.
struct ClosedOnPanic(EventSink);

impl Drop for ClosedOnPanic {
    fn drop(&mut self) {
        if std::thread::panicking() {
            (self.0)(FromWorker::Closed);
        }
    }
}

/// [`worker_main`]; `worklet` makes the realm an `AudioWorkletGlobalScope`
/// (no script of its own: modules arrive through `addModule`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn worker_main_with(
    mut options: WorkerOptions,
    services: lumen_common::EngineServices,
    sink: EventSink,
    rx: Receiver<ToWorker>,
    terminate: Arc<AtomicBool>,
    queue: Sender<ToWorker>,
    heap: Arc<AtomicUsize>,
    worklet: Option<crate::worklet::WorkletInit>,
) {
    let _closed = ClosedOnPanic(sink.clone());
    let local_wake: Arc<dyn Fn() + Send + Sync> = {
        let queue = queue.clone();
        Arc::new(move || {
            let _ = queue.send(ToWorker::Wake);
        })
    };
    // Fetch the worker's own script first: no runtime is needed to fail
    // cleanly, and the response URL is the realm's location.
    let mut source = String::new();
    // (A worklet has its document's.)
    let mut csp = options.client.csp.as_ref().map(|c| Arc::new(c.inherited()));
    if worklet.is_none() {
        let script = options.source.take().unwrap_or_else(|| {
            fetch_top_script(&services, &options.client, &options.url, options.module)
        });
        match script {
            Ok(script) => {
                source = script.source;
                options.url = script.url;
                csp = script.csp;
            }
            Err(e) => {
                let message = if e == POLICY_REFUSAL {
                    String::new()
                } else {
                    format!("Failed to load worker script '{}': {e}", options.url)
                };
                sink(FromWorker::LoadFailed(message));
                sink(FromWorker::Closed);
                return;
            }
        }
    }
    let mut client = worker_client(&options.url, options.client.clone());
    client.set_policies(csp);
    let deadline: Rc<Cell<Option<Instant>>> = Rc::default();
    let interrupted: Rc<Cell<bool>> = Rc::default();
    let over = {
        let (deadline, interrupted) = (deadline.clone(), interrupted.clone());
        let terminate = terminate.clone();
        Rc::new(move || {
            if terminate.load(Ordering::Relaxed) {
                return true;
            }
            let over = deadline.get().is_some_and(|due| Instant::now() >= due);
            if over {
                interrupted.set(true);
            }
            over
        })
    };
    let shared = Rc::new(WorkerShared {
        user_agent: options.user_agent.clone(),
        caches: options.caches.clone(),
        secure: options.secure,
        isolated: options.isolated,
        url: options.url.clone(),
        origin: options.origin.clone(),
        module: options.module,
        name: options.name.clone(),
        client,
        gate: Rc::default(),
        services,
        limits: options.limits,
        sink,
        waker: options.waker.clone(),
        tab: options.tab,
        queue,
        local_wake: local_wake.clone(),
        terminate: terminate.clone(),
        timers: RefCell::new(Timers::default()),
        net: RefCell::new(NetState::new()),
        sockets: RefCell::default(),
        bodies: RefCell::new(HashMap::new()),
        next_body: Cell::new(1),
        canvas_handles: Rc::default(),
        fonts: Cell::new(FontScope::NONE),
        deadline,
        interrupted,
        over,
        time_origin: Instant::now(),
        close_requested: Cell::new(false),
        load_failed: RefCell::new(None),
        module_prefetch: Arc::default(),
        rejections: Rc::new(RefCell::new(Vec::new())),
        handled: Rc::default(),
        children: RefCell::new(PageWorkers::default()),
        shared: options.shared,
        hub: options.hub.clone(),
        storage: options.storage.clone(),
        hub_realm: Cell::new(None),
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

    let runtime =
        Runtime::new_with_alloc(RustAllocator).expect("cannot allocate a QuickJS runtime");
    runtime.set_memory_limit(shared.limits.memory_limit);
    runtime.set_gc_threshold(shared.limits.gc_threshold);
    runtime.set_max_stack_size(shared.limits.max_stack);
    {
        let over = shared.over.clone();
        runtime.set_interrupt_handler(Some(Box::new(move || over())));
    }
    {
        let rejections = shared.rejections.clone();
        let late = shared.handled.clone();
        runtime.set_host_promise_rejection_tracker(Some(Box::new(
            move |ctx, promise, reason, handled| {
                let mut list = rejections.borrow_mut();
                if handled {
                    let before = list.len();
                    list.retain(|(p, _)| {
                        p.clone().restore(&ctx).is_ok_and(|v: Value| v != promise)
                    });
                    let mut late = late.borrow_mut();
                    if list.len() == before && late.len() < 64 {
                        late.push(Persistent::save(&ctx, promise));
                    }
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
            n.set("primordials", natives::primordials(&ctx, None)?)?;
            n.set("markLink", natives::mark_link(&ctx)?)?;
            ctx.globals().set("__lumenWorker", n)?;
            let source = WORKER_PRELUDE_MIN.as_str();
            let prelude = crate::code::OwnFile {
                name: "worker",
                id: crate::code::id_of(source),
                text: &|| source.into(),
                strict: true,
            };
            let i = Object::from_value(prelude.run(&ctx, None, None)?)?;
            // (The prelude reads the Trusted Types directives itself.)
            shared.gate.set_policies(&ctx, shared.client.csp.clone());
            if shared.may_wait() {
                crate::wasm_abi::let_wait(&ctx);
            }
            if shared.isolated {
                show_shared_buffers(&ctx)?;
            }
            Ok::<_, rquickjs::Error>(Persistent::save(&ctx, i))
        })();
        match built {
            Ok(p) => Some(p),
            Err(e) => {
                let msg = match e {
                    rquickjs::Error::Exception => crate::muted::describe(&ctx.catch()),
                    other => other.to_string(),
                };
                shared.error(
                    format!("JavaScript unavailable: worker prelude failed: {msg}"),
                    String::new(),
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
        next_measure: Cell::new(Instant::now()),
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
    /// When `heap` may be measured again.
    next_measure: Cell<Instant>,
}

impl WorkerThread {
    /// Run the worker's script (classic or module) as the first task.
    /// Returns `false` when the script could not be evaluated.
    fn start(&mut self, source: &str) -> bool {
        let module = self.shared.module;
        let url = self.shared.url.as_str().to_owned();
        self.entry(|ctx, i| {
            let result = if module {
                let (shared, cx) = (&self.shared, module_fetch_context(&self.shared));
                shared
                    .module_prefetch
                    .prefetch_imports(&cx, &url, source, "");
                run_module(ctx, i, source, &url)
            } else {
                let mut opts = EvalOptions::default();
                opts.strict = false;
                opts.filename = Some(url.clone());
                ctx.eval_with_options::<Value, _>(source, opts).map(drop)
            };
            if let Err(e) = result {
                // An import that cannot be fetched is a failed load, not an
                // uncaught error.
                if let Some(message) = self.shared.load_failed.borrow_mut().take() {
                    let _ = ctx.catch();
                    self.shared.send(FromWorker::LoadFailed(message));
                } else {
                    self.report_error(ctx, i, e);
                }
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
            match received {
                Ok(ToWorker::Message(wire)) => {
                    self.entry(|ctx, i| self.call::<_, ()>(ctx, i, "message", (wire.text(),)));
                }
                Ok(ToWorker::Hub(event)) => {
                    self.entry(|ctx, i| self.deliver_hub(ctx, i, event));
                }
                Ok(ToWorker::Child(id, event)) => {
                    self.entry(|ctx, i| self.deliver_child(ctx, i, id, event));
                }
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
                            desc.set(
                                "redirect",
                                match request.redirect {
                                    Redirect::Follow => "follow",
                                    Redirect::Manual => "manual",
                                    Redirect::Error => "error",
                                },
                            )?;
                            desc.set("mode", request.mode)?;
                            desc.set("credentials", request.credentials)?;
                            desc.set("cache", request.cache)?;
                            desc.set("referrer", request.referrer.clone())?;
                            desc.set("clientUrl", request.client_url.clone())?;
                            desc.set("clientId", request.client_id.clone())?;
                            desc.set("resultingClientId", request.resulting_client_id.clone())?;
                            desc.set("preload", request.preload)?;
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
                            .and_then(|f| f.call::<_, ()>((client, wire.text())))
                        {
                            self.report_error(ctx, i, e);
                        }
                    });
                }
                Ok(ToWorker::Event(name, args)) => {
                    self.entry(|ctx, i| {
                        if let Err(e) = i
                            .get::<_, Function>(name)
                            .and_then(|f| f.call::<_, ()>((args,)))
                        {
                            self.report_error(ctx, i, e);
                        }
                    });
                }
                Ok(ToWorker::Preload { id, response }) => {
                    self.entry(|ctx, i| {
                        let result = (|| {
                            let row = Object::new(ctx.clone())?;
                            if let Some(response) = response {
                                let headers: Vec<String> = response
                                    .headers
                                    .into_iter()
                                    .flat_map(|(name, value)| [name, value])
                                    .collect();
                                row.set("status", response.status)?;
                                row.set("headers", headers)?;
                                row.set("body", ArrayBuffer::new(ctx.clone(), response.body)?)?;
                            }
                            i.get::<_, Function>("preload")?.call::<_, ()>((id, row))
                        })();
                        if let Err(e) = result {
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
                            .and_then(|f| f.call::<_, ()>((port.text(),)))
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
            if self.shared.net.borrow().in_flight() {
                self.entry(|ctx, i| {
                    self.deliver_network(ctx, i);
                    self.deliver_heads(ctx, i);
                });
            }
            if !self.shared.sockets.borrow().is_empty() {
                self.entry(|ctx, i| self.deliver_sockets(ctx, i));
            }
            let now = Instant::now();
            if self
                .shared
                .timers
                .borrow()
                .next_due(Pace::Full)
                .is_some_and(|due| due <= now)
            {
                self.entry(|ctx, i| self.run_timers(ctx, i, now));
            }
            if crate::worklet::collect(&self.shared) {
                self.entry(|ctx, i| crate::worklet::render(ctx, i, &self.shared));
            }
            if self.stop_requested() {
                self.finish();
                return;
            }
        }
    }

    /// Deliver a `MessagePort`/`BroadcastChannel` event.
    fn deliver_hub<'js>(&self, ctx: &Ctx<'js>, i: &Object<'js>, event: HubEvent) {
        match event {
            HubEvent::PortReady { port } => {
                let Some(realm) = self.shared.hub_realm.get() else {
                    return;
                };
                if let Some(wire) = self.shared.hub.take(realm, port) {
                    self.call::<_, ()>(ctx, i, "portMessage", (port, wire.text()));
                }
            }
            HubEvent::PortDone { port } => {
                self.call::<_, ()>(ctx, i, "portDone", (port,));
            }
            HubEvent::Broadcast { sub, wire, origin } => {
                self.call::<_, ()>(ctx, i, "broadcastMessage", (sub, wire, origin));
            }
            // Workers have no `localStorage` and never subscribe to
            // permission changes or ask the platform.
            HubEvent::Storage { .. }
            | HubEvent::Permission { .. }
            | HubEvent::NotificationEvent { .. }
            | HubEvent::Platform { .. }
            | HubEvent::Track { .. }
            | HubEvent::TrackData { .. }
            | HubEvent::MediaDevices
            | HubEvent::Recorder { .. } => {}
            HubEvent::Codec { id, event } => {
                if let Err(e) = crate::codecs::deliver(ctx, i, id, &event) {
                    self.report_error(ctx, i, e);
                }
            }
            HubEvent::WebGlEvicted => {
                self.call::<_, ()>(ctx, i, "glEvicted", ());
            }
            HubEvent::WebGlPace => {
                self.call::<_, ()>(ctx, i, "glWake", ());
            }
            HubEvent::WebGlShown => self.shared.wake_page(),
        }
    }

    /// Deliver an event of nested worker `id`.
    fn deliver_child<'js>(&self, ctx: &Ctx<'js>, i: &Object<'js>, id: u32, event: FromWorker) {
        match event {
            FromWorker::Message(wire) => {
                self.call::<_, ()>(ctx, i, "workerMessage", (id, wire.text()));
            }
            FromWorker::Error {
                message,
                filename,
                line,
                col,
                stack,
            } => {
                self.call::<_, ()>(
                    ctx,
                    i,
                    "workerError",
                    (id, message, filename, line, col, stack),
                );
            }
            FromWorker::LoadFailed(message) => {
                if !message.is_empty() {
                    self.shared.console(4, message);
                }
                self.call::<_, ()>(ctx, i, "workerLoadFailed", (id,));
            }
            FromWorker::Console(level, text) => self.shared.console(level, text),
            FromWorker::Closed => {
                self.shared.children.borrow_mut().remove(id);
                self.call::<_, ()>(ctx, i, "workerClosed", (id,));
            }
            _ => {}
        }
    }

    fn finish(&self) {
        self.shared.send(FromWorker::Closed);
    }

    /// Time until the next timer; `None` = wait for a message or a wake
    /// from a helper thread.
    fn wait_duration(&self) -> Option<Duration> {
        let now = Instant::now();
        let at = self.shared.timers.borrow().next_due(Pace::Full)?;
        Some(at.saturating_duration_since(now))
    }
}

impl Drop for WorkerThread {
    fn drop(&mut self) {
        if let Some(id) = self.shared.hub_realm.take() {
            self.shared.hub.unregister(id);
        }
        self.shared.children.borrow_mut().clear();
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
        self.shared.handled.borrow_mut().clear();
        self.shared.sockets.borrow_mut().close_all();
        // Surfaces this realm created (`OffscreenCanvas`, `ImageBitmap`):
        // transferred element placeholders were disowned at transfer time.
        for handle in self.shared.canvas_handles.borrow_mut().take_owned() {
            self.shared.services.canvas.release(handle);
        }
        let fonts = self.shared.fonts.replace(FontScope::NONE);
        if fonts != FontScope::NONE {
            self.shared.services.text.drop_font_scope(fonts);
        }
        self.shared.gate.release_values();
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
        s.deadline.set(s.due());
        s.interrupted.set(false);
        self.timeout_reported.set(false);
        let out = self.context.with(|ctx| {
            let i = internals.clone().restore(&ctx).ok()?;
            let r = f(&ctx, &i);
            self.settle(&ctx, &i);
            Some(r)
        });
        self.report_violations();
        s.deadline.set(None);
        s.interrupted.set(false);
        self.measure_heap();
        out
    }

    /// Tell everybody about the violations of the worker's policies since
    /// the last call.
    fn report_violations(&self) {
        let s = &self.shared;
        let (Some(csp), Some(internals)) = (&s.client.csp, &self.internals) else {
            return;
        };
        if !csp.pending() {
            return;
        }
        let (notes, violations) = csp.take();
        for note in notes {
            s.console(4, note);
        }
        let mut reports = Vec::new();
        for violation in &violations {
            if let Some(message) = &violation.message {
                let level = if violation.policy.report_only { 2 } else { 4 };
                s.console(level, message.clone());
            }
            reports.extend(csp.reports(violation, &s.url));
        }
        lumen_common::csp::send_reports(s.services.fetcher.clone(), s.client.clone(), reports);
        self.context.with(|ctx| {
            let Ok(i) = internals.clone().restore(&ctx) else {
                return;
            };
            for violation in &violations {
                let url = s.url.as_str();
                match crate::csp::event_init(&ctx, violation, csp.status(), url) {
                    Ok(args) => {
                        self.call::<_, ()>(&ctx, &i, "cspViolation", args);
                    }
                    Err(e) => self.report_error(&ctx, &i, e),
                }
            }
            self.settle(&ctx, &i);
        });
    }

    /// Publish the heap size. The engine walks every object for it, so a busy
    /// worker spends at most a twentieth of its time here.
    fn measure_heap(&self) {
        let start = Instant::now();
        if start < self.next_measure.get() {
            return;
        }
        self.heap.store(
            usize::try_from(self._runtime.memory_usage().malloc_size).unwrap_or(0)
                + self.shared.children.borrow().heap_bytes(),
            Ordering::Relaxed,
        );
        self.next_measure.set(Instant::now() + start.elapsed() * 20);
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
                .error(format!("Uncaught {other}"), String::new()),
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
                );
            }
            return;
        }
        if self
            .call::<_, ()>(ctx, i, "reportValue", (v.clone(),))
            .is_none()
        {
            let _ = ctx.catch();
            // (The page that owns the worker gets this.)
            let message = match crate::muted::text(&v, false) {
                Some(_) => "Script error.".to_owned(),
                None => format!("Uncaught {}", crate::muted::describe(&v)),
            };
            s.error(message, String::new());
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
            s.deadline.set(s.due());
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
        for p in std::mem::take(&mut *s.handled.borrow_mut()) {
            if let Ok(p) = p.restore(ctx) {
                self.call::<_, ()>(ctx, i, "rejectionHandled", (p,));
            }
        }
        self.drain(ctx, i);
    }

    /// Deliver finished network requests (worker-internal fetches).
    fn deliver_network<'js>(&self, ctx: &Ctx<'js>, i: &Object<'js>) {
        let s = &self.shared;
        loop {
            let Ok(done) = s.net.borrow().rx.try_recv() else {
                break;
            };
            let started = s.net.borrow_mut().finished(&done);
            for (id, plan) in started.fetches {
                spawn_fetch(&**s, id, plan);
            }
            for (id, plan, tx) in started.streams {
                spawn_stream(&**s, id, plan, tx);
            }
            if done.finished {
                continue;
            }
            if s.net.borrow_mut().cancelled.remove(&done.id) {
                continue;
            }
            if let Err(e) = &done.result
                && e != POLICY_REFUSAL
            {
                for line in e.split('\n') {
                    s.console(4, line.to_owned());
                }
            }
            match net_result(ctx, &**s, done.result) {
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

    /// Deliver streaming fetch heads (the script pulls the chunks).
    fn deliver_heads<'js>(&self, ctx: &Ctx<'js>, i: &Object<'js>) {
        let s = &self.shared;
        while !s.interrupted.get() {
            let Some((id, head)) = s.net.borrow_mut().next_head() else {
                break;
            };
            match head.map(|head| stream_head_result(ctx, &head)) {
                Ok(Ok(obj)) => {
                    self.call::<_, ()>(ctx, i, "netHead", (id, obj));
                }
                Ok(Err(e)) => self.report_error(ctx, i, e),
                Err(message) => {
                    if message != POLICY_REFUSAL {
                        s.console(4, message);
                    }
                    self.call::<_, ()>(ctx, i, "netFail", (id,));
                }
            }
            self.drain(ctx, i);
        }
    }

    fn deliver_sockets<'js>(&self, ctx: &Ctx<'js>, i: &Object<'js>) {
        let s = &self.shared;
        while !s.interrupted.get() {
            let Some((name, args)) = crate::socket::next_call(ctx, &mut s.sockets.borrow_mut())
            else {
                break;
            };
            match args {
                Ok(args) => {
                    self.call::<_, ()>(ctx, i, name, (Rest(args),));
                }
                Err(e) => self.report_error(ctx, i, e),
            }
            self.drain(ctx, i);
        }
    }

    fn run_timers<'js>(&self, ctx: &Ctx<'js>, i: &Object<'js>, now: Instant) {
        let s = &self.shared;
        let limit = s.timers.borrow().seq();
        loop {
            if s.interrupted.get() {
                break;
            }
            let Some(timer) = s.timers.borrow_mut().pop_due(now, limit, Pace::Full) else {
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

/// A `data:` script URL's MIME type and text.
fn data_url_script(url: &Url) -> std::result::Result<(String, String), String> {
    let invalid = || "invalid data: URL".to_owned();
    let rest = url.as_str().strip_prefix("data:").ok_or_else(invalid)?;
    let (meta, data) = rest.split_once(',').ok_or_else(invalid)?;
    let (mime, bytes) = match meta.strip_suffix(";base64") {
        Some(mime) => (mime, crate::base64::decode(data).ok_or_else(invalid)?),
        None => (meta, percent_decode(data).into_bytes()),
    };
    Ok((
        mime.to_owned(),
        String::from_utf8_lossy(&bytes).into_owned(),
    ))
}

/// The lowercase MIME essence of a `Content-Type` value.
pub(crate) fn essence(content_type: &str) -> String {
    let essence = content_type.split(';').next().unwrap_or("");
    essence.trim().to_ascii_lowercase()
}

/// A JavaScript MIME type (MIME Sniffing §4.6).
pub(crate) fn is_js_mime(essence: &str) -> bool {
    let Some((kind, subtype)) = essence.split_once('/') else {
        return false;
    };
    match kind {
        "application" => matches!(
            subtype,
            "ecmascript" | "javascript" | "x-ecmascript" | "x-javascript"
        ),
        "text" => matches!(
            subtype,
            "ecmascript"
                | "javascript"
                | "javascript1.0"
                | "javascript1.1"
                | "javascript1.2"
                | "javascript1.3"
                | "javascript1.4"
                | "javascript1.5"
                | "jscript"
                | "livescript"
                | "x-ecmascript"
                | "x-javascript"
        ),
        _ => false,
    }
}

fn is_json_mime(essence: &str) -> bool {
    matches!(essence, "application/json" | "text/json") || essence.ends_with("+json")
}

/// MIME types Chrome refuses for any classic script; other ones (`text/html`,
/// `text/plain`, none at all) still start a same-origin classic worker, but
/// never an `importScripts()` or module script.
fn is_blocked_script_mime(essence: &str) -> bool {
    ["audio/", "image/", "video/"]
        .iter()
        .any(|kind| essence.starts_with(kind))
        || essence == "text/csv"
}

fn wrong_mime(essence: &str) -> String {
    format!("MIME type ('{essence}') is not executable")
}

pub(crate) fn script_text(body: &[u8]) -> String {
    String::from_utf8_lossy(strip_bom(body)).into_owned()
}

/// A fetched classic script.
struct Classic {
    text: String,
    /// The URL that answered.
    url: Url,
    /// MIME essence.
    mime: String,
    /// Its errors are not for the page (an opaque response).
    muted: bool,
    status: u16,
    headers: Vec<(String, String)>,
}

/// Fetch a classic script; `directive`: the one of a content security policy
/// that decides.
fn fetch_classic(
    services: &lumen_common::EngineServices,
    client: &Client,
    mode: Mode,
    directive: Directive,
    url: &Url,
) -> std::result::Result<Classic, String> {
    let mut request = Request::from_client(url.clone(), Destination::Script, client);
    request.mode = mode;
    request.amend_checks(|check| check.directive = directive);
    if url.scheme() == "data" {
        request.check_policies().map_err(|e| e.to_string())?;
        let (mime, text) = data_url_script(url)?;
        return Ok(Classic {
            text,
            url: url.clone(),
            mime: essence(&mime),
            muted: false,
            status: 200,
            headers: Vec::new(),
        });
    }
    let response = services
        .fetcher
        .fetch(&request)
        .map_err(|e| e.to_string())?;
    if !response.is_success() {
        return Err(format!("HTTP status {}", response.status));
    }
    let mime = essence(response.header("content-type").unwrap_or(""));
    let muted = response.tainting.is_opaque();
    Ok(Classic {
        text: script_text(&response.body),
        url: response.url,
        mime,
        muted,
        status: response.status,
        headers: response.headers,
    })
}

/// Fetch the script a worker is constructed with, on the calling thread. The
/// constructor checked the origin of `url` ([`script_url`]); the request mode
/// keeps redirects in it.
fn fetch_top_script(
    services: &lumen_common::EngineServices,
    client: &Client,
    url: &Url,
    module: bool,
) -> std::result::Result<TopScript, String> {
    let script = fetch_classic(
        services,
        client,
        Mode::SameOrigin,
        Directive::WorkerSrc,
        url,
    )?;
    let mime = &script.mime;
    let network = matches!(url.scheme(), "http" | "https");
    if (network && is_blocked_script_mime(mime)) || (module && !is_js_mime(mime)) {
        return Err(wrong_mime(mime));
    }
    let csp = if network {
        Csp::of_response(&script.headers, &script.url, script.status)
    } else {
        client.csp.as_ref().map(|csp| csp.inherited())
    };
    Ok(TopScript::new(script.text, script.url, csp.map(Arc::new)))
}

/// Fetch an `importScripts()` script and whether its errors are muted: any
/// origin, but only a JavaScript MIME type.
fn fetch_import(shared: &WorkerShared, url: &Url) -> std::result::Result<(String, bool), String> {
    let script = fetch_classic(
        &shared.services,
        &shared.client,
        Mode::NoCors,
        Directive::ScriptSrcElem,
        url,
    )?;
    if matches!(url.scheme(), "http" | "https") && !is_js_mime(&script.mime) {
        return Err(wrong_mime(&script.mime));
    }
    Ok((script.text, script.muted))
}

fn module_fetch_context(shared: &WorkerShared) -> crate::modprefetch::FetchContext {
    crate::modprefetch::FetchContext {
        client: shared.client.clone(),
        base: shared.url.clone(),
        fetcher: shared.services.fetcher.clone(),
        integrity: Arc::default(),
    }
}

/// Fetch an imported module (also `audioWorklet.addModule`): CORS applies to
/// other origins, and the MIME type must match the import.
pub(crate) fn fetch_module(
    shared: &WorkerShared,
    url: &Url,
    json: bool,
) -> std::result::Result<String, String> {
    let (source, mime) = match url.scheme() {
        "data" | "blob" => {
            let script = fetch_classic(
                &shared.services,
                &shared.client,
                Mode::Cors,
                Directive::ScriptSrcElem,
                url,
            )?;
            (script.text, script.mime)
        }
        _ => {
            let cx = module_fetch_context(shared);
            let prefetch = &shared.module_prefetch;
            let module = prefetch
                .take(url.as_str())
                .unwrap_or_else(|| crate::modprefetch::fetch(&cx, url.as_str(), ""))?;
            if !json {
                prefetch.prefetch_imports(&cx, url.as_str(), &module.source, "");
            }
            (module.source, module.mime)
        }
    };
    let ok = if json {
        is_json_mime(&mime)
    } else {
        is_js_mime(&mime)
    };
    if ok {
        Ok(source)
    } else {
        Err(wrong_mime(&mime))
    }
}

impl NetRealm for WorkerShared {
    fn services(&self) -> &lumen_common::EngineServices {
        &self.services
    }

    fn net(&self) -> &RefCell<NetState> {
        &self.net
    }

    fn bodies(&self) -> &RefCell<HashMap<u32, Vec<u8>>> {
        &self.bodies
    }

    fn store_body(&self, body: Vec<u8>) -> u32 {
        let id = self.next_body.get();
        self.next_body.set(id.wrapping_add(1).max(1));
        self.bodies.borrow_mut().insert(id, body);
        id
    }

    fn sockets(&self) -> &RefCell<SocketState> {
        &self.sockets
    }

    fn waker(&self) -> Option<Arc<dyn Fn() + Send + Sync>> {
        Some(self.local_wake.clone())
    }

    fn client(&self) -> Client {
        self.client.clone()
    }

    fn plan(&self, request: ScriptRequest) -> std::result::Result<Request, String> {
        net::plan(&self.client, &self.url, request)
    }

    fn blob(&self, href: &str) -> Option<ScriptResponse> {
        net::fetch_blob(&*self.services.fetcher, &self.client, href)
    }

    fn paused<T>(&self, f: impl FnOnce() -> T) -> T {
        let armed = self.deadline.take();
        let out = f();
        if armed.is_some() {
            self.deadline.set(self.due());
        }
        out
    }

    fn console_error(&self, text: &str) {
        self.console(4, text.to_owned());
    }
}

/// Build the worker-native object `W`.
fn install_worker<'js>(ctx: &Ctx<'js>, s: &Rc<WorkerShared>) -> Result<Object<'js>> {
    let n = crate::natives::private_object(ctx)?;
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
    crate::csp::install(ctx, &n, &s.gate)?;
    {
        let sh = s.clone();
        n.set(
            "trustedRequired",
            Function::new(ctx.clone(), move || {
                crate::natives::Nullable(sh.trusted_policy().required_by)
            })?,
        )?;
    }
    {
        let sh = s.clone();
        n.set(
            "trusted",
            Function::new(ctx.clone(), move |ctx: Ctx<'js>| -> Result<Object<'js>> {
                crate::trusted::install_types(&ctx, sh.trusted_policy(), &sh.gate)
            })?,
        )?;
    }
    {
        let sh = s.clone();
        n.set(
            "trustedViolation",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, policy: String, kind: String, sample: String, name: String| {
                    if let Some(csp) = &sh.client.csp {
                        let at = sh.gate.caller(&ctx);
                        crate::trusted::report(csp, &policy, &kind, sample, &name, at, None);
                    }
                },
            )?,
        )?;
    }
    def!("postMessage", |sh, wire: String| {
        sh.send(FromWorker::Message(Parcel::new(&sh.hub, wire)));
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
                   stack: String| {
        sh.send(FromWorker::Error {
            message,
            filename,
            line,
            col,
            stack,
        });
    });
    // WebAssembly in the worker realm: same natives as the document.
    {
        let sh = s.clone();
        n.set(
            "wasm",
            Function::new(ctx.clone(), move |ctx: Ctx<'js>| -> Result<Object<'js>> {
                let may_wait = sh.may_wait();
                crate::wasm::install_with(&ctx, sh.over.clone(), may_wait).map(|(n, _)| n)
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
                let (page, worker) = (sh.clone(), sh.clone());
                crate::canvas::install_worker(
                    &ctx,
                    &sh.services,
                    sh.canvas_handles.clone(),
                    Rc::new(move || page.wake_page()),
                    Rc::new(move || worker.fonts.get()),
                )
            })?,
        )?;
    }
    // `self.fonts`: as a document's, but without `@font-face` rules.
    {
        let sh = s.clone();
        n.set(
            "fontFaceUrls",
            Function::new(ctx.clone(), move |body: String| {
                natives::font_face_urls(&sh.services, &body, &sh.url)
            })?,
        )?;
        let sh = s.clone();
        n.set(
            "addFontFace",
            Function::new(ctx.clone(), move |body: String, data: Value<'js>| -> bool {
                let face = sh.services.style.parse_font_face(&body, &sh.url);
                let (Some(face), Some(data)) = (face, natives::js_bytes(data)) else {
                    return false;
                };
                if sh.fonts.get() == FontScope::NONE {
                    sh.fonts.set(FontScope::new_unique());
                }
                let text = &sh.services.text;
                text.register_web_font(sh.fonts.get(), &face, data).is_ok()
            })?,
        )?;
        for name in ["cssFontFaces", "matchFontFaces"] {
            n.set(name, Function::new(ctx.clone(), Vec::<u32>::new)?)?;
        }
    }
    // WebCodecs (the `codecs` chunk).
    {
        let sh = s.clone();
        n.set(
            "codecs",
            Function::new(ctx.clone(), move |ctx: Ctx<'js>| -> Result<Object<'js>> {
                let worker = sh.clone();
                let realm = crate::codecs::Realm {
                    services: sh.services.clone(),
                    hub: sh.hub.clone(),
                    id: Rc::new(move || worker.hub_realm()),
                    handles: sh.canvas_handles.clone(),
                    page: None,
                };
                crate::codecs::install(&ctx, realm)
            })?,
        )?;
    }
    // WebGL on the same canvases.
    {
        let sh = s.clone();
        n.set(
            "webgl",
            Function::new(ctx.clone(), move |ctx: Ctx<'js>| -> Result<Object<'js>> {
                let realm = crate::webgl::Realm {
                    gl: RefCell::default(),
                    canvas: sh.services.canvas.clone(),
                    handles: sh.canvas_handles.clone(),
                    deadline: sh.deadline.clone(),
                    pace: Default::default(),
                    host: Box::new(sh.clone()),
                };
                crate::webgl::install(&ctx, realm)
            })?,
        )?;
    }
    def!("setTimer", |sh, delay: f64, repeat: bool| -> u32 {
        sh.timers.borrow_mut().add(Instant::now(), delay, repeat)
    });
    def!("clearTimer", |sh, id: f64| {
        // (Any number may come, and only those of timers mean something.)
        if id >= 1.0 && id <= f64::from(u32::MAX) {
            sh.timers.borrow_mut().clear(id as u32);
        }
    });
    n.set(
        "fixInterface",
        Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>, object: Value<'js>, is_ctor: bool| {
                crate::realm::fix_interface(&ctx, &object, is_ctor, false)
            },
        )?,
    )?;
    n.set(
        "member",
        Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>, func: Value<'js>, home: Value<'js>, promise: bool| {
                crate::realm::mark_member(&ctx, &func, &home, promise)
            },
        )?,
    )?;
    def!("now", |sh| crate::shared::coarse_ms(
        sh.time_origin.elapsed()
    ));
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
    crate::decoder::install(ctx, &n)?;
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
    def!("origin", |sh| sh.client.initiator.serialized());
    {
        let sh = s.clone();
        n.set(
            "importScript",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, href: String| -> Result<()> {
                    let error = |name: &str, what: String| {
                        Exception::throw_dom(
                            &ctx,
                            name,
                            &format!(
                                "Failed to execute 'importScripts' on 'WorkerGlobalScope': {what}"
                            ),
                        )
                    };
                    let url = sh
                        .url
                        .join(&href)
                        .or_else(|_| Url::parse(&href))
                        .map_err(|_| {
                            error("SyntaxError", format!("The URL '{href}' is invalid."))
                        })?;
                    let failed = || {
                        error(
                            "NetworkError",
                            format!("The script at '{url}' failed to load."),
                        )
                    };
                    let (source, muted) = sh.paused(|| fetch_import(&sh, &url)).map_err(|e| {
                        if e != POLICY_REFUSAL {
                            sh.console(4, format!("importScripts('{url}'): {e}"));
                        }
                        failed()
                    })?;
                    // What went wrong in another origin's script stays there.
                    if muted {
                        crate::muted::mute(&ctx, url.as_str())?;
                    }
                    let mut opts = EvalOptions::default();
                    opts.strict = false;
                    opts.filename = Some(url.as_str().to_owned());
                    match ctx.eval_with_options::<Value, _>(source, opts) {
                        Err(rquickjs::Error::Exception) if muted => {
                            let _ = ctx.catch();
                            Err(failed())
                        }
                        other => other.map(drop),
                    }
                },
            )?,
        )?;
    }
    n.set(
        "errorInfo",
        Function::new(ctx.clone(), |e: Value<'js>| crate::muted::info(&e))?,
    )?;
    n.set(
        "mutedText",
        Function::new(ctx.clone(), |e: Value<'js>| {
            crate::natives::Nullable(crate::muted::text(&e, false))
        })?,
    )?;
    n.set(
        "part",
        Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>,
             name: String,
             before: String,
             after: String,
             internals: Object<'js>,
             natives: Object<'js>|
             -> Result<Object<'js>> {
                let source = natives::part_text(&name, &before, &after)
                    .ok_or_else(|| Exception::throw_type(&ctx, &format!("unknown part {name}")))?;
                let part = crate::code::OwnFile {
                    name: &name,
                    id: crate::code::id_of(&source),
                    text: &|| source.as_str().into(),
                    strict: false,
                };
                natives::run_private(&ctx, None, &part, internals, natives)
            },
        )?,
    )?;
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
        let sh = s.clone();
        n.set(
            "powerEfficient",
            Function::new(ctx.clone(), move |mime: String| -> bool {
                sh.services.media.power_efficient(&mime)
            })?,
        )?;
    }
    n.set(
        "chunk",
        Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>,
             name: String,
             internals: Object<'js>,
             natives: Object<'js>|
             -> Result<Object<'js>> {
                natives::eval_chunk(&ctx, None, &name, internals, natives)
            },
        )?,
    )?;
    {
        let sh = s.clone();
        n.set(
            "meta",
            Function::new(ctx.clone(), move |ctx: Ctx<'js>| -> Result<Array<'js>> {
                let a = Array::new(ctx.clone())?;
                a.set(0, sh.url.as_str().to_owned())?;
                a.set(
                    1,
                    match sh.origin.storage() {
                        Some(origin) if origin != "file://" => origin,
                        _ => "null",
                    },
                )?;
                a.set(2, sh.name.clone())?;
                a.set(3, sh.user_agent.clone())?;
                a.set(
                    4,
                    std::thread::available_parallelism().map_or(4, |n| n.get() as u32),
                )?;
                a.set(5, sh.module)?;
                let kind = match (&sh.sw, &sh.worklet) {
                    (Some(_), _) => "service",
                    (_, Some(_)) => "worklet",
                    _ if sh.shared => "shared",
                    _ => "dedicated",
                };
                a.set(6, kind)?;
                a.set(7, sh.secure)?;
                a.set(8, crate::natives::device_memory())?;
                a.set(9, sh.isolated)?;
                Ok(a)
            })?,
        )?;
    }
    natives::install_net(ctx, &n, s)?;
    natives::install_codecs(ctx, &n)?;
    natives::install_webcrypto(ctx, &n)?;
    {
        let sh = s.clone();
        n.set(
            "ws",
            Function::new(ctx.clone(), move |ctx: Ctx<'js>| {
                crate::socket::install(&ctx, &sh)
            })?,
        )?;
    }
    def!(
        "blobRegister",
        |sh, url: String, content_type: String, value: Value<'js>| {
            if let Ok(url) = Url::parse(&url) {
                let bytes = natives::js_bytes(value).unwrap_or_default();
                sh.services
                    .fetcher
                    .register_blob(&url, &content_type, bytes);
            }
        }
    );
    def!("blobRevoke", |sh, url: String| {
        if let Ok(url) = Url::parse(&url) {
            sh.services.fetcher.revoke_blob(&url);
        }
    });
    def!("language", |sh| {
        let _ = &sh;
        crate::intl::system_locale()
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
        Rc::new(move || sh.origin.clone()) as Rc<dyn Fn() -> OriginKey>
    };
    let storage_origin = {
        let sh = s.clone();
        Rc::new(move || sh.origin.storage().map(str::to_owned)) as Rc<dyn Fn() -> Option<String>>
    };
    crate::storage::install_natives(ctx, &n, &s.storage, storage_origin)?;
    install_messaging(ctx, &n, s.hub.clone(), realm, origin)?;
    Ok(n)
}

/// Makes `SharedArrayBuffer` of a new realm of an isolated document one that
/// workers can have, and a property of `globalThis` again (the realms'
/// scripts take it away).
pub(crate) fn show_shared_buffers(ctx: &Ctx<'_>) -> Result<()> {
    crate::wasm_abi::share_buffers(ctx);
    let class = crate::wasm_abi::shared_class(ctx)?;
    let property = Property::from(class).writable().configurable();
    ctx.globals().prop("SharedArrayBuffer", property)
}

/// Cross-realm `MessagePort`/`BroadcastChannel` natives shared by the page
/// and worker realms.
fn install_messaging<'js>(
    ctx: &Ctx<'js>,
    n: &Object<'js>,
    hub: Arc<crate::hub::Hub>,
    realm: Rc<dyn Fn() -> u64>,
    origin: Rc<dyn Fn() -> OriginKey>,
) -> Result<()> {
    n.set(
        "detach",
        Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>, value: Value<'js>| -> Result<()> {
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
    n.set(
        "isPinned",
        Function::new(ctx.clone(), |value: Value<'js>| {
            crate::wasm_abi::is_pinned(&value)
        })?,
    )?;
    n.set(
        "sharedSend",
        Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>, value: Value<'js>, ticket: String, most: f64| {
                crate::wasm_abi::send_shared(&ctx, &value, ticket, most as usize)
            },
        )?,
    )?;
    n.set(
        "sharedTake",
        Function::new(ctx.clone(), |ctx: Ctx<'js>, ticket: String| {
            crate::wasm_abi::take_shared(&ctx, &ticket)
        })?,
    )?;
    n.set(
        "toBase64",
        Function::new(ctx.clone(), |value: Value<'js>| -> String {
            crate::base64::encode(&natives::js_bytes(value).unwrap_or_default())
        })?,
    )?;
    n.set(
        "fromBase64",
        Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>, text: String| -> Result<ArrayBuffer<'js>> {
                let bytes = crate::base64::decode(&text)
                    .ok_or_else(|| Exception::throw_type(&ctx, "invalid clone data"))?;
                ArrayBuffer::new(ctx, bytes)
            },
        )?,
    )?;
    n.set(
        "isProxy",
        Function::new(ctx.clone(), |value: Value<'js>| natives::is_proxy(&value))?,
    )?;
    for (name, plain) in [
        ("plainWire", crate::realm::Plain::Wire),
        ("plainClone", crate::realm::Plain::Clone),
        ("plainRead", crate::realm::Plain::Read),
    ] {
        n.set(
            name,
            Function::new(ctx.clone(), move |value: Value<'js>| plain.run(&value))?,
        )?;
    }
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
                hub.post(realm(), port, Parcel::new(&hub, wire));
            })?,
        )?;
    }
    n.set("ticket", Function::new(ctx.clone(), crate::hub::ticket)?)?;
    {
        let (hub, realm) = (hub.clone(), realm.clone());
        n.set(
            "portMove",
            Function::new(ctx.clone(), move |port: u64, ticket: String| {
                hub.move_port(realm(), port, ticket)
            })?,
        )?;
    }
    {
        let (hub, realm) = (hub.clone(), realm.clone());
        n.set(
            "portBind",
            Function::new(ctx.clone(), move |ticket: String| {
                hub.bind_port(realm(), &ticket).unwrap_or(0)
            })?,
        )?;
    }
    {
        let hub = hub.clone();
        n.set(
            "discard",
            Function::new(ctx.clone(), move |packed: String| {
                drop(Parcel::new(&hub, packed));
            })?,
        )?;
    }
    {
        let (hub, realm) = (hub.clone(), realm.clone());
        n.set(
            "portStart",
            Function::new(ctx.clone(), move |port: u64| hub.start_port(realm(), port))?,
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
        let (hub, realm) = (hub.clone(), realm.clone());
        n.set(
            "broadcastCreate",
            Function::new(ctx.clone(), move |name: String| {
                hub.subscribe(realm(), origin().as_str().to_owned(), name)
            })?,
        )?;
    }
    {
        let (hub, realm) = (hub.clone(), realm.clone());
        n.set(
            "broadcastPost",
            Function::new(ctx.clone(), move |sub: u64, wire: String| {
                hub.broadcast(realm(), sub, wire);
            })?,
        )?;
    }
    {
        let (hub, realm) = (hub.clone(), realm.clone());
        n.set(
            "broadcastClose",
            Function::new(ctx.clone(), move |sub: u64| hub.unsubscribe(realm(), sub))?,
        )?;
    }
    Ok(())
}

/// The `Worker` natives available inside a worker realm (nested workers).
fn install_child_workers<'js>(ctx: &Ctx<'js>, s: &Rc<WorkerShared>) -> Result<Object<'js>> {
    let n = crate::natives::private_object(ctx)?;
    {
        let sh = s.clone();
        n.set(
            "create",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, input: String, module: bool, name: String| -> Result<u32> {
                    let url = script_url(
                        &ctx,
                        "Worker",
                        sh.url.join(&input).or_else(|_| Url::parse(&input)).ok(),
                        &input,
                        &sh.url.origin(),
                    )?;
                    let options = WorkerOptions {
                        source: preload_blob(&sh.services, &sh.client, &url, module),
                        origin: worker_origin(&url, sh.origin.clone()),
                        url,
                        module,
                        name,
                        client: sh.client.clone(),
                        secure: sh.secure,
                        isolated: sh.isolated,
                        user_agent: sh.user_agent.clone(),
                        caches: sh.caches.clone(),
                        limits: sh.limits,
                        waker: sh.waker.clone(),
                        tab: sh.tab,
                        hub: sh.hub.clone(),
                        storage: sh.storage.clone(),
                        shared: false,
                        sw: None,
                    };
                    let queue = sh.queue.clone();
                    sh.children
                        .borrow_mut()
                        .create(options, sh.services.clone(), |id| {
                            Arc::new(move |event| {
                                let _ = queue.send(ToWorker::Child(id, event));
                            })
                        })
                        .map_err(|e| Exception::throw_dom(&ctx, "NetworkError", &e))
                },
            )?,
        )?;
    }
    {
        let sh = s.clone();
        n.set(
            "post",
            Function::new(ctx.clone(), move |id: u32, wire: String| {
                sh.children.borrow().post(id, Parcel::new(&sh.hub, wire));
            })?,
        )?;
    }
    {
        let sh = s.clone();
        n.set(
            "terminate",
            Function::new(ctx.clone(), move |id: u32| {
                sh.children.borrow_mut().remove(id);
            })?,
        )?;
    }
    let realm = {
        let sh = s.clone();
        Rc::new(move || sh.hub_realm()) as Rc<dyn Fn() -> u64>
    };
    let origin = {
        let sh = s.clone();
        Rc::new(move || sh.origin.clone()) as Rc<dyn Fn() -> OriginKey>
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
        ctx: &Ctx<'js>,
        base: &str,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<String> {
        // A bare specifier would need an import map, which workers lack.
        let relative = ["/", "./", "../"].iter().any(|p| name.starts_with(p));
        let url = if relative {
            Url::parse(base)
                .unwrap_or_else(|_| self.base.clone())
                .join(name)
        } else {
            Url::parse(name)
        };
        url.map(Into::into).map_err(|_| {
            Exception::throw_type(
                ctx,
                &format!(
                    "Failed to resolve module specifier \"{name}\". Relative references must start with either \"/\", \"./\", or \"../\"."
                ),
            )
        })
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
        let fetched = Url::parse(name).map_err(|e| e.to_string()).and_then(|url| {
            self.shared
                .paused(|| fetch_module(&self.shared, &url, json))
        });
        let source = fetched.map_err(|e| {
            let message = format!("Failed to load module script '{name}': {e}");
            *self.shared.load_failed.borrow_mut() = Some(message.clone());
            self.shared.console(4, message);
            Exception::throw_type(
                ctx,
                &format!("Failed to fetch dynamically imported module: {name}"),
            )
        })?;
        let source = if json {
            // Parsed first: a JSON module must not run as code.
            ctx.json_parse(source.as_str())?;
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
