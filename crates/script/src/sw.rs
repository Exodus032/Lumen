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

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use lumen_common::EngineServices;
use lumen_common::Url;
use lumen_common::net::{
    Destination, EventSourceConn, EventSourceRequest, FetchStream, Fetcher, Method, Request,
    Response, ResponseHead, WebSocketConn, WebSocketRequest,
};
use rquickjs::{Array, ArrayBuffer, Ctx, Exception, Function, Object, Result, Value};

use crate::natives::{Nullable, js_bytes};
use crate::shared::Shared;
use crate::worker::{self, FromWorker, ToWorker, WorkerOptions};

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

struct RegState {
    /// The script ran and its `activate` event completed at least once.
    installed: bool,
    /// The registration currently controls clients (installing done).
    active: bool,
    /// `install`/`activate` failed (the registration stays, inactive).
    failed: Option<String>,
    runtime: Option<Arc<SwRuntime>>,
}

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
    pub script_url: Url,
    pub scope: Url,
    pub module: bool,
    /// The directory of the script URL: the default (widest) scope.
    script_dir: Url,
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
        let script_dir = script_url.join("./").unwrap_or_else(|_| script_url.clone());
        Registration {
            id,
            origin,
            script_url,
            scope,
            module,
            script_dir,
            manager,
            state: Mutex::new(RegState {
                installed: false,
                active: false,
                failed: None,
                runtime: None,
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
            let mut st = reg.state.lock().unwrap();
            st.installed = true;
            st.active = true;
        }
        reg
    }

    fn installed(&self) -> bool {
        self.state.lock().unwrap().installed
    }

    /// State as the page sees it: `[installing, active]`.
    fn flags(&self) -> (bool, bool) {
        let st = self.state.lock().unwrap();
        (!st.installed && st.failed.is_none(), st.active)
    }

    fn set_runtime(&self, runtime: Arc<SwRuntime>) {
        self.state.lock().unwrap().runtime = Some(runtime);
    }

    fn clear_runtime(&self, which: &Arc<SwRuntime>) {
        let mut st = self.state.lock().unwrap();
        if let Some(current) = &st.runtime
            && Arc::ptr_eq(current, which)
        {
            st.runtime = None;
        }
    }

    fn stop_runtime(&self) {
        if let Some(runtime) = self.state.lock().unwrap().runtime.take() {
            runtime.stop();
        }
    }

    fn set_active(&self) {
        let mut st = self.state.lock().unwrap();
        st.installed = true;
        st.active = true;
        st.failed = None;
    }

    fn set_failed(&self, message: String) {
        let mut st = self.state.lock().unwrap();
        st.failed = Some(message);
        st.active = false;
    }

    /// The live runtime, starting one (resume, no install) when the
    /// registration is installed but its worker was stopped.
    fn ensure_runtime(self: &Arc<Self>) -> Option<Arc<SwRuntime>> {
        if let Some(rt) = self.state.lock().unwrap().runtime.clone() {
            return Some(rt);
        }
        self.start(false).ok()?;
        self.state.lock().unwrap().runtime.clone()
    }

    /// Start the worker thread; blocks until the script was evaluated (and,
    /// for `fresh`, its `install` event dispatched). `fresh` runs install and
    /// activate; otherwise the script is resumed for an event.
    fn start(self: &Arc<Self>, fresh: bool) -> std::result::Result<(), String> {
        let manager = self
            .manager
            .upgrade()
            .ok_or_else(|| "the service worker manager is gone".to_owned())?;
        let services = manager
            .worker_services()
            .ok_or_else(|| "service workers are not available".to_owned())?;
        let _guard = self.start_lock.lock().unwrap();
        if let Some(rt) = self.state.lock().unwrap().runtime.clone() {
            if !fresh {
                return Ok(());
            }
            // A fresh start (register/update) replaces the old worker.
            rt.stop();
            self.state.lock().unwrap().runtime = None;
        }
        let (to_tx, to_rx) = mpsc::channel();
        let (from_tx, from_rx) = mpsc::channel();
        let (start_tx, start_rx) = mpsc::channel();
        let terminate = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let options = WorkerOptions {
            source: None,
            url: self.script_url.clone(),
            module: self.module,
            name: String::new(),
            top_level: None,
            limits: manager.limits,
            waker: None,
            hub: manager.hub.clone(),
            storage: manager.storage.clone(),
            shared: false,
            sw: Some(SwInit {
                manager: self.manager.clone(),
                reg: self.id,
                origin: self.origin.clone(),
                scope: self.scope.clone(),
                script_dir: self.script_dir.clone(),
                resume: !fresh,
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
                .map_err(|e| format!("cannot start the service worker: {e}"))?;
        }
        {
            let heap = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let wake = to_tx.clone();
            let spawned = std::thread::Builder::new()
                .name(format!("lumen-sw-script-{}", self.id))
                .stack_size(worker::WORKER_STACK_SIZE)
                .spawn(move || {
                    worker::worker_main(options, services, from_tx, to_rx, terminate, wake, heap)
                });
            if let Err(e) = spawned {
                return Err(format!("cannot start the service worker: {e}"));
            }
        }
        self.set_runtime(runtime.clone());
        match start_rx.recv_timeout(START_TIMEOUT) {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => {
                runtime.stop();
                self.clear_runtime(&runtime);
                Err(e)
            }
            Err(_) => {
                runtime.stop();
                self.clear_runtime(&runtime);
                Err("the service worker script did not start in time".to_owned())
            }
        }
    }

    fn info(&self) -> Vec<String> {
        let (installing, active) = self.flags();
        vec![
            self.id.to_string(),
            self.script_url.as_str().to_owned(),
            self.scope.as_str().to_owned(),
            u8::from(installing).to_string(),
            u8::from(active).to_string(),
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
/// Registered lazily when its realm first touches `navigator.serviceWorker`.
pub(crate) struct SwClient {
    pub id: u32,
    pub url: Url,
    pub origin: String,
    queue: Mutex<Vec<ClientMsg>>,
    waker: Option<Arc<dyn Fn() + Send + Sync>>,
    manager: Weak<ServiceWorkers>,
}

#[derive(Clone, Debug)]
pub(crate) enum ClientMsg {
    Message {
        wire: String,
        script_url: String,
        scope: String,
    },
    Controller {
        script_url: String,
        scope: String,
    },
}

impl SwClient {
    fn wake(&self) {
        if let Some(wake) = &self.waker {
            wake();
        }
    }

    /// Take the queued events (kind tag + strings, as `swDeliver` expects).
    pub(crate) fn take(&self) -> Vec<Vec<String>> {
        let mut queue = self.queue.lock().unwrap();
        std::mem::take(&mut *queue)
            .into_iter()
            .map(|m| match m {
                ClientMsg::Message {
                    wire,
                    script_url,
                    scope,
                } => vec!["message".to_owned(), wire, script_url, scope],
                ClientMsg::Controller { script_url, scope } => {
                    vec!["controller".to_owned(), script_url, scope]
                }
            })
            .collect()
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
            self_ref: Mutex::new(Weak::new()),
        });
        *sw.self_ref.lock().unwrap() = Arc::downgrade(&sw);
        sw
    }

    fn weak_self(&self) -> Weak<ServiceWorkers> {
        self.self_ref.lock().unwrap().clone()
    }

    /// Load persisted registrations from `path` (TSV: origin, script, scope,
    /// module) and persist later changes there.
    pub(crate) fn set_persist_path(&self, path: Option<PathBuf>) {
        *self.persist.lock().unwrap() = path.clone();
        let Some(path) = path else {
            return;
        };
        let Ok(text) = std::fs::read_to_string(&path) else {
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

    fn persist_path(&self) -> Option<PathBuf> {
        self.persist.lock().unwrap().clone()
    }

    fn save_locked(&self, state: &SwState) {
        let Some(path) = self.persist_path() else {
            return;
        };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let text: String = state
            .regs
            .iter()
            .map(|r| {
                format!(
                    "{}\t{}\t{}\t{}\n",
                    r.origin,
                    r.script_url.as_str(),
                    r.scope.as_str(),
                    u8::from(r.module)
                )
            })
            .collect();
        let _ = std::fs::write(path, text);
    }

    // --- registrations ---------------------------------------------------

    /// Register (or update) `script_url` under `scope` for `origin`.
    pub(crate) fn register(
        &self,
        origin: &str,
        script_url: Url,
        scope: Url,
        module: bool,
    ) -> std::result::Result<u32, String> {
        if !matches!(script_url.scheme(), "http" | "https") {
            return Err(format!(
                "Failed to register a ServiceWorker: The URL protocol of the script ('{}') is not supported.",
                script_url.scheme()
            ));
        }
        if script_url.origin().ascii_serialization() != origin {
            return Err(format!(
                "Failed to register a ServiceWorker: The origin of the provided scriptURL ('{}') does not match the current origin ('{origin}').",
                script_url.origin().ascii_serialization()
            ));
        }
        if scope.origin().ascii_serialization() != origin {
            return Err(format!(
                "Failed to register a ServiceWorker: The origin of the provided scope ('{}') does not match the current origin ('{origin}').",
                scope.origin().ascii_serialization()
            ));
        }
        let existing = {
            let state = self.inner.lock().unwrap();
            state
                .regs
                .iter()
                .find(|r| r.origin == origin && r.scope == scope)
                .cloned()
        };
        if let Some(reg) = &existing
            && reg.script_url == script_url
            && reg.module == module
            && reg.installed()
            && reg.state.lock().unwrap().runtime.is_some()
        {
            return Ok(reg.id);
        }
        if let Some(reg) = existing {
            reg.start(true)?;
            return Ok(reg.id);
        }
        let reg = {
            let mut state = self.inner.lock().unwrap();
            let id = state.next_reg;
            state.next_reg = state.next_reg.wrapping_add(1).max(1);
            let reg = Arc::new(Registration::new(
                self.weak_self(),
                id,
                origin.to_owned(),
                script_url,
                scope,
                module,
            ));
            state.regs.push(reg.clone());
            self.save_locked(&state);
            reg
        };
        match reg.start(true) {
            Ok(()) => Ok(reg.id),
            Err(e) => {
                let mut state = self.inner.lock().unwrap();
                state.regs.retain(|r| r.id != reg.id);
                self.save_locked(&state);
                Err(e)
            }
        }
    }

    pub(crate) fn unregister(&self, id: u32) -> bool {
        let reg = {
            let mut state = self.inner.lock().unwrap();
            let Some(reg) = state.regs.iter().find(|r| r.id == id).cloned() else {
                return false;
            };
            state.regs.retain(|r| r.id != id);
            self.save_locked(&state);
            reg
        };
        reg.stop_runtime();
        true
    }

    pub(crate) fn update(&self, id: u32) -> std::result::Result<(), String> {
        let reg = self.registration(id).ok_or("no such registration")?;
        reg.start(true)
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
        self.controller(url).map(|r| {
            let mut info = r.info();
            info.truncate(3);
            info
        })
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

    pub(crate) fn registration_info(&self, id: u32) -> Option<Vec<String>> {
        self.registration(id).map(|r| r.info())
    }

    /// The registration matching `url` (its scope containing the URL) or,
    /// for `None`, the current document's registration.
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

    pub(crate) fn new_client(
        self: &Arc<Self>,
        url: Url,
        waker: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Arc<SwClient> {
        let id = {
            let mut state = self.inner.lock().unwrap();
            let id = state.next_client;
            state.next_client = state.next_client.wrapping_add(1).max(1);
            id
        };
        let client = Arc::new(SwClient {
            id,
            origin: url.origin().ascii_serialization(),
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
        client
    }

    fn push_to_client(&self, id: u32, msg: ClientMsg) {
        let client = self.inner.lock().unwrap().clients.get(&id).cloned();
        if let Some(client) = client.and_then(|c| c.upgrade()) {
            client.queue.lock().unwrap().push(msg);
            client.wake();
        }
    }

    fn notify_controllers(&self, reg: &Registration) {
        let clients: Vec<Arc<SwClient>> = {
            let state = self.inner.lock().unwrap();
            state
                .clients
                .values()
                .filter_map(Weak::upgrade)
                .filter(|c| c.origin == reg.origin && scope_matches(&reg.scope, &c.url))
                .collect()
        };
        for client in clients {
            client.queue.lock().unwrap().push(ClientMsg::Controller {
                script_url: reg.script_url.as_str().to_owned(),
                scope: reg.scope.as_str().to_owned(),
            });
            client.wake();
        }
    }

    fn clients_of(&self, reg: &Registration) -> Vec<(u32, String)> {
        let state = self.inner.lock().unwrap();
        state
            .clients
            .values()
            .filter_map(Weak::upgrade)
            .filter(|c| c.origin == reg.origin && scope_matches(&reg.scope, &c.url))
            .map(|c| (c.id, c.url.as_str().to_owned()))
            .collect()
    }

    // --- events from worker threads --------------------------------------

    fn handle_event(&self, reg: &Arc<Registration>, runtime: &Arc<SwRuntime>, event: FromWorker) {
        match event {
            FromWorker::SwActivated => {
                reg.set_active();
                self.notify_controllers(reg);
            }
            FromWorker::SwFailed(message) => {
                reg.set_failed(message);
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
        if request.method == Method::Options {
            return None;
        }
        let state = self.inner.lock().unwrap();
        let origin = request.url.origin().ascii_serialization();
        if request.destination == Destination::Document {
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
        let client = request.referrer.as_ref().or(request.top_level.as_ref())?;
        let client_origin = client.origin().ascii_serialization();
        state
            .regs
            .iter()
            .filter(|r| r.origin == client_origin && r.active_or_installed())
            .filter(|r| scope_matches(&r.scope, client))
            .max_by_key(|r| r.scope.as_str().len())
            .cloned()
    }

    fn dispatch(&self, request: &Request) -> Option<Response> {
        let reg = self.registration_for_request(request)?;
        let runtime = reg.ensure_runtime()?;
        let id = self.next_fetch.fetch_add(1, Ordering::Relaxed);
        let desc = SwRequestDesc {
            url: request.url.as_str().to_owned(),
            method: method_name(request.method).to_owned(),
            headers: request
                .headers
                .iter()
                .flat_map(|(k, v)| [k.clone(), v.clone()])
                .collect(),
            body: request.body.clone(),
            destination: destination_name(request.destination).to_owned(),
            client_url: request
                .referrer
                .as_ref()
                .or(request.top_level.as_ref())
                .map(|u| u.as_str().to_owned()),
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
            return None;
        }
        match reply_rx.recv_timeout(FETCH_TIMEOUT) {
            Ok(Some(reply)) => Some(Response {
                url: request.url.clone(),
                status: reply.status,
                headers: reply.headers,
                body: reply.body,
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
        }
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
        let st = self.state.lock().unwrap();
        st.active && st.installed
    }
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

fn method_name(method: Method) -> &'static str {
    match method {
        Method::Get => "GET",
        Method::Head => "HEAD",
        Method::Post => "POST",
        Method::Put => "PUT",
        Method::Delete => "DELETE",
        Method::Patch => "PATCH",
        Method::Options => "OPTIONS",
    }
}

fn destination_name(destination: Destination) -> &'static str {
    match destination {
        Destination::Document => "document",
        Destination::Style => "style",
        Destination::Image => "image",
        Destination::Script => "script",
        Destination::Font => "font",
        Destination::Other => "",
    }
}

/// Fetch a service worker script: text plus headers (for the
/// `Service-Worker-Allowed` check).
pub(crate) fn fetch_script(
    services: &EngineServices,
    url: &Url,
) -> std::result::Result<(String, Vec<(String, String)>), String> {
    let mut request = Request::get(url.clone(), Destination::Script);
    request.cache = lumen_common::net::CacheMode::Reload;
    let response = services
        .fetcher
        .fetch(&request)
        .map_err(|e| e.to_string())?;
    if !response.is_success() {
        return Err(format!("HTTP status {}", response.status));
    }
    let text = String::from_utf8_lossy(
        response
            .body
            .strip_prefix(b"\xEF\xBB\xBF")
            .unwrap_or(&response.body),
    )
    .into_owned();
    Ok((text, response.headers))
}

/// Whether `scope` is allowed by the script's `Service-Worker-Allowed`
/// header (or the script's own directory when there is none).
pub(crate) fn scope_allowed(headers: &[(String, String)], script_dir: &Url, scope: &Url) -> bool {
    let allowed = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("service-worker-allowed"))
        .and_then(|(_, v)| scope.join(v.trim()).ok());
    let max = allowed.unwrap_or_else(|| script_dir.clone());
    path_within(scope.path(), max.path())
}

// ---------------------------------------------------------------------------
// The fetcher wrapper.
// ---------------------------------------------------------------------------

/// A [`Fetcher`] that lets active service workers handle requests first.
pub struct ServiceWorkerFetcher {
    inner: Arc<dyn Fetcher>,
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
        ServiceWorkerFetcher { inner, sw }
    }

    pub fn service_workers(&self) -> &Arc<ServiceWorkers> {
        &self.sw
    }
}

impl Fetcher for ServiceWorkerFetcher {
    fn fetch(&self, request: &Request) -> std::result::Result<Response, lumen_common::Error> {
        if let Some(response) = self.sw.dispatch(request) {
            return Ok(response);
        }
        self.inner.fetch(request)
    }

    fn fetch_stream(
        &self,
        request: &Request,
        out: &mut dyn FetchStream,
    ) -> std::result::Result<(), lumen_common::Error> {
        if let Some(response) = self.sw.dispatch(request) {
            let head = ResponseHead {
                url: response.url,
                status: response.status,
                headers: response.headers,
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
    fn document_cookies(&self, url: &Url) -> String {
        self.inner.document_cookies(url)
    }

    fn set_document_cookie(&self, url: &Url, cookie: &str) {
        self.inner.set_document_cookie(url, cookie);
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
}

// ---------------------------------------------------------------------------
// Manager helpers used by the natives.
// ---------------------------------------------------------------------------

impl ServiceWorkers {
    fn clients_of_reg(&self, reg: u32) -> Option<Vec<(u32, String)>> {
        let reg = self.registration(reg)?;
        Some(self.clients_of(&reg))
    }

    /// `clients.claim()`: this registration takes over every client in its
    /// scope; each gets a `controllerchange`.
    fn claim(&self, reg: u32) -> u32 {
        let Some(registration) = self.registration(reg) else {
            return 0;
        };
        let clients = self.clients_of(&registration);
        for (id, _) in &clients {
            self.push_to_client(
                *id,
                ClientMsg::Controller {
                    script_url: registration.script_url.as_str().to_owned(),
                    scope: registration.scope.as_str().to_owned(),
                },
            );
        }
        clients.len() as u32
    }

    fn client_message_from_worker(&self, reg: u32, client: u32, wire: String) {
        let Some(registration) = self.registration(reg) else {
            return;
        };
        self.push_to_client(
            client,
            ClientMsg::Message {
                wire,
                script_url: registration.script_url.as_str().to_owned(),
                scope: registration.scope.as_str().to_owned(),
            },
        );
    }

    /// `postMessage` from a page to the worker controlling `reg`.
    pub(crate) fn post_to_worker(&self, reg: u32, client: u32, wire: String) -> bool {
        let Some(registration) = self.registration(reg) else {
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
    origin: Rc<dyn Fn() -> String>,
) -> Result<()> {
    {
        let (sw, origin) = (sw.clone(), origin.clone());
        n.set(
            "cacheNames",
            Function::new(ctx.clone(), move || -> Vec<String> {
                sw.as_ref()
                    .map(|s| s.cache_names(&origin()))
                    .unwrap_or_default()
            })?,
        )?;
    }
    {
        let (sw, origin) = (sw.clone(), origin.clone());
        n.set(
            "cacheHas",
            Function::new(ctx.clone(), move |name: String| -> bool {
                sw.as_ref().is_some_and(|s| s.cache_has(&origin(), &name))
            })?,
        )?;
    }
    {
        let (sw, origin) = (sw.clone(), origin.clone());
        n.set(
            "cacheDelete",
            Function::new(ctx.clone(), move |name: String| -> bool {
                sw.as_ref()
                    .is_some_and(|s| s.cache_delete(&origin(), &name))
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
                        .map(|s| s.cache_keys(&origin(), &name, url.as_deref(), ignore))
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
                        .map(|s| s.cache_match_all(&origin(), &name, url.as_deref(), ignore))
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
                    let Some(sw) = sw.as_ref() else {
                        return false;
                    };
                    let body = js_bytes(body).unwrap_or_default();
                    let headers = headers
                        .chunks(2)
                        .filter(|c| c.len() == 2)
                        .map(|c| (c[0].clone(), c[1].clone()))
                        .collect();
                    sw.cache_put(
                        &origin(),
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
                    .is_some_and(|s| s.cache_delete_entry(&origin(), &name, &url))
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
        Rc::new(move || sh.doc_url().origin().ascii_serialization()) as Rc<dyn Fn() -> String>
    };
    cache_natives(ctx, n, Some(s.sw.clone()), origin)
}

/// Natives behind the page realm's `navigator.serviceWorker`.
pub(crate) fn install_page<'js>(ctx: &Ctx<'js>, s: &Rc<Shared>) -> Result<Object<'js>> {
    let out = Object::new(ctx.clone())?;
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
                Nullable(sh.sw.controller_info(&sh.doc_url()))
            })?,
        )?;
    }
    {
        let sh = s.clone();
        out.set(
            "current",
            Function::new(ctx.clone(), move || -> Nullable<Vec<String>> {
                Nullable(sh.sw.registration_for_url(&sh.doc_url()))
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
                      script: String,
                      scope: String,
                      module: bool|
                      -> Result<Vec<String>> {
                    let doc = sh.doc_url();
                    let origin = doc.origin().ascii_serialization();
                    let script_url = doc.join(&script).map_err(|_| {
                        Exception::throw_dom(
                            &ctx,
                            "SyntaxError",
                            &format!(
                                "Failed to register a ServiceWorker: The provided scriptURL ('{script}') is invalid."
                            ),
                        )
                    })?;
                    let scope_url = doc.join(&scope).map_err(|_| {
                        Exception::throw_dom(
                            &ctx,
                            "SyntaxError",
                            &format!(
                                "Failed to register a ServiceWorker: The provided scope ('{scope}') is invalid."
                            ),
                        )
                    })?;
                    match sh.sw.register(&origin, script_url, scope_url, module) {
                        Ok(id) => sh
                            .sw
                            .registration_info(id)
                            .ok_or_else(|| Exception::throw_type(&ctx, "registration disappeared")),
                        Err(e) => {
                            let name = if e.contains("origin") {
                                "SecurityError"
                            } else {
                                "TypeError"
                            };
                            Err(Exception::throw_dom(&ctx, name, &e))
                        }
                    }
                },
            )?,
        )?;
    }
    {
        let sh = s.clone();
        out.set(
            "state",
            Function::new(ctx.clone(), move |id: u32| -> Nullable<Vec<String>> {
                Nullable(sh.sw.registration_info(id))
            })?,
        )?;
    }
    {
        let sh = s.clone();
        out.set(
            "registrations",
            Function::new(ctx.clone(), move || -> Vec<Vec<String>> {
                sh.sw
                    .registrations_info(&sh.doc_url().origin().ascii_serialization())
            })?,
        )?;
    }
    {
        let sh = s.clone();
        out.set(
            "registration",
            Function::new(
                ctx.clone(),
                move |url: Option<String>| -> Nullable<Vec<String>> {
                    let doc = sh.doc_url();
                    let parsed = url.as_deref().and_then(|u| doc.join(u).ok()).unwrap_or(doc);
                    Nullable(sh.sw.registration_for_url(&parsed))
                },
            )?,
        )?;
    }
    {
        let sh = s.clone();
        out.set(
            "unregister",
            Function::new(ctx.clone(), move |id: u32| -> bool { sh.sw.unregister(id) })?,
        )?;
    }
    {
        let sh = s.clone();
        out.set(
            "update",
            Function::new(ctx.clone(), move |ctx: Ctx<'js>, id: u32| -> Result<()> {
                sh.sw
                    .update(id)
                    .map_err(|e| Exception::throw_dom(&ctx, "TypeError", &e))
            })?,
        )?;
    }
    {
        let sh = s.clone();
        out.set(
            "post",
            Function::new(ctx.clone(), move |id: u32, wire: String| -> bool {
                let client = sh.sw_client_id();
                sh.sw.post_to_worker(id, client, wire)
            })?,
        )?;
    }
    {
        let sh = s.clone();
        out.set(
            "messages",
            Function::new(ctx.clone(), move || -> Vec<Vec<String>> {
                sh.sw_client
                    .borrow()
                    .as_ref()
                    .map(|c| c.take())
                    .unwrap_or_default()
            })?,
        )?;
    }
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
    let origin = sw
        .map(|w| w.origin.clone())
        .unwrap_or_else(|| s.url.origin().ascii_serialization());
    let manager = sw.and_then(|w| w.manager.upgrade());
    let origin_fn = {
        let origin = origin.clone();
        Rc::new(move || origin.clone()) as Rc<dyn Fn() -> String>
    };
    cache_natives(ctx, n, manager.clone(), origin_fn)?;
    let Some(_) = sw else {
        return Ok(());
    };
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
                    let _ = tx.send(Ok(()));
                }
            })?,
        )?;
    }
    {
        let ws = s.clone();
        n.set(
            "swActivated",
            Function::new(ctx.clone(), move || {
                ws.send(FromWorker::SwActivated);
            })?,
        )?;
    }
    {
        let ws = s.clone();
        n.set(
            "swFailed",
            Function::new(ctx.clone(), move |message: String| {
                ws.send(FromWorker::SwFailed(message));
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
            Function::new(ctx.clone(), move || -> Vec<Vec<String>> {
                let Some(sw) = ws.sw.as_ref() else {
                    return Vec::new();
                };
                let Some(manager) = sw.manager.upgrade() else {
                    return Vec::new();
                };
                manager
                    .clients_of_reg(sw.reg)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(id, url)| vec![id.to_string(), url, "window".to_owned()])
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
                    manager.client_message_from_worker(sw.reg, client, wire);
                }
            })?,
        )?;
    }
    {
        let ws = s.clone();
        n.set(
            "swClaim",
            Function::new(ctx.clone(), move || -> u32 {
                let Some(sw) = ws.sw.as_ref() else {
                    return 0;
                };
                sw.manager.upgrade().map_or(0, |m| m.claim(sw.reg))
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

/// Per-worker service worker configuration.
#[derive(Clone)]
pub(crate) struct SwInit {
    pub manager: Weak<ServiceWorkers>,
    pub reg: u32,
    pub origin: String,
    pub scope: Url,
    /// The script's own directory (default maximum scope).
    pub script_dir: Url,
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
    pub client_url: Option<String>,
}

/// What the worker answered with `respondWith`.
#[derive(Clone, Debug)]
pub(crate) struct SwReply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}
