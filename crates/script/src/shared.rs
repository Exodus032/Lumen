//! State shared by a context's native functions (behind one `Rc`): the
//! host, services, timers, network bookkeeping, wrapper table, console
//! limiter, history and `document.write` buffering.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender, SyncSender, TryRecvError, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use lumen_common::dom::{Document, NodeId};
use lumen_common::media::{ContentKeys, MediaPlayer, VideoSurfaceRef};
use lumen_common::msg::{ConsoleLevel, ConsoleMessage, EngineEvent};
use lumen_common::net::{
    Client, Destination, EventSourceEvent, Initiator, ReferrerPolicy, Request, Tainting,
    WebSocketCommand, WebSocketEvent,
};
use lumen_common::script::{ACTIVATION_TIME, ScriptHost};
use lumen_common::security::Sandbox;
use lumen_common::web_storage::{Area, SessionStorage};
use lumen_common::{EngineServices, Origin, Url};
use rquickjs::{Object, Persistent, Value};

use crate::ScriptLimits;
use crate::fnsource::StrippedSources;
use crate::net::ScriptResponse;
use crate::worker::PageEvent;

/// Console rate limit (`PLAN.md` §8.1).
pub(crate) const CONSOLE_PER_SECOND: u32 = 100;
/// Longest console message in bytes.
pub(crate) const CONSOLE_MAX_BYTES: usize = 4096;
/// Concurrent network helper threads per context, which mostly wait: as many
/// as an HTTP/2 server takes. (Servers without HTTP/2 get no more than six
/// connections: the fetcher sees to that.)
pub(crate) const MAX_PARALLEL_FETCHES: usize = 128;
/// Poll interval while network requests are in flight.
pub(crate) const NET_POLL: Duration = Duration::from_millis(10);
/// Poll interval while a media player is loading/playing/seeking.
pub(crate) const MEDIA_POLL: Duration = Duration::from_millis(40);
/// Size limit of one `history.state`.
pub(crate) const MAX_HISTORY_STATE_BYTES: usize = 2 << 20;

/// One `PerformanceResourceTiming` row kept by the engine (times relative to
/// the document's time origin).
pub(crate) struct PerfResource {
    pub id: u64,
    pub url: Box<str>,
    pub tainting: lumen_common::net::Tainting,
    pub initiator: Box<str>,
    pub start: f64,
    pub duration: f64,
    pub transfer_size: u64,
    pub encoded_body_size: u64,
    pub decoded_body_size: u64,
    pub fetch: Option<lumen_common::net::FetchTiming>,
}

/// A [`lumen_common::script::Vital`] at time `at` (ms since the origin).
pub(crate) struct VitalRow {
    pub id: u64,
    pub at: f64,
    pub vital: lumen_common::script::Vital,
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
    pub kind: Tainting,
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
    pub queue: VecDeque<(u32, Request)>,
    /// Streaming requests waiting for a free helper.
    pub stream_queue: VecDeque<(u32, Request, SyncSender<StreamEvent>)>,
    /// Requests whose result script no longer wants (`abort()`).
    pub cancelled: HashSet<u32>,
    pub next_id: u32,
    /// Streaming fetches whose body has not ended (JS pulls chunks).
    pub streams: HashMap<u32, StreamConn>,
    /// Body bytes of the `keepalive` requests under way.
    pub kept: Arc<std::sync::atomic::AtomicUsize>,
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
            kept: Arc::default(),
        }
    }

    pub fn in_flight(&self) -> bool {
        self.outstanding > 0
    }
}

impl NetState {
    /// A request finished ([`NetDone`]): the waiting ones that may start now.
    pub fn finished(&mut self, done: &NetDone) -> Started {
        let mut started = Started::default();
        // (A streaming fetch stopped counting when its body ended; the exit of
        // its thread must not count another request out.)
        if !done.finished {
            self.outstanding = self.outstanding.saturating_sub(1);
        }
        if done.from_thread {
            self.threads = self.threads.saturating_sub(1);
            while self.threads < MAX_PARALLEL_FETCHES
                && let Some(job) = self.queue.pop_front()
            {
                self.threads += 1;
                started.fetches.push(job);
            }
            while self.threads < MAX_PARALLEL_FETCHES
                && let Some(job) = self.stream_queue.pop_front()
            {
                self.threads += 1;
                started.streams.push(job);
            }
        }
        started
    }

    /// The next streaming fetch whose head arrived, or that failed before.
    pub fn next_head(&mut self) -> Option<(u32, Result<StreamHead, String>)> {
        let mut found = None;
        for (&id, conn) in &mut self.streams {
            if let Some(message) = conn.error.take() {
                found = Some((id, Err(message)));
                break;
            }
            if conn.head_delivered {
                continue;
            }
            let event = conn.pending.take().or_else(|| match conn.rx.try_recv() {
                Ok(event) => Some(event),
                // Its helper never ran.
                Err(TryRecvError::Disconnected) => {
                    Some(StreamEvent::Fail("the request could not start".to_owned()))
                }
                Err(TryRecvError::Empty) => None,
            });
            match event {
                Some(StreamEvent::Head(head)) => {
                    conn.head_delivered = true;
                    return Some((id, Ok(head)));
                }
                Some(StreamEvent::Fail(message)) => {
                    found = Some((id, Err(message)));
                    break;
                }
                other => conn.pending = other,
            }
        }
        if let Some((id, _)) = &found {
            self.streams.remove(id);
            self.outstanding = self.outstanding.saturating_sub(1);
        }
        found
    }
}

/// Requests to start on helper threads ([`NetState::finished`]).
#[derive(Default)]
pub(crate) struct Started {
    pub fetches: Vec<(u32, Request)>,
    pub streams: Vec<(u32, Request, SyncSender<StreamEvent>)>,
}

/// What the network natives need of the realm they run in: a document
/// ([`Shared`]) or a worker (`worker::WorkerShared`).
pub(crate) trait NetRealm: 'static {
    fn services(&self) -> &EngineServices;
    fn net(&self) -> &RefCell<NetState>;
    fn bodies(&self) -> &RefCell<HashMap<u32, Vec<u8>>>;
    fn store_body(&self, body: Vec<u8>) -> u32;
    fn sockets(&self) -> &RefCell<SocketState>;
    /// Wakes the realm's loop from a helper thread.
    fn waker(&self) -> Option<Arc<dyn Fn() + Send + Sync>>;
    /// What the realm's requests are made as.
    fn client(&self) -> Client;
    /// Check a script request against the realm's origin and base URL.
    fn plan(&self, request: crate::net::ScriptRequest) -> Result<Request, String>;
    /// The response of a `blob:` URL the realm may read.
    fn blob(&self, href: &str) -> Option<ScriptResponse>;
    /// Run `f` (which blocks) without counting the time against the entry
    /// deadline.
    fn paused<T>(&self, f: impl FnOnce() -> T) -> T;
    fn console_error(&self, text: &str);
}

impl NetRealm for Shared {
    fn services(&self) -> &EngineServices {
        &self.services
    }

    fn net(&self) -> &RefCell<NetState> {
        &self.net
    }

    fn bodies(&self) -> &RefCell<HashMap<u32, Vec<u8>>> {
        &self.bodies
    }

    fn store_body(&self, body: Vec<u8>) -> u32 {
        Shared::store_body(self, body)
    }

    fn sockets(&self) -> &RefCell<SocketState> {
        &self.sockets
    }

    fn waker(&self) -> Option<Arc<dyn Fn() + Send + Sync>> {
        self.waker.borrow().clone()
    }

    fn client(&self) -> Client {
        self.host.borrow().client()
    }

    fn plan(&self, request: crate::net::ScriptRequest) -> Result<Request, String> {
        let base = self.with_doc(|d| d.base_url());
        crate::net::plan(&self.client(), &base, request)
    }

    fn blob(&self, href: &str) -> Option<ScriptResponse> {
        let client = self.client();
        // (Another realm's goes through the fetcher, which asks the policies.)
        let own = self.blobs.borrow().contains_key(href);
        if own && let Some(url) = client.csp.as_ref().and_then(|_| Url::parse(href).ok()) {
            let request = Request::from_client(url, Destination::Other, &client);
            request.check_policies().ok()?;
        }
        crate::natives::blob_response(self, href)
            .or_else(|| crate::net::fetch_blob(&*self.services.fetcher, &client, href))
    }

    fn paused<T>(&self, f: impl FnOnce() -> T) -> T {
        Shared::paused(self, f)
    }

    fn console_error(&self, text: &str) {
        self.console(ConsoleLevel::Error, text, None);
    }
}

impl crate::webgl::Host for Rc<Shared> {
    fn tab(&self) -> Arc<crate::webgl::tabs::Tab> {
        let tab = self.host.borrow().tab();
        self.hub.gl_tabs.get(tab)
    }

    fn eviction_notice(&self) -> Box<dyn Fn() + Send> {
        self.hub.eviction_notice(self.hub_realm())
    }

    fn pace_notice(&self) -> Box<dyn Fn() -> crate::webgl::pace::Notify> {
        let (hub, realm) = (self.hub.clone(), self.hub_realm());
        Box::new(move || hub.pace_notice(realm))
    }

    fn warn(&self, text: &str) {
        self.console(ConsoleLevel::Warn, text, None);
    }

    fn painted(&self) {}

    fn arrival_notice(&self) -> crate::webgl::Notices {
        let (hub, realm) = (self.hub.clone(), self.hub_realm());
        Box::new(move || hub.arrival_notice(realm))
    }
}

/// One live WebSocket (the thread is owned by lumen-net).
pub(crate) struct WsConn {
    pub command: Sender<WebSocketCommand>,
    pub events: lumen_common::queue::Receiver<WebSocketEvent>,
}

/// One live `EventSource`.
pub(crate) struct EsConn {
    pub command: Sender<()>,
    pub events: lumen_common::queue::Receiver<EventSourceEvent>,
}

/// WebSocket/EventSource connections of one context, by script-side id.
#[derive(Default)]
pub(crate) struct SocketState {
    pub ws: HashMap<u32, WsConn>,
    pub sources: HashMap<u32, EsConn>,
    /// WebRTC connections and what waits for their page (`rtc.rs`).
    pub rtc: crate::rtc::RtcState,
    next_id: u32,
}

impl SocketState {
    pub fn next_id(&mut self) -> u32 {
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.next_id
    }

    pub fn is_empty(&self) -> bool {
        self.ws.is_empty() && self.sources.is_empty() && self.rtc.is_empty()
    }

    /// The realm is going away: a polite `away` close, then the senders die
    /// so the threads stop (EventSource threads see the dropped command
    /// channel between body reads).
    pub fn close_all(&mut self) {
        for (_, conn) in self.ws.drain() {
            let _ = conn.command.send(WebSocketCommand::Close {
                code: 1001,
                reason: String::new(),
            });
        }
        self.sources.clear();
        self.rtc = crate::rtc::RtcState::default();
    }
}

/// One scheduled timer.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Timer {
    pub id: u32,
    pub interval: Option<Duration>,
    pub nesting: u32,
}

/// How often timers run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pace {
    /// When they are due.
    Full,
    /// Of a hidden page: once a second.
    Hidden,
    /// Of one that is hidden for a while and silent, too, and those that
    /// timers set again and again once a minute (as in Chrome).
    Resting,
}

/// A page that had loaded when it was hidden rests after this long…
const REST: Duration = Duration::from_secs(10);
/// …and one that had not after this.
const REST_UNLOADED: Duration = Duration::from_secs(5 * 60);
/// Timers set by timers so many levels deep wait for the minute.
const CHAINED: u32 = 5;
const MINUTE: Duration = Duration::from_secs(60);
/// Sound keeps a page from resting, for this long after it ended.
const SILENT: Duration = Duration::from_secs(30);

/// `setTimeout`/`setInterval` queue ordered by (due time, creation order).
#[derive(Debug, Default)]
pub(crate) struct Timers {
    queue: BTreeMap<(Instant, u64), Timer>,
    /// Tasks of the browser's own, with their time and place in `seq`.
    tasks: VecDeque<(Instant, u64, u32)>,
    index: HashMap<u32, (Instant, u64)>,
    next_id: u32,
    seq: u64,
    /// Nesting level of the timer callback currently running (0 outside).
    pub current_nesting: u32,
    /// The running timer was cleared by its own callback.
    pub running: Option<(u32, bool)>,
    /// When the last timer batch ran while hidden (≥ 1 s apart).
    pub last_hidden_batch: Option<Instant>,
    /// The page is hidden, and rests from then on.
    rests_from: Option<Instant>,
    /// When chained timers last ran while it rested.
    last_chained: Option<Instant>,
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

    /// Schedule a task to run as soon as possible, also in a hidden tab.
    pub fn add_task(&mut self, now: Instant) -> u32 {
        self.next_id += 1;
        self.seq += 1;
        self.tasks.push_back((now, self.seq, self.next_id));
        self.next_id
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

    /// The page was hidden or shown.
    pub fn set_visible(&mut self, visible: bool, loaded: bool, now: Instant) {
        self.last_hidden_batch = None;
        self.last_chained = None;
        self.rests_from = (!visible).then(|| now + if loaded { REST } else { REST_UNLOADED });
    }

    /// When a timer due at `due` may run.
    fn allowed(&self, due: Instant, nesting: u32, pace: Pace) -> Instant {
        if pace == Pace::Full {
            return due;
        }
        let batch = self.last_hidden_batch.map(|t| t + Duration::from_secs(1));
        let at = batch.map_or(due, |t| due.max(t));
        match self.last_chained {
            Some(last) if self.chained(at, nesting, pace) => at.max(last + MINUTE),
            _ => at,
        }
    }

    fn chained(&self, at: Instant, nesting: u32, pace: Pace) -> bool {
        pace == Pace::Resting && nesting >= CHAINED && self.rests_from.is_some_and(|t| at >= t)
    }

    /// The timers `deepest` levels deep, at most, ran at `now` in a hidden
    /// page.
    pub fn ran_hidden(&mut self, now: Instant, deepest: u32, pace: Pace) {
        self.last_hidden_batch = Some(now);
        if self.chained(now, deepest, pace) {
            self.last_chained = Some(now);
        }
    }

    /// The earliest due time, adjusted for hidden-tab throttling.
    pub fn next_due(&self, pace: Pace) -> Option<Instant> {
        if let Some(&(due, ..)) = self.tasks.front() {
            return Some(due);
        }
        let mut next: Option<Instant> = None;
        for (&(due, _), timer) in &self.queue {
            if next.is_some_and(|next| next <= due) {
                break;
            }
            let at = self.allowed(due, timer.nesting, pace);
            next = Some(next.map_or(at, |next| next.min(at)));
        }
        next
    }

    /// Remove and return the earliest timer due at `now` that existed when
    /// the batch started (`seq_limit`).
    pub fn pop_due(&mut self, now: Instant, seq_limit: u64, pace: Pace) -> Option<Timer> {
        if self
            .tasks
            .front()
            .is_some_and(|&(_, seq, _)| seq <= seq_limit)
        {
            return self.tasks.pop_front().map(|(_, _, id)| Timer {
                id,
                interval: None,
                nesting: 0,
            });
        }
        let key = *self
            .queue
            .range(..=(now, u64::MAX))
            .find(|((due, seq), timer)| {
                *seq <= seq_limit && self.allowed(*due, timer.nesting, pace) <= now
            })?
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
    /// The element is in the viewport (as far as known).
    pub seen: bool,
    /// As the page set them.
    pub volume: f64,
    pub muted: bool,
}

/// Media players of one context, by id handed to script (`M.create`).
#[derive(Default)]
pub(crate) struct MediaState {
    pub players: HashMap<u32, MediaSlot>,
    pub next_id: u32,
    /// Last `AudioPlaying` value reported to the shell.
    pub audible: bool,
    /// The user muted the page.
    pub muted: bool,
    /// The keys of `MediaKeys` objects (`eme.rs`), by id.
    pub keys: HashMap<u32, Arc<ContentKeys>>,
    pub last_keys: u32,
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
    hosts: RefCell<HashMap<u32, std::rc::Weak<RefCell<dyn ScriptHost>>>>,
    /// QuickJS context pointer → that realm's `Shared` (module loader and
    /// promise-rejection routing).
    contexts: RefCell<HashMap<usize, std::rc::Weak<Shared>>>,
    /// Document id → what script enters that realm with.
    linkers: RefCell<HashMap<u32, std::rc::Weak<crate::context::Linker>>>,
    /// How many realm entries of this runtime are on the stack. Above zero
    /// the runtime lock is held (script is running): a realm entered then
    /// (a frame started synchronously by `appendChild`) runs nested.
    pub depth: Cell<u32>,
    /// Document ids of the realms entered, innermost last (the entry realm
    /// of a cross-realm call: `postMessage`'s `source`).
    pub entries: RefCell<Vec<u32>>,
    /// The realm that last collected the runtime's heap, and when that
    /// collection ended.
    pub collected: Cell<Option<(u32, Instant)>>,
    /// How long that took.
    pub collecting: Cell<Duration>,
    /// Since when the realm of a document that is gone (a frame taken out of
    /// its page) waits for a collection.
    pub abandoned: Cell<Option<Instant>>,
    /// The windows script here can have, by browsing context.
    windows: RefCell<HashMap<u32, Window>>,
    /// Compiled code for all of them.
    pub code: crate::code::CodeCache,
}

/// The window of a browsing context, one object whatever it shows.
#[derive(Clone)]
pub(crate) struct Window {
    pub object: Persistent<Object<'static>>,
    /// The document whose realm made it: its global object, or what stands for
    /// a window of another origin (`foreign`).
    pub doc: u32,
    pub foreign: bool,
    /// It still shows the empty document it began with: its next document, if
    /// of this origin, keeps the properties and listeners.
    pub initial: bool,
}

impl RealmRegistry {
    /// Whether one of the documents can be heard, or could a moment ago.
    fn sounds(&self) -> bool {
        let lately = |s: &Shared| {
            s.last_sound.get().is_some_and(|t| t.elapsed() < SILENT)
                || s.media.try_borrow().is_ok_and(|m| m.audible)
        };
        let contexts = self.contexts.borrow();
        contexts
            .values()
            .any(|s| s.upgrade().is_some_and(|s| lately(&s)))
    }

    fn new() -> RealmRegistry {
        RealmRegistry {
            next: Cell::new(1),
            hosts: RefCell::new(HashMap::new()),
            contexts: RefCell::new(HashMap::new()),
            linkers: RefCell::default(),
            depth: Cell::new(0),
            entries: RefCell::new(Vec::new()),
            collected: Cell::new(None),
            collecting: Cell::default(),
            abandoned: Cell::default(),
            windows: RefCell::default(),
            code: crate::code::CodeCache::default(),
        }
    }

    /// More than one realm lives here.
    pub(crate) fn crowded(&self) -> bool {
        self.contexts.borrow().len() > 1 && self.living() > 1
    }

    /// How many documents have a realm here.
    pub(crate) fn living(&self) -> usize {
        let contexts = self.contexts.borrow();
        let live = contexts.values().filter_map(std::rc::Weak::upgrade);
        live.filter(|s| !s.gone.get()).count()
    }

    /// Whether the document `doc` still has its realm.
    pub(crate) fn lives(&self, doc: u32) -> bool {
        self.shared_of_doc(doc).is_some_and(|s| !s.gone.get())
    }

    /// The window of the browsing context `id`.
    pub(crate) fn window(&self, id: u32) -> Option<Window> {
        self.windows.borrow().get(&id).cloned()
    }

    pub(crate) fn set_window(&self, id: u32, window: Window) {
        let last = self.windows.borrow_mut().insert(id, window);
        drop(last);
    }

    pub(crate) fn take_window(&self, id: u32) -> Option<Window> {
        self.windows.borrow_mut().remove(&id)
    }

    /// Whether the window of `id` is that of its empty document.
    pub(crate) fn set_initial(&self, id: u32, initial: bool) {
        if let Some(window) = self.windows.borrow_mut().get_mut(&id) {
            window.initial = initial;
        }
    }

    /// Let go of the windows `gone` names.
    pub(crate) fn forget_windows(&self, gone: impl Fn(u32, &Window) -> bool) {
        let gone: Vec<Window> = {
            let mut windows = self.windows.borrow_mut();
            let ids: Vec<u32> = windows
                .iter()
                .filter(|(id, w)| gone(**id, w))
                .map(|(id, _)| *id)
                .collect();
            ids.iter().filter_map(|id| windows.remove(id)).collect()
        };
        // (Dropping one can run code that asks for these.)
        drop(gone);
    }

    /// The windows of other origins that the realm of `doc` made.
    pub(crate) fn windows_made_by(&self, doc: u32) -> Vec<u32> {
        let windows = self.windows.borrow();
        let made = windows.iter().filter(|(_, w)| w.foreign && w.doc == doc);
        made.map(|(id, _)| *id).collect()
    }

    /// A realm whose document is there.
    pub(crate) fn live(&self) -> Option<Rc<crate::context::Linker>> {
        let linkers = self.linkers.borrow();
        let mut live = linkers.values().filter_map(std::rc::Weak::upgrade);
        live.find(|l| !l.shared.gone.get())
    }

    /// The realm of the browsing context `id`'s document.
    pub(crate) fn shared_of_context(&self, id: u32) -> Option<Rc<Shared>> {
        let contexts = self.contexts.borrow();
        let mut live = contexts.values().filter_map(std::rc::Weak::upgrade);
        live.find(|s| s.context == id && !s.gone.get())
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
        let mut contexts = self.contexts.borrow_mut();
        contexts.retain(|_, realm| realm.strong_count() > 0);
        contexts.insert(ctx, shared);
    }

    pub(crate) fn link(&self, doc: u32, realm: &Rc<crate::context::Linker>) {
        let mut linkers = self.linkers.borrow_mut();
        linkers.retain(|_, realm| realm.strong_count() > 0);
        linkers.insert(doc, Rc::downgrade(realm));
    }

    pub(crate) fn linker(&self, doc: u32) -> Option<Rc<crate::context::Linker>> {
        self.linkers.borrow().get(&doc)?.upgrade()
    }

    /// Every realm script can still reach, shown or not.
    pub(crate) fn all(&self) -> Vec<Rc<Shared>> {
        let contexts = self.contexts.borrow();
        contexts
            .values()
            .filter_map(std::rc::Weak::upgrade)
            .collect()
    }

    pub(crate) fn shared_for(&self, ctx: usize) -> Option<Rc<Shared>> {
        self.contexts.borrow().get(&ctx).and_then(|w| w.upgrade())
    }

    /// The live realm of document `doc`.
    pub(crate) fn shared_of_doc(&self, doc: u32) -> Option<Rc<Shared>> {
        let contexts = self.contexts.borrow();
        contexts
            .values()
            .filter_map(std::rc::Weak::upgrade)
            .find(|s| s.doc_id == doc)
    }

    /// (The realm keeps `host`.)
    pub(crate) fn register(&self, host: &Rc<RefCell<dyn ScriptHost>>) -> u32 {
        let id = self.next.get();
        self.next.set(id + 1);
        let mut hosts = self.hosts.borrow_mut();
        hosts.retain(|_, host| host.strong_count() > 0);
        hosts.insert(id, Rc::downgrade(host));
        id
    }

    pub fn host(&self, doc: u32) -> Option<Rc<RefCell<dyn ScriptHost>>> {
        self.hosts.borrow().get(&doc)?.upgrade()
    }
}

/// See [`Shared::session_area`].
pub(crate) enum SessionArea {
    Tab(SessionStorage, String),
    Own(RefCell<Area>),
}

impl SessionArea {
    pub fn read<R>(&self, f: impl FnOnce(&Area) -> R) -> R {
        match self {
            SessionArea::Tab(tab, key) => tab.read(key, f),
            SessionArea::Own(area) => f(&area.borrow()),
        }
    }

    pub fn write<R>(&self, f: impl FnOnce(&mut Area) -> R) -> R {
        match self {
            SessionArea::Tab(tab, key) => tab.write(key, f),
            SessionArea::Own(area) => f(&mut area.borrow_mut()),
        }
    }
}

pub(crate) struct Shared {
    pub host: Rc<RefCell<dyn ScriptHost>>,
    pub services: EngineServices,
    pub limits: ScriptLimits,
    /// The tab's `sessionStorage` and this document's part of it; an area of
    /// its own in a document with an opaque origin.
    pub session_storage: std::cell::OnceCell<SessionArea>,
    /// This realm's subscriptions to changes of `localStorage` and
    /// `sessionStorage` (created on first use or `storage` listener).
    pub storage_sub: Cell<Option<u64>>,
    pub session_sub: Cell<Option<u64>>,
    /// The profile's permission store and platform services.
    pub perms: Arc<crate::permissions::Perms>,
    /// This realm's permission-change subscription (first request,
    /// `PermissionStatus` or notification).
    pub perm_sub: Cell<Option<u64>>,
    pub timers: RefCell<Timers>,
    pub net: RefCell<NetState>,
    /// Response bodies not yet read by script, by body id.
    pub bodies: RefCell<HashMap<u32, Vec<u8>>>,
    /// Canvas surfaces script may name; those it created (`OffscreenCanvas`,
    /// `ImageBitmap`) are released with the context. Element canvases are
    /// owned by the page instead.
    pub canvas_handles: Rc<RefCell<crate::canvas::Handles>>,
    pub next_body: Cell<u32>,
    /// The `style` attributes script wrote last.
    pub inline_styles: RefCell<crate::inline_style::InlineStyles>,
    /// `blob:` URLs created by script: URL → (content type, bytes).
    pub blobs: RefCell<HashMap<String, (String, Vec<u8>)>>,
    console: RefCell<ConsoleLimiter>,
    /// Nodes that have a live (or not yet finalized) JS wrapper.
    pub wrapped: RefCell<NodeSet>,
    /// The nodes whose wrappers have (or had) listeners.
    pub hearing: RefCell<NodeSet>,
    /// Interrupt deadline of the running entry (shared with the handler).
    pub deadline: Rc<Cell<Option<Instant>>>,
    /// The interrupt handler fired during the running entry.
    pub interrupted: Rc<Cell<bool>>,
    /// Asks both whether the running script has to end; who is not QuickJS
    /// (wasm) asks it too.
    pub over: Rc<dyn Fn() -> bool>,
    /// The page's clock during `run_pending` (fake clocks in tests).
    pub clock: Cell<Option<Instant>>,
    /// When `run_pending` last ran: polled helpers (active media players,
    /// waker-less fetches) are due a poll interval after it.
    pub last_pending: Cell<Option<Instant>>,
    pub time_origin: Instant,
    /// `performance.timeOrigin`: the same moment in Unix time (fixed, pages
    /// name things after it).
    pub unix_origin: f64,
    pub raf_wanted: Cell<bool>,
    /// The animation frame loops that draw WebGL.
    pub gl_pace: crate::webgl::pace::Pace,
    /// The document has a fullscreen element.
    pub fullscreen: Cell<bool>,
    pub observers: crate::observe::Observers,
    pub visible: Cell<bool>,
    /// When the page was last heard to stop.
    pub last_sound: Cell<Option<Instant>>,
    pub ready_state: Cell<ReadyState>,
    /// The names child frames had when script last asked for the list.
    pub frame_names: RefCell<HashSet<String>>,
    /// The last answer of `windowNamed`, for that version of the tree.
    pub last_named: RefCell<Option<(u64, String, Vec<u32>)>>,
    /// `performance.now()` at the start and end of `DOMContentLoaded` and
    /// window `load` dispatch (0 = not yet): `performance.timing`.
    pub nav_timing: Cell<[f64; 6]>,
    /// Largest paints, layout shifts and long tasks, oldest first, as
    /// `[kind, …]` rows (see `context.rs`), and the kinds observers wait
    /// for (bits).
    pub vitals: RefCell<std::collections::VecDeque<VitalRow>>,
    pub vitals_wanted: Cell<u8>,
    /// Script wants to know when the next frame is out (event timing).
    pub frame_wanted: Cell<bool>,
    /// The page uses the Navigation API (`navigation` chunk).
    pub navigation_api: Cell<bool>,
    /// Finished subresources (PerformanceResourceTiming), newest last:
    /// bounded by `perf_limit` (250 like browsers by default).
    pub perf_resources: RefCell<VecDeque<PerfResource>>,
    /// Those that found the buffer full, until the page made room.
    pub perf_overflow: RefCell<VecDeque<PerfResource>>,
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
    /// The last node the running script wrote, and the last one any script
    /// in `<head>` wrote into the body.
    pub written: Cell<Option<NodeId>>,
    pub written_to_body: Cell<Option<NodeId>>,
    /// The script-created parser of `document.open()` on a frame document
    /// whose own parse finished (see `docwrite.rs`).
    pub script_parser: RefCell<Option<crate::docwrite::ScriptParser>>,
    /// When the user last acted (see [`Self::activation`]).
    pub activated_at: Cell<Option<Instant>>,
    /// The referrer policy of the link script is following.
    pub refers_with: Cell<Option<ReferrerPolicy>>,
    /// Files the user chose or dropped that script has seen: a `File`
    /// object holds its index here (its bytes are read on first use).
    pub host_files: RefCell<Vec<crate::forms::HostFile>>,
    /// A trusted `copy`/`cut` is being dispatched (`clipboardData.setData`
    /// in a canceled one writes the clipboard).
    pub clipboard_event: Cell<bool>,
    pub module_seq: Cell<u32>,
    /// A module could not be loaded since the last module script started.
    pub import_failed: Cell<bool>,
    /// External module scripts already evaluated (module map).
    pub modules: RefCell<HashSet<String>>,
    /// Modules the loader loaded: a script element for one of them runs it
    /// only if nothing else did.
    pub imported: RefCell<HashSet<String>>,
    /// Module sources fetched ahead of the loader (`modprefetch.rs`).
    pub module_prefetch: Arc<crate::modprefetch::ModulePrefetch>,
    /// `import()`s whose modules are on their way, oldest first.
    pub imports: RefCell<VecDeque<crate::imports::Waiting>>,
    pub rejections: Rc<RefCell<Rejections>>,
    pub trusted: crate::trusted::State,
    /// What `eval` asks before it evaluates a string.
    pub gate: Rc<crate::csp::Gate>,
    /// The nonces module scripts were allowed by, by URL: their imports have
    /// them too. Empty without a content security policy.
    pub module_nonces: RefCell<HashMap<String, String>>,
    /// The merged import map (`<script type="importmap">`).
    pub import_map: RefCell<Arc<crate::importmap::ImportMap>>,
    /// One source copy per script compiled without function source.
    pub stripped: RefCell<StrippedSources>,
    /// URLs of classic scripts with muted errors (see `muted.rs`):
    /// `window.onerror` sees "Script error." for them.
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
    /// Media stream tracks and what feeds and reads them (`mstream.rs`).
    pub mstream: RefCell<Option<Rc<crate::mstream::Streams>>>,
    /// Asked to hear about devices being plugged in; the platform's guard, if
    /// it can tell.
    pub device_watch: RefCell<Option<Option<Box<dyn std::any::Any + Send>>>>,
    /// A trusted `click`, `keydown`, `mouseup` or `pointerup` happened in
    /// this document: unmuted playback is allowed from now on (sticky
    /// activation; never cleared while the document lives).
    pub sticky_activation: Cell<bool>,
    /// Script animates along scroll timelines (`I.timelinesMoved`).
    pub timelines: Cell<bool>,
    /// The browsing contexts of the frames whose realms are children of this
    /// one, by `<iframe>` element.
    pub frames: RefCell<HashMap<NodeId, u32>>,
    /// Same-runtime child realms' document ids → their `<iframe>` element.
    pub frame_docs: RefCell<HashMap<u32, NodeId>>,
    /// The document is no longer shown.
    pub gone: Cell<bool>,
    /// It was told so (see `leave.rs`).
    pub left: Cell<bool>,
    /// The event of leaving it that is being dispatched: no dialogs, windows
    /// or navigations.
    pub dismissal: Cell<Option<&'static str>>,
    /// The page listens to `beforeunload`.
    pub guarded: Cell<bool>,
    /// The realm's WebAssembly state, once it is used.
    pub wasm: RefCell<Option<std::rc::Weak<RefCell<crate::wasm::WasmRt>>>>,
    /// The parent realm's document id (same-runtime frames).
    pub parent_doc: Cell<Option<u32>>,
    /// The browsing context of that parent.
    pub parent_context: Cell<Option<u32>>,
    /// A same-runtime frame's `<iframe>` in the parent document and the
    /// parent realm's internals (`window.frameElement` is the parent realm's
    /// wrapper of it; the frame's `load` is dispatched there).
    pub frame_element: RefCell<Option<(NodeId, Persistent<Object<'static>>)>>,
    /// This realm is an iframe's (`window.frameElement` is non-null).
    pub is_frame: Cell<bool>,
    /// The document may not run scripts (a sandboxed frame without
    /// `allow-scripts`); the realm serves the scripts of its parent.
    pub no_scripts: Cell<bool>,
    /// Browsing-context name (`window.name`): the `<iframe name>` it started
    /// with, then whatever script assigned.
    pub window_name: RefCell<String>,
    /// This realm's document id (unique in the runtime).
    pub doc_id: u32,
    /// Its browsing context ([`ScriptHost::context`]).
    pub context: u32,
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
    /// Whether the document needs one was asked.
    pub sw_checked: Cell<bool>,
    hub_realm: Cell<Option<u64>>,
    /// Events of this document's workers, ports and channels, in the order
    /// they were sent.
    events_tx: Sender<PageEvent>,
    events: Receiver<PageEvent>,
    /// Taken from `events` by [`Shared::events_waiting`].
    peeked: RefCell<Option<PageEvent>>,
    /// This document's own opaque origin, once something asked for it.
    opaque_origin: RefCell<Option<Origin>>,
}

/// Numbers for the documents of hosts that have no browsing contexts, apart
/// from those of the ones that have.
fn next_context() -> u32 {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1 << 30);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// Resource timing rows kept while the page is asked to make room.
const MAX_WAITING_RESOURCES: usize = 1000;
/// Milliseconds as script sees times: no finer than 0.1 ms, High Resolution
/// Time's limit for documents that are not cross-origin isolated.
pub(crate) fn coarse_ms(t: Duration) -> f64 {
    (t.as_micros() / 100) as f64 / 10.0
}

impl Shared {
    /// Whether `name` may be a named property of the window. Most names asked
    /// for are of no element or frame, and that must cost nothing.
    pub fn may_name(&self, name: &str) -> bool {
        let frames = self.frame_names.borrow();
        self.with_doc(|d| d.may_have_name(name)) || (!frames.is_empty() && frames.contains(name))
    }

    /// The document's `load` event has not finished yet.
    pub fn loading(&self) -> bool {
        let t = self.nav_timing.get();
        self.ready_state.get() != ReadyState::Complete || (t[2] != 0.0 && t[3] == 0.0)
    }

    /// Record milestone `i` of [`Shared::nav_timing`] (first time only).
    pub fn mark_nav_timing(&self, i: usize) {
        let mut t = self.nav_timing.get();
        if t[i] == 0.0 {
            t[i] = coarse_ms(self.time_origin.elapsed());
            self.nav_timing.set(t);
        }
    }

    /// Milliseconds from the time origin to `at`.
    pub fn since_origin(&self, at: Instant) -> f64 {
        coarse_ms(at.saturating_duration_since(self.time_origin))
    }

    /// Record a finished subresource and return its row id. Beyond
    /// [`Shared::perf_limit`] it waits in `perf_overflow` (`true`) while the
    /// page can be told so, else it is dropped.
    pub fn record_perf_resource(
        &self,
        resource: &lumen_common::script::ResourceTiming,
    ) -> (u64, bool) {
        let start = self.since_origin(resource.start);
        let end = self.since_origin(resource.end);
        let id = self.perf_next_id.get();
        self.perf_next_id.set(id.wrapping_add(1).max(1));
        let row = PerfResource {
            id,
            url: resource.url.clone().into_boxed_str(),
            tainting: resource.tainting,
            initiator: resource.initiator.clone().into_boxed_str(),
            start,
            duration: ((end - start).max(0.0) * 10.0).round() / 10.0,
            transfer_size: resource.transfer_size,
            encoded_body_size: resource.encoded_body_size,
            decoded_body_size: resource.decoded_body_size,
            fetch: resource.fetch.clone(),
        };
        let mut waiting = self.perf_overflow.borrow_mut();
        let mut rows = self.perf_resources.borrow_mut();
        let full = !waiting.is_empty() || rows.len() >= self.perf_limit.get();
        if !full {
            rows.push_back(row);
        } else if self.perf_win_loaded.get() && waiting.len() < MAX_WAITING_RESOURCES {
            waiting.push_back(row);
        }
        (id, full)
    }

    /// Timers run at visible rates: the tab is visible, or the user turned
    /// background throttling off (`Prefs::throttle_background`, read live).
    pub fn timers_pace(&self) -> Pace {
        if self.visible.get() || !self.services.prefs.get().throttle_background {
            return Pace::Full;
        }
        let calls = !self.sockets.borrow().rtc.is_empty();
        if calls || self.realms.sounds() {
            Pace::Hidden
        } else {
            Pace::Resting
        }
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
        let visible = host.borrow().viewport().visible;
        let activated_at = host.borrow().activated_at();
        let mut timers = Timers::default();
        if !visible {
            timers.set_visible(false, false, Instant::now());
        }
        let realms = Rc::new(RealmRegistry::new());
        let doc_id = realms.register(&host);
        let context = match host.borrow().context() {
            // (A host without browsing contexts: one for each document.)
            0 => next_context(),
            id => id,
        };
        let (events_tx, events) = channel();
        let time_origin = host
            .borrow()
            .navigation_timing()
            .map_or_else(Instant::now, |t| t.start);
        Shared {
            host,
            services,
            limits,
            session_storage: Default::default(),
            storage_sub: Cell::new(None),
            session_sub: Cell::new(None),
            perms,
            perm_sub: Cell::new(None),
            timers: RefCell::new(timers),
            net: RefCell::new(NetState::new()),
            bodies: RefCell::new(HashMap::new()),
            canvas_handles: Rc::default(),
            next_body: Cell::new(1),
            inline_styles: RefCell::default(),
            blobs: RefCell::new(HashMap::new()),
            console: RefCell::new(ConsoleLimiter {
                window: None,
                count: 0,
                suppressed: 0,
            }),
            wrapped: RefCell::default(),
            hearing: RefCell::default(),
            deadline: Rc::new(Cell::new(None)),
            interrupted: Rc::new(Cell::new(false)),
            over: Rc::new(|| false),
            clock: Cell::new(None),
            last_pending: Cell::new(None),
            time_origin,
            unix_origin: SystemTime::now()
                .checked_sub(time_origin.elapsed())
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0.0, coarse_ms),
            raf_wanted: Cell::new(false),
            gl_pace: Default::default(),
            fullscreen: Cell::new(false),
            observers: Default::default(),
            visible: Cell::new(visible),
            last_sound: Cell::new(None),
            ready_state: Cell::new(ReadyState::Loading),
            frame_names: RefCell::default(),
            last_named: RefCell::default(),
            nav_timing: Cell::new([0.0; 6]),
            vitals: RefCell::default(),
            vitals_wanted: Cell::new(0),
            frame_wanted: Cell::new(false),
            navigation_api: Cell::new(false),
            perf_resources: RefCell::new(VecDeque::new()),
            perf_overflow: RefCell::default(),
            perf_next_id: Cell::new(1),
            perf_limit: Cell::new(250),
            perf_paint: Cell::new([-1.0; 2]),
            perf_win_loaded: Cell::new(false),
            current_script: Cell::new(None),
            write_buffer: RefCell::new(None),
            written: Cell::new(None),
            written_to_body: Cell::new(None),
            script_parser: RefCell::new(None),
            activated_at: Cell::new(activated_at),
            refers_with: Cell::new(None),
            host_files: RefCell::new(Vec::new()),
            clipboard_event: Cell::new(false),
            module_seq: Cell::new(0),
            import_failed: Cell::new(false),
            modules: RefCell::new(HashSet::new()),
            imported: RefCell::new(HashSet::new()),
            module_prefetch: Arc::default(),
            imports: RefCell::default(),
            rejections: Rc::new(RefCell::new(Vec::new())),
            trusted: Default::default(),
            gate: Rc::default(),
            module_nonces: RefCell::default(),
            stripped: RefCell::new(StrippedSources::default()),
            muted_scripts: RefCell::default(),
            import_map: RefCell::default(),
            workers: RefCell::default(),
            waker: RefCell::new(None),
            hub,
            shared_workers,
            sw,
            sw_client: RefCell::new(None),
            sw_checked: Cell::new(false),
            hub_realm: Cell::new(None),
            events_tx,
            events,
            peeked: RefCell::new(None),
            opaque_origin: RefCell::new(None),
            sockets: RefCell::default(),
            audio: RefCell::new(None),
            mstream: RefCell::new(None),
            device_watch: RefCell::new(None),
            media: RefCell::new(MediaState {
                next_id: 1,
                ..MediaState::default()
            }),
            sticky_activation: Cell::new(activated_at.is_some()),
            timelines: Cell::new(false),
            frames: RefCell::new(HashMap::new()),
            frame_docs: RefCell::new(HashMap::new()),
            gone: Cell::new(false),
            left: Cell::new(false),
            dismissal: Cell::new(None),
            guarded: Cell::new(false),
            wasm: RefCell::default(),
            parent_doc: Cell::new(None),
            parent_context: Cell::new(None),
            frame_element: RefCell::new(None),
            is_frame: Cell::new(false),
            no_scripts: Cell::new(false),
            window_name: RefCell::default(),
            doc_id,
            context,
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

    /// The document's `sessionStorage`: shared with the tab's documents of
    /// its origin, those in frames only with frames in the same place
    /// (Chrome's partitions: the top-level site, and whether another site
    /// is in between).
    pub fn session_area(&self) -> &SessionArea {
        self.session_storage.get_or_init(|| {
            let key = self.origin_key();
            let Some(origin) = key.storage() else {
                return SessionArea::Own(RefCell::default());
            };
            let client = self.client();
            let top = client.top_level.origin();
            let third_party = client.cross_site_ancestor
                || (self.is_frame.get() && !lumen_common::site::same_site(&top, &self.origin()));
            let key = if third_party {
                let top = lumen_common::site::site_key(&top);
                let nested = u8::from(client.cross_site_ancestor);
                format!("{origin} {nested} {top}")
            } else {
                origin.to_owned()
            };
            SessionArea::Tab(self.host.borrow().session_storage(), key)
        })
    }

    /// This realm's subscription to changes of [`Self::session_area`]
    /// (`None`: nobody else can make any).
    pub fn session_sub(&self) -> Option<u64> {
        if let Some(sub) = self.session_sub.get() {
            return Some(sub);
        }
        let SessionArea::Tab(tab, key) = self.session_area() else {
            return None;
        };
        let name = format!("{}{}", crate::hub::STORAGE_CHANNEL, tab.id());
        let sub = self.hub.subscribe(self.hub_realm(), key.clone(), name);
        self.session_sub.set(Some(sub));
        Some(sub)
    }

    pub fn hub_realm(&self) -> u64 {
        if let Some(id) = self.hub_realm.get() {
            return id;
        }
        let send = self.event_sender();
        let id = self
            .hub
            .register(Arc::new(move |event| send(PageEvent::Hub(event))));
        self.hub_realm.set(Some(id));
        id
    }

    /// Queues an event for this document and wakes its loop.
    fn event_sender(&self) -> impl Fn(PageEvent) + Send + Sync + 'static {
        let (tx, waker) = (self.events_tx.clone(), self.waker.borrow().clone());
        move |event| {
            let _ = tx.send(event);
            if let Some(wake) = &waker {
                wake();
            }
        }
    }

    /// The event sink of this document's worker `id`.
    pub fn worker_sink(&self, id: u32) -> crate::worker::EventSink {
        let send = self.event_sender();
        Arc::new(move |event| send(PageEvent::Worker(id, event)))
    }

    /// The next worker, port or channel event, if any.
    pub fn next_event(&self) -> Option<PageEvent> {
        let peeked = self.peeked.borrow_mut().take();
        peeked.or_else(|| self.events.try_recv().ok())
    }

    /// Whether [`Shared::next_event`] has more.
    pub fn events_waiting(&self) -> bool {
        let mut peeked = self.peeked.borrow_mut();
        if peeked.is_none() {
            *peeked = self.events.try_recv().ok();
        }
        peeked.is_some()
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

    /// The document's origin ([`Document::origin`]): what every same-origin
    /// check and all site data go by.
    pub fn origin(&self) -> Origin {
        let (origin, loaded, about) =
            self.with_doc(|d| (d.origin(), d.security.is_some(), d.url.scheme() == "about"));
        if loaded || origin.is_tuple() {
            return origin;
        }
        // A document the page did not load: its URL gives a new opaque
        // origin every time, so keep the first (an `about:` frame's is its
        // creator's).
        let parent = self.parent_doc.get().filter(|_| about);
        if let Some(parent) = parent.and_then(|doc| self.realms.shared_of_doc(doc)) {
            return parent.origin();
        }
        self.opaque_origin
            .borrow_mut()
            .get_or_insert(origin)
            .clone()
    }

    /// Let go of every JS value of this realm the engine cannot see: they
    /// would keep the realm (and, at the end, the runtime) forever.
    pub fn release_values(&self, ctx: &rquickjs::Ctx<'_>) {
        // (Dropping one can run code that asks for these.)
        let element = self.frame_element.borrow_mut().take();
        let rejections = std::mem::take(&mut *self.rejections.borrow_mut());
        let imports = std::mem::take(&mut *self.imports.borrow_mut());
        drop((element, rejections, imports));
        // (The windows of its frames, which go with it.)
        let frames = std::mem::take(&mut *self.frames.borrow_mut());
        if !frames.is_empty() {
            self.realms
                .forget_windows(|id, _| frames.values().any(|&f| f == id));
        }
        self.gate.release_values();
        let wasm = self.wasm.borrow().as_ref().and_then(std::rc::Weak::upgrade);
        if let Some(wasm) = wasm {
            crate::wasm::release_values(ctx, &wasm);
        }
    }

    /// What this document's requests are made as.
    pub fn client(&self) -> Client {
        NetRealm::client(self)
    }

    /// `navigator.userAgent`: the `User-Agent` header `lumen-net` sends for
    /// the document (site interventions included), or for the creator of an
    /// `about:` one.
    pub fn user_agent(&self) -> &'static str {
        let mut url = self.client().url;
        // (Sandboxed: it does not act for its creator.)
        if url.scheme() == "about"
            && let Some(creator) = self.with_doc(|d| d.fallback_base.clone())
        {
            url = creator;
        }
        lumen_common::net::user_agent_for(&url)
    }

    /// Who the navigation script asks for comes from.
    pub fn navigation_initiator(&self) -> Initiator {
        let mut initiator = self.client().initiator;
        if let Some(policy) = self.refers_with.get() {
            initiator.refer_with(policy);
        }
        initiator
    }

    /// `crossOriginIsolated`.
    pub fn isolated(&self) -> bool {
        self.with_doc(|d| d.security.as_ref().is_some_and(|s| s.isolated))
    }

    /// Whether the document's frame is sandboxed without
    /// `allow-same-origin`: its URL says nothing about its origin.
    pub fn sandboxed_origin(&self) -> bool {
        self.with_doc(|d| d.is_sandboxed(Sandbox::ORIGIN))
    }

    /// The key of this document's origin for state shared with other realms
    /// (see [`crate::hub::OriginKey`]).
    pub fn origin_key(&self) -> crate::hub::OriginKey {
        if self.doc_url().scheme() == "file" && !self.sandboxed_origin() {
            return crate::hub::OriginKey::local_files();
        }
        crate::hub::OriginKey::of(&self.origin())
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
        let (tab, view) = {
            let host = self.host.borrow();
            (host.tab(), host.viewport())
        };
        let client = self.sw.new_client(
            self.doc_url(),
            self.origin_key().as_str().to_owned(),
            tab,
            self.is_frame.get(),
            self.waker.borrow().clone(),
        );
        client.set_view(view.visible, view.focused);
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
        self.wrapped.borrow_mut().remove(node);
        self.hearing.borrow_mut().remove(node);
        self.observers.forget(node);
        let top = self.with_doc(|d| {
            if node.index() >= d.len() {
                return None;
            }
            let top = d.owning_root(node);
            (top != NodeId::ROOT).then_some(top)
        });
        if let Some(top) = top {
            self.recycle_if_unreferenced(top);
        }
    }

    /// The document is being left, or its window closes: it opens nothing.
    pub(crate) fn goes_away(&self) -> bool {
        self.dismissal.get().is_some() || self.host.borrow().context_closed(self.context)
    }

    /// Transient activation: the user acted a moment ago.
    pub fn activation(&self) -> bool {
        let own = self.activated_at.get();
        let Ok(host) = self.host.try_borrow() else {
            return own.is_some_and(|at| at.elapsed() < ACTIVATION_TIME);
        };
        // (One in a document of this origin around this one counts here, too.)
        let last = own.max(host.activated_at());
        if last.is_some() {
            self.sticky_activation.set(true);
        }
        last.is_some_and(|at| at.elapsed() < ACTIVATION_TIME && !host.gesture_used(at))
    }

    /// One gesture opens one window.
    pub fn consume_activation(&self) {
        self.activated_at.set(None);
        self.host.borrow_mut().consume_activation();
    }

    /// The autoplay policy: the user did something here, or where it counts
    /// for this document.
    pub fn may_play_sound(&self) -> bool {
        self.sticky_activation.get() || self.host.borrow().activated_before()
    }

    /// Recycle the detached subtree at `top` (shadow trees and template
    /// contents included; a template's content goes with it) unless
    /// a node inside has a wrapper or is the running script.
    pub fn recycle_if_unreferenced(&self, top: NodeId) {
        let wrapped = self.wrapped.borrow();
        let current = self.current_script.get();
        let mut host = self.host.borrow_mut();
        let doc = host.document_mut();
        if top == NodeId::ROOT
            || doc.node(top).parent().is_some()
            || doc.template_host(top).is_some()
        {
            return;
        }
        let mut trees = Vec::new();
        let mut next = Some(top);
        while let Some(tree) = next {
            for n in std::iter::once(tree).chain(doc.shadow_including_descendants(tree)) {
                if wrapped.contains(n) || Some(n) == current {
                    return;
                }
                trees.extend(doc.existing_template_content(n));
            }
            next = trees.pop();
        }
        doc.recycle(top);
    }
}

/// Nodes of a document, a bit for each it has.
#[derive(Default)]
pub(crate) struct NodeSet(Vec<u64>);

impl NodeSet {
    pub fn insert(&mut self, node: NodeId) {
        let at = node.index() / 64;
        if at >= self.0.len() {
            self.0.resize(at + 1, 0);
        }
        self.0[at] |= 1 << (node.index() % 64);
    }

    pub fn remove(&mut self, node: NodeId) {
        if let Some(bits) = self.0.get_mut(node.index() / 64) {
            *bits &= !(1 << (node.index() % 64));
        }
    }

    pub fn contains(&self, node: NodeId) -> bool {
        self.0
            .get(node.index() / 64)
            .is_some_and(|bits| bits >> (node.index() % 64) & 1 == 1)
    }

    pub fn iter(&self) -> impl Iterator<Item = NodeId> {
        self.0.iter().enumerate().flat_map(|(at, &bits)| {
            (0..64)
                .filter(move |bit| bits >> bit & 1 == 1)
                .map(move |bit| NodeId::from_index(at * 64 + bit))
        })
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

    /// The helper thread of a streaming fetch exits after script read the
    /// whole body, maybe once the next request started: that one is still in
    /// flight (a worker stopped looking for its response).
    #[test]
    fn an_exiting_stream_thread_is_not_a_finished_request() {
        let mut net = NetState::new();
        let (tx, rx) = std::sync::mpsc::sync_channel(8);
        net.streams.insert(
            2,
            StreamConn {
                rx,
                pending: None,
                head_delivered: false,
                error: None,
            },
        );
        (net.outstanding, net.threads) = (1, 2);
        let exited = NetDone {
            id: 1,
            result: Err(String::new()),
            from_thread: true,
            finished: true,
        };
        net.finished(&exited);
        assert!(net.in_flight());
        assert_eq!(net.threads, 1);
        assert!(net.next_head().is_none());
        tx.send(StreamEvent::Fail("gone".into())).unwrap();
        assert!(matches!(net.next_head(), Some((2, Err(m))) if m == "gone"));
        assert!(!net.in_flight() && net.streams.is_empty());

        // A helper that could not start (it held the sender) is a failure.
        let (tx, rx) = std::sync::mpsc::sync_channel(8);
        net.streams.insert(
            3,
            StreamConn {
                rx,
                pending: None,
                head_delivered: false,
                error: None,
            },
        );
        net.outstanding = 1;
        assert!(net.next_head().is_none());
        drop(tx);
        assert!(matches!(net.next_head(), Some((3, Err(_)))));
        assert!(!net.in_flight());
    }

    #[test]
    fn timers_order_and_clamp() {
        let t0 = Instant::now();
        let mut t = Timers::default();
        let a = t.add(t0, 10.0, false);
        let b = t.add(t0, 0.0, false);
        let c = t.add(t0, 10.0, true);
        assert_eq!(t.next_due(Pace::Full), Some(t0));
        let limit = t.seq();
        let now = t0 + Duration::from_millis(10);
        let order: Vec<u32> = std::iter::from_fn(|| t.pop_due(now, limit, Pace::Full))
            .map(|x| x.id)
            .collect();
        assert_eq!(order, [b, a, c]);
        t.current_nesting = 6;
        let d = t.add(t0, 0.0, false);
        t.current_nesting = 0;
        assert_eq!(t.next_due(Pace::Full), Some(t0 + Duration::from_millis(4)));
        t.clear(d);
        assert!(t.is_empty());
        assert_eq!(truncate("héllo", 5), "h…");
    }

    /// In a page hidden for a while, timers that timers set wait for the
    /// minute, others for the second.
    #[test]
    fn chained_timers_of_hidden_pages_run_once_a_minute() {
        let t0 = Instant::now();
        let s = Duration::from_secs;
        // How often a timer that sets itself again runs in 5 minutes.
        let count = |loaded: bool, pace: Pace| {
            let mut t = Timers::default();
            t.set_visible(false, loaded, t0);
            t.add(t0, 100.0, true);
            let (mut now, mut runs) = (t0, 0);
            loop {
                now = t.next_due(pace).unwrap().max(now);
                if now >= t0 + s(300) {
                    return runs;
                }
                let timer = t.pop_due(now, u64::MAX, pace).unwrap();
                t.ran_hidden(now, timer.nesting, pace);
                t.rearm(now, timer);
                runs += 1;
            }
        };
        assert!((14..=17).contains(&count(true, Pace::Resting)));
        assert!((298..=301).contains(&count(false, Pace::Resting)));
        assert!((298..=301).contains(&count(true, Pace::Hidden)), "it plays");
        // A new timer does not wait for the chained ones.
        let mut t = Timers::default();
        t.set_visible(false, true, t0);
        t.ran_hidden(t0 + s(20), CHAINED, Pace::Resting);
        t.add(t0 + s(20), 0.0, false);
        assert_eq!(t.next_due(Pace::Resting), Some(t0 + s(21)));
        t.set_visible(true, true, t0 + s(20));
        assert_eq!(t.next_due(Pace::Full), Some(t0 + s(20)));
    }
}
