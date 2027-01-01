//! # lumen-script (P2-Script) — JavaScript
//!
//! [`ScriptEngine`] implements [`lumen_common::script::ScriptService`]: one
//! instance per process (it owns `localStorage`), creating one QuickJS-NG
//! runtime + context per scripted document (`PLAN.md` §8.2, P2-Script).
//!
//! ## Design
//!
//! * **Native core + JS prelude.** Rust exposes a private set of small native
//!   functions that work on `NodeId` numbers (tree navigation and mutation
//!   through `Document`'s recording methods, attributes, selectors through
//!   `services.style`, fragment parse/serialize through `services.html`,
//!   layout/style queries through the [`ScriptHost`], timers, network,
//!   storage, history, dialogs, console). The Web API surface (`Node`,
//!   `Element`, events, `fetch`, `XMLHttpRequest`, `URL`, …) is written in
//!   JavaScript on top of them: `src/prelude.js` (the core, evaluated per
//!   context) and `src/lazy.js` (chunks evaluated on first use: `dom` —
//!   style/classList/dataset/geometry/reflected attributes/rare Node and
//!   Document members, reached through a proxy spliced into the Node/
//!   Element/Document prototype chains until loaded; `forms` — form
//!   controls, validation, form submission/reset, `el.click()` activation
//!   of controls and labels, reached the same way through the prototypes of
//!   the form-associated element classes and `<form>` named access; `win` —
//!   storage, `matchMedia`, location/history, console object inspection,
//!   clipboard, rare events; `net` — fetch/XHR/Blob/FormData/
//!   AbortController; `url`; `extra` — MutationObserver/DOMParser/
//!   MessageChannel/IntersectionObserver/PerformanceObserver). QuickJS keeps the
//!   source text of every function in the heap (nested functions again), so
//!   the prelude is minified (comments and indentation stripped) and never
//!   wrapped in an outer function, and external scripts and modules ≥ 16 KiB
//!   are compiled without their function source
//!   (`JS_EVAL_FLAG_STRIP_SOURCE`). Such a script's text is not kept,
//!   only its length and hash (`fnsource.rs`): `Function.prototype.toString`
//!   (a proxy that still looks native) fetches the text again — normally
//!   from the fetcher's memory cache, verified against the hash, held for
//!   the rest of the entry — and finds a stripped function's text from its
//!   position (MediaWiki's module store saves `String(fn)` to
//!   `localStorage` and evaluates it on the next visit). QuickJS allocates
//!   through Rust's global allocator, sharing one heap with the rest of the
//!   engine. `on<type>` properties of nodes and other targets are served by
//!   one proxy; the window has none in its chain (undeclared globals must
//!   still throw `ReferenceError`), so `window.on<type>` are plain data
//!   properties read at dispatch time.
//! * **Intersection observers** are checked in the rendering update (after
//!   the animation frame callbacks, `ScriptContext::run_animation_frame`)
//!   while they have targets; a frame is requested on `observe`, after
//!   entries that changed the DOM and after trusted events that move boxes
//!   (`scroll`, `resize`, `load` …). The root rectangle is the viewport or
//!   the root element's border box plus `rootMargin`; ancestors' overflow
//!   clipping is not applied. `PerformanceObserver` supports no entry type.
//! * **Wrappers.** One wrapper per `NodeId` (identity and expandos kept).
//!   Wrappers of connected nodes are held strongly, wrappers of detached
//!   nodes only weakly (`WeakRef` + `FinalizationRegistry`); when the last
//!   wrapper inside a detached subtree dies, the subtree is
//!   [`Document::recycle`](lumen_common::dom::Document::recycle)d. Wrappers
//!   cost ≈100 B each.
//! * **Entries.** Every [`ScriptContext`] method is an *entry*: it arms the
//!   interrupt deadline ([`ScriptLimits::entry_timeout`]), runs, drains the
//!   microtask queue (bounded by the same deadline), reports uncaught errors
//!   and unhandled rejections as `Console` errors (with URL and line), and
//!   demotes wrappers of nodes detached during the entry.
//! * **Document lifecycle facts** are inferred from the page's dispatches:
//!   `readystatechange` on the document moves `document.readyState` from
//!   `loading` to `interactive` (first) and `complete` (second), and so does
//!   `DOMContentLoaded` / window `load`. While `readyState` is `loading`,
//!   `document.write` from a classic script run with an element is buffered
//!   and inserted after that element (fragment-parsed with the element's
//!   parent as context) before `run_classic` returns; afterwards it is
//!   ignored with a console warning.
//! * **Network.** `fetch`/XHR run on helper threads (≤ 6 per context, queue
//!   beyond) through the shared `Fetcher`, with CORS (preflight, credentials,
//!   response tainting/filtering), `no-cors` opaque responses and mixed-content
//!   blocking; results are delivered by `run_pending`. Synchronous XHR and
//!   static imports not there yet fetch on the tab
//!   thread; the entry deadline is paused while blocked.
//!
//! RAM (measured; `empty_context_heap`, `library_script_heap`,
//! `large_external_scripts_drop_function_source`, `process_ram_measurement`
//! tests, release build): an empty context is 0.49 MB of JS heap (510,888 B
//! with the phase-3 hooks and observer stubs; +0.52 MB process private bytes); the `dom` chunk
//! adds 0.31 MB when first used, `forms` 0.15 MB, the other chunks together
//! 0.18 MB; a ~300 KB library-like script adds 2.4 MB
//! of heap after GC inline, 2.0 MB as an external script (source stripped;
//! its text is fetched again when a function is stringified).
//! Wikipedia "Rust (programming language)" (2026-11-30, in-process harness,
//! after GC): 10.9 MB of JS heap — 9.7 MB without `IntersectionObserver` and
//! stringified functions, +0.3 MB for the modules that run once Vector's
//! observers work, +0.9 MB of module sources MediaWiki's module store keeps
//! (plus 0.88 MB of them in `localStorage`); the text of its 5 stripped
//! scripts (1.14 MB) is not kept.
//! `localStorage` ≤ 5 MiB per origin and ≤ 16 MiB per process (least
//! recently used origins are evicted); console ≤ 100 messages/s, ≤ 4 KiB
//! each; ≤ 50 history states of ≤ 64 KiB.
//!
//! Forms (phase 3, `PLAN.md` §9.2): control state lives in the page; the
//! `F` natives (`forms.rs`, built on first use) expose the `ScriptHost` form
//! methods and the form flags. Script fires the events of script-initiated
//! form algorithms itself (`el.click()` checkbox/radio pre-activation with
//! revert on cancel, `requestSubmit`, `reset`, `checkValidity`/
//! `reportValidity`), then calls the host; trusted clicks run no default
//! action here (the page does them, `<summary>` included). `<input pattern>`
//! is matched by [`ScriptContext::pattern_matches`] with QuickJS `RegExp`
//! (`v` flag; ≤ 16 compiled patterns cached per context).
//!
//! Known limitations: static imports are fetched synchronously (mostly ahead of
//! time, `modprefetch.rs`; dynamic `import()` waits for nothing); no CSSOM, Range/Selection, Shadow DOM or custom elements; CORS
//! checks apply to the final response of a redirect chain only;
//! `RadioNodeList`s are static snapshots; `valueAsNumber` covers
//! `number range date month time datetime-local`.

// `deny`, not `forbid`: the single exception is `context::eval_stripped`
// (one FFI round trip that drops function source text, PLAN.md §2.1).
#![deny(unsafe_code)]

mod audio;
mod base64;
mod cache_store;
mod canvas;
#[allow(unsafe_code)]
mod code;
mod code_cache;
mod codec;
mod codecs;
mod context;
mod csp;
mod css;
mod css_defaults;
#[cfg(test)]
mod damaged;
mod decoder;
mod docwrite;
mod eme;
mod fnsource;
mod forms;
mod hub;
mod idb_store;
mod importmap;
mod imports;
mod inline_style;
mod inner_text;
mod intl;
mod leave;
mod media;
mod modprefetch;
mod mstream;
mod muted;
mod natives;
mod net;
mod observe;
mod offsets;
// (`build.rs` uses some of it.)
#[allow(unsafe_code, dead_code)]
mod own_files;
mod pac;
mod permissions;
mod pixels;
mod precompile;
mod profile;
// Asks the engine to run another realm's functions on adopted nodes.
#[allow(unsafe_code)]
mod realm;
mod rtc;
mod scarce;
mod shared;
mod socket;
mod storage;
mod sw;
mod trusted;
// WebAssembly's only unsafe island: an ArrayBuffer aliasing linear
// memory and re-entry from a host callback (PLAN.md §5).
mod vitals;
mod wasm;
#[allow(unsafe_code)]
mod wasm_abi;
mod wc;
/// Windows CNG backend (`bcrypt.dll`): the crate's crypto `unsafe` island.
#[allow(unsafe_code)]
mod webcrypto;
/// Software WebGL 1.0 (GLSL compiler, CPU rasterizer). Helpers that complete
/// the GL/GLSL surface but are not called yet are kept for the next passes.
#[allow(dead_code)]
mod webgl;
mod webxml;
mod worker;
mod worklet;
mod xml;
mod xpath;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lumen_common::script::{ScriptContext, ScriptHost, ScriptService};
use lumen_common::{EngineServices, Url};

#[cfg(debug_assertions)]
#[doc(hidden)]
pub use code::{OwnGlobals, own_globals};
/// Re-exports of the service worker entry points.
pub use pac::proxy_script;
pub use sw::{ServiceWorkerFetcher, ServiceWorkerHost, ServiceWorkers};

/// Per-context resource limits (`PLAN.md` §8.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScriptLimits {
    /// Hard JS heap limit; allocations beyond it throw `out of memory`.
    pub memory_limit: usize,
    /// Heap growth that triggers the cycle collector.
    pub gc_threshold: usize,
    /// Maximum JS stack size.
    pub max_stack: usize,
    /// Longest a single entry (event dispatch, timer batch, microtask drain
    /// …) may run before the interrupt handler aborts it.
    pub entry_timeout: Duration,
    /// Longest a classic/module script evaluation (parse + compile + run)
    /// may take. The tab thread is off the UI thread, and a large app bundle
    /// (Instagram's initial bundle, Next.js hydration) legitimately runs for
    /// several seconds; runaway loops are still interrupted at this limit.
    pub script_timeout: Duration,
}

impl Default for ScriptLimits {
    fn default() -> Self {
        ScriptLimits {
            // A runaway cap, not a budget: pages expect the 4 GiB of
            // Chrome. (Duolingo's start page parses 14 MB of JSON for one
            // animation, 1.3 MB many times for others, and stayed blank
            // with 512 MiB.)
            memory_limit: 2 << 30,
            gc_threshold: 2 << 20,
            // QuickJS measures the native stack between its stack top and
            // the current frame (≈0.9 KiB per JS call); Chrome allows
            // ≈10k frames of simple recursion and scripts probe for it (4 MiB
            // gave 4.6k). Tab, frame and worker threads reserve 16 MiB, so
            // 10 MiB leaves 6 MiB for Rust frames and callbacks.
            max_stack: 10 << 20,
            entry_timeout: Duration::from_secs(15),
            script_timeout: Duration::from_secs(15),
        }
    }
}

/// Process-wide JavaScript service (shared by all tabs). Owns the site
/// storage (`localStorage`, IndexedDB files, CacheStorage: in memory, or
/// persisted per profile with [`ScriptEngine::with_storage_dir`]) and the
/// service worker registrations.
pub struct ScriptEngine {
    limits: ScriptLimits,
    storage: Arc<storage::SiteStorage>,
    /// Cross-realm MessagePort/BroadcastChannel routing (process lifetime).
    hub: Arc<hub::Hub>,
    /// Process-wide `SharedWorker` runtimes.
    shared_workers: Arc<Mutex<worker::SharedWorkers>>,
    /// Service worker registrations, clients and caches.
    service_workers: Arc<ServiceWorkers>,
    /// Site permissions and the platform services behind them.
    perms: Arc<permissions::Perms>,
}

impl std::fmt::Debug for ScriptEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ScriptEngine { .. }")
    }
}

impl Default for ScriptEngine {
    fn default() -> ScriptEngine {
        let hub = Arc::new(hub::Hub::default());
        let storage = storage::SiteStorage::new();
        let service_workers =
            ServiceWorkers::new(ScriptLimits::default(), hub.clone(), storage.clone());
        let perms = permissions::Perms::new(
            lumen_common::permissions::PermissionStore::in_memory(),
            Arc::new(lumen_common::permissions::NoDevices),
            &hub,
        );
        service_workers.set_permissions(perms.store.clone());
        ScriptEngine {
            limits: ScriptLimits::default(),
            storage,
            hub,
            shared_workers: Arc::default(),
            service_workers,
            perms,
        }
    }
}

impl ScriptEngine {
    pub fn new() -> ScriptEngine {
        ScriptEngine::default()
    }

    /// An engine whose contexts use `limits` instead of the defaults.
    pub fn with_limits(limits: ScriptLimits) -> ScriptEngine {
        let mut engine = ScriptEngine::default();
        engine.limits = limits;
        engine.service_workers =
            ServiceWorkers::new(limits, engine.hub.clone(), engine.storage.clone());
        engine
            .service_workers
            .set_permissions(engine.perms.store.clone());
        engine
    }

    /// Persist site storage (`localStorage`, IndexedDB, CacheStorage) under
    /// `dir` (the profile's local data). `None`, or no call, keeps it in
    /// memory for the process lifetime (tests, incognito).
    pub fn with_storage_dir(self, dir: Option<std::path::PathBuf>) -> ScriptEngine {
        if let Some(dir) = dir {
            self.storage.set_dir(dir);
        }
        self
    }

    /// Write pending site-storage changes now (clean shutdown). Cheap when
    /// nothing changed; a no-op for in-memory engines.
    pub fn flush_storage(&self) {
        self.storage.flush();
    }

    /// Clear browsing data: every origin's `localStorage`, IndexedDB
    /// databases, caches and service workers, in memory and on disk.
    pub fn clear_site_data(&self) {
        self.service_workers.unregister_all(|_| true);
        self.storage.clear_all();
    }

    /// The same for some origins.
    pub fn clear_site_data_of(&self, origins: &std::collections::HashSet<String>) {
        self.service_workers
            .unregister_all(|origin| origins.contains(origin));
        for origin in origins {
            self.storage.clear_origin(origin);
        }
    }

    /// The build compiled scripts are of, for a process that cannot see it.
    pub fn with_build(self, build: u64) -> ScriptEngine {
        code_cache::set_build(build);
        self
    }

    /// Delete the compiled scripts kept on disk.
    pub fn clear_code_cache(&self) {
        code_cache::clear();
    }

    /// Persist service worker registrations in `path` (a profile file: scope
    /// and script URL per origin) and load the ones already recorded there.
    pub fn with_service_worker_file(self, path: Option<std::path::PathBuf>) -> ScriptEngine {
        self.service_workers.set_persist_path(path);
        self
    }

    /// Keep compiled bytecode of large scripts in `dir` across loads and
    /// sessions (see `code_cache.rs`); `None` leaves the cache off.
    pub fn with_code_cache_dir(self, dir: Option<std::path::PathBuf>) -> ScriptEngine {
        code_cache::set_dir(dir);
        self
    }

    /// Use the profile's permission decisions (`store`; the default is an
    /// empty in-memory store) — the shell answers prompts and edits
    /// decisions through the same store.
    pub fn with_permissions(
        mut self,
        store: Arc<lumen_common::permissions::PermissionStore>,
    ) -> ScriptEngine {
        self.service_workers.set_permissions(store.clone());
        self.perms = permissions::Perms::new(store, self.perms.devices.clone(), &self.hub);
        self
    }

    /// Platform services behind granted permissions (location, media
    /// devices, clipboard reads); the default has none.
    pub fn with_devices(
        mut self,
        devices: Arc<dyn lumen_common::permissions::DeviceServices>,
    ) -> ScriptEngine {
        // The store is already routed to this engine's hub.
        self.perms = Arc::new(permissions::Perms {
            store: self.perms.store.clone(),
            devices,
        });
        self
    }

    /// The profile's permission store.
    pub fn permissions(&self) -> Arc<lumen_common::permissions::PermissionStore> {
        self.perms.store.clone()
    }

    /// The ports of its realms, for a browser with several processes.
    pub fn port_links(&self) -> Arc<dyn lumen_common::script::PortLinks> {
        Arc::new(hub::Links(self.hub.clone()))
    }

    /// The process-wide service worker manager (the shell wraps its fetcher
    /// with [`ServiceWorkerFetcher`] using this).
    pub fn service_workers(&self) -> Arc<ServiceWorkers> {
        self.service_workers.clone()
    }
}

impl ScriptService for ScriptEngine {
    fn hand_over(&self) -> Option<lumen_common::disk::Stores> {
        Some(lumen_common::disk::Stores {
            permissions: self.permissions(),
            devices: self.perms.devices.clone(),
            storage: self.storage.dir(),
            workers: self.service_workers.hand_over(),
            code: code_cache::folder(),
            build: code_cache::build(),
        })
    }

    fn create_context(
        &self,
        host: Rc<RefCell<dyn ScriptHost>>,
        services: &EngineServices,
    ) -> Box<dyn ScriptContext> {
        Box::new(context::JsContext::new(
            host,
            services.clone(),
            self.limits,
            self.hub.clone(),
            self.shared_workers.clone(),
            self.service_workers.clone(),
            self.perms.clone(),
        ))
    }

    fn switched(
        &self,
        url: &Url,
        name: lumen_common::permissions::PermissionName,
        usual: bool,
    ) -> bool {
        self.perms.store.switched(url, name, usual)
    }

    fn serves(&self, origin: &lumen_common::Origin) -> bool {
        origin.is_tuple() && self.service_workers.serves(&origin.ascii_serialization())
    }

    fn precompile_classic(&self, source: &str, url: &Url, external: bool, wait: bool) {
        let strip = external && source.len() >= context::STRIP_SOURCE_MIN;
        let limits = precompile::Limits {
            max_stack: self.limits.max_stack,
            memory_limit: self.limits.memory_limit,
        };
        precompile::submit(source, url.as_str(), strip, wait, limits);
    }
}
