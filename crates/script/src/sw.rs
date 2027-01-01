//! Service Workers: registrations, lifecycle, fetch interception, client
//! messaging and the shared CacheStorage.
//!
//! A registration is a per-origin record (`scope`, `script_url`, module
//! flag) owned by the process-wide [`ServiceWorkers`] table
//! (`ScriptEngine::service_workers`). Its service worker runs on its own
//! thread with its own QuickJS realm, using the dedicated-worker machinery of
//! [`crate::worker`] plus the `swglobal` prelude chunk (`sw.js`): the
//! `install`/`activate`/`fetch`/`message` events, `registration`, `clients`,
//! `skipWaiting()` and `caches`. An idle worker (30 s without an event) is
//! stopped; the registration and the caches stay, and the next event starts
//! the script again (no second install), like browsers.
//!
//! [`ServiceWorkerFetcher`] wraps the process fetcher: navigation and
//! subresource requests whose client (the navigation URL, or a subresource's
//! referrer document) falls in an active registration's scope are handed to
//! that worker's `fetch` event; anything the event does not answer with
//! `respondWith` goes to the network.
//!
//! CacheStorage (`crate::cache_store`, in the engine's site storage) is
//! keyed by origin, so the page realm and its service workers share caches
//! (and a stopped worker's caches survive); with a profile directory the
//! caches persist across restarts. Registrations persist per profile in a
//! small TSV (`set_persist_path`).

mod host;

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use lumen_common::EngineServices;
use lumen_common::Url;
use lumen_common::csp::{Csp, Directive};
use lumen_common::fetch::method_name;
use lumen_common::msg::TabId;
use lumen_common::net::{
    CacheMode, Client, Credentials, Destination, EventSourceConn, EventSourceRequest, FetchStream,
    Fetcher, Method, Mode, Request, Response, ResponseHead, Tainting, WebSocketConn,
    WebSocketRequest,
};
use rquickjs::{Array, ArrayBuffer, Ctx, Exception, Function, Object, Result, Value};

use lumen_common::disk::disk;

use crate::hub::{OriginKey, Parcel};
use crate::natives::{Nullable, js_bytes};
use crate::shared::Shared;
use crate::worker::{self, FromWorker, ToWorker, WorkerOptions};

pub use host::ServiceWorkerHost;

/// How long a service worker may take to answer a `fetch` event before the
/// request falls back to the network (a hung worker must not hang the page).
const FETCH_TIMEOUT: Duration = Duration::from_secs(15);
/// How long `register()`/`update()` waits for the script to be fetched and
/// evaluated (the page thread blocks on this, like a synchronous fetch).
const START_TIMEOUT: Duration = Duration::from_secs(20);
/// Idle workers stop after this long without an event (memory).
pub(crate) const IDLE: Duration = Duration::from_secs(30);

// ---------------------------------------------------------------------------
// Registrations.
// ---------------------------------------------------------------------------

/// `ServiceWorker.state` of a registration's worker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Installing,
    Installed,
    Activating,
    Activated,
    Redundant,
}

impl Phase {
    fn as_str(self) -> &'static str {
        match self {
            Phase::Installing => "installing",
            Phase::Installed => "installed",
            Phase::Activating => "activating",
            Phase::Activated => "activated",
            Phase::Redundant => "redundant",
        }
    }
}

struct RegState {
    script_url: Url,
    module: bool,
    /// The text the current worker runs (`None`: restored, not fetched yet);
    /// `update()` compares.
    source: Option<Script>,
    /// Counts the workers this registration had: each is its own
    /// `ServiceWorker` object.
    version: u32,
    phase: Phase,
    /// A worker of this registration was activated: it controls clients.
    active: bool,
    runtime: Option<Arc<SwRuntime>>,
    /// The activated worker a new one is replacing: it comes back when the
    /// new one fails.
    previous: Option<Replaced>,
    /// `register()` calls answered when the started worker evaluated.
    jobs: Vec<Job>,
    preload: host::Preload,
}

/// A worker's script, module flag, text and version.
type Replaced = (Url, bool, Option<Script>, u32);

/// A fetched worker script.
#[derive(Clone)]
struct Script {
    text: String,
    /// The headers of its response that make the worker's content security
    /// policies.
    policies: Vec<(String, String)>,
}

/// A `register()`/`update()` call: the client and its id for the promise.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Job {
    client: u32,
    id: u32,
}

/// Why `register()` rejects: exception name and message.
type Rejection = (&'static str, String);

/// A live worker thread of one registration.
pub(crate) struct SwRuntime {
    tx: Sender<ToWorker>,
    terminate: Arc<std::sync::atomic::AtomicBool>,
}

impl SwRuntime {
    fn stop(&self) {
        self.terminate.store(true, Ordering::Relaxed);
        let _ = self.tx.send(ToWorker::Terminate);
    }
}

impl Drop for SwRuntime {
    fn drop(&mut self) {
        self.stop();
    }
}

impl std::fmt::Debug for SwRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SwRuntime { .. }")
    }
}

pub(crate) struct Registration {
    pub id: u32,
    pub origin: String,
    pub scope: Url,
    manager: Weak<ServiceWorkers>,
    state: Mutex<RegState>,
    /// Serializes starts of the runtime.
    start_lock: Mutex<()>,
}

impl std::fmt::Debug for Registration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Registration")
            .field("id", &self.id)
            .field("scope", &self.scope.as_str())
            .finish_non_exhaustive()
    }
}

impl Registration {
    fn new(
        manager: Weak<ServiceWorkers>,
        id: u32,
        origin: String,
        script_url: Url,
        scope: Url,
        module: bool,
    ) -> Registration {
        Registration {
            id,
            origin,
            scope,
            manager,
            state: Mutex::new(RegState {
                script_url,
                module,
                source: None,
                version: 0,
                phase: Phase::Redundant,
                active: false,
                runtime: None,
                previous: None,
                jobs: Vec::new(),
                preload: host::Preload::default(),
            }),
            start_lock: Mutex::new(()),
        }
    }

    /// Persisted registration restored at startup: considered activated so
    /// the first request in its scope starts the script (resume semantics).
    fn restored(
        manager: Weak<ServiceWorkers>,
        id: u32,
        origin: String,
        script_url: Url,
        scope: Url,
        module: bool,
    ) -> Registration {
        let reg = Registration::new(manager, id, origin, script_url, scope, module);
        {
            let mut st = reg.state();
            st.phase = Phase::Activated;
            st.active = true;
        }
        reg
    }

    fn state(&self) -> std::sync::MutexGuard<'_, RegState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn clear_runtime(&self, which: &Arc<SwRuntime>) {
        let mut st = self.state();
        if let Some(current) = &st.runtime
            && Arc::ptr_eq(current, which)
        {
            st.runtime = None;
        }
    }

    fn stop_runtime(&self) {
        let runtime = self.state().runtime.take();
        if let Some(runtime) = runtime {
            runtime.stop();
        }
    }

    /// The new worker failed: the one it was replacing stays (its script
    /// starts again for the next event). `false`: there was none.
    fn revert(&self) -> bool {
        let mut st = self.state();
        let Some((script_url, module, source, version)) = st.previous.take() else {
            return false;
        };
        st.script_url = script_url;
        st.module = module;
        st.source = source;
        st.version = version;
        st.phase = Phase::Activated;
        true
    }

    /// The live runtime, starting one (resume, no install) when the
    /// registration is installed but its worker was stopped.
    fn ensure_runtime(self: &Arc<Self>) -> Option<Arc<SwRuntime>> {
        let running = self.state().runtime.clone();
        if running.is_some() {
            return running;
        }
        self.start(None).ok()?;
        self.state().runtime.clone()
    }

    /// Start the worker thread; blocks until the script was evaluated (and,
    /// for a new worker, its `install` event dispatched). `fresh` holds the
    /// fetched script of a new worker, which installs and activates;
    /// otherwise the current one is resumed for an event.
    fn start(self: &Arc<Self>, fresh: Option<Script>) -> std::result::Result<(), Rejection> {
        let failed = |message: &str| ("TypeError", message.to_owned());
        let manager = self
            .manager
            .upgrade()
            .ok_or_else(|| failed("the service worker manager is gone"))?;
        let services = manager
            .worker_services()
            .ok_or_else(|| failed("service workers are not available"))?;
        let _guard = self.start_lock.lock().unwrap_or_else(|e| e.into_inner());
        // (Its own statement: the lock must be free again below.)
        let running = self.state().runtime.clone();
        if running.is_some() && fresh.is_none() {
            return Ok(());
        }
        let resume = fresh.is_none();
        let (script_url, module) = {
            let st = self.state();
            (st.script_url.clone(), st.module)
        };
        let source = match fresh {
            Some(source) => source,
            None => fetch_script(&services, &script_url, &self.scope)?,
        };
        let previous = {
            let mut st = self.state();
            st.source = Some(source.clone());
            if !resume {
                st.version = st.version.wrapping_add(1).max(1);
                st.phase = Phase::Installing;
            }
            st.runtime.take()
        };
        // A new worker replaces the old one.
        if let Some(previous) = previous {
            previous.stop();
        }
        let csp = Csp::of_response(&source.policies, &script_url, 200);
        let (to_tx, to_rx) = mpsc::channel();
        let (from_tx, from_rx) = mpsc::channel();
        let (start_tx, start_rx) = mpsc::channel();
        let terminate = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let options = WorkerOptions {
            source: Some(Ok(worker::TopScript::new(
                source.text,
                script_url.clone(),
                csp.map(Arc::new),
            ))),
            url: script_url.clone(),
            module,
            name: String::new(),
            client: Client::top(script_url.clone()),
            origin: OriginKey::tuple(self.origin.clone()),
            secure: true,
            isolated: false,
            user_agent: lumen_common::net::user_agent_for(&script_url).to_owned(),
            caches: Some(self.manager.clone()),
            limits: manager.limits,
            waker: None,
            tab: None,
            hub: manager.hub.clone(),
            storage: manager.storage.clone(),
            shared: false,
            sw: Some(SwInit {
                manager: self.manager.clone(),
                reg: self.id,
                origin: self.origin.clone(),
                scope: self.scope.clone(),
                resume,
                start: start_tx,
            }),
        };
        let runtime = Arc::new(SwRuntime {
            tx: to_tx.clone(),
            terminate: terminate.clone(),
        });
        // The monitor owns the event receiver for the lifetime of the thread
        // and identifies the runtime it belongs to (a fresh start replaces
        // the slot while the old thread finishes).
        {
            let reg = self.clone();
            let monitor_runtime = runtime.clone();
            let manager = Arc::downgrade(&manager);
            std::thread::Builder::new()
                .name(format!("lumen-sw-{}", self.id))
                .spawn(move || {
                    while let Ok(event) = from_rx.recv() {
                        let Some(manager) = manager.upgrade() else {
                            break;
                        };
                        manager.handle_event(&reg, &monitor_runtime, event);
                    }
                })
                .map_err(|e| failed(&format!("cannot start the service worker: {e}")))?;
        }
        {
            let heap = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let wake = to_tx.clone();
            let spawned = std::thread::Builder::new()
                .name(format!("lumen-sw-script-{}", self.id))
                .stack_size(worker::WORKER_STACK_SIZE)
                .spawn(move || {
                    let sink = Arc::new(move |event| {
                        let _ = from_tx.send(event);
                    });
                    worker::worker_main(options, services, sink, to_rx, terminate, wake, heap)
                });
            if let Err(e) = spawned {
                return Err(failed(&format!("cannot start the service worker: {e}")));
            }
        }
        self.state().runtime = Some(runtime.clone());
        let started = match start_rx.recv_timeout(START_TIMEOUT) {
            Ok(Ok(())) => return Ok(()),
            Ok(Err(e)) => e,
            Err(_) => "the service worker script did not start in time".to_owned(),
        };
        runtime.stop();
        self.clear_runtime(&runtime);
        Err(failed(&started))
    }

    /// What the page side needs of the registration and its worker:
    /// `[registration, scriptURL, scope, version, state]`.
    fn info(&self) -> Vec<String> {
        let st = self.state();
        vec![
            self.id.to_string(),
            st.script_url.as_str().to_owned(),
            self.scope.as_str().to_owned(),
            st.version.to_string(),
            st.phase.as_str().to_owned(),
        ]
    }
}

// ---------------------------------------------------------------------------
// Manager.
// ---------------------------------------------------------------------------

struct SwState {
    regs: Vec<Arc<Registration>>,
    next_reg: u32,
    clients: HashMap<u32, Weak<SwClient>>,
    next_client: u32,
}

/// A document's endpoint for service worker messages and control changes.
/// Registered when its realm starts if its origin has a registration, else
/// when it first touches `navigator.serviceWorker`.
pub(crate) struct SwClient {
    pub id: u32,
    /// `Client.id`.
    uuid: String,
    pub tab: Option<TabId>,
    /// In a frame.
    nested: bool,
    visible: AtomicBool,
    focused: AtomicBool,
    pub url: Url,
    /// Its [`address`] now (`pushState`): its requests are known by it.
    at: Mutex<String>,
    pub origin: String,
    queue: Mutex<Vec<ClientMsg>>,
    waker: Option<Arc<dyn Fn() + Send + Sync>>,
    manager: Weak<ServiceWorkers>,
}

/// An event for a document's `navigator.serviceWorker` objects; `info` is
/// [`Registration::info`] when it was sent.
#[derive(Debug)]
pub(crate) enum ClientMsg {
    /// The service worker posted a message.
    Message { info: Vec<String>, wire: Parcel },
    /// The registration controls the document now.
    Controller { info: Vec<String> },
    /// Its worker changed state (or a new one is installing).
    State { info: Vec<String> },
    /// The worker a `Done` introduced can be announced (`updatefound`).
    Found { info: Vec<String> },
    /// `WindowClient.navigate()`.
    Navigate { url: String },
    /// A `register()`/`update()` promise resolves.
    Done { info: Vec<String>, job: u32 },
    Rejected {
        job: u32,
        name: &'static str,
        message: String,
    },
}

impl SwClient {
    /// What `clients` in a worker knows of it.
    fn row(&self) -> Vec<String> {
        let flag = |flag: &AtomicBool| u8::from(flag.load(Ordering::Relaxed)).to_string();
        vec![
            self.id.to_string(),
            self.uuid.clone(),
            self.url.as_str().to_owned(),
            if self.nested { "nested" } else { "top-level" }.to_owned(),
            flag(&self.visible),
            flag(&self.focused),
        ]
    }

    /// Its document is at `url`.
    pub(crate) fn moved(&self, url: &Url) {
        let mut at = self.at.lock().unwrap();
        if *at != address(url) {
            address(url).clone_into(&mut at);
        }
    }

    pub(crate) fn set_view(&self, visible: bool, focused: bool) {
        self.visible.store(visible, Ordering::Relaxed);
        self.focused.store(focused, Ordering::Relaxed);
    }

    fn wake(&self) {
        if let Some(wake) = &self.waker {
            wake();
        }
    }

    /// Take the queued events (kind tag + strings, as `swDeliver` expects).
    pub(crate) fn take(&self) -> Vec<ClientMsg> {
        std::mem::take(&mut *self.queue.lock().unwrap())
    }

    pub(crate) fn pending(&self) -> bool {
        !self.queue.lock().unwrap().is_empty()
    }
}

impl Drop for SwClient {
    fn drop(&mut self) {
        if let Some(manager) = self.manager.upgrade() {
            manager.inner.lock().unwrap().clients.remove(&self.id);
        }
    }
}

impl ClientMsg {
    /// The row `I.swDeliver` takes: the kind, what belongs to it, the info.
    pub(crate) fn row(&self) -> Vec<String> {
        let (kind, info, extra) = match self {
            ClientMsg::Message { info, wire } => {
                ("message", &info[..], vec![wire.text().to_owned()])
            }
            ClientMsg::Controller { info } => ("controller", &info[..], Vec::new()),
            ClientMsg::State { info } => ("state", &info[..], Vec::new()),
            ClientMsg::Found { info } => ("found", &info[..], Vec::new()),
            ClientMsg::Navigate { url } => ("navigate", &[][..], vec![url.clone()]),
            ClientMsg::Done { info, job } => ("done", &info[..], vec![job.to_string()]),
            ClientMsg::Rejected { job, name, message } => (
                "rejected",
                &[][..],
                vec![job.to_string(), (*name).to_owned(), message.clone()],
            ),
        };
        let mut row = vec![kind.to_owned()];
        row.extend(extra);
        row.extend_from_slice(info);
        row
    }
}

/// Process-wide service workers: registrations, clients and CacheStorage.
pub struct ServiceWorkers {
    inner: Mutex<SwState>,
    base: Mutex<Option<Arc<dyn Fetcher>>>,
    /// Engine services for the worker realm (fetcher = base, no script
    /// service: the manager must not keep its own engine alive).
    services: Mutex<Option<EngineServices>>,
    pub(crate) limits: crate::ScriptLimits,
    pub(crate) hub: Arc<crate::hub::Hub>,
    /// The profile's site storage (CacheStorage; IndexedDB for workers).
    pub(crate) storage: Arc<crate::storage::SiteStorage>,
    persist: Mutex<Option<PathBuf>>,
    next_fetch: AtomicU32,
    outside: Mutex<host::Outside>,
    /// Ids given to documents that are still loading (`resultingClientId`).
    reserved: Mutex<Vec<(Url, String)>>,
    /// The manager's own allocation: registrations hold a `Weak` of it.
    self_ref: Mutex<Weak<ServiceWorkers>>,
}

impl std::fmt::Debug for ServiceWorkers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ServiceWorkers { .. }")
    }
}

impl ServiceWorkers {
    pub(crate) fn new(
        limits: crate::ScriptLimits,
        hub: Arc<crate::hub::Hub>,
        storage: Arc<crate::storage::SiteStorage>,
    ) -> Arc<ServiceWorkers> {
        let sw = Arc::new(ServiceWorkers {
            inner: Mutex::new(SwState {
                regs: Vec::new(),
                next_reg: 1,
                clients: HashMap::new(),
                next_client: 1,
            }),
            base: Mutex::new(None),
            services: Mutex::new(None),
            limits,
            hub,
            storage,
            persist: Mutex::new(None),
            next_fetch: AtomicU32::new(1),
            outside: Mutex::default(),
            reserved: Mutex::default(),
            self_ref: Mutex::new(Weak::new()),
        });
        *sw.self_ref.lock().unwrap() = Arc::downgrade(&sw);
        sw
    }

    fn weak_self(&self) -> Weak<ServiceWorkers> {
        self.self_ref.lock().unwrap().clone()
    }

    /// Load persisted registrations from `path` (TSV: origin, script, scope,
    /// module, navigation preload and its header) and persist later changes there.
    pub(crate) fn set_persist_path(&self, path: Option<PathBuf>) {
        *self.persist.lock().unwrap() = path.clone();
        let Some(path) = path else {
            return;
        };
        let Some(text) = (disk().read(&path).ok()).and_then(|b| String::from_utf8(b).ok()) else {
            return;
        };
        let mut state = self.inner.lock().unwrap();
        for line in text.lines() {
            let mut cols = line.split('\t');
            let (Some(origin), Some(script), Some(scope)) = (cols.next(), cols.next(), cols.next())
            else {
                continue;
            };
            let module = cols.next() == Some("1");
            let (Ok(script), Ok(scope)) = (Url::parse(script), Url::parse(scope)) else {
                continue;
            };
            let id = state.next_reg;
            state.next_reg = state.next_reg.wrapping_add(1).max(1);
            let reg = Registration::restored(
                self.weak_self(),
                id,
                origin.to_owned(),
                script,
                scope,
                module,
            );
            {
                let preload = &mut reg.state().preload;
                preload.enabled = cols.next() == Some("1");
                if let Some(header) = cols.next() {
                    preload.header = header.replace("%09", "\t").replace("%25", "%");
                }
            }
            state.regs.push(Arc::new(reg));
        }
    }

    /// The fetcher the worker realm uses for its own requests (the wrapped
    /// fetcher's inner one, so a worker's `fetch` is not re-intercepted).
    pub(crate) fn set_base_fetcher(&self, fetcher: Arc<dyn Fetcher>) {
        *self.base.lock().unwrap() = Some(fetcher);
    }

    /// Give the manager the engine services a worker realm needs. Called from
    /// every document realm creation (cheap Arc clones).
    pub(crate) fn set_services(&self, services: &EngineServices) {
        let mut stored = self.services.lock().unwrap();
        if stored.is_some() {
            return;
        }
        let base = self
            .base
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| services.fetcher.clone());
        *stored = Some(EngineServices {
            fetcher: base,
            script: None,
            ..services.clone()
        });
    }

    fn worker_services(&self) -> Option<EngineServices> {
        self.services.lock().unwrap().clone()
    }

    /// Another process has the workers of its site now: this one forgets its
    /// own. Where they are listed.
    pub(crate) fn hand_over(&self) -> Option<PathBuf> {
        let path = self.persist.lock().unwrap().take();
        self.inner.lock().unwrap().regs.clear();
        path
    }

    fn persist_path(&self) -> Option<PathBuf> {
        self.persist.lock().unwrap().clone()
    }

    fn save_locked(&self, state: &SwState) {
        let Some(path) = self.persist_path() else {
            return;
        };
        let text: String = state
            .regs
            .iter()
            .map(|r| {
                let st = r.state();
                format!(
                    "{}\t{}\t{}\t{}\t{}\t{}\n",
                    r.origin,
                    st.script_url.as_str(),
                    r.scope.as_str(),
                    u8::from(st.module),
                    u8::from(st.preload.enabled),
                    st.preload.header.replace('%', "%25").replace('\t', "%09"),
                )
            })
            .collect();
        let _ = disk().write(&path, text.as_bytes());
    }

    // --- registrations ---------------------------------------------------

    /// `register()`: checks the URLs, then registers `script_url` under
    /// `scope` for `origin` on a thread of its own; `job` settles the promise.
    pub(crate) fn register(
        &self,
        origin: &str,
        script_url: Url,
        scope: Url,
        module: bool,
        job: Job,
    ) -> std::result::Result<(), Rejection> {
        let failed =
            |name, why: String| Err((name, format!("Failed to register a ServiceWorker: {why}")));
        if !matches!(script_url.scheme(), "http" | "https") {
            return failed(
                "TypeError",
                format!("The URL protocol of the script ('{script_url}') is not supported."),
            );
        }
        for (what, url) in [("scriptURL", &script_url), ("scope", &scope)] {
            let theirs = url.origin().ascii_serialization();
            if theirs != origin {
                return failed(
                    "SecurityError",
                    format!(
                        "The origin of the provided {what} ('{theirs}') does not match the current origin ('{origin}')."
                    ),
                );
            }
        }
        let origin = origin.to_owned();
        self.run_job(job, move |manager| {
            manager.register_now(origin, script_url, scope, module, job)
        })
    }

    /// `registration.update()`: a changed script installs as a new worker.
    pub(crate) fn update(
        &self,
        origin: &str,
        id: u32,
        job: Job,
    ) -> std::result::Result<(), Rejection> {
        let reg = self.own_registration(origin, id);
        self.run_job(job, move |manager| {
            let reg = reg
                .filter(|r| manager.registration(r.id).is_some())
                .ok_or_else(|| {
                    (
                        "TypeError",
                        "Failed to update a ServiceWorker: The registration was removed."
                            .to_owned(),
                    )
                })?;
            let (url, old) = {
                let st = reg.state();
                (st.script_url.clone(), st.source.clone())
            };
            let source = manager.fetch(&url, &reg.scope)?;
            if old.is_none_or(|old| old.text == source.text) {
                manager.finish(&reg, job);
                return Ok(());
            }
            let module = reg.state().module;
            manager.install(&reg, (url, module, source), job)
        })
    }

    /// Run `work` (it fetches and waits for scripts) off the calling tab's
    /// thread; an error rejects `job`.
    fn run_job(
        &self,
        job: Job,
        work: impl FnOnce(&ServiceWorkers) -> std::result::Result<(), Rejection> + Send + 'static,
    ) -> std::result::Result<(), Rejection> {
        let manager = self.weak_self();
        let run = move || {
            let Some(manager) = manager.upgrade() else {
                return;
            };
            let result =
                crate::net::guarded(|| work(&manager)).unwrap_or_else(|e| Err(("TypeError", e)));
            if let Err((name, message)) = result {
                let id = job.id;
                manager.push_to_client(
                    job.client,
                    ClientMsg::Rejected {
                        job: id,
                        name,
                        message,
                    },
                );
            }
        };
        std::thread::Builder::new()
            .name("lumen-sw-register".into())
            .spawn(run)
            .map(drop)
            .map_err(|e| ("TypeError", format!("cannot start the service worker: {e}")))
    }

    fn fetch(&self, url: &Url, scope: &Url) -> std::result::Result<Script, Rejection> {
        let services = self
            .worker_services()
            .ok_or_else(|| ("TypeError", "service workers are not available".to_owned()))?;
        fetch_script(&services, url, scope)
    }

    fn finish(&self, reg: &Registration, job: Job) {
        let info = reg.info();
        self.push_to_client(job.client, ClientMsg::Done { info, job: job.id });
    }

    /// Start a new worker of `reg` from (script URL, module flag, text);
    /// `job` resolves when it was evaluated.
    fn install(
        &self,
        reg: &Arc<Registration>,
        (script_url, module, source): (Url, bool, Script),
        job: Job,
    ) -> std::result::Result<(), Rejection> {
        {
            let mut st = reg.state();
            if st.phase == Phase::Activated {
                st.previous = Some((
                    st.script_url.clone(),
                    st.module,
                    st.source.clone(),
                    st.version,
                ));
            }
            st.script_url = script_url;
            st.module = module;
            st.jobs.push(job);
        }
        reg.start(Some(source)).inspect_err(|_| {
            reg.state()
                .jobs
                .retain(|j| (j.client, j.id) != (job.client, job.id));
            if !reg.revert() {
                reg.state().phase = Phase::Redundant;
            }
        })
    }

    fn register_now(
        &self,
        origin: String,
        script_url: Url,
        scope: Url,
        module: bool,
        job: Job,
    ) -> std::result::Result<(), Rejection> {
        let find = |state: &SwState| {
            state
                .regs
                .iter()
                .find(|r| r.origin == origin && r.scope == scope)
                .cloned()
        };
        let existing = find(&self.inner.lock().unwrap());
        if let Some(reg) = &existing {
            let st = reg.state();
            if st.script_url == script_url && st.module == module && st.phase != Phase::Redundant {
                drop(st);
                self.finish(reg, job);
                return Ok(());
            }
        }
        let source = self.fetch(&script_url, &scope)?;
        let mut state = self.inner.lock().unwrap();
        // (Another call may have registered the scope meanwhile.)
        let (reg, new) = match find(&state) {
            Some(reg) => (reg, false),
            None => {
                let id = state.next_reg;
                state.next_reg = state.next_reg.wrapping_add(1).max(1);
                let reg = Arc::new(Registration::new(
                    self.weak_self(),
                    id,
                    origin.clone(),
                    script_url.clone(),
                    scope.clone(),
                    module,
                ));
                state.regs.push(reg.clone());
                (reg, true)
            }
        };
        drop(state);
        let result = self.install(&reg, (script_url, module, source), job);
        if result.is_err() && new {
            self.remove(reg.id);
        } else {
            self.save_locked(&self.inner.lock().unwrap());
        }
        result
    }

    /// Forget registration `id` and stop its worker.
    fn remove(&self, id: u32) -> Option<Arc<Registration>> {
        let mut state = self.inner.lock().unwrap();
        let at = state.regs.iter().position(|r| r.id == id)?;
        let reg = state.regs.remove(at);
        self.save_locked(&state);
        drop(state);
        reg.stop_runtime();
        self.close_notes(id);
        Some(reg)
    }

    pub(crate) fn unregister(&self, origin: &str, id: u32) -> bool {
        let Some(reg) = self
            .own_registration(origin, id)
            .and_then(|r| self.remove(r.id))
        else {
            return false;
        };
        self.set_phase(&reg, Phase::Redundant);
        true
    }

    /// Unregister the workers of the origins `of` says.
    pub(crate) fn unregister_all(&self, of: impl Fn(&str) -> bool) {
        let regs: Vec<_> = {
            let state = self.inner.lock().unwrap();
            let regs = state.regs.iter().filter(|r| of(&r.origin));
            regs.map(|r| (r.origin.clone(), r.id)).collect()
        };
        for (origin, id) in regs {
            self.unregister(&origin, id);
        }
    }

    /// The worker of `reg` reached `phase`: its clients hear of it.
    fn set_phase(&self, reg: &Registration, phase: Phase) {
        {
            let mut st = reg.state();
            st.phase = phase;
            if phase == Phase::Activated {
                st.active = true;
                st.previous = None;
            }
        }
        let info = reg.info();
        self.notify(
            |c| c.origin == reg.origin,
            || ClientMsg::State { info: info.clone() },
        );
    }

    /// Registration `id`, if it is one of `origin`: script names it.
    fn own_registration(&self, origin: &str, id: u32) -> Option<Arc<Registration>> {
        self.registration(id).filter(|r| r.origin == origin)
    }

    fn registration(&self, id: u32) -> Option<Arc<Registration>> {
        self.inner
            .lock()
            .unwrap()
            .regs
            .iter()
            .find(|r| r.id == id)
            .cloned()
    }

    /// The active registration whose scope contains `url` (longest scope).
    fn controller(&self, url: &Url) -> Option<Arc<Registration>> {
        let origin = url.origin().ascii_serialization();
        let state = self.inner.lock().unwrap();
        state
            .regs
            .iter()
            .filter(|r| r.origin == origin && r.active_or_installed())
            .filter(|r| scope_matches(&r.scope, url))
            .max_by_key(|r| r.scope.as_str().len())
            .cloned()
    }

    pub(crate) fn controller_info(&self, url: &Url) -> Option<Vec<String>> {
        self.controller(url).map(|r| r.info())
    }

    pub(crate) fn registrations_info(&self, origin: &str) -> Vec<Vec<String>> {
        let state = self.inner.lock().unwrap();
        state
            .regs
            .iter()
            .filter(|r| r.origin == origin)
            .map(|r| r.info())
            .collect()
    }

    /// The registration matching `url`.
    pub(crate) fn registration_for_url(&self, url: &Url) -> Option<Vec<String>> {
        self.controller(url)
            .or_else(|| {
                let origin = url.origin().ascii_serialization();
                let state = self.inner.lock().unwrap();
                state
                    .regs
                    .iter()
                    .filter(|r| r.origin == origin && scope_matches(&r.scope, url))
                    .max_by_key(|r| r.scope.as_str().len())
                    .cloned()
            })
            .map(|r| r.info())
    }

    // --- clients ---------------------------------------------------------

    /// Whether documents of `origin` may be somebody's clients.
    pub(crate) fn serves(&self, origin: &str) -> bool {
        let state = self.inner.lock().unwrap();
        state.regs.iter().any(|r| r.origin == origin)
    }

    pub(crate) fn new_client(
        self: &Arc<Self>,
        url: Url,
        origin: String,
        tab: Option<TabId>,
        nested: bool,
        waker: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Arc<SwClient> {
        let id = {
            let mut state = self.inner.lock().unwrap();
            let id = state.next_client;
            state.next_client = state.next_client.wrapping_add(1).max(1);
            id
        };
        let reserved = {
            let mut reserved = self.reserved.lock().unwrap();
            let at = reserved
                .iter()
                .position(|(at, _)| address(at) == address(&url));
            at.map(|at| reserved.remove(at).1)
        };
        let client = Arc::new(SwClient {
            id,
            uuid: reserved.unwrap_or_else(uuid),
            tab,
            nested,
            visible: AtomicBool::new(false),
            focused: AtomicBool::new(false),
            origin,
            at: Mutex::new(address(&url).to_owned()),
            url,
            queue: Mutex::new(Vec::new()),
            waker,
            manager: Arc::downgrade(self),
        });
        self.inner
            .lock()
            .unwrap()
            .clients
            .insert(id, Arc::downgrade(&client));
        self.window_arrived(&client);
        client
    }

    fn live_clients(&self) -> Vec<Arc<SwClient>> {
        let state = self.inner.lock().unwrap();
        let mut clients: Vec<_> = state.clients.values().filter_map(Weak::upgrade).collect();
        drop(state);
        clients.sort_unstable_by_key(|c| c.id);
        clients
    }

    fn push_to_client(&self, id: u32, msg: ClientMsg) {
        let client = self.inner.lock().unwrap().clients.get(&id).cloned();
        if let Some(client) = client.and_then(|c| c.upgrade()) {
            client.queue.lock().unwrap().push(msg);
            client.wake();
        }
    }

    /// Queue `msg()` for every live client `wanted` picks.
    fn notify(&self, wanted: impl Fn(&SwClient) -> bool, msg: impl Fn() -> ClientMsg) {
        for client in self.live_clients() {
            if wanted(&client) {
                client.queue.lock().unwrap().push(msg());
                client.wake();
            }
        }
    }

    fn notify_controllers(&self, reg: &Registration) {
        let info = reg.info();
        self.notify(
            |c| c.origin == reg.origin && scope_matches(&reg.scope, &c.url),
            || ClientMsg::Controller { info: info.clone() },
        );
    }

    /// Documents of `reg`'s origin: those in its scope, or `all`.
    fn clients_of(&self, reg: &Registration, all: bool) -> Vec<Arc<SwClient>> {
        let mut clients = self.live_clients();
        clients.retain(|c| c.origin == reg.origin && (all || scope_matches(&reg.scope, &c.url)));
        clients
    }

    // --- events from worker threads --------------------------------------

    fn handle_event(&self, reg: &Arc<Registration>, runtime: &Arc<SwRuntime>, event: FromWorker) {
        match event {
            // The states of a stopped worker no longer matter.
            FromWorker::Sw(event) => {
                let current = reg.state().runtime.clone();
                if current.is_some_and(|rt| !Arc::ptr_eq(&rt, runtime)) {
                    return;
                }
                match event {
                    SwEvent::Evaluated => {
                        // The promise settles first, then `updatefound`.
                        let jobs = std::mem::take(&mut reg.state().jobs);
                        for &job in &jobs {
                            self.finish(reg, job);
                        }
                        self.set_phase(reg, Phase::Installing);
                        for job in jobs {
                            let info = reg.info();
                            self.push_to_client(job.client, ClientMsg::Found { info });
                        }
                    }
                    SwEvent::Installed => self.set_phase(reg, Phase::Installed),
                    SwEvent::Activating => self.set_phase(reg, Phase::Activating),
                    SwEvent::Activated => {
                        let claimed = reg.state().active;
                        self.set_phase(reg, Phase::Activated);
                        if !claimed {
                            self.notify_controllers(reg);
                        }
                    }
                    SwEvent::Claim => {
                        reg.state().active = true;
                        self.notify_controllers(reg);
                    }
                    SwEvent::Failed => {
                        self.set_phase(reg, Phase::Redundant);
                        if reg.revert() {
                            self.save_locked(&self.inner.lock().unwrap());
                            reg.stop_runtime();
                        } else {
                            self.remove(reg.id);
                        }
                    }
                }
            }
            FromWorker::Console(level, text) => {
                let name = match level {
                    0 | 1 => "log",
                    2 => "info",
                    3 => "warn",
                    _ => "error",
                };
                eprintln!("service worker {}: [{name}] {text}", reg.scope.as_str());
            }
            FromWorker::Error {
                message,
                filename,
                line,
                ..
            } => {
                eprintln!(
                    "service worker {}: Uncaught {message} ({filename}:{line})",
                    reg.scope.as_str()
                );
            }
            FromWorker::Closed | FromWorker::Idle => {
                reg.clear_runtime(runtime);
            }
            _ => {}
        }
    }

    // --- fetch interception ----------------------------------------------

    /// The registration that should handle `request`, if any.
    fn registration_for_request(&self, request: &Request) -> Option<Arc<Registration>> {
        if !matches!(request.url.scheme(), "http" | "https") {
            return None;
        }
        if request.method == Method::Options || request.sandboxed {
            return None;
        }
        let state = self.inner.lock().unwrap();
        let origin = request.url.origin().ascii_serialization();
        if request.destination.is_navigation() {
            // A navigation is handled by the worker registered under the
            // URL being navigated to.
            return state
                .regs
                .iter()
                .filter(|r| r.origin == origin && r.active_or_installed())
                .filter(|r| scope_matches(&r.scope, &request.url))
                .max_by_key(|r| r.scope.as_str().len())
                .cloned();
        }
        let client = controlled_client(request)?;
        // A sandboxed document at a URL in scope is not controlled.
        if !request.initiator.same_origin(client) {
            return None;
        }
        let client_origin = client.origin().ascii_serialization();
        state
            .regs
            .iter()
            .filter(|r| r.origin == client_origin && r.active_or_installed())
            .filter(|r| scope_matches(&r.scope, client))
            .max_by_key(|r| r.scope.as_str().len())
            .cloned()
    }

    /// What the worker `request` belongs to has to say about it, if there is
    /// one: for a document that another process asks for.
    pub fn document(
        &self,
        request: &Request,
        services: &EngineServices,
    ) -> std::result::Result<Option<Response>, lumen_common::Error> {
        self.set_services(services);
        self.dispatch(request)
    }

    fn dispatch(
        &self,
        request: &Request,
    ) -> std::result::Result<Option<Response>, lumen_common::Error> {
        let Some(reg) = self.registration_for_request(request) else {
            return Ok(None);
        };
        // (A worker must not see what the document's policies refuse.)
        request.check_policies()?;
        let Some(runtime) = reg.ensure_runtime() else {
            return Ok(None);
        };
        let id = self.next_fetch.fetch_add(1, Ordering::Relaxed);
        let navigation = request.destination.is_navigation();
        let preload = self.preload(&reg, request);
        // (The newest document of that address: a request does not name its
        // own.)
        let client_id = controlled_client(request)
            .filter(|_| !navigation)
            .and_then(|url| {
                let clients = self.live_clients();
                let client = clients
                    .iter()
                    .rev()
                    .find(|c| *c.at.lock().unwrap() == address(url));
                client.map(|c| c.uuid.clone())
            });
        let resulting = navigation.then(|| {
            let id = uuid();
            let mut reserved = self.reserved.lock().unwrap();
            reserved.retain(|(url, _)| *url != request.url);
            // (Those that became no document.)
            if reserved.len() >= 16 {
                reserved.remove(0);
            }
            reserved.push((request.url.clone(), id.clone()));
            id
        });
        let desc = SwRequestDesc {
            client_id: client_id.unwrap_or_default(),
            resulting_client_id: resulting.unwrap_or_default(),
            preload: preload.is_some(),
            url: request.url.as_str().to_owned(),
            method: method_name(request.method).to_owned(),
            headers: headers_with_accept(request),
            body: request.body.clone(),
            destination: destination_name(request.destination).to_owned(),
            // (The page follows the redirects of a navigation.)
            redirect: if navigation {
                lumen_common::net::Redirect::Manual
            } else {
                request.redirect
            },
            mode: match request.mode {
                Mode::Navigate => "navigate",
                Mode::SameOrigin => "same-origin",
                Mode::NoCors => "no-cors",
                Mode::Cors => "cors",
            },
            credentials: match request.credentials {
                Credentials::Include => "include",
                Credentials::SameOrigin => "same-origin",
                Credentials::Omit => "omit",
            },
            cache: match request.cache {
                CacheMode::Default => "default",
                CacheMode::Stored => "force-cache",
                CacheMode::OnlyStored => "only-if-cached",
                CacheMode::Validate => "no-cache",
                CacheMode::Reload => "reload",
                CacheMode::NoStore => "no-store",
            },
            referrer: request
                .referrer
                .as_ref()
                .map_or_else(String::new, |url| url.as_str().to_owned()),
            client_url: controlled_client(request).map(|u| u.as_str().to_owned()),
        };
        let (reply_tx, reply_rx) = mpsc::channel();
        if runtime
            .tx
            .send(ToWorker::Fetch {
                id,
                request: desc,
                reply: reply_tx,
            })
            .is_err()
        {
            return Ok(None);
        }
        if let Some(preload) = preload {
            preload.start(id, runtime.tx.clone());
        }
        Ok(match reply_rx.recv_timeout(FETCH_TIMEOUT) {
            Ok(Some(reply)) => Some(Response {
                url: request.url.clone(),
                status: reply.status,
                headers: reply.headers,
                body: reply.body,
                // Only responses the worker itself could read reach it
                // (`respondWith` an opaque one goes to the network).
                tainting: Tainting::Basic,
            }),
            Ok(None) => None,
            Err(RecvTimeoutError::Disconnected) => None,
            Err(RecvTimeoutError::Timeout) => {
                eprintln!(
                    "service worker {}: fetch event timed out; using the network",
                    reg.scope.as_str()
                );
                None
            }
        })
    }

    // --- CacheStorage -----------------------------------------------------

    fn caches(&self) -> std::sync::MutexGuard<'_, crate::cache_store::CacheStore> {
        self.storage
            .caches
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Mutations schedule the index write when they changed something.
    fn changed(&self, changed: bool) -> bool {
        if changed {
            self.storage.schedule();
        }
        changed
    }

    fn cache_names(&self, origin: &str) -> Vec<String> {
        self.caches().names(origin)
    }

    fn cache_has(&self, origin: &str, name: &str) -> bool {
        self.caches().has(origin, name)
    }

    fn cache_delete(&self, origin: &str, name: &str) -> bool {
        let deleted = self.caches().delete(origin, name);
        self.changed(deleted)
    }

    fn cache_keys(
        &self,
        origin: &str,
        name: &str,
        url: Option<&str>,
        ignore_search: bool,
    ) -> Vec<String> {
        self.caches().keys(origin, name, url, ignore_search)
    }

    /// Matching entries with their bodies (read from disk outside the lock).
    fn cache_match_all(
        &self,
        origin: &str,
        name: &str,
        url: Option<&str>,
        ignore_search: bool,
    ) -> Vec<crate::cache_store::Matched> {
        let (found, dir) = self.caches().match_all(origin, name, url, ignore_search);
        found
            .into_iter()
            .filter_map(|e| crate::cache_store::read_body(e, dir.as_deref()))
            .collect()
    }

    // Mirrors one Cache API entry (origin/name/URL/status/headers/body).
    #[allow(clippy::too_many_arguments)]
    fn cache_put(
        &self,
        origin: &str,
        name: &str,
        url: String,
        status: u16,
        status_text: String,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    ) -> bool {
        let stored = self
            .caches()
            .put(origin, name, url, status, status_text, headers, body);
        self.changed(stored)
    }

    fn cache_delete_entry(&self, origin: &str, name: &str, url: &str) -> bool {
        let deleted = self.caches().delete_entry(origin, name, url);
        self.changed(deleted)
    }
}

impl Drop for ServiceWorkers {
    fn drop(&mut self) {
        let regs: Vec<Arc<Registration>> = {
            let mut state = self.inner.lock().unwrap();
            std::mem::take(&mut state.regs)
        };
        for reg in regs {
            reg.stop_runtime();
        }
    }
}

impl Registration {
    fn active_or_installed(&self) -> bool {
        let state = self.state();
        state.active || state.phase == Phase::Activating
    }

    /// `registration.active` is there: from the worker's `activate` event on.
    /// (Which it may be in before it is known here.)
    fn has_active_worker(&self) -> bool {
        let state = self.state();
        state.active || matches!(state.phase, Phase::Installed | Phase::Activating)
    }
}

/// The document or worker a subresource request belongs to. A `blob:` worker
/// is controlled like the page that started it.
fn controlled_client(request: &Request) -> Option<&Url> {
    request
        .referrer
        .as_ref()
        .filter(|url| matches!(url.scheme(), "http" | "https"))
        .or(request.top_level.as_ref())
}

/// `url` without its fragment.
fn address(url: &Url) -> &str {
    let s = url.as_str();
    s.split_once('#').map_or(s, |(address, _)| address)
}

/// A random (version 4) UUID.
fn uuid() -> String {
    let mut b = crate::natives::random_bytes(16);
    b[6] = b[6] & 0x0F | 0x40;
    b[8] = b[8] & 0x3F | 0x80;
    let hex = |part: &[u8]| part.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let [a, b, c, d, e] = [&b[..4], &b[4..6], &b[6..8], &b[8..10], &b[10..]].map(hex);
    format!("{a}-{b}-{c}-{d}-{e}")
}

fn scope_matches(scope: &Url, url: &Url) -> bool {
    if scope.scheme() != url.scheme()
        || scope.host_str() != url.host_str()
        || scope.port() != url.port()
    {
        return false;
    }
    path_within(url.path(), scope.path())
}

fn path_within(child: &str, parent: &str) -> bool {
    if parent == "/" {
        return child.starts_with('/');
    }
    if parent.ends_with('/') {
        return child.starts_with(parent);
    }
    child == parent
        || (child.starts_with(parent) && child.as_bytes().get(parent.len()) == Some(&b'/'))
}

/// The headers of `request`, names and values in turn. `Accept` is set before
/// a worker sees the request (Fetch §4.1): workers tell documents by it.
fn headers_with_accept(request: &Request) -> Vec<String> {
    let mut headers: Vec<String> = Vec::with_capacity(2 * request.headers.len() + 2);
    for (name, value) in &request.headers {
        headers.extend([name.clone(), value.clone()]);
    }
    let known = request.headers.iter();
    if !known
        .into_iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("accept"))
    {
        let accept = lumen_common::net::accept_for(request.destination, &request.url);
        headers.extend(["accept".to_owned(), accept.to_owned()]);
    }
    headers
}

fn destination_name(destination: Destination) -> &'static str {
    match destination {
        Destination::Document => "document",
        Destination::Frame => "iframe",
        Destination::Style => "style",
        Destination::Image => "image",
        Destination::Script => "script",
        Destination::Font => "font",
        Destination::Track => "track",
        Destination::Other => "",
    }
}

/// Fetch a service worker script and check that it may control `scope`.
fn fetch_script(
    services: &EngineServices,
    url: &Url,
    scope: &Url,
) -> std::result::Result<Script, Rejection> {
    let failed = |name, why: String| {
        Err((
            name,
            format!(
                "Failed to register a ServiceWorker for scope ('{scope}') with script ('{url}'): {why}"
            ),
        ))
    };
    // Fetched as its own client: the registering document has its origin.
    let mut request =
        Request::from_client(url.clone(), Destination::Script, &Client::top(url.clone()));
    request.mode = lumen_common::net::Mode::SameOrigin;
    request.cache = lumen_common::net::CacheMode::Reload;
    let response = match services.fetcher.fetch(&request) {
        Ok(response) => response,
        Err(e) => {
            return failed(
                "TypeError",
                format!("An unknown error occurred when fetching the script ({e})."),
            );
        }
    };
    if !response.is_success() {
        return failed(
            "TypeError",
            format!(
                "A bad HTTP response code ({}) was received when fetching the script.",
                response.status
            ),
        );
    }
    if response.url != *url {
        return failed(
            "SecurityError",
            "The script resource is behind a redirect, which is disallowed.".to_owned(),
        );
    }
    let mime = worker::essence(response.header("content-type").unwrap_or(""));
    if !worker::is_js_mime(&mime) {
        return failed(
            "SecurityError",
            format!("The script has an unsupported MIME type ('{mime}')."),
        );
    }
    let max = max_scope(&response, url);
    if !path_within(scope.path(), &max) {
        return failed(
            "SecurityError",
            format!(
                "The path of the provided scope ('{}') is not under the max scope allowed ('{max}'). Adjust the scope, move the Service Worker script, or use the Service-Worker-Allowed HTTP header to allow the scope.",
                scope.path()
            ),
        );
    }
    Ok(Script {
        text: worker::script_text(&response.body),
        policies: response
            .headers
            .into_iter()
            .filter(|(k, _)| {
                let k = k.to_ascii_lowercase();
                k.starts_with("content-security-policy") || k == "reporting-endpoints"
            })
            .collect(),
    })
}

/// The widest scope path a script may control: its `Service-Worker-Allowed`
/// header, or its own directory.
fn max_scope(response: &Response, url: &Url) -> String {
    response
        .header("service-worker-allowed")
        .and_then(|v| url.join(v.trim()).ok())
        .or_else(|| url.join("./").ok())
        .map_or_else(|| "/".to_owned(), |u| u.path().to_owned())
}

// ---------------------------------------------------------------------------
// The fetcher wrapper.
// ---------------------------------------------------------------------------

/// A [`Fetcher`] that lets active service workers handle requests first.
pub struct ServiceWorkerFetcher {
    inner: Arc<dyn Fetcher>,
    /// Somebody else asks the workers about documents
    /// ([`ServiceWorkers::document`]).
    parts_only: bool,
    sw: Arc<ServiceWorkers>,
}

impl std::fmt::Debug for ServiceWorkerFetcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ServiceWorkerFetcher { .. }")
    }
}

impl ServiceWorkerFetcher {
    /// Wrap `inner`; requests from controlled clients are dispatched to
    /// `sw`'s workers, everything else goes to `inner`.
    pub fn new(inner: Arc<dyn Fetcher>, sw: Arc<ServiceWorkers>) -> ServiceWorkerFetcher {
        sw.set_base_fetcher(inner.clone());
        ServiceWorkerFetcher {
            inner,
            parts_only: false,
            sw,
        }
    }

    /// … but for documents, which `inner` asks the workers about itself.
    pub fn for_parts(inner: Arc<dyn Fetcher>, sw: Arc<ServiceWorkers>) -> ServiceWorkerFetcher {
        ServiceWorkerFetcher {
            parts_only: true,
            ..ServiceWorkerFetcher::new(inner, sw)
        }
    }

    fn dispatch(
        &self,
        request: &Request,
    ) -> std::result::Result<Option<Response>, lumen_common::Error> {
        if self.parts_only && request.destination.is_navigation() {
            return Ok(None);
        }
        self.sw.dispatch(request)
    }

    pub fn service_workers(&self) -> &Arc<ServiceWorkers> {
        &self.sw
    }
}

impl Fetcher for ServiceWorkerFetcher {
    fn fetch(&self, request: &Request) -> std::result::Result<Response, lumen_common::Error> {
        if let Some(response) = self.dispatch(request)? {
            return Ok(response);
        }
        self.inner.fetch(request)
    }

    fn fetch_stream(
        &self,
        request: &Request,
        out: &mut dyn FetchStream,
    ) -> std::result::Result<(), lumen_common::Error> {
        if let Some(response) = self.dispatch(request)? {
            let head = ResponseHead {
                url: response.url,
                status: response.status,
                headers: response.headers,
                tainting: response.tainting,
            };
            if !out.head(head) {
                return Ok(());
            }
            for chunk in response.body.chunks(32 * 1024) {
                if !out.chunk(chunk) {
                    break;
                }
            }
            return Ok(());
        }
        self.inner.fetch_stream(request, out)
    }

    fn timing(&self, request: &Request) -> Option<lumen_common::net::FetchTiming> {
        self.inner.timing(request)
    }

    fn register_blob(&self, url: &Url, content_type: &str, bytes: Vec<u8>) {
        self.inner.register_blob(url, content_type, bytes);
    }

    fn revoke_blob(&self, url: &Url) {
        self.inner.revoke_blob(url);
    }

    // The wrapper must forward the fetcher's stateful operations: the cookie
    // jar behind `document.cookie` lives in the wrapped fetcher, and
    // WebSocket/EventSource threads need its transport (a tab wrapped for
    // service workers still has a normal cookie jar and network stack).
    fn document_cookies(&self, client: &Client) -> String {
        self.inner.document_cookies(client)
    }

    fn hidden(&self, page: &Url, top: &Url) -> Option<lumen_common::blocking::Hidden> {
        self.inner.hidden(page, top)
    }

    fn hidden_by_name(&self, page: &Url, top: &Url, names: &[u32]) -> String {
        self.inner.hidden_by_name(page, top, names)
    }

    fn set_document_cookie(&self, client: &Client, cookie: &str) {
        self.inner.set_document_cookie(client, cookie);
    }

    fn websocket(&self, request: WebSocketRequest) -> lumen_common::Result<WebSocketConn> {
        self.inner.websocket(request)
    }

    fn event_source(
        self: Arc<Self>,
        request: EventSourceRequest,
    ) -> lumen_common::Result<EventSourceConn> {
        self.inner.clone().event_source(request)
    }

    fn rtc(&self) -> Option<&dyn lumen_common::rtc::RtcService> {
        self.inner.rtc()
    }
}

// ---------------------------------------------------------------------------
// Manager helpers used by the natives.
// ---------------------------------------------------------------------------

impl ServiceWorkers {
    fn clients_of_reg(&self, reg: u32, all: bool) -> Option<Vec<Arc<SwClient>>> {
        let reg = self.registration(reg)?;
        Some(self.clients_of(&reg, all))
    }

    fn client_message_from_worker(&self, reg: u32, client: u32, wire: Parcel) {
        if let Some(registration) = self.registration(reg) {
            let info = registration.info();
            let own = self.clients_of(&registration, true);
            if own.iter().any(|c| c.id == client) {
                self.push_to_client(client, ClientMsg::Message { info, wire });
            }
        }
    }

    /// `postMessage` from a page of `origin` to the worker of `reg`.
    fn post_to_worker(&self, origin: &str, reg: u32, client: u32, wire: Parcel) -> bool {
        let Some(registration) = self.own_registration(origin, reg) else {
            return false;
        };
        let Some(runtime) = registration.ensure_runtime() else {
            return false;
        };
        runtime
            .tx
            .send(ToWorker::ClientMessage { client, wire })
            .is_ok()
    }
}

// ---------------------------------------------------------------------------
// Page-realm natives.
// ---------------------------------------------------------------------------

/// CacheStorage natives (shared by the page and worker realms). Bodies cross
/// as `ArrayBuffer`s, so no realm-local body table is involved.
fn cache_natives<'js>(
    ctx: &Ctx<'js>,
    n: &Object<'js>,
    sw: Option<Arc<ServiceWorkers>>,
    origin: Rc<dyn Fn() -> Option<String>>,
) -> Result<()> {
    {
        let origin = origin.clone();
        n.set(
            "cacheAllowed",
            Function::new(ctx.clone(), move || origin().is_some())?,
        )?;
    }
    {
        let (sw, origin) = (sw.clone(), origin.clone());
        n.set(
            "cacheNames",
            Function::new(ctx.clone(), move || -> Vec<String> {
                sw.as_ref()
                    .zip(origin())
                    .map(|(s, o)| s.cache_names(&o))
                    .unwrap_or_default()
            })?,
        )?;
    }
    {
        let (sw, origin) = (sw.clone(), origin.clone());
        n.set(
            "cacheHas",
            Function::new(ctx.clone(), move |name: String| -> bool {
                sw.as_ref()
                    .zip(origin())
                    .is_some_and(|(s, o)| s.cache_has(&o, &name))
            })?,
        )?;
    }
    {
        let (sw, origin) = (sw.clone(), origin.clone());
        n.set(
            "cacheDelete",
            Function::new(ctx.clone(), move |name: String| -> bool {
                sw.as_ref()
                    .zip(origin())
                    .is_some_and(|(s, o)| s.cache_delete(&o, &name))
            })?,
        )?;
    }
    {
        let (sw, origin) = (sw.clone(), origin.clone());
        n.set(
            "cacheKeys",
            Function::new(
                ctx.clone(),
                move |name: String, url: Option<String>, ignore: bool| -> Vec<String> {
                    sw.as_ref()
                        .zip(origin())
                        .map(|(s, o)| s.cache_keys(&o, &name, url.as_deref(), ignore))
                        .unwrap_or_default()
                },
            )?,
        )?;
    }
    {
        let (sw, origin) = (sw.clone(), origin.clone());
        n.set(
            "cacheMatch",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>,
                      name: String,
                      url: Option<String>,
                      ignore: bool|
                      -> Result<Array<'js>> {
                    let out = Array::new(ctx.clone())?;
                    let rows = sw
                        .as_ref()
                        .zip(origin())
                        .map(|(s, o)| s.cache_match_all(&o, &name, url.as_deref(), ignore))
                        .unwrap_or_default();
                    for (i, entry) in rows.into_iter().enumerate() {
                        let row = Array::new(ctx.clone())?;
                        row.set(0, entry.url)?;
                        row.set(1, entry.status)?;
                        row.set(2, entry.status_text)?;
                        let headers: Vec<String> = entry
                            .headers
                            .into_iter()
                            .flat_map(|(k, v)| [k, v])
                            .collect();
                        row.set(3, headers)?;
                        row.set(4, ArrayBuffer::new(ctx.clone(), entry.body)?)?;
                        out.set(i, row)?;
                    }
                    Ok(out)
                },
            )?,
        )?;
    }
    {
        let (sw, origin) = (sw.clone(), origin.clone());
        n.set(
            "cachePut",
            Function::new(
                ctx.clone(),
                move |_ctx: Ctx<'js>,
                      name: String,
                      url: String,
                      status: u32,
                      status_text: String,
                      headers: Vec<String>,
                      body: Value<'js>|
                      -> bool {
                    let Some((sw, origin)) = sw.as_ref().zip(origin()) else {
                        return false;
                    };
                    let body = js_bytes(body).unwrap_or_default();
                    let headers = headers
                        .chunks(2)
                        .filter(|c| c.len() == 2)
                        .map(|c| (c[0].clone(), c[1].clone()))
                        .collect();
                    sw.cache_put(
                        &origin,
                        &name,
                        url,
                        status as u16,
                        status_text,
                        headers,
                        body,
                    )
                },
            )?,
        )?;
    }
    {
        let (sw, origin) = (sw.clone(), origin.clone());
        n.set(
            "cacheDeleteEntry",
            Function::new(ctx.clone(), move |name: String, url: String| -> bool {
                sw.as_ref()
                    .zip(origin())
                    .is_some_and(|(s, o)| s.cache_delete_entry(&o, &name, &url))
            })?,
        )?;
    }
    Ok(())
}

/// CacheStorage natives on the page realm's main native object (the `net`
/// chunk's `caches`). Separate from the container object so no Rust closure
/// holds a handle to the native object itself (a GC cycle QuickJS keeps).
pub(crate) fn install_caches_page<'js>(
    ctx: &Ctx<'js>,
    n: &Object<'js>,
    s: &Rc<Shared>,
) -> Result<()> {
    let origin = {
        let sh = s.clone();
        Rc::new(move || sh.origin_key().storage().map(str::to_owned))
            as Rc<dyn Fn() -> Option<String>>
    };
    cache_natives(ctx, n, Some(s.sw.clone()), origin)
}

/// The document's URL for looking up its service worker; `None` for an
/// opaque origin, which has none.
fn service_url(sh: &Shared) -> Option<Url> {
    sh.origin().is_tuple().then(|| sh.doc_url())
}

/// A [`Rejection`] as an exception.
fn reject(ctx: &Ctx<'_>, name: &str, message: &str) -> rquickjs::Error {
    if name == "TypeError" {
        Exception::throw_type(ctx, message)
    } else {
        Exception::throw_dom(ctx, name, message)
    }
}

/// Natives behind the page realm's `navigator.serviceWorker`.
pub(crate) fn install_page<'js>(ctx: &Ctx<'js>, s: &Rc<Shared>) -> Result<Object<'js>> {
    let out = crate::natives::private_object(ctx)?;
    {
        let sh = s.clone();
        out.set(
            "client",
            Function::new(ctx.clone(), move || -> u32 { sh.sw_client_id() })?,
        )?;
    }
    {
        let sh = s.clone();
        out.set(
            "controller",
            Function::new(ctx.clone(), move || -> Nullable<Vec<String>> {
                Nullable(service_url(&sh).and_then(|url| sh.sw.controller_info(&url)))
            })?,
        )?;
    }
    {
        let sh = s.clone();
        out.set(
            "current",
            Function::new(ctx.clone(), move || -> Nullable<Vec<String>> {
                Nullable(service_url(&sh).and_then(|url| sh.sw.registration_for_url(&url)))
            })?,
        )?;
    }
    {
        let sh = s.clone();
        out.set(
            "register",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>,
                      job: u32,
                      script: String,
                      scope: String,
                      module: bool|
                      -> Result<()> {
                    let doc = sh.doc_url();
                    let origin = sh.origin().ascii_serialization();
                    let parse = |what: &str, url: &str| {
                        doc.join(url).map_err(|_| {
                            Exception::throw_type(
                                &ctx,
                                &format!(
                                    "Failed to register a ServiceWorker: The provided {what} ('{url}') is invalid."
                                ),
                            )
                        })
                    };
                    let (script, scope) = (parse("scriptURL", &script)?, parse("scope", &scope)?);
                    let mut probe =
                        Request::from_client(script.clone(), Destination::Script, &sh.client());
                    probe.amend_checks(|check| check.directive = Directive::WorkerSrc);
                    if probe.check_policies().is_err() {
                        return Err(reject(
                            &ctx,
                            "SecurityError",
                            &format!("Failed to register a ServiceWorker: The provided scriptURL ('{script}') violates the Content Security Policy."),
                        ));
                    }
                    let job = Job {
                        client: sh.sw_client_id(),
                        id: job,
                    };
                    sh.sw
                        .register(&origin, script, scope, module, job)
                        .map_err(|(name, message)| reject(&ctx, name, &message))
                },
            )?,
        )?;
    }
    {
        let sh = s.clone();
        out.set(
            "registrations",
            Function::new(ctx.clone(), move || -> Vec<Vec<String>> {
                sh.sw.registrations_info(&sh.origin().ascii_serialization())
            })?,
        )?;
    }
    {
        let sh = s.clone();
        out.set(
            "registration",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, url: Option<String>| -> Result<Nullable<Vec<String>>> {
                    let Some(doc) = service_url(&sh) else {
                        return Ok(Nullable(None));
                    };
                    let url = match url {
                        None => Some(doc),
                        Some(url) => sh.with_doc(|d| d.resolve_url(&url)),
                    };
                    let own = sh.origin();
                    let Some(url) = url.as_ref().filter(|u| u.origin() == own) else {
                        // (What is no URL has the origin `null`, as in Chrome.)
                        let theirs =
                            url.map_or("null".to_owned(), |u| u.origin().ascii_serialization());
                        return Err(Exception::throw_dom(
                            &ctx,
                            "SecurityError",
                            &format!(
                                "Failed to get a ServiceWorkerRegistration: The origin of the provided documentURL ('{theirs}') does not match the current origin ('{}').",
                                own.ascii_serialization()
                            ),
                        ));
                    };
                    Ok(Nullable(sh.sw.registration_for_url(url)))
                },
            )?,
        )?;
    }
    {
        let sh = s.clone();
        out.set(
            "unregister",
            Function::new(ctx.clone(), move |id: u32| -> bool {
                sh.sw.unregister(&sh.origin().ascii_serialization(), id)
            })?,
        )?;
    }
    {
        let sh = s.clone();
        out.set(
            "update",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, job: u32, id: u32| -> Result<()> {
                    let job = Job {
                        client: sh.sw_client_id(),
                        id: job,
                    };
                    sh.sw
                        .update(&sh.origin().ascii_serialization(), id, job)
                        .map_err(|(name, message)| reject(&ctx, name, &message))
                },
            )?,
        )?;
    }
    {
        let sh = s.clone();
        out.set(
            "post",
            Function::new(ctx.clone(), move |id: u32, wire: String| -> bool {
                let client = sh.sw_client_id();
                let wire = Parcel::new(&sh.hub, wire);
                let origin = sh.origin().ascii_serialization();
                sh.sw.post_to_worker(&origin, id, client, wire)
            })?,
        )?;
    }
    let sh = s.clone();
    let origin = move || sh.origin().ascii_serialization();
    out.set(
        "outside",
        host::natives(ctx, Arc::downgrade(&s.sw), origin)?,
    )?;
    Ok(out)
}

// ---------------------------------------------------------------------------
// Worker-realm (service worker) natives.
// ---------------------------------------------------------------------------

/// `self.registration`, `clients`, lifecycle and fetch-response natives plus
/// the shared CacheStorage surface.
pub(crate) fn install_worker<'js>(
    ctx: &Ctx<'js>,
    n: &Object<'js>,
    s: &Rc<crate::worker::WorkerShared>,
) -> Result<()> {
    let sw = s.sw.as_ref();
    let origin = s.origin.storage().map(str::to_owned);
    let manager = s.caches.as_ref().and_then(std::sync::Weak::upgrade);
    let origin_fn = { Rc::new(move || origin.clone()) as Rc<dyn Fn() -> Option<String>> };
    cache_natives(ctx, n, manager.clone(), origin_fn)?;
    let Some(sw) = sw else {
        return Ok(());
    };
    let own = sw.origin.clone();
    n.set(
        "outside",
        host::natives(ctx, sw.manager.clone(), move || own.clone())?,
    )?;
    host::window_natives(ctx, n, &sw.manager, sw.reg)?;
    {
        let ws = s.clone();
        // `registration.unregister()` and `update()`.
        n.set(
            "swUnregister",
            Function::new(ctx.clone(), move || -> bool {
                let sw = ws.sw.as_ref();
                sw.and_then(|sw| Some(sw.manager.upgrade()?.unregister(&sw.origin, sw.reg)))
                    .unwrap_or(false)
            })?,
        )?;
    }
    {
        let ws = s.clone();
        n.set(
            "swUpdate",
            Function::new(ctx.clone(), move || {
                // (No document waits for it.)
                let job = Job { client: 0, id: 0 };
                if let Some(sw) = ws.sw.as_ref()
                    && let Some(manager) = sw.manager.upgrade()
                {
                    let _ = manager.update(&sw.origin, sw.reg, job);
                }
            })?,
        )?;
    }
    {
        let ws = s.clone();
        n.set(
            "swInfo",
            Function::new(ctx.clone(), move |ctx: Ctx<'js>| -> Result<Array<'js>> {
                let Some(sw) = ws.sw.as_ref() else {
                    return Err(Exception::throw_type(&ctx, "not a service worker"));
                };
                let a = Array::new(ctx.clone())?;
                a.set(0, sw.script_url.clone())?;
                a.set(1, sw.scope.clone())?;
                a.set(2, sw.origin.clone())?;
                a.set(3, i32::from(sw.resume))?;
                a.set(4, sw.reg)?;
                Ok(a)
            })?,
        )?;
    }
    {
        let ws = s.clone();
        n.set(
            "swStarted",
            Function::new(ctx.clone(), move || {
                if let Some(sw) = ws.sw.as_ref()
                    && let Some(tx) = sw.start.borrow_mut().take()
                {
                    if !sw.resume {
                        ws.send(FromWorker::Sw(SwEvent::Evaluated));
                    }
                    let _ = tx.send(Ok(()));
                }
            })?,
        )?;
    }
    for (name, event) in [
        ("swInstalled", SwEvent::Installed),
        ("swActivating", SwEvent::Activating),
        ("swActivated", SwEvent::Activated),
        ("swFailed", SwEvent::Failed),
        ("swClaim", SwEvent::Claim),
    ] {
        let ws = s.clone();
        n.set(
            name,
            Function::new(ctx.clone(), move || ws.send(FromWorker::Sw(event)))?,
        )?;
    }
    {
        let ws = s.clone();
        n.set(
            "swSelfPost",
            Function::new(ctx.clone(), move |wire: String| {
                ws.post_to_self(wire);
            })?,
        )?;
    }
    {
        let ws = s.clone();
        n.set(
            "fetchReply",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>,
                      id: u32,
                      status: i32,
                      headers: Vec<String>,
                      body: Value<'js>|
                      -> Result<()> {
                    let Some(sw) = ws.sw.as_ref() else {
                        return Ok(());
                    };
                    let Some(reply) = sw.pending.borrow_mut().remove(&id) else {
                        return Ok(());
                    };
                    let (status, headers, body) = if status < 0 {
                        (0, Vec::new(), Vec::new())
                    } else {
                        let headers = headers
                            .chunks(2)
                            .filter(|c| c.len() == 2)
                            .map(|c| (c[0].clone(), c[1].clone()))
                            .collect();
                        let body = js_bytes(body).unwrap_or_default();
                        let _ = &ctx;
                        (status as u16, headers, body)
                    };
                    let _ = reply.send((status > 0).then_some(SwReply {
                        status,
                        headers,
                        body,
                    }));
                    Ok(())
                },
            )?,
        )?;
    }
    {
        let ws = s.clone();
        n.set(
            "swClients",
            Function::new(ctx.clone(), move |all: bool| -> Vec<Vec<String>> {
                let Some(sw) = ws.sw.as_ref() else {
                    return Vec::new();
                };
                let Some(manager) = sw.manager.upgrade() else {
                    return Vec::new();
                };
                manager
                    .clients_of_reg(sw.reg, all)
                    .unwrap_or_default()
                    .iter()
                    .map(|client| client.row())
                    .collect()
            })?,
        )?;
    }
    {
        let ws = s.clone();
        n.set(
            "swClientPost",
            Function::new(ctx.clone(), move |client: u32, wire: String| {
                let Some(sw) = ws.sw.as_ref() else {
                    return;
                };
                if let Some(manager) = sw.manager.upgrade() {
                    let wire = Parcel::new(&ws.hub, wire);
                    manager.client_message_from_worker(sw.reg, client, wire);
                }
            })?,
        )?;
    }
    {
        let ws = s.clone();
        n.set(
            "swSkipWaiting",
            Function::new(ctx.clone(), move || {
                let _ = &ws;
            })?,
        )?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Types shared with `worker.rs`.
// ---------------------------------------------------------------------------

/// Lifecycle progress of a service worker.
#[derive(Clone, Copy, Debug)]
pub(crate) enum SwEvent {
    /// The script ran; `install` is being dispatched.
    Evaluated,
    Installed,
    Activating,
    Activated,
    /// `install` failed.
    Failed,
    /// `clients.claim()`: the registration takes over every client in its
    /// scope.
    Claim,
}

/// Per-worker service worker configuration.
#[derive(Clone)]
pub(crate) struct SwInit {
    pub manager: Weak<ServiceWorkers>,
    pub reg: u32,
    pub origin: String,
    pub scope: Url,
    /// Start the script for events without running install/activate again.
    pub resume: bool,
    /// Signals `register()` when the script started (or failed).
    pub start: Sender<std::result::Result<(), String>>,
}

/// A service worker's runtime state inside its thread.
pub(crate) struct SwWorker {
    pub manager: Weak<ServiceWorkers>,
    pub reg: u32,
    pub origin: String,
    pub scope: String,
    pub script_url: String,
    pub resume: bool,
    pub start: RefCell<Option<Sender<std::result::Result<(), String>>>>,
    pub pending: RefCell<HashMap<u32, Sender<Option<SwReply>>>>,
}

/// A request handed to a `fetch` event (native values, not a JS object).
#[derive(Clone)]
pub(crate) struct SwRequestDesc {
    pub url: String,
    pub method: String,
    /// Flat name/value pairs.
    pub headers: Vec<String>,
    pub body: Option<Vec<u8>>,
    pub destination: String,
    pub redirect: lumen_common::net::Redirect,
    pub mode: &'static str,
    pub credentials: &'static str,
    pub cache: &'static str,
    pub referrer: String,
    pub client_url: Option<String>,
    pub client_id: String,
    pub resulting_client_id: String,
    /// A [`ToWorker::Preload`] follows.
    pub preload: bool,
}

/// What the worker answered with `respondWith`.
#[derive(Clone, Debug)]
pub(crate) struct SwReply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}
