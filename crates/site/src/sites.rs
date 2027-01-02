//! The browser's end of all of it: every tab has a [`Route`] to the engine
//! that shows its page, in the process of the page's site or, for the
//! browser's own pages and errors, right here.
//!
//! A navigation is the browser's business. It asks for the document itself,
//! and only the answer says where it belongs: after the last redirect, with
//! the response's own restrictions, or nowhere at all (a download). The page
//! that is left never learns where its tab went; the process that shows the
//! new one gets the answer to its own request for it ([`Route::wants`]).

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use lumen_common::disk::Stores;
use lumen_common::geom::{Point, Rect};
use lumen_common::inspect::{HERE, InspectCommand, ToolsMessage};
use lumen_common::msg::*;
use lumen_common::net::*;
use lumen_common::permissions::{PermissionName, SiteEvent};
use lumen_common::prefs::EnginePrefs;
use lumen_common::security::{DOWNLOAD_SANDBOXED, Sandbox};
use lumen_common::web_storage::{SessionStorage, Step};
use lumen_common::{Error, Origin, Result, Url};
use lumen_page::abroad::Window;
use lumen_page::elsewhere::{Arrived, DocumentRequest};
use lumen_sandbox::Role;
use lumen_sandbox::broker::Broker;

use crate::fetch::{Violations, violations};
use crate::frames::{self, Inlays, NUMBERS, Nest, Windows};
use crate::guard::{self, Site};
use crate::keep::{self, Kept};
use crate::message::{Opened, Printed, Settings, ToSite};
use crate::paint::{Look, View};
use crate::process::{Loss, Process, Tenant};
use crate::workers::{Door, Wish};

/// A process without a tab stays this long: going back to its site is common.
const LINGER: Duration = Duration::from_secs(10);

/// A process has this long to store what is left.
const PATIENCE: Duration = Duration::from_secs(1);

/// Keys wait this long at most for the press before them.
const HELD: Duration = Duration::from_millis(500);

/// See [`Route::pointer_passes`].
const PASSES: u8 = 64;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Do it in a moment, on a thread of its own.
pub(crate) fn later(what: impl FnOnce() + std::marker::Send + 'static) {
    after(Duration::from_millis(50), what);
}

fn after(time: Duration, what: impl FnOnce() + std::marker::Send + 'static) {
    let _ = std::thread::Builder::new()
        .stack_size(64 << 10)
        .spawn(move || {
            std::thread::sleep(time);
            what();
        });
}

pub(crate) fn without_fragment(url: &Url) -> Url {
    let mut url = url.clone();
    url.set_fragment(None);
    url
}

/// Documents that are here before the engine that shows them asks. The
/// engines of the browser process have this one as their fetcher.
pub struct Parked {
    inner: Arc<dyn Fetcher>,
    documents: Mutex<HashMap<Url, Document>>,
}

/// The answer to a request for a document.
#[derive(Clone)]
pub(crate) struct Document {
    pub response: Result<Response>,
    pub timing: Option<FetchTiming>,
}

impl Parked {
    pub fn new(inner: Arc<dyn Fetcher>) -> Arc<Parked> {
        let documents = Mutex::default();
        Arc::new(Parked { inner, documents })
    }

    fn take(&self, request: &Request) -> Option<Document> {
        if request.destination != Destination::Document {
            return None;
        }
        lock(&self.documents).remove(&request.url)
    }
}

impl Fetcher for Parked {
    fn fetch(&self, request: &Request) -> Result<Response> {
        match self.take(request) {
            Some(document) => document.response,
            None => self.inner.fetch(request),
        }
    }

    fn timing(&self, request: &Request) -> Option<FetchTiming> {
        self.inner.timing(request)
    }

    fn fetch_stream(&self, request: &Request, out: &mut dyn FetchStream) -> Result<()> {
        self.inner.fetch_stream(request, out)
    }

    fn register_blob(&self, url: &Url, content_type: &str, bytes: Vec<u8>) {
        self.inner.register_blob(url, content_type, bytes);
    }

    fn revoke_blob(&self, url: &Url) {
        self.inner.revoke_blob(url);
    }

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

    fn websocket(&self, request: WebSocketRequest) -> Result<WebSocketConn> {
        self.inner.websocket(request)
    }

    fn event_source(self: Arc<Self>, request: EventSourceRequest) -> Result<EventSourceConn> {
        Arc::clone(&self.inner).event_source(request)
    }

    fn rtc(&self) -> Option<&dyn lumen_common::rtc::RtcService> {
        self.inner.rtc()
    }
}

/// What the browser puts in for its site processes.
pub struct Parts {
    /// Lumen itself.
    pub program: PathBuf,
    /// The network of the profile.
    pub fetcher: Arc<dyn Fetcher>,
    /// Engines of this process, for the browser's own pages; their fetcher is
    /// `parked`.
    pub local: Arc<dyn TabSpawner>,
    pub parked: Arc<Parked>,
    pub prefs: Arc<EnginePrefs>,
    pub scripts: bool,
    pub incognito: bool,
    pub stores: Option<Stores>,
    /// Whether pages may be heard.
    pub audible: fn() -> bool,
    /// The helpers that pages may use: those for the graphics card.
    pub helpers: fn(Role) -> Option<Arc<Broker>>,
    /// Service workers have a wish ([`Wish::Focus`]: for the tab). What comes
    /// of [`Wish::Open`] is told to [`TabSpawner::worker_window`].
    pub on_wish: Box<dyn Fn(Wish) + Send + Sync>,
}

/// A tab for a window that a worker wished for: the worker's process, its
/// number for the wish, and the address.
type Expected = (TabId, Weak<Process>, u32, Url);

/// All site processes of a profile.
pub struct Sites {
    parts: Parts,
    processes: Mutex<HashMap<Site, Arc<Process>>>,
    /// Counts them.
    started: AtomicU32,
    /// Most bytes each of them gets.
    memory: AtomicUsize,
    pub(crate) windows: Mutex<Windows>,
    /// Tabs whose discarded page has not gone yet.
    leaving: Mutex<HashMap<TabId, Arc<Route>>>,
    /// What the profile keeps for its sites.
    stores: Option<Stores>,
    /// Windows that service workers wished for: the process, its number for
    /// the wish.
    wishes: Mutex<Vec<(u32, Weak<Process>, u32)>>,
    /// … whose tabs have no engine yet.
    expected: Mutex<Vec<Expected>>,
    own: Weak<Sites>,
}

impl Sites {
    pub fn new(parts: Parts) -> Arc<Sites> {
        let stores = parts.stores.clone();
        let sites = Arc::new_cyclic(|own| Sites {
            stores,
            parts,
            processes: Mutex::default(),
            started: AtomicU32::new(0),
            memory: AtomicUsize::new(lumen_sandbox::partner::MEMORY),
            windows: Mutex::default(),
            leaving: Mutex::default(),
            wishes: Mutex::default(),
            expected: Mutex::default(),
            own: Weak::clone(own),
        });
        if let Some(stores) = &sites.stores {
            let own = Arc::downgrade(&sites);
            (stores.permissions).subscribe(move |event| {
                if let Some(sites) = own.upgrade() {
                    sites.decided(event);
                }
            });
        }
        sites
    }

    /// The next processes get so many bytes each at most.
    pub fn limit_memory(&self, bytes: usize) {
        self.memory.store(bytes, Ordering::Relaxed);
    }

    fn all(&self) -> Vec<Arc<Process>> {
        lock(&self.processes).values().cloned().collect()
    }

    /// The processes hear of decisions about origins they know.
    fn decided(&self, event: &SiteEvent) {
        for process in self.all() {
            let theirs = match event {
                SiteEvent::Changed { origin, .. } => process.knows(origin),
                SiteEvent::Notification { id, .. } => *id >> 32 == u64::from(process.number),
            };
            if theirs {
                if let SiteEvent::Notification { id, kind, .. } = event {
                    process.noted(*id, *kind);
                }
                process.tell(&ToSite::Site(event.clone()));
            }
        }
    }

    pub(crate) fn stores(&self) -> Option<&Stores> {
        self.stores.as_ref()
    }

    pub(crate) fn helper(&self, role: Role) -> Option<Arc<Broker>> {
        matches!(role, Role::Video | Role::Webgl).then(|| (self.parts.helpers)(role))?
    }

    pub(crate) fn wish(&self, from: &Arc<Process>, wish: Wish) {
        let wish = match wish {
            Wish::Open(request, url) => {
                let mut wishes = lock(&self.wishes);
                if wishes.len() >= 16 {
                    wishes.remove(0);
                }
                // (Numbers of several processes are several times the same.)
                static NEXT: AtomicU32 = AtomicU32::new(1);
                let own = NEXT.fetch_add(1, Ordering::Relaxed);
                wishes.push((own, Arc::downgrade(from), request));
                Wish::Open(own, url)
            }
            wish => wish,
        };
        (self.parts.on_wish)(wish);
    }

    fn settings(&self, site: &Site) -> Settings {
        Settings {
            prefs: self.parts.prefs.get(),
            scripts: self.parts.scripts,
            audible: (self.parts.audible)(),
            incognito: self.parts.incognito,
            kept: Kept::of(self.stores.as_ref()),
            site: site.clone(),
            first: {
                let turn = self.started.fetch_add(1, Ordering::Relaxed);
                (1 + turn % ((1 << (32 - NUMBERS)) - 1)) << NUMBERS
            },
        }
    }

    /// The process for `site`, a new one if there is none.
    pub(crate) fn process(&self, site: &Site) -> std::io::Result<Arc<Process>> {
        let mut processes = lock(&self.processes);
        if let Some(process) = processes.get(site)
            && !process.is_over()
        {
            return Ok(Arc::clone(process));
        }
        let process = Process::start(
            (&self.parts.program, self.memory.load(Ordering::Relaxed)),
            site.clone(),
            self.settings(site),
            Arc::clone(&self.parts.fetcher),
            self.stores.clone(),
            Weak::clone(&self.own),
        )?;
        let first = processes.is_empty();
        processes.insert(site.clone(), Arc::clone(&process));
        if first {
            sweep(Weak::clone(&self.own));
        }
        Ok(process)
    }

    /// The process for `site`, if there is one.
    pub fn of(&self, site: &Site) -> Option<Arc<Process>> {
        lock(&self.processes).get(site).cloned()
    }

    /// The network for documents.
    pub(crate) fn door(&self) -> Door {
        Door {
            inner: Arc::clone(&self.parts.fetcher),
            sites: Weak::clone(&self.own),
        }
    }

    /// The process ids, by site (for `about:processes` and tests).
    pub fn running(&self) -> Vec<(Site, u32)> {
        let processes = lock(&self.processes);
        let running = processes.iter().filter(|(_, p)| !p.is_over());
        running.map(|(site, p)| (site.clone(), p.id())).collect()
    }
}

impl Drop for Sites {
    /// What the last pages sent as they went is still under way.
    fn drop(&mut self) {
        let last: Vec<_> = self.all();
        if last.is_empty() {
            return;
        }
        let _ = std::thread::Builder::new()
            .name("lumen-sites".to_owned())
            .stack_size(64 << 10)
            .spawn(move || {
                let until = Instant::now() + 2 * PATIENCE;
                for process in &last {
                    process.finish();
                }
                for process in &last {
                    process.has_finished(until);
                }
                let busy = |p: &Arc<Process>| {
                    !p.is_over() && p.network().is_some_and(|network| network.is_busy())
                };
                loop {
                    std::thread::sleep(Duration::from_millis(100));
                    if Instant::now() > until || !last.iter().any(busy) {
                        return;
                    }
                }
            });
    }
}

/// Ends the processes nobody needs, as long as there are any.
fn sweep(sites: Weak<Sites>) {
    let _ = std::thread::Builder::new()
        .name("lumen-sites".to_owned())
        .stack_size(64 << 10)
        .spawn(move || {
            loop {
                std::thread::sleep(Duration::from_secs(1));
                let Some(sites) = sites.upgrade() else { return };
                for process in sites.all() {
                    process.check();
                    process.easel.look();
                }
                let mut processes = lock(&sites.processes);
                let mut old = Vec::new();
                processes.retain(|_, p| {
                    let stays = !p.is_over() && p.idle().is_none_or(|idle| idle < LINGER);
                    if !stays {
                        old.push(Arc::clone(p));
                    }
                    stays
                });
                let last = processes.is_empty();
                drop(processes);
                for process in old {
                    process.finish();
                    process.has_finished(Instant::now() + PATIENCE);
                }
                if last && lock(&sites.processes).is_empty() {
                    return;
                }
            }
        });
}

impl TabSpawner for Sites {
    fn clear_storage(&self, origins: Option<&HashSet<String>>) {
        let list = self.stores.as_ref().and_then(|s| s.workers.as_ref());
        if let Some(list) = list {
            keep::forget_workers(list, origins);
        }
        let origins: Option<Vec<String>> = origins.map(|o| o.iter().cloned().collect());
        for process in self.all() {
            process.tell(&ToSite::Clear(origins.clone()));
        }
        self.finish();
    }

    fn finish(&self) {
        let all = self.all();
        for process in &all {
            process.finish();
        }
        let until = Instant::now() + PATIENCE;
        for process in all {
            process.has_finished(until);
        }
    }

    fn worker_window(&self, request: u32, tab: Option<TabId>, url: &Url) {
        let wish = {
            let mut wishes = lock(&self.wishes);
            let at = wishes.iter().position(|(own, ..)| *own == request);
            at.map(|at| wishes.remove(at))
        };
        let Some((_, from, request)) = wish else {
            return;
        };
        let Some(process) = from.upgrade() else {
            return;
        };
        match tab.filter(|_| process.site.has(url)) {
            // (Its page's engine is told when there is one.)
            Some(tab) => lock(&self.expected).push((tab, from, request, url.clone())),
            None => {
                let (tab, url) = (None, url.clone());
                process.tell(&ToSite::WindowOpened { request, tab, url });
            }
        }
    }

    fn residents(&self) -> Vec<(u32, String)> {
        let list = |p: Arc<Process>| {
            let pages = p.shows().join(" ");
            (p.id(), format!("{:?}: {pages}", p.site))
        };
        self.all().into_iter().map(list).collect()
    }

    fn prefs_changed(&self) {
        let prefs = self.parts.prefs.get();
        for process in lock(&self.processes).values() {
            process.tell(&ToSite::Prefs(prefs));
        }
    }

    fn wake(
        &self,
        window: &SleepingWindow,
        tab: TabId,
        sink: Arc<dyn EventSink>,
    ) -> Sender<EngineCommand> {
        let slept = window.0.downcast_ref::<Slept>();
        let (Some(slept), Some(sites)) = (slept, self.own.upgrade()) else {
            return self.spawn(tab, sink);
        };
        let (commands, received) = channel();
        let route = Route::start(sites, tab, sink, received, State::default());
        // (Before the first command: the window has the way to it only now.)
        route.wake_up(slept);
        commands
    }

    fn spawn(&self, tab: TabId, sink: Arc<dyn EventSink>) -> Sender<EngineCommand> {
        let (commands, received) = channel();
        if let Some(sites) = self.own.upgrade() {
            Route::start(sites, tab, sink, received, State::default());
        }
        commands
    }
}

/// The engine that shows a tab's page.
#[derive(Clone, Default)]
enum Seat {
    /// None yet.
    #[default]
    Empty,
    Here(Sender<EngineCommand>),
    There(Arc<Process>, u64),
}

impl Seat {
    fn command(&self, command: EngineCommand) {
        match self {
            Seat::Empty => {}
            Seat::Here(engine) => {
                let _ = engine.send(command);
            }
            Seat::There(process, engine) => {
                process.command(*engine, command);
            }
        }
    }

    fn is(&self, process: &Arc<Process>, engine: u64) -> bool {
        matches!(self, Seat::There(p, e) if *e == engine && Arc::ptr_eq(p, process))
    }
}

/// A navigation on its way.
#[derive(Clone)]
struct Trip {
    url: Url,
    kind: LoadKind,
    post: Option<Arc<PostData>>,
    initiator: Initiator,
    entry: Option<SessionEntry>,
    /// The document, for the engine that shows it.
    document: Option<Document>,
    /// A load of this address has come to nothing: this one, or the one
    /// before it, which a page ends that loads itself again.
    failed: bool,
}

#[derive(Default)]
struct State {
    seat: Seat,
    /// Counts the engines of this process: events of earlier ones are
    /// nobody's.
    turn: u64,
    /// What every engine of the tab has to be told: the last of each kind.
    standing: Vec<EngineCommand>,
    /// For the next `Navigate`.
    entry: Option<SessionEntry>,
    storage: Option<SessionStorage>,
    sandbox: Sandbox,
    /// The latest navigation, and its number.
    trip: Option<Trip>,
    trips: u64,
    /// The tab says that it loads something: the next engine need not.
    announced: bool,
    /// The address of the page that is shown.
    address: Option<Url>,
    /// It has shown more than the empty document it opened with.
    used: bool,
    view: Option<Arc<View>>,
    numbers: Numbers,
    /// The frame of another process that has the keyboard.
    focus: Option<u32>,
    /// So often may the page pass the last thing the pointer did on to such
    /// a frame.
    passes: u8,
    /// The frame of another process whose script the user is asked about.
    slow: Option<u32>,
    /// The one whose video has a window of its own.
    pictured: Option<u32>,
    /// How far the page is scrolled.
    scroll: Point,
    /// Automation has asked a frame in it so often.
    asked: u32,
    /// What it has asked the page and got no answer to yet, …
    asks: VecDeque<String>,
    /// … and what the next page is asked, since the last one is gone.
    again: Vec<String>,
    /// The last address the user himself sent it to.
    typed: Option<Url>,
    /// For the first engine, before there was one.
    early: Vec<EngineCommand>,
    /// … and after the document that comes first.
    late: Vec<EngineCommand>,
    /// Its number among the windows of its group, if others know it.
    window: Option<u32>,
    /// The place it left there when it was discarded.
    slept: Option<SleepingWindow>,
    /// Its last engine has ended.
    gone: bool,
    /// What the developer tools have set for all documents of the tab.
    looked: Vec<Arc<str>>,
    /// Holds the route until the tab is over.
    keep: Option<Arc<Route>>,
    /// The page has not said yet where the last press went, …
    pressed: bool,
    /// … and these keys came after it.
    held: Vec<EngineCommand>,
    /// Its picture is still on the screen.
    before: Option<(Arc<Process>, u64)>,
    over: bool,
}

/// The numbers of the tab's frames go up ([`Frame::generation`]), whichever
/// engine they are of: each of those counts from the beginning.
#[derive(Default)]
struct Numbers {
    /// [`State::turn`] and the page of the last one.
    of: (u64, Option<u64>),
    /// What was there before its engine.
    base: u64,
    last: u64,
}

impl Numbers {
    fn number(&mut self, turn: u64, frame: &mut Frame) {
        let page = frame.display_list.remote.as_ref().map(|page| page.page());
        if self.of != (turn, page) {
            (self.of, self.base) = ((turn, page), self.last);
        }
        frame.generation += self.base;
        self.last = self.last.max(frame.generation);
    }
}

pub struct Route {
    sites: Arc<Sites>,
    tab: TabId,
    sink: Arc<dyn EventSink>,
    state: Mutex<State>,
    /// Something in it that somebody waits for.
    changed: Condvar,
    own: Weak<Route>,
}

/// A window that others know, on its way into another process.
pub(crate) struct Moving {
    pub id: u32,
    /// All of its group.
    pub windows: Vec<Window>,
    /// It has shown nothing yet but the empty document it opened with.
    pub initial: bool,
}

/// A discarded tab whose window others know: its place is kept in the process
/// that had its page.
struct Slept {
    process: Arc<Process>,
    token: u64,
}

impl Drop for Slept {
    fn drop(&mut self) {
        self.process.tell(&ToSite::Forsake(self.token));
        self.process.wake();
    }
}

/// Who asked for a document: a request of a process, if one did.
type Asker = Option<(Arc<Process>, u64)>;

impl Route {
    fn start(
        sites: Arc<Sites>,
        tab: TabId,
        sink: Arc<dyn EventSink>,
        commands: Receiver<EngineCommand>,
        state: State,
    ) -> Arc<Route> {
        let route = Arc::new_cyclic(|own| Route {
            sites,
            tab,
            sink,
            state: Mutex::new(state),
            changed: Condvar::new(),
            own: Weak::clone(own),
        });
        // (What its pages store for the session outlives their processes.)
        (lock(&route.state).storage).get_or_insert_with(SessionStorage::default);
        lock(&route.state).keep = Some(Arc::clone(&route));
        let own = Arc::clone(&route);
        let _ = std::thread::Builder::new()
            .name(format!("route-{}", tab.0))
            .stack_size(256 << 10)
            .spawn(move || {
                own.wait_for_last();
                let route = Arc::downgrade(&own);
                drop(own);
                while let Ok(command) = commands.recv() {
                    let Some(route) = route.upgrade() else { return };
                    if !route.command(command) {
                        route.release();
                        return;
                    }
                }
                if let Some(route) = route.upgrade() {
                    route.close();
                }
            });
        route
    }

    /// The tab was discarded a moment ago: its window's place is known only
    /// when that page has gone.
    fn wait_for_last(self: &Arc<Route>) {
        let last = lock(&self.sites.leaving).get(&self.tab).cloned();
        let Some(last) = last.filter(|last| !Arc::ptr_eq(last, self)) else {
            return;
        };
        let state = lock(&last.state);
        let wait = last
            .changed
            .wait_timeout_while(state, PATIENCE, |s| !s.gone);
        let slept = match wait {
            Ok((mut state, _)) => state.slept.take(),
            Err(_) => None,
        };
        if let Some(slept) = slept
            && let Some(slept) = slept.0.downcast_ref::<Slept>()
        {
            self.wake_up(slept);
        }
    }

    /// Its window goes on where it fell asleep.
    fn wake_up(self: &Arc<Route>, slept: &Slept) {
        let mut state = lock(&self.state);
        if !matches!(state.seat, Seat::Empty) {
            return;
        }
        let own = Arc::clone(self) as _;
        if let Some(engine) = slept.process.reopen(own, slept.token) {
            state.seat = Seat::There(Arc::clone(&slept.process), engine);
            if let Some(storage) = state.storage.clone() {
                let command = EngineCommand::SetSessionStorage(storage);
                state.seat.command(command);
            }
        }
    }

    /// A frame of another process does not answer, or does again.
    pub(crate) fn slow(&self, frame: u32, slow: bool) {
        lock(&self.state).slow = slow.then_some(frame);
        self.emit(EngineEvent::Unresponsive(slow));
    }

    /// The page, or a frame of another process in it, has a window for a
    /// video, or gives it back. Whoever had it before hears of it.
    pub(crate) fn pictures(&self, frame: Option<u32>, event: EngineEvent) {
        let shows = matches!(event, EngineEvent::PictureInPicture(Some(_)));
        let mut state = lock(&self.state);
        if !shows && state.pictured != frame {
            return;
        }
        let before = std::mem::replace(&mut state.pictured, frame.filter(|_| shows));
        let closed = EngineCommand::PictureInPicture(PictureInPictureNews::Closed { pause: false });
        if shows && before != frame {
            match before {
                None => state.seat.command(closed),
                Some(before) => {
                    drop(state);
                    if let Some(nest) = frames::nest(&self.sites, before) {
                        nest.command(closed);
                    }
                }
            }
        }
        self.emit(event);
    }

    /// A frame has answered what the page was asked.
    pub(crate) fn answered(&self) {
        lock(&self.state).asks.pop_front();
    }

    pub(crate) fn emit(&self, mut event: EngineEvent) {
        if let EngineEvent::FrameReady(frame) = &mut event {
            let state = &mut *lock(&self.state);
            state.numbers.number(state.turn, frame);
        }
        self.sink.send(self.tab, event);
    }

    /// What only the frame with the keyboard gets, or the one that asked.
    fn for_frame(&self, command: &EngineCommand) -> Option<Arc<Nest>> {
        match command {
            EngineCommand::Input(event) if frames::is_typed(event) => {
                let frame = lock(&self.state).focus?;
                frames::nest(&self.sites, frame)
            }
            EngineCommand::Paste(_)
            | EngineCommand::SelectPopupReply { .. }
            | EngineCommand::PickerReply { .. }
            | EngineCommand::Autofill(_) => {
                let frame = lock(&self.state).focus?;
                frames::nest(&self.sites, frame)
            }
            EngineCommand::FilesChosen(id, _) => frames::chooser(&self.sites, *id),
            _ => None,
        }
    }

    /// What an engine has to be told if the developer tools look at the tab.
    pub(crate) fn looked_at(&self) -> Vec<EngineCommand> {
        let state = lock(&self.state);
        let attach = EngineCommand::Inspect(InspectCommand::Attach);
        if !state.standing.contains(&attach) {
            return Vec::new();
        }
        let set = state.looked.iter().map(|json| {
            let json = Arc::clone(json);
            EngineCommand::Inspect(InspectCommand::Message { to: HERE, json })
        });
        std::iter::once(attach).chain(set).collect()
    }

    /// The developer tools have something for the documents of the tab, those
    /// of frames elsewhere as well. `true`: none of it is for the page's own
    /// engine.
    fn inspects(&self, command: &InspectCommand) -> bool {
        let all = match command {
            InspectCommand::Attach => command.clone(),
            InspectCommand::Detach => {
                lock(&self.state).looked.clear();
                command.clone()
            }
            InspectCommand::Message { to, json } => {
                if let Some(nest) = frames::nest_around(&self.sites, *to) {
                    nest.command(EngineCommand::Inspect(command.clone()));
                    return true;
                }
                // (The tools set these for the tab, asking its page.)
                const SET: [&str; 3] = [
                    "Network.enable",
                    "Network.setCacheDisabled",
                    "Network.emulateNetworkConditions",
                ];
                let quoted = |name: &&str| json.contains(&format!("\"{name}\""));
                let Some(set) = SET.iter().find(|name| quoted(name)) else {
                    return false;
                };
                let mut state = lock(&self.state);
                state
                    .looked
                    .retain(|old| !old.contains(&format!("\"{set}\"")));
                state.looked.push(Arc::clone(json));
                let json = Arc::clone(json);
                InspectCommand::Message { to: HERE, json }
            }
        };
        for nest in frames::nests_in(&self.sites, &self.own) {
            nest.command(EngineCommand::Inspect(all.clone()));
        }
        false
    }

    /// The window wants something. `false`: the tab is over.
    fn command(self: &Arc<Route>, command: EngineCommand) -> bool {
        if let EngineCommand::Inspect(inspect) = &command
            && self.inspects(inspect)
        {
            return true;
        }
        {
            let mut state = lock(&self.state);
            let ends = matches!(
                command,
                EngineCommand::Stop | EngineCommand::Shutdown | EngineCommand::Discard
            );
            let goes = matches!(&command, EngineCommand::Navigate { url, .. } if url.scheme() != "javascript");
            let empty = matches!(state.seat, Seat::Empty);
            if empty && state.trip.is_some() && !(ends || goes || stands(&command)) {
                state.late.push(command);
                return true;
            }
        }
        if let EngineCommand::Input(event) = &command
            && frames::is_typed(event)
        {
            let mut state = lock(&self.state);
            if state.pressed && state.focus.is_some() {
                state.held.push(command);
                if state.held.len() == 1 {
                    let own = Arc::downgrade(self);
                    drop(state);
                    after(HELD, move || {
                        if let Some(route) = own.upgrade() {
                            route.pressed();
                        }
                    });
                }
                return true;
            }
        }
        if let Some(nest) = self.for_frame(&command) {
            nest.command(command);
            return true;
        }
        if let EngineCommand::PictureInPicture(news) = &command {
            let frame = {
                let mut state = lock(&self.state);
                let over = matches!(
                    news,
                    PictureInPictureNews::Closed { .. } | PictureInPictureNews::Refused
                );
                match over {
                    true => state.pictured.take(),
                    false => state.pictured,
                }
            };
            if let Some(nest) = frame.and_then(|frame| frames::nest(&self.sites, frame)) {
                nest.command(command);
                return true;
            }
        }
        if command == EngineCommand::GiveUp {
            let frame = lock(&self.state).slow.take();
            if let Some(nest) = frame.and_then(|frame| self.inlays().nest(frame)) {
                nest.command(command);
                return true;
            }
        }
        match command {
            EngineCommand::Navigate {
                url,
                kind,
                post,
                initiator,
            } => self.navigate(url, kind, post, initiator),
            EngineCommand::SetSessionEntry(entry) => lock(&self.state).entry = Some(entry),
            EngineCommand::SetSessionStorage(storage) => {
                let mut state = lock(&self.state);
                state.storage = Some(storage.clone());
                state
                    .seat
                    .command(EngineCommand::SetSessionStorage(storage));
            }
            EngineCommand::Stop => {
                let mut state = lock(&self.state);
                state.trips += 1;
                let stopped = state.trip.take().filter(|_| state.announced);
                state.announced = false;
                state.seat.command(EngineCommand::Stop);
                drop(state);
                if let Some(trip) = stopped {
                    self.failed(trip.url);
                }
            }
            EngineCommand::Shutdown | EngineCommand::Discard => {
                let mut state = lock(&self.state);
                state.over = true;
                if matches!(state.seat, Seat::Empty) {
                    drop(state);
                    self.emit(EngineEvent::Exited);
                    return false;
                }
                if matches!(command, EngineCommand::Discard) {
                    let own = Arc::clone(self);
                    lock(&self.sites.leaving).insert(self.tab, own);
                }
                state.seat.command(command);
            }
            command => {
                let mut state = lock(&self.state);
                if matches!(
                    command,
                    EngineCommand::Input(_) | EngineCommand::FileDrag { .. }
                ) {
                    // (To the frame it is over, and the one it has left.
                    // The page may be some events behind.)
                    state.passes = state.passes.saturating_add(2).min(PASSES);
                }
                if let EngineCommand::Input(InputEvent::MouseDown { .. }) = &command {
                    state.pressed = state.focus.is_some();
                }
                if let EngineCommand::Eval { source } = &command {
                    // (Each of them may be in another process.)
                    let frames = source.split(' ').step_by(2);
                    let depth = frames.take_while(|word| *word == "@frame").count();
                    state.asked = state.asked.saturating_add(depth as u32);
                }
                if let EngineCommand::ScrollPosition(to) = &command {
                    state.scroll = *to;
                }
                if let EngineCommand::SetSandbox(sandbox) = &command {
                    state.sandbox = *sandbox;
                }
                if stands(&command) {
                    let kind = std::mem::discriminant(&command);
                    state.standing.retain(|c| std::mem::discriminant(c) != kind);
                    state.standing.push(command.clone());
                }
                if matches!(state.seat, Seat::Empty) {
                    if needs_page(&command) {
                        self.sit(&mut state, Seat::Empty, None);
                    } else if !stands(&command) {
                        state.early.push(command);
                        return true;
                    }
                }
                if let EngineCommand::Eval { source } = &command {
                    state.asks.push_back(source.clone());
                }
                state.seat.command(command);
            }
        }
        true
    }

    /// The window has let go of the tab. Its engine may still have something
    /// to say, and says when it has ended.
    fn close(&self) {
        let mut state = lock(&self.state);
        if !std::mem::replace(&mut state.over, true) {
            state.seat.command(EngineCommand::Shutdown);
        }
        if state.gone || matches!(state.seat, Seat::Empty) {
            drop(state);
            self.release();
        }
    }

    fn release(&self) {
        // (Not dropped with the lock: it may be the last.)
        let keep = lock(&self.state).keep.take();
        drop(keep);
    }

    fn leave(&self, state: &mut State) {
        for (process, engine) in state.before.take().into_iter().chain(match &state.seat {
            Seat::There(process, engine) => Some((Arc::clone(process), *engine)),
            _ => None,
        }) {
            process.tell(&ToSite::Forget { tab: engine });
        }
        if let Seat::There(process, engine) = &state.seat {
            process.leave(*engine);
        }
        if let Some(id) = state.window.take() {
            frames::window_gone(&self.sites, id);
        }
        state.seat = Seat::Empty;
    }

    /// A load that comes to nothing: the page stays.
    fn failed(&self, url: Url) {
        let error = Error::Cancelled;
        self.emit(EngineEvent::LoadFailed { url, error });
    }

    // --- navigation ----------------------------------------------------------

    fn navigate(
        self: &Arc<Route>,
        url: Url,
        kind: LoadKind,
        post: Option<Arc<PostData>>,
        initiator: Initiator,
    ) {
        let mut state = lock(&self.state);
        let entry = state.entry.take();
        state.typed = (initiator == Initiator::Browser).then(|| url.clone());
        // Whoever shows the page now is asked first: it may only have to
        // scroll, or its user may want to stay.
        let page = matches!(state.seat, Seat::There(..));
        let script = url.scheme() == "javascript";
        let trip = Trip {
            url: url.clone(),
            kind,
            post: post.clone(),
            initiator: initiator.clone(),
            entry: entry.clone(),
            document: None,
            failed: false,
        };
        let own_page = Site::of(&url).is_none() && !is_wrapped(&url);
        let foreign = is_blank(&url) && maker(&initiator).is_some();
        if page || script || (own_page && !foreign && !matches!(state.seat, Seat::Empty)) {
            if !script {
                state.trips += 1;
                state.trip = Some(trip);
            }
            if let Some(entry) = entry {
                state.seat.command(EngineCommand::SetSessionEntry(entry));
            }
            state.seat.command(EngineCommand::Navigate {
                url,
                kind,
                post,
                initiator,
            });
            return;
        }
        state.trips += 1;
        let number = state.trips;
        if own_page && !foreign {
            self.sit(&mut state, Seat::Empty, Some(trip));
            return;
        }
        let announced = std::mem::replace(&mut state.announced, true);
        let before = state.trip.replace(trip.clone());
        drop(state);
        if let Some(before) = before.filter(|_| announced) {
            self.failed(before.url);
        }
        self.emit(EngineEvent::LoadStarted { url });
        self.fetch(number, trip, None);
    }

    /// Ask the server for the document of `trip`.
    fn fetch(self: &Arc<Route>, number: u64, trip: Trip, asker: Asker) {
        let own = Arc::clone(self);
        let sandbox = lock(&self.state).sandbox;
        // (The process it will most likely need starts meanwhile.)
        if asker.is_none()
            && let Some(site) = Site::of(&inner(&trip.url))
        {
            let sites = Arc::clone(&self.sites);
            let _ = std::thread::Builder::new()
                .stack_size(128 << 10)
                .spawn(move || sites.process(&site).map(drop));
        }
        let started = std::thread::Builder::new()
            .name("lumen-document".to_owned())
            .stack_size(1 << 20)
            .spawn(move || {
                let parts = &own.sites.parts;
                let request = DocumentRequest::new(
                    &inner(&trip.url),
                    trip.kind,
                    trip.post.as_deref(),
                    &trip.initiator,
                    sandbox,
                    parts.prefs.get(),
                );
                let asked = Request::get(request.request.url.clone(), Destination::Document);
                let checks = Request {
                    checks: request.request.checks.clone(),
                    ..Request::get(trip.url.clone(), Destination::Document)
                };
                let arrived = match is_blank(&trip.url) {
                    true => Arrived::Document(Ok(blank(&trip.url)), Origin::new_opaque()),
                    false => request.run(&own.sites.door(), sandbox),
                };
                let timing = parts.fetcher.timing(&asked);
                let refused = violations(&checks);
                own.arrived((number, trip), arrived, (timing, refused), asker);
            });
        if let Err(e) = started {
            eprintln!("lumen: no thread for a document: {e}");
        }
    }

    fn arrived(
        self: &Arc<Route>,
        (number, mut trip): (u64, Trip),
        arrived: Arrived,
        (timing, refused): (Option<FetchTiming>, Violations),
        asker: Asker,
    ) {
        let answer = |response| {
            if let Some((process, id)) = &asker
                && let Some(network) = process.network()
            {
                network.answer(*id, response, None);
            }
        };
        let mut state = lock(&self.state);
        if state.trips != number || state.over {
            drop(state);
            answer(Err(Error::Cancelled));
            return;
        }
        // Nothing to show: an engine that asked ends its load itself.
        let nothing = |mut state: MutexGuard<'_, State>| {
            state.trip = None;
            state.announced = false;
            drop(state);
            if asker.is_some() {
                answer(Ok(no_content(&trip.url)));
            } else {
                self.failed(trip.url.clone());
            }
        };
        match arrived {
            Arrived::Nothing => nothing(state),
            Arrived::Download(file) => {
                let own = match &trip.initiator {
                    Initiator::Origin(source) => source.sandbox,
                    _ => Sandbox::NONE,
                };
                let refused = (own | state.sandbox).contains(Sandbox::DOWNLOADS);
                nothing(state);
                self.emit(match refused {
                    true => EngineEvent::Console(ConsoleMessage {
                        level: ConsoleLevel::Error,
                        text: DOWNLOAD_SANDBOXED.to_owned(),
                        source: None,
                    }),
                    false => EngineEvent::Download(*file),
                });
            }
            // (The page that asks looks whether its user has just acted.)
            Arrived::External(url) if asker.is_some() => {
                state.typed = (trip.initiator == Initiator::Browser).then(|| url.clone());
                state.trip = None;
                state.announced = false;
                drop(state);
                answer(Err(Error::External(url.to_string())));
            }
            Arrived::External(url) => {
                nothing(state);
                let initiator = trip.initiator.clone();
                self.emit(EngineEvent::External { url, initiator });
            }
            Arrived::Document(response, _) => {
                let site = response.as_ref().ok().and_then(|r| match is_blank(&r.url) {
                    true => maker(&trip.initiator),
                    false => Site::of(&r.url),
                });
                // (The page that asks and the one that comes are of one site.)
                if let (Some((process, id)), Some(site)) = (&asker, &site)
                    && process.site == *site
                    && state.seat.is_process(process)
                {
                    state.trip = None;
                    drop(state);
                    if let Some(network) = process.network() {
                        network.answer_with(*id, response, timing, refused);
                    }
                    return;
                }
                if let Ok(response) = &response {
                    trip.url = shown(&trip.url, &response.url);
                }
                trip.post = None;
                trip.document = Some(Document { response, timing });
                let seat = site.map(|site| (self.sites.process(&site), site));
                let there = match seat {
                    Some((Ok(process), _)) => {
                        let window = self.move_window(&mut state, Some(&process));
                        process
                            .open(Arc::clone(self) as _, window)
                            .map(|engine| Seat::There(process, engine))
                    }
                    Some((Err(e), site)) => {
                        eprintln!("lumen: no process for {site:?}: {e}");
                        let why = format!("Lumen cannot start a process for this site ({e}).");
                        trip.document = Some(Document {
                            response: Err(Error::Other(why)),
                            timing: None,
                        });
                        None
                    }
                    None => None,
                };
                if there.is_none() {
                    self.move_window(&mut state, None);
                }
                self.sit(&mut state, there.unwrap_or_default(), Some(trip.clone()));
                drop(state);
                answer(Err(Error::Cancelled));
            }
        }
    }

    /// The page goes to `to` (`None`: to an engine of this process): if other
    /// windows know this one, the way it is known there.
    fn move_window(&self, state: &mut State, to: Option<&Arc<Process>>) -> Option<Moving> {
        let from = match &state.seat {
            Seat::There(process, engine) => Some((process, *engine)),
            _ => None,
        };
        let (id, windows) = frames::move_window(&self.sites, state.window, from, to)?;
        state.window = Some(id);
        Some(Moving {
            id,
            windows,
            initial: !state.used,
        })
    }

    /// The tab goes on in `seat` (`Empty`: an engine of this process), with
    /// `trip` if that is where it goes.
    fn sit(self: &Arc<Route>, state: &mut State, seat: Seat, trip: Option<Trip>) {
        let seat = match seat {
            Seat::Empty => {
                state.turn += 1;
                let sink = Arc::new(Here {
                    route: Arc::downgrade(self),
                    turn: state.turn,
                });
                Seat::Here(self.sites.parts.local.spawn(self.tab, sink))
            }
            seat => seat,
        };
        let last = std::mem::replace(&mut state.seat, seat);
        last.command(EngineCommand::Shutdown);
        if let Seat::There(process, engine) = last {
            // (One that was never painted over is not on the screen.)
            if let Some((process, engine)) = state.before.replace((process, engine)) {
                process.tell(&ToSite::Forget { tab: engine });
            }
        }
        let asks = std::mem::take(&mut state.asks);
        state.again.extend(asks);
        state.view = None;
        state.focus = None;
        state.scroll = Point::ZERO;
        for command in &state.standing {
            state.seat.command(command.clone());
        }
        if let Some(storage) = &state.storage {
            let storage = storage.clone();
            state
                .seat
                .command(EngineCommand::SetSessionStorage(storage));
        }
        for command in std::mem::take(&mut state.early) {
            state.seat.command(command);
        }
        self.wished(state);
        let Some(mut trip) = trip else { return };
        if let Some(entry) = trip.entry.take() {
            state.seat.command(EngineCommand::SetSessionEntry(entry));
        }
        if matches!(state.seat, Seat::Here(_))
            && let Some(document) = trip.document.take()
        {
            let url = without_fragment(&inner(&trip.url));
            lock(&self.sites.parts.parked.documents).insert(url, document);
        }
        state.seat.command(EngineCommand::Navigate {
            url: trip.url.clone(),
            kind: trip.kind,
            post: trip.post.clone(),
            initiator: match (&state.seat, Site::of(&trip.url)) {
                (Seat::There(..), Some(site)) => {
                    guard::introduced(&trip.initiator, &trip.url, &site)
                }
                _ => trip.initiator.clone(),
            },
        });
        for command in std::mem::take(&mut state.late) {
            state.seat.command(command);
        }
        state.trip = Some(trip);
    }

    /// Its page has an engine: a worker may wait for that.
    fn wished(&self, state: &State) {
        let mut expected = lock(&self.sites.expected);
        let Some(at) = expected.iter().position(|(tab, ..)| *tab == self.tab) else {
            return;
        };
        let engine = match &state.seat {
            Seat::Empty => return,
            Seat::Here(_) => None,
            Seat::There(process, engine) => Some((process, *engine)),
        };
        let (_, from, request, url) = expected.swap_remove(at);
        if let Some(from) = from.upgrade() {
            let engine = engine.filter(|(process, _)| Arc::ptr_eq(process, &from));
            let tab = engine.map(|(_, engine)| engine);
            from.tell(&ToSite::WindowOpened { request, tab, url });
        }
    }

    pub(crate) fn tab(&self) -> TabId {
        self.tab
    }

    /// An engine of this tab says something.
    fn event(&self, event: EngineEvent) {
        let mut state = lock(&self.state);
        match &event {
            // (The window knows since the request went out.)
            EngineEvent::LoadStarted { .. } if std::mem::take(&mut state.announced) => return,
            EngineEvent::NavigationCommitted { url } => {
                state.address = Some(without_fragment(url));
                self.wished(&state);
                state.used |= !is_blank(url);
                // (One in another process got its document from here: the trip
                // ended then, and this may be the next one.)
                if matches!(state.seat, Seat::Here(_)) {
                    state.trip = None;
                }
                for source in std::mem::take(&mut state.again) {
                    state.asks.push_back(source.clone());
                    state.seat.command(EngineCommand::Eval { source });
                }
            }
            // (A page that sends its tab elsewhere while it still loads ends
            // that load first.)
            EngineEvent::LoadFailed { url, .. } => {
                if let Some(trip) = &mut state.trip {
                    trip.failed |= trip.url == *url;
                }
            }
            EngineEvent::Stayed => state.trip = None,
            EngineEvent::EvalResult(_) => drop(state.asks.pop_front()),
            EngineEvent::Exited => {
                self.leave(&mut state);
                let mut leaving = lock(&self.sites.leaving);
                if (leaving.get(&self.tab)).is_some_and(|r| std::ptr::eq(Arc::as_ptr(r), self)) {
                    leaving.remove(&self.tab);
                }
                drop(leaving);
                state.gone = true;
                self.changed.notify_all();
                if state.over {
                    let keep = state.keep.take();
                    drop(state);
                    self.emit(event);
                    return drop(keep);
                }
            }
            _ => {}
        }
        drop(state);
        self.emit(event);
    }
}

impl Seat {
    fn is_process(&self, process: &Arc<Process>) -> bool {
        matches!(self, Seat::There(p, _) if Arc::ptr_eq(p, process))
    }
}

/// `view-source:` shows a document of its address.
fn inner(url: &Url) -> Url {
    let inner = url.as_str().strip_prefix("view-source:");
    let inner = inner.and_then(|inner| Url::parse(inner).ok());
    inner.unwrap_or_else(|| url.clone())
}

fn is_blank(url: &Url) -> bool {
    url.scheme() == "about" && url.path() == "blank"
}

/// The site of the document that has a tab go somewhere.
fn maker(initiator: &Initiator) -> Option<Site> {
    let Initiator::Origin(source) = initiator else {
        return None;
    };
    Site::of(&Url::parse(&source.origin.ascii_serialization()).ok()?)
}

fn blank(url: &Url) -> Response {
    Response {
        status: 200,
        headers: vec![("Content-Type".to_owned(), "text/html".to_owned())],
        ..no_content(url)
    }
}

fn is_wrapped(url: &Url) -> bool {
    url.scheme() == "view-source"
}

/// The address of the document that came for `asked` from `last`.
fn shown(asked: &Url, last: &Url) -> Url {
    let mut url = last.clone();
    if url.fragment().is_none() {
        url.set_fragment(inner(asked).fragment());
    }
    if is_wrapped(asked) {
        return Url::parse(&format!("view-source:{url}")).unwrap_or(url);
    }
    url
}

fn no_content(url: &Url) -> Response {
    Response {
        url: url.clone(),
        status: 204,
        headers: Vec::new(),
        body: Vec::new(),
        tainting: Tainting::Basic,
    }
}

/// Every engine of a tab has to know the last of these.
pub(crate) fn stands(command: &EngineCommand) -> bool {
    matches!(
        command,
        EngineCommand::Resize { .. }
            | EngineCommand::SetVisible(_)
            | EngineCommand::SetFocus(_)
            | EngineCommand::SetColorScheme(_)
            | EngineCommand::SetWindowPlace(_)
            | EngineCommand::Mute(_)
            | EngineCommand::SetSandbox(_)
            | EngineCommand::Accessibility(_)
            | EngineCommand::Inspect(InspectCommand::Attach | InspectCommand::Detach)
            | EngineCommand::Tools(ToolsMessage::Grant)
    )
}

/// Answered by a page only: a tab that has none yet gets the empty one.
fn needs_page(command: &EngineCommand) -> bool {
    matches!(
        command,
        EngineCommand::AskClose
            | EngineCommand::Eval { .. }
            | EngineCommand::ReportMemory
            | EngineCommand::Print(_)
            | EngineCommand::Find { .. }
            | EngineCommand::Glance
            | EngineCommand::Input(_)
    )
}

/// The events of an engine of this process.
struct Here {
    route: Weak<Route>,
    turn: u64,
}

impl EventSink for Here {
    fn send(&self, _: TabId, event: EngineEvent) {
        let Some(route) = self.route.upgrade() else {
            return;
        };
        let state = lock(&route.state);
        if state.turn != self.turn || !matches!(state.seat, Seat::Here(_)) {
            return;
        }
        let first = matches!(event, EngineEvent::FrameReady(_));
        drop(state);
        if first {
            route.painted_over();
        }
        route.event(event);
    }
}

impl Route {
    /// The frames of other processes in its page.
    fn inlays(&self) -> Arc<Inlays> {
        Arc::new(Inlays {
            sites: Arc::downgrade(&self.sites),
            route: Weak::clone(&self.own),
        })
    }

    /// The new page has a picture: the one before it goes.
    fn painted_over(&self) {
        if let Some((process, engine)) = lock(&self.state).before.take() {
            process.tell(&ToSite::Forget { tab: engine });
        }
    }

    fn has(&self, process: &Arc<Process>, engine: u64) -> bool {
        lock(&self.state).seat.is(process, engine)
    }
}

impl Tenant for Route {
    fn event(&self, from: &Arc<Process>, engine: u64, event: EngineEvent) {
        if let EngineEvent::PermissionPrompt(prompt) = &event
            && !from.asks(prompt, Some(&prompt.origin))
        {
            return;
        }
        if self.has(from, engine) {
            return match event {
                EngineEvent::PictureInPicture(_) => self.pictures(None, event),
                event => Route::event(self, event),
            };
        }
        // Of one that leaves: its last words, and that it is gone.
        match event {
            EngineEvent::Console(_) => self.emit(event),
            EngineEvent::Exited => from.leave(engine),
            _ => {}
        }
    }

    fn look(&self, from: &Arc<Process>, engine: u64, look: Look) {
        let mut state = lock(&self.state);
        if !state.seat.is(from, engine) {
            return;
        }
        let easel = Arc::clone(&from.easel);
        let view = state.view.get_or_insert_with(|| {
            // (What a page did not paint in time is asked for again.)
            let route = Weak::clone(&self.own);
            let again = move || {
                if let Some(route) = route.upgrade() {
                    route.again();
                }
            };
            let frames = self.inlays();
            View::new(TabId(engine), easel, Box::new(again), frames)
        });
        let frame = view.changed(look);
        drop(state);
        self.painted_over();
        self.emit(EngineEvent::FrameReady(frame));
    }

    fn wants(&self, from: &Arc<Process>, engine: u64, url: &Url, id: u64) -> bool {
        let mut state = lock(&self.state);
        if !state.seat.is(from, engine) {
            return false;
        }
        let number = state.trips;
        let Some(trip) = &mut state.trip else {
            return false;
        };
        if without_fragment(&inner(&trip.url)) != *url {
            return false;
        }
        if let Some(document) = trip.document.take() {
            state.trip = None;
            drop(state);
            if let Some(network) = from.network() {
                network.answer(id, document.response, document.timing);
            }
            return true;
        }
        let trip = trip.clone();
        drop(state);
        if let Some(route) = self.own.upgrade() {
            route.fetch(number, trip, Some((Arc::clone(from), id)));
        }
        true
    }

    fn opened(&self, from: &Arc<Process>, opened: Opened) {
        let tab = TabId::fresh();
        let (commands, received) = channel();
        let (window, sink) = OpenedWindow::new(tab, commands);
        let state = {
            let own = lock(&self.state);
            State {
                seat: Seat::There(Arc::clone(from), opened.tab),
                sandbox: opened.sandbox,
                storage: own.storage.as_ref().map(SessionStorage::copy),
                ..State::default()
            }
        };
        let route = Route::start(Arc::clone(&self.sites), tab, sink, received, state);
        let storage = route.storage();
        from.adopt(opened.tab, route);
        self.emit(EngineEvent::CopiedSession(storage.unwrap_or_default()));
        self.emit(EngineEvent::OpenPopup {
            window,
            shape: opened.shape,
            url: opened.url,
            post: opened.post,
            initiator: opened.initiator,
            sandbox: opened.sandbox,
        });
    }

    fn prints(&self, from: &Arc<Process>, engine: u64, page: u64, job: Printed) {
        let list = from.printed(page, &job, self.inlays());
        let event = EngineEvent::PrintJob(Box::new(job.job(list)));
        Tenant::event(self, from, engine, event);
    }

    fn was_sent_to(&self, url: &Url) -> bool {
        lock(&self.state).typed.as_ref() == Some(url)
    }

    fn asleep(&self, from: &Arc<Process>, engine: u64, token: u64) {
        from.sleep();
        let process = Arc::clone(from);
        let slept = SleepingWindow(Arc::new(Slept { process, token }));
        lock(&self.state).slept = Some(slept.clone());
        Tenant::event(self, from, engine, EngineEvent::Asleep(slept));
    }

    fn lost(&self, from: &Arc<Process>, engine: u64, loss: Loss) {
        let Some(route) = self.own.upgrade() else {
            return;
        };
        let mut state = lock(&self.state);
        if !state.seat.is(from, engine) {
            return;
        }
        for _ in std::mem::take(&mut state.asks) {
            let why = "the page's process has ended".to_owned();
            self.emit(EngineEvent::EvalResult(Err(why)));
        }
        if state.over {
            state.seat = Seat::Empty;
            drop(state);
            self.emit(EngineEvent::Exited);
            return;
        }
        // Who is not to blame comes back by itself: now if in sight, else when
        // the user does. (If that was wrong, the next time is in sight.)
        let hidden = state.standing.contains(&EngineCommand::SetVisible(false));
        if loss == Loss::Beside || loss == Loss::Crash && hidden {
            state.seat = Seat::Empty;
            state.trips += 1;
            state.trip = None;
            drop(state);
            self.emit(EngineEvent::PageLost);
            return;
        }
        // An error page in its place, whose button loads it again.
        let trip = state.trip.take().filter(|t| !t.failed);
        let url = trip.map(|t| t.url).or(state.address.clone());
        let url = url.unwrap_or_else(|| Url::parse("about:blank").expect("valid URL"));
        state.trips += 1;
        let why = match loss {
            Loss::Own => "This page did not answer any more and was ended. Reload it to go on.",
            _ => "This page's process has ended. Reload the page to go on.",
        };
        let why = why.to_owned();
        let trip = Trip {
            url,
            kind: LoadKind::Reload,
            post: None,
            initiator: Initiator::Browser,
            entry: None,
            document: Some(Document {
                response: Err(Error::Other(why)),
                timing: None,
            }),
            failed: false,
        };
        route.sit(&mut state, Seat::Empty, Some(trip));
    }

    fn address(&self) -> Option<Url> {
        lock(&self.state).address.clone()
    }

    fn speaks_as(&self, _: PermissionName) -> Option<String> {
        lumen_common::permissions::origin_key(lock(&self.state).address.as_ref()?)
    }

    fn route(&self) -> Option<Arc<Route>> {
        self.own.upgrade()
    }
}

/// For the frames of other processes in its page.
impl Route {
    /// Its page stored something for the session.
    pub(crate) fn stored(&self, key: &str, steps: Vec<Step>) {
        let storage = lock(&self.state).storage.clone();
        storage.unwrap_or_default().follow(key, steps);
    }

    pub(crate) fn storage(&self) -> Option<SessionStorage> {
        lock(&self.state).storage.clone()
    }

    /// As much of the page's address as another site may know.
    pub(crate) fn site_address(&self) -> Url {
        let address = lock(&self.state).address.clone();
        let origin = address.map(|url| url.origin().ascii_serialization());
        (origin.and_then(|origin| Url::parse(&origin).ok()))
            .unwrap_or_else(|| Url::parse("about:blank").expect("valid URL"))
    }

    /// Whether automation waits for an answer of a frame.
    pub(crate) fn is_asked(&self) -> bool {
        let asked = &mut lock(&self.state).asked;
        let was = *asked > 0;
        *asked = asked.saturating_sub(1);
        was
    }

    pub(crate) fn pointer_passes(&self) -> bool {
        let passes = &mut lock(&self.state).passes;
        let may = *passes > 0;
        *passes = passes.saturating_sub(1);
        may
    }

    pub(crate) fn scrolled(&self) -> Point {
        lock(&self.state).scroll
    }

    pub(crate) fn focus(&self, frame: u32) {
        lock(&self.state).focus = Some(frame);
    }

    pub(crate) fn unfocus(&self, frame: u32) {
        {
            let focus = &mut lock(&self.state).focus;
            if *focus != Some(frame) {
                return;
            }
            *focus = None;
        }
        self.pressed();
    }

    /// The last press has arrived: the keys after it follow.
    pub(crate) fn pressed(&self) {
        let (held, focus, seat) = {
            let mut state = lock(&self.state);
            state.pressed = false;
            let held = std::mem::take(&mut state.held);
            (held, state.focus, state.seat.clone())
        };
        let nest = focus.and_then(|frame| frames::nest(&self.sites, frame));
        for key in held {
            match &nest {
                Some(nest) => nest.command(key),
                None => seat.command(key),
            }
        }
    }

    pub(crate) fn has_focus(&self, frame: u32) -> bool {
        lock(&self.state).focus == Some(frame)
    }

    /// `parts` of the frame looks different; `false`: this page did not show
    /// it yet.
    pub(crate) fn repaint(&self, frame: u32, parts: Option<&[Rect]>) -> bool {
        let view = lock(&self.state).view.clone();
        let changed = view.and_then(|view| view.frame_changed(frame, parts));
        let shown = changed.is_some();
        if let Some(frame) = changed {
            self.emit(EngineEvent::FrameReady(frame));
        }
        shown
    }
}

impl Route {
    /// The window paints the page once more, a moment later.
    fn again(self: &Arc<Route>) {
        let own = Arc::downgrade(self);
        later(move || {
            let Some(route) = own.upgrade() else { return };
            let frame = lock(&route.state).view.as_ref().map(|view| view.again());
            if let Some(frame) = frame {
                route.emit(EngineEvent::FrameReady(frame));
            }
        });
    }
}
