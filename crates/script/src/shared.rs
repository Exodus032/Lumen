//! State shared by a context's native functions (behind one `Rc`): the
//! host, services, timers, network bookkeeping, wrapper table, console
//! limiter, history and `document.write` buffering.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender, SyncSender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lumen_common::dom::{Document, NodeId};
use lumen_common::media::{MediaPlayer, VideoSurfaceRef};
use lumen_common::msg::{ConsoleLevel, ConsoleMessage, EngineEvent};
use lumen_common::net::{EventSourceEvent, WebSocketCommand, WebSocketEvent};
use lumen_common::script::ScriptHost;
use lumen_common::{EngineServices, Url};
use rquickjs::{Object, Persistent, Value};

use crate::ScriptLimits;
use crate::fnsource::StrippedSources;
use crate::net::{Plan, ScriptResponse};
use crate::storage::Area;

/// Console rate limit (`PLAN.md` §8.1).
pub(crate) const CONSOLE_PER_SECOND: u32 = 100;
/// Longest console message in bytes.
pub(crate) const CONSOLE_MAX_BYTES: usize = 4096;
/// Concurrent network helper threads per context.
pub(crate) const MAX_PARALLEL_FETCHES: usize = 6;
/// Poll interval while network requests are in flight.
pub(crate) const NET_POLL: Duration = Duration::from_millis(10);
/// Poll interval while a media player is loading/playing/seeking.
pub(crate) const MEDIA_POLL: Duration = Duration::from_millis(40);
/// `history` state entries kept and their size limit.
pub(crate) const MAX_HISTORY_STATES: usize = 50;
pub(crate) const MAX_HISTORY_STATE_BYTES: usize = 64 << 10;

/// One `PerformanceResourceTiming` row kept by the engine (times relative to
/// the document's time origin).
pub(crate) struct PerfResource {
    pub id: u64,
    pub url: Box<str>,
    pub initiator: Box<str>,
    pub start: f64,
    pub duration: f64,
    pub transfer_size: u64,
    pub encoded_body_size: u64,
    pub decoded_body_size: u64,
}

/// One finished network request.
pub(crate) struct NetDone {
    pub id: u32,
    pub result: Result<ScriptResponse, String>,
    /// Sent by a helper thread (frees a helper slot).
    pub from_thread: bool,
    /// A helper thread exiting (no result to deliver; `id` is unused).
    pub finished: bool,
}

/// Checked streaming response head (CORS-tainted view of [`ResponseHead`]).
pub(crate) struct StreamHead {
    pub url: Url,
    pub status: u16,
    pub status_text: &'static str,
    pub headers: Vec<(String, String)>,
    pub kind: &'static str,
    pub redirected: bool,
}

/// Events of one streaming fetch body.
pub(crate) enum StreamEvent {
    Head(StreamHead),
    Chunk(Vec<u8>),
    End,
    Fail(String),
}

/// A streaming fetch in flight.
pub(crate) struct StreamConn {
    pub rx: Receiver<StreamEvent>,
    /// An event taken from `rx` but not consumed yet (`netRead` peeks).
    pub pending: Option<StreamEvent>,
    pub head_delivered: bool,
    /// Set when the request could not even be planned.
    pub error: Option<String>,
}

/// Script network requests of one context.
pub(crate) struct NetState {
    pub tx: Sender<NetDone>,
    pub rx: Receiver<NetDone>,
    /// Helper threads currently running.
    pub threads: usize,
    /// Requests started and not yet delivered to script.
    pub outstanding: usize,
    /// Planned requests waiting for a free helper.
    pub queue: VecDeque<(u32, Plan)>,
    /// Streaming requests waiting for a free helper.
    pub stream_queue: VecDeque<(u32, Plan, SyncSender<StreamEvent>)>,
    /// Requests whose result script no longer wants (`abort()`).
    pub cancelled: HashSet<u32>,
    pub next_id: u32,
    /// Streaming fetches whose body has not ended (JS pulls chunks).
    pub streams: HashMap<u32, StreamConn>,
}

impl NetState {
    pub(crate) fn new() -> NetState {
        let (tx, rx) = channel();
        NetState {
            tx,
            rx,
            threads: 0,
            outstanding: 0,
            queue: VecDeque::new(),
            stream_queue: VecDeque::new(),
            cancelled: HashSet::new(),
            next_id: 1,
            streams: HashMap::new(),
        }
    }

    pub fn in_flight(&self) -> bool {
        self.outstanding > 0
    }
}

/// One live WebSocket (the thread is owned by lumen-net).
pub(crate) struct WsConn {
    pub command: Sender<WebSocketCommand>,
    pub events: Receiver<WebSocketEvent>,
}

/// One live `EventSource`.
pub(crate) struct EsConn {
    pub command: Sender<()>,
    pub events: Receiver<EventSourceEvent>,
}

/// WebSocket/EventSource connections of one context, by script-side id.
#[derive(Default)]
pub(crate) struct SocketState {
    pub ws: HashMap<u32, WsConn>,
    pub sources: HashMap<u32, EsConn>,
    next_id: u32,
}

impl SocketState {
    pub fn next_id(&mut self) -> u32 {
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.next_id
    }
}

/// One scheduled timer.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Timer {
    pub id: u32,
    pub interval: Option<Duration>,
    pub nesting: u32,
}

/// `setTimeout`/`setInterval` queue ordered by (due time, creation order).
#[derive(Debug, Default)]
pub(crate) struct Timers {
    queue: BTreeMap<(Instant, u64), Timer>,
    index: HashMap<u32, (Instant, u64)>,
    next_id: u32,
    seq: u64,
    /// Nesting level of the timer callback currently running (0 outside).
    pub current_nesting: u32,
    /// The running timer was cleared by its own callback.
    pub running: Option<(u32, bool)>,
    /// When the last timer batch ran while hidden (≥ 1 s apart).
    pub last_hidden_batch: Option<Instant>,
}

impl Timers {
    /// Schedule a timer `delay_ms` after `now`; HTML clamps nested timers
    /// (nesting > 5) to ≥ 4 ms.
    pub fn add(&mut self, now: Instant, delay_ms: f64, repeat: bool) -> u32 {
        self.next_id += 1;
        let id = self.next_id;
        let nesting = self.current_nesting + 1;
        let delay = Self::clamp(delay_ms, nesting);
        self.insert(
            now + delay,
            Timer {
                id,
                interval: repeat.then_some(delay),
                nesting,
            },
        );
        id
    }

    fn clamp(delay_ms: f64, nesting: u32) -> Duration {
        let mut ms = if delay_ms.is_finite() && delay_ms > 0.0 {
            delay_ms.min(2_147_483_647.0)
        } else {
            0.0
        };
        if nesting > 5 && ms < 4.0 {
            ms = 4.0;
        }
        Duration::from_secs_f64(ms / 1000.0)
    }

    fn insert(&mut self, due: Instant, timer: Timer) {
        self.seq += 1;
        let key = (due, self.seq);
        self.index.insert(timer.id, key);
        self.queue.insert(key, timer);
    }

    pub fn clear(&mut self, id: u32) {
        if let Some(key) = self.index.remove(&id) {
            self.queue.remove(&key);
        }
        if let Some((running, cleared)) = &mut self.running
            && *running == id
        {
            *cleared = true;
        }
    }

    /// Highest sequence number handed out so far (timers created later are
    /// not run by the current `run_pending`).
    pub fn seq(&self) -> u64 {
        self.seq
    }

    /// The earliest due time, adjusted for hidden-tab throttling.
    pub fn next_due(&self, visible: bool) -> Option<Instant> {
        let (due, _) = *self.queue.keys().next()?;
        Some(match (visible, self.last_hidden_batch) {
            (false, Some(last)) => due.max(last + Duration::from_secs(1)),
            _ => due,
        })
    }

    /// Remove and return the earliest timer due at `now` that existed when
    /// the batch started (`seq_limit`).
    pub fn pop_due(&mut self, now: Instant, seq_limit: u64, visible: bool) -> Option<Timer> {
        if !visible
            && let Some(last) = self.last_hidden_batch
            && now < last + Duration::from_secs(1)
        {
            return None;
        }
        let key = *self
            .queue
            .range(..=(now, u64::MAX))
            .find(|((_, seq), _)| *seq <= seq_limit)?
            .0;
        let timer = self.queue.remove(&key)?;
        self.index.remove(&timer.id);
        Some(timer)
    }

    /// Re-arm an interval timer after its callback ran.
    pub fn rearm(&mut self, now: Instant, timer: Timer) {
        let nesting = timer.nesting + 1;
        let interval = timer.interval.unwrap_or_default();
        let interval = interval.max(Self::clamp(interval.as_secs_f64() * 1000.0, nesting));
        self.insert(now + interval, Timer { nesting, ..timer });
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }
}

/// Console flood protection: ≤ 100 messages per second.
#[derive(Debug)]
pub(crate) struct ConsoleLimiter {
    window: Option<Instant>,
    count: u32,
    suppressed: u32,
}

/// `history.pushState` bookkeeping.
#[derive(Debug, Default)]
pub(crate) struct History {
    /// (URL, JSON state) of pushed/replaced entries, oldest first.
    pub states: VecDeque<(Url, Option<String>)>,
    /// Entries added by this document (for `history.length`).
    pub pushed: u32,
}

impl History {
    pub fn state_for(&self, url: &Url) -> Option<String> {
        self.states
            .iter()
            .rev()
            .find(|(u, _)| u == url)
            .and_then(|(_, s)| s.clone())
    }
}

/// `document.readyState`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ReadyState {
    Loading,
    Interactive,
    Complete,
}

impl ReadyState {
    pub fn as_str(self) -> &'static str {
        match self {
            ReadyState::Loading => "loading",
            ReadyState::Interactive => "interactive",
            ReadyState::Complete => "complete",
        }
    }
}

/// Rejected promises without handler, reported after the microtask drain.
pub(crate) type Rejections = Vec<(Persistent<Value<'static>>, Persistent<Value<'static>>)>;

/// One playing `<video>`/`<audio>` and the element it draws into.
pub(crate) struct MediaSlot {
    pub player: Box<dyn MediaPlayer>,
    pub element: Option<NodeId>,
    pub surface: VideoSurfaceRef,
}

/// Media players of one context, by id handed to script (`M.create`).
#[derive(Default)]
pub(crate) struct MediaState {
    pub players: HashMap<u32, MediaSlot>,
    pub next_id: u32,
    /// Last `AudioPlaying` value reported to the shell.
    pub audible: bool,
}

impl MediaState {
    pub fn any_active(&self) -> bool {
        self.players.values().any(|s| s.player.active())
    }
}

/// All same-runtime document realms of one tab: doc id → host. Lets a native
/// resolve a node passed from another document (cross-document adoption).
pub(crate) struct RealmRegistry {
    next: Cell<u32>,
    hosts: RefCell<HashMap<u32, Rc<RefCell<dyn ScriptHost>>>>,
    /// QuickJS context pointer → that realm's `Shared` (module loader and
    /// promise-rejection routing).
    contexts: RefCell<HashMap<usize, std::rc::Weak<Shared>>>,
    /// How many realm entries of this runtime are on the stack. Above zero
    /// the runtime lock is held (script is running): a realm entered then
    /// (a frame started synchronously by `appendChild`) runs nested.
    pub depth: Cell<u32>,
    /// Document ids of the realms entered, innermost last (the entry realm
    /// of a cross-realm call: `postMessage`'s `source`).
    pub entries: RefCell<Vec<u32>>,
}

impl RealmRegistry {
    fn new() -> RealmRegistry {
        RealmRegistry {
            next: Cell::new(1),
            hosts: RefCell::new(HashMap::new()),
            contexts: RefCell::new(HashMap::new()),
            depth: Cell::new(0),
            entries: RefCell::new(Vec::new()),
        }
    }

    /// Script of this runtime is running (see [`RealmRegistry::depth`]).
    pub(crate) fn nested(&self) -> bool {
        self.depth.get() > 0
    }

    /// The document id of the innermost entered realm.
    pub(crate) fn entry(&self) -> Option<u32> {
        self.entries.borrow().last().copied()
    }

    pub(crate) fn register_context(&self, ctx: usize, shared: std::rc::Weak<Shared>) {
        self.contexts.borrow_mut().insert(ctx, shared);
    }

    pub(crate) fn shared_for(&self, ctx: usize) -> Option<Rc<Shared>> {
        self.contexts.borrow().get(&ctx).and_then(|w| w.upgrade())
    }

    pub(crate) fn register(&self, host: Rc<RefCell<dyn ScriptHost>>) -> u32 {
        let id = self.next.get();
        self.next.set(id + 1);
        self.hosts.borrow_mut().insert(id, host);
        id
    }

    pub fn host(&self, doc: u32) -> Option<Rc<RefCell<dyn ScriptHost>>> {
        self.hosts.borrow().get(&doc).cloned()
    }
}

pub(crate) struct Shared {
    pub host: Rc<RefCell<dyn ScriptHost>>,
    pub services: EngineServices,
    pub limits: ScriptLimits,
    pub session_storage: RefCell<Area>,
    /// This realm's `localStorage` change subscription (created on first
    /// `localStorage` use or `storage` listener).
    pub storage_sub: Cell<Option<u64>>,
    /// The profile's permission store and platform services.
    pub perms: Arc<crate::permissions::Perms>,
    /// This realm's permission-change subscription (first request,
    /// `PermissionStatus` or notification).
    pub perm_sub: Cell<Option<u64>>,
    pub timers: RefCell<Timers>,
    pub net: RefCell<NetState>,
    /// Response bodies not yet read by script, by body id.
    pub bodies: RefCell<HashMap<u32, Vec<u8>>>,
    /// Canvas surfaces created by script (`OffscreenCanvas`, `ImageBitmap`);
    /// released when the context is dropped. Element canvases are owned by
    /// the page instead.
    pub canvas_handles: RefCell<HashSet<u32>>,
    /// WebGL contexts of this realm (software renderers and their objects).
    pub gl: RefCell<crate::webgl::Store>,
    pub next_body: Cell<u32>,
    /// Compression/DecompressionStream codecs, by id.
    pub codecs: RefCell<HashMap<u32, crate::codec::Codec>>,
    pub next_codec: Cell<u32>,
    /// `blob:` URLs created by script: URL → (content type, bytes).
    pub blobs: RefCell<HashMap<String, (String, Vec<u8>)>>,
    console: RefCell<ConsoleLimiter>,
    /// Nodes that have a live (or not yet finalized) JS wrapper.
    pub wrapped: RefCell<HashSet<NodeId>>,
    /// Interrupt deadline of the running entry (shared with the handler).
    pub deadline: Rc<Cell<Option<Instant>>>,
    /// The interrupt handler fired during the running entry.
    pub interrupted: Rc<Cell<bool>>,
    /// The page's clock during `run_pending` (fake clocks in tests).
    pub clock: Cell<Option<Instant>>,
    /// When `run_pending` last ran: polled helpers (active media players,
    /// waker-less fetches) are due a poll interval after it.
    pub last_pending: Cell<Option<Instant>>,
    pub time_origin: Instant,
    pub raf_wanted: Cell<bool>,
    /// Intersection/resize observers have targets (layout changes then
    /// request an animation frame so they re-check).
    pub observers_active: Cell<bool>,
    pub visible: Cell<bool>,
    pub ready_state: Cell<ReadyState>,
    /// `performance.now()` at the start and end of `DOMContentLoaded` and
    /// window `load` dispatch (0 = not yet): `performance.timing`.
    pub nav_timing: Cell<[f64; 4]>,
    /// Finished subresources (PerformanceResourceTiming), newest last:
    /// bounded by `perf_limit` (250 like browsers by default).
    pub perf_resources: RefCell<VecDeque<PerfResource>>,
    pub perf_next_id: Cell<u64>,
    pub perf_limit: Cell<usize>,
    /// First paint / first contentful paint (`performance.now()`-relative
    /// milliseconds; -1 until the page paints them).
    pub perf_paint: Cell<[f64; 2]>,
    /// The `win` chunk (the JS `performance` implementation) is loaded and
    /// has its `I.perfPainted`/`I.perfResourceAdded` hooks installed.
    pub perf_win_loaded: Cell<bool>,
    /// The classic script running with an element (`document.currentScript`).
    pub current_script: Cell<Option<NodeId>>,
    /// `document.write` output of the running parser-inserted script.
    pub write_buffer: RefCell<Option<String>>,
    /// The script-created parser of `document.open()` on a frame document
    /// whose own parse finished (see `docwrite.rs`).
    pub script_parser: RefCell<Option<crate::docwrite::ScriptParser>>,
    pub history: RefCell<History>,
    /// A trusted `click`/`keydown` is being dispatched (popups allowed).
    pub user_activation: Cell<bool>,
    /// Files the user chose or dropped that script has seen: a `File`
    /// object holds its index here (its bytes are read on first use).
    pub host_files: RefCell<Vec<lumen_common::forms::SelectedFile>>,
    /// A trusted `copy`/`cut` is being dispatched (`clipboardData.setData`
    /// in a canceled one writes the clipboard).
    pub clipboard_event: Cell<bool>,
    pub module_seq: Cell<u32>,
    /// External module scripts already evaluated (module map).
    pub modules: RefCell<HashSet<String>>,
    /// Module sources fetched ahead of the loader (`modprefetch.rs`).
    pub module_prefetch: Arc<crate::modprefetch::ModulePrefetch>,
    /// The document URL at the end of the last entry (`hashchange.oldURL`).
    pub last_url: RefCell<Url>,
    pub rejections: Rc<RefCell<Rejections>>,
    /// The merged import map (`<script type="importmap">`).
    pub import_map: RefCell<crate::importmap::ImportMap>,
    /// One source copy per script compiled without function source.
    pub stripped: RefCell<StrippedSources>,
    /// URLs of classic scripts with muted errors (cross-origin, fetched
    /// without CORS): `window.onerror` sees "Script error." for them.
    pub muted_scripts: RefCell<std::collections::HashSet<String>>,
    /// Dedicated workers started by this document (own threads; terminated
    /// with the context).
    pub workers: RefCell<crate::worker::PageWorkers>,
    /// Wakes the tab thread when a worker or fetch helper thread queues an
    /// event (from `ScriptHost::waker`); `None` in tests.
    pub waker: RefCell<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// WebSockets and EventSources (one thread each, closed with the context).
    pub sockets: RefCell<SocketState>,
    /// `<video>`/`<audio>` players (`Drop` stops their threads).
    pub media: RefCell<MediaState>,
    /// Web Audio natives once the `audio` chunk loaded (`audio.rs`).
    pub audio: RefCell<Option<Rc<crate::audio::AudioNatives>>>,
    /// A trusted `click`, `keydown`, `mouseup` or `pointerup` happened in
    /// this document: unmuted playback is allowed from now on (sticky
    /// activation; never cleared while the document lives).
    pub sticky_activation: Cell<bool>,
    /// Same-origin child realms' window objects by `<iframe>` element
    /// (same QuickJS runtime: the parent can use them directly).
    pub frames: RefCell<HashMap<NodeId, Persistent<Object<'static>>>>,
    /// Same-runtime child realms' document ids → their `<iframe>` element.
    pub frame_docs: RefCell<HashMap<u32, NodeId>>,
    /// The parent realm's document id (same-runtime frames).
    pub parent_doc: Cell<Option<u32>>,
    /// This realm's parent window (a frame's `window.parent`).
    pub parent_window: RefCell<Option<Persistent<Object<'static>>>>,
    /// A same-runtime frame's `<iframe>` in the parent document and the
    /// parent realm's internals (`window.frameElement` is the parent realm's
    /// wrapper of it; the frame's `load` is dispatched there).
    pub frame_element: RefCell<Option<(NodeId, Persistent<Object<'static>>)>>,
    /// Origin of the parent window in a frame realm.
    pub parent_origin: RefCell<Option<String>>,
    /// This realm is an iframe's (`window.frameElement` is non-null).
    pub is_frame: Cell<bool>,
    /// Browsing-context name (`window.name`): the `<iframe name>` it started
    /// with, then whatever script assigned.
    pub window_name: RefCell<String>,
    /// Origin of the window that opened this tab (`window.opener`), if any.
    pub opener: RefCell<Option<String>>,
    /// This realm's document id (unique among a tab's same-runtime realms).
    pub doc_id: u32,
    /// All same-runtime document realms (parent/child frame links).
    pub realms: Rc<RealmRegistry>,
    /// Cross-realm port/broadcast routing.
    pub hub: Arc<crate::hub::Hub>,
    /// Process-wide shared worker runtimes.
    pub shared_workers: Arc<Mutex<crate::worker::SharedWorkers>>,
    /// Service worker registrations and caches (process-wide).
    pub sw: Arc<crate::sw::ServiceWorkers>,
    /// This document's service worker client endpoint (created lazily when
    /// the page touches `navigator.serviceWorker`).
    pub sw_client: RefCell<Option<Arc<crate::sw::SwClient>>>,
    hub_realm: Cell<Option<u64>>,
    hub_rx: RefCell<Option<std::sync::mpsc::Receiver<crate::hub::HubEvent>>>,
}

impl Shared {
    /// Record milestone `i` of [`Shared::nav_timing`] (first time only).
    pub fn mark_nav_timing(&self, i: usize) {
        let mut t = self.nav_timing.get();
        if t[i] == 0.0 {
            t[i] = self.time_origin.elapsed().as_secs_f64() * 1000.0;
            self.nav_timing.set(t);
        }
    }

    /// Record a finished subresource and return its row id. Oldest rows are
    /// dropped beyond [`Shared::perf_limit`] (like the browser resource
    /// timing buffer).
    pub fn record_perf_resource(&self, resource: &lumen_common::script::ResourceTiming) -> u64 {
        let start = resource
            .start
            .saturating_duration_since(self.time_origin)
            .as_secs_f64()
            * 1000.0;
        let end = resource
            .end
            .saturating_duration_since(self.time_origin)
            .as_secs_f64()
            * 1000.0;
        let id = self.perf_next_id.get();
        self.perf_next_id.set(id.wrapping_add(1).max(1));
        let mut rows = self.perf_resources.borrow_mut();
        rows.push_back(PerfResource {
            id,
            url: resource.url.clone().into_boxed_str(),
            initiator: resource.initiator.clone().into_boxed_str(),
            start,
            duration: (end - start).max(0.0),
            transfer_size: resource.transfer_size,
            encoded_body_size: resource.encoded_body_size,
            decoded_body_size: resource.decoded_body_size,
        });
        let limit = self.perf_limit.get();
        while rows.len() > limit {
            rows.pop_front();
        }
        id
    }

    /// Timers run at visible rates: the tab is visible, or the user turned
    /// background throttling off (`Prefs::throttle_background`, read live).
    pub fn timers_unthrottled(&self) -> bool {
        self.visible.get() || !self.services.prefs.get().throttle_background
    }

    pub fn new(
        host: Rc<RefCell<dyn ScriptHost>>,
        services: EngineServices,
        limits: ScriptLimits,
        hub: Arc<crate::hub::Hub>,
        shared_workers: Arc<Mutex<crate::worker::SharedWorkers>>,
        sw: Arc<crate::sw::ServiceWorkers>,
        perms: Arc<crate::permissions::Perms>,
    ) -> Shared {
        let (visible, url) = {
            let h = host.borrow();
            (h.viewport().visible, h.document().url.clone())
        };
        let mut history = History::default();
        history.states.push_back((url.clone(), None));
        let last_url = RefCell::new(url);
        let realms = Rc::new(RealmRegistry::new());
        let doc_id = realms.register(host.clone());
        Shared {
            host,
            services,
            limits,
            session_storage: RefCell::new(Area::default()),
            storage_sub: Cell::new(None),
            perms,
            perm_sub: Cell::new(None),
            timers: RefCell::new(Timers::default()),
            net: RefCell::new(NetState::new()),
            bodies: RefCell::new(HashMap::new()),
            canvas_handles: RefCell::new(HashSet::new()),
            gl: RefCell::new(crate::webgl::Store::default()),
            next_body: Cell::new(1),
            codecs: RefCell::new(HashMap::new()),
            next_codec: Cell::new(1),
            blobs: RefCell::new(HashMap::new()),
            console: RefCell::new(ConsoleLimiter {
                window: None,
                count: 0,
                suppressed: 0,
            }),
            wrapped: RefCell::new(HashSet::new()),
            deadline: Rc::new(Cell::new(None)),
            interrupted: Rc::new(Cell::new(false)),
            clock: Cell::new(None),
            last_pending: Cell::new(None),
            time_origin: Instant::now(),
            raf_wanted: Cell::new(false),
            observers_active: Cell::new(false),
            visible: Cell::new(visible),
            ready_state: Cell::new(ReadyState::Loading),
            nav_timing: Cell::new([0.0; 4]),
            perf_resources: RefCell::new(VecDeque::new()),
            perf_next_id: Cell::new(1),
            perf_limit: Cell::new(250),
            perf_paint: Cell::new([-1.0; 2]),
            perf_win_loaded: Cell::new(false),
            current_script: Cell::new(None),
            write_buffer: RefCell::new(None),
            script_parser: RefCell::new(None),
            history: RefCell::new(history),
            user_activation: Cell::new(false),
            host_files: RefCell::new(Vec::new()),
            clipboard_event: Cell::new(false),
            module_seq: Cell::new(0),
            modules: RefCell::new(HashSet::new()),
            module_prefetch: Arc::default(),
            last_url,
            rejections: Rc::new(RefCell::new(Vec::new())),
            stripped: RefCell::new(StrippedSources::default()),
            muted_scripts: RefCell::default(),
            import_map: RefCell::default(),
            workers: RefCell::default(),
            waker: RefCell::new(None),
            hub,
            shared_workers,
            sw,
            sw_client: RefCell::new(None),
            hub_realm: Cell::new(None),
            hub_rx: RefCell::new(None),
            sockets: RefCell::default(),
            audio: RefCell::new(None),
            media: RefCell::new(MediaState {
                next_id: 1,
                ..MediaState::default()
            }),
            sticky_activation: Cell::new(false),
            frames: RefCell::new(HashMap::new()),
            frame_docs: RefCell::new(HashMap::new()),
            parent_doc: Cell::new(None),
            parent_window: RefCell::new(None),
            frame_element: RefCell::new(None),
            parent_origin: RefCell::new(None),
            is_frame: Cell::new(false),
            window_name: RefCell::default(),
            opener: RefCell::default(),
            doc_id,
            realms,
        }
    }

    /// This realm's hub id, registering it on first use.
    /// Leave the hub (the realm is going away).
    pub fn leave_hub(&self) {
        if let Some(id) = self.hub_realm.take() {
            self.hub.unregister(id);
        }
    }

    /// The profile's site storage (`localStorage`, IndexedDB, caches).
    pub fn storage(&self) -> &Arc<crate::storage::SiteStorage> {
        &self.sw.storage
    }

    /// This realm's `localStorage` change subscription for `origin`.
    pub fn storage_sub(&self, origin: &str) -> u64 {
        if let Some(sub) = self.storage_sub.get() {
            return sub;
        }
        let realm = self.hub_realm();
        let sub = self.hub.subscribe(
            realm,
            origin.to_owned(),
            crate::hub::STORAGE_CHANNEL.to_owned(),
        );
        self.storage_sub.set(Some(sub));
        sub
    }

    pub fn hub_realm(&self) -> u64 {
        if let Some(id) = self.hub_realm.get() {
            return id;
        }
        let waker = self.waker.borrow().clone();
        let (id, rx) = self.hub.register(waker);
        self.hub_realm.set(Some(id));
        *self.hub_rx.borrow_mut() = Some(rx);
        id
    }

    /// The next cross-realm event, if any.
    pub fn next_hub_event(&self) -> Option<crate::hub::HubEvent> {
        let rx = self.hub_rx.borrow_mut();
        rx.as_ref()?.try_recv().ok()
    }

    /// Wake the tab thread if it is waiting for its next deadline.
    pub fn wake(&self) {
        if let Some(w) = self.waker.borrow().as_ref() {
            w();
        }
    }

    /// Current time: the page's `now` inside `run_pending`, else the real clock.
    pub fn now(&self) -> Instant {
        self.clock.get().unwrap_or_else(Instant::now)
    }

    pub fn with_doc<R>(&self, f: impl FnOnce(&Document) -> R) -> R {
        f(self.host.borrow().document())
    }

    pub fn with_doc_mut<R>(&self, f: impl FnOnce(&mut Document) -> R) -> R {
        f(self.host.borrow_mut().document_mut())
    }

    pub fn doc_url(&self) -> Url {
        self.with_doc(|d| d.url.clone())
    }

    /// The URL this document's requests and storage use (origin, same-origin
    /// checks): the creator's for the `about:blank`/`about:srcdoc` document
    /// of a same-origin frame (a realm with a parent window: it has its
    /// creator's origin), otherwise the document URL. Sandboxed frames run
    /// isolated and keep their opaque origin. (Cloudflare's bot-management
    /// beacon posts from an `about:blank` frame: from origin `null` it
    /// failed CORS.)
    pub fn client_url(&self) -> Url {
        let local_frame = self.parent_window.borrow().is_some();
        self.with_doc(|d| match &d.fallback_base {
            Some(creator) if local_frame && d.url.scheme() == "about" => creator.clone(),
            _ => d.url.clone(),
        })
    }

    /// Run `f` (which blocks: dialog, synchronous fetch) without counting the
    /// time against the entry deadline.
    pub fn paused<R>(&self, f: impl FnOnce() -> R) -> R {
        let had = self.deadline.take();
        let r = f();
        if had.is_some() {
            self.deadline
                .set(Some(Instant::now() + self.limits.entry_timeout));
        }
        r
    }

    /// Emit a console message, applying the rate and size limits.
    pub fn console(&self, level: ConsoleLevel, text: &str, source: Option<(Url, u32)>) {
        let now = Instant::now();
        let mut out = Vec::with_capacity(2);
        {
            let mut c = self.console.borrow_mut();
            if c.window.is_none_or(|w| now >= w + Duration::from_secs(1)) {
                if c.suppressed > 0 {
                    out.push(ConsoleMessage {
                        level: ConsoleLevel::Warn,
                        text: format!(
                            "{} console messages suppressed (more than {CONSOLE_PER_SECOND}/s)",
                            c.suppressed
                        ),
                        source: None,
                    });
                }
                c.window = Some(now);
                c.count = 0;
                c.suppressed = 0;
            }
            if c.count >= CONSOLE_PER_SECOND {
                c.suppressed += 1;
            } else {
                c.count += 1;
                out.push(ConsoleMessage {
                    level,
                    text: truncate(text, CONSOLE_MAX_BYTES),
                    source,
                });
            }
        }
        if !out.is_empty() {
            let mut host = self.host.borrow_mut();
            for m in out {
                host.emit(EngineEvent::Console(m));
            }
        }
    }

    /// A new response body id.
    /// This realm's service worker client id, registering the endpoint on
    /// first use (it then receives `message`/`controllerchange` events).
    pub fn sw_client_id(&self) -> u32 {
        if let Some(client) = self.sw_client.borrow().as_ref() {
            return client.id;
        }
        let client = self
            .sw
            .new_client(self.doc_url(), self.waker.borrow().clone());
        let id = client.id;
        *self.sw_client.borrow_mut() = Some(client);
        id
    }

    pub fn store_body(&self, body: Vec<u8>) -> u32 {
        let id = self.next_body.get();
        self.next_body.set(id.wrapping_add(1).max(1));
        self.bodies.borrow_mut().insert(id, body);
        id
    }

    /// `node`'s wrapper died: recycle its detached tree if nothing in it is
    /// wrapped any more.
    pub fn unwrapped(&self, node: NodeId) {
        self.wrapped.borrow_mut().remove(&node);
        let top = self.with_doc(|d| {
            if node.index() >= d.len() {
                return None;
            }
            let top = d.ancestors(node).last().unwrap_or(node);
            (top != NodeId::ROOT).then_some(top)
        });
        if let Some(top) = top {
            self.recycle_if_unreferenced(top);
        }
    }

    /// Recycle the detached subtree at `top` (shadow trees included) unless
    /// a node inside has a wrapper or is the running script.
    pub fn recycle_if_unreferenced(&self, top: NodeId) {
        let wrapped = self.wrapped.borrow();
        let current = self.current_script.get();
        let mut host = self.host.borrow_mut();
        let doc = host.document_mut();
        if top == NodeId::ROOT || doc.node(top).parent().is_some() {
            return;
        }
        let referenced = std::iter::once(top)
            .chain(doc.shadow_including_descendants(top))
            .any(|n| wrapped.contains(&n) || Some(n) == current);
        if !referenced {
            doc.recycle(top);
        }
    }
}

/// Cut `text` to at most `max` bytes on a char boundary (with an ellipsis).
pub(crate) fn truncate(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut end = max - 3;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timers_order_and_clamp() {
        let t0 = Instant::now();
        let mut t = Timers::default();
        let a = t.add(t0, 10.0, false);
        let b = t.add(t0, 0.0, false);
        let c = t.add(t0, 10.0, true);
        assert_eq!(t.next_due(true), Some(t0));
        let limit = t.seq();
        let now = t0 + Duration::from_millis(10);
        let order: Vec<u32> = std::iter::from_fn(|| t.pop_due(now, limit, true))
            .map(|x| x.id)
            .collect();
        assert_eq!(order, [b, a, c]);
        t.current_nesting = 6;
        let d = t.add(t0, 0.0, false);
        t.current_nesting = 0;
        assert_eq!(t.next_due(true), Some(t0 + Duration::from_millis(4)));
        t.clear(d);
        assert!(t.is_empty());
        assert_eq!(truncate("héllo", 5), "h…");
    }
}
