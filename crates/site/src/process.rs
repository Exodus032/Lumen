//! A site's process, as the browser sees it.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::{Duration, Instant};

use lumen_common::capture_use;
use lumen_common::disk::Stores;
use lumen_common::display::{DisplayList, FrameBufferMut, Hole};
use lumen_common::display_capture::{self, Answer};
use lumen_common::forms::{LENT, SelectedFile};
use lumen_common::media::VideoSurfaceRef;
use lumen_common::msg::{
    EngineCommand, EngineEvent, InputEvent, PictureInPicture, PrintJob, TabId,
};
use lumen_common::net::{Destination, Fetcher, Initiator, Request, Response, Tainting};
use lumen_common::permissions::{
    NotificationAction, NotificationEventKind, PermissionName, PermissionPrompt,
};
use lumen_common::rtc;
use lumen_common::shown::Damage;
use lumen_common::style::Color;
use lumen_common::tracks::TrackKind;
use lumen_common::{Rect, Url};
use lumen_page::abroad::{ELSEWHERE, FrameStart};
use lumen_sandbox::Role;
use lumen_sandbox::broker::Lending;
use lumen_sandbox::partner::{Inbox, Outbox, Partner};

use crate::engine::PRINTED;
use crate::fetch::{Ask, Asked, Network, Tell, violations};
use crate::film::{Film, Reel};
use crate::frames::{self, Nest};
use crate::guard::{self, Site};
use crate::keep::{Got, Keeper, Want};
use crate::live::{Hold, Shelf};
use crate::message::{FromSite, Opened, Paged, Printed, Settings, ToSite};
use crate::paint::{Easel, Inlay, InlayParams, Look, Memory, News, Pixels, Studio, View};
use crate::pulse::{Need, Pulse};
use crate::sites::{Document, Moving, Route, Sites, without_fragment};
use crate::wire::{Origins, decode, encode};
use crate::workers::{Served, Wish};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What an engine's process ended of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Loss {
    /// Nobody knows which of its engines it was.
    Crash,
    /// The engine did not answer any more.
    Own,
    /// Another one did not.
    Beside,
}

/// Who gets what comes from the engine of a tab.
pub trait Tenant: Send + Sync {
    /// Never waits: other tabs of the process are behind this one.
    fn event(&self, from: &Arc<Process>, engine: u64, event: EngineEvent);
    fn look(&self, from: &Arc<Process>, engine: u64, look: crate::paint::Look);
    /// The engine wants the document at `url`: the answer goes to the request
    /// `id` of the process.
    fn wants(&self, from: &Arc<Process>, engine: u64, url: &Url, id: u64) -> bool;
    /// It opened a window with the engine [`Opened::tab`].
    fn opened(&self, from: &Arc<Process>, opened: Opened);
    /// The user sent it to this address himself.
    fn was_sent_to(&self, _: &Url) -> bool {
        false
    }
    /// Its tab was discarded, and other windows know it.
    fn asleep(&self, _: &Arc<Process>, _: u64, _: u64) {}
    /// The document `page` there is to be printed.
    fn prints(&self, _: &Arc<Process>, _: u64, _: u64, _: Printed) {}
    /// The process is no more.
    fn lost(&self, from: &Arc<Process>, engine: u64, loss: Loss);
    /// The address of the page the engine is part of.
    fn address(&self) -> Option<Url>;
    /// … and of the document it shows.
    fn shows(&self) -> Option<Url> {
        self.address()
    }
    /// In whose name its documents use the permission, if they have it.
    fn speaks_as(&self, _: PermissionName) -> Option<String> {
        None
    }
    /// The tab it is.
    fn route(&self) -> Option<Arc<Route>> {
        None
    }
    /// The frame that has sent itself to `url`, if it is one that runs apart
    /// from the page around it.
    fn frame(&self, _: &Arc<Process>, _: &Url) -> Option<Arc<Nest>> {
        None
    }
}

pub struct Process {
    pub site: Site,
    /// Its windows and frames have numbers that begin with this one.
    pub number: u32,
    sites: Weak<Sites>,
    partner: Partner,
    outbox: Outbox,
    origins: Arc<Origins>,
    pub easel: Arc<Easel>,
    network: OnceLock<Network>,
    /// Its cameras, microphones and shared displays.
    shelf: Arc<Shelf>,
    uses: Mutex<Uses>,
    /// Its conversations with helpers, by number.
    loans: Mutex<HashMap<u64, Lending>>,
    /// The videos of its tabs in windows of their own.
    films: Mutex<HashMap<u64, Weak<Film>>>,
    keeper: OnceLock<Keeper>,
    /// Files its pages were given, by the number in their name.
    lent: Mutex<Vec<PathBuf>>,
    /// PDF files on their way.
    files: Mutex<HashMap<u64, Sender<Paged>>>,
    /// Who waits for the answers of its service workers.
    serving: Mutex<HashMap<u64, Sender<Served>>>,
    /// When the user last used a notification of its site: a worker may open
    /// or show a window then.
    clicked: Mutex<Option<Instant>>,
    /// The notifications of its workers on the screen: only it knows what
    /// they are for.
    notes: Mutex<HashSet<u64>>,
    /// Discarded windows whose place is there.
    asleep: AtomicU32,
    /// It has stored everything ([`ToSite::Finish`]).
    finished: (Mutex<bool>, Condvar),
    tenants: Mutex<Tenants>,
}

/// Who uses the open cameras and microphones.
#[derive(Default)]
struct Uses {
    /// What the process says of its engines: a camera, a microphone.
    said: HashMap<u64, (bool, bool)>,
    /// The marks on the tabs.
    marks: Vec<capture_use::Guard>,
    /// The tabs that are connected to other browsers.
    connected: HashMap<u64, rtc::InUse>,
}

struct Tenants {
    of: HashMap<u64, Arc<dyn Tenant>>,
    /// Of the engines somebody waits for.
    pulses: HashMap<u64, Pulse>,
    /// The engine the process was ended for.
    stuck: Option<u64>,
    /// The addresses of the pages that the last frames were in: what they
    /// sent as they went comes after them.
    gone: VecDeque<Url>,
    /// Since when there is none.
    empty: Option<Instant>,
    next: u64,
    over: bool,
}

/// So long after the user has used a notification may a worker show a window.
const CLICKED: Duration = Duration::from_secs(10);

/// The numbers a process gives to the engines of windows its pages open begin
/// at 1, the browser's here.
const OURS: u64 = 1 << 32;

/// A printed document there; it goes with the last that has its list.
struct Sheets {
    process: Arc<Process>,
    page: u64,
}

impl Drop for Sheets {
    fn drop(&mut self) {
        self.process.tell(&ToSite::Forget { tab: self.page });
    }
}

struct Bench(Weak<Process>);

impl Studio for Bench {
    fn memory(&self, len: usize) -> Option<(Box<dyn Pixels>, Memory)> {
        let (shared, there) = self.0.upgrade()?.partner.memory(len).ok()?;
        Some((Box::new(shared), Memory { there, len }))
    }

    fn order(&self, paint: crate::paint::Paint) -> bool {
        self.0
            .upgrade()
            .is_some_and(|p| p.tell(&ToSite::Paint(paint)))
    }
}

impl Process {
    /// Start one for `site`.
    pub fn start(
        (program, memory): (&Path, usize),
        site: Site,
        settings: Settings,
        fetcher: Arc<dyn Fetcher>,
        stores: Option<Stores>,
        sites: Weak<Sites>,
    ) -> std::io::Result<Arc<Process>> {
        let (partner, outbox, inbox) = Partner::start(program, memory)?;
        let process = Arc::new_cyclic(|own: &Weak<Process>| Process {
            site: site.clone(),
            number: settings.first >> frames::NUMBERS,
            sites,
            partner,
            outbox,
            origins: Arc::new(Origins::new(true)),
            easel: Easel::new(Box::new(Bench(own.clone()))),
            network: OnceLock::new(),
            shelf: {
                let (to, changed) = (own.clone(), own.clone());
                Shelf::new(
                    Arc::new(move |live| {
                        (to.upgrade()).is_some_and(|p| p.tell(&ToSite::Live(live)))
                    }),
                    Box::new(move || {
                        if let Some(process) = changed.upgrade() {
                            process.mark();
                        }
                    }),
                )
            },
            uses: Mutex::default(),
            loans: Mutex::default(),
            films: Mutex::default(),
            keeper: OnceLock::new(),
            lent: Mutex::default(),
            files: Mutex::default(),
            serving: Mutex::default(),
            clicked: Mutex::default(),
            notes: Mutex::default(),
            asleep: AtomicU32::new(0),
            finished: Default::default(),
            tenants: Mutex::new(Tenants {
                of: HashMap::new(),
                pulses: HashMap::new(),
                stuck: None,
                gone: VecDeque::new(),
                empty: Some(Instant::now()),
                next: OURS,
                over: false,
            }),
        });
        let own = Arc::downgrade(&process);
        let tops = Arc::new(move |url: &Url| {
            own.upgrade().is_some_and(|p| {
                let tenants: Vec<_> = {
                    let tenants = lock(&p.tenants);
                    if tenants.gone.contains(url) {
                        return true;
                    }
                    tenants.of.values().cloned().collect()
                };
                tenants.iter().any(|t| t.address().as_ref() == Some(url)) || p.site.has(url)
            })
        });
        let own = Arc::downgrade(&process);
        let send = Arc::new(move |tell| own.upgrade().is_some_and(|p| p.tell(&ToSite::Net(tell))));
        let _ = (process.network).set(Network::new(site, tops, fetcher, send));
        let own = Arc::downgrade(&process);
        let speakers = Arc::new(move |name| {
            let Some(process) = own.upgrade() else {
                return Vec::new();
            };
            let all = process.all();
            all.iter().filter_map(|(_, t)| t.speaks_as(name)).collect()
        });
        let own = Arc::downgrade(&process);
        let answer = Arc::new(move |id, got| {
            if let Some(process) = own.upgrade() {
                process.tell(&ToSite::Net(Tell::Got { id, got }));
            }
        });
        let keeper = Keeper::new(
            process.site.clone(),
            stores,
            speakers,
            answer,
            Arc::clone(&process.shelf),
        );
        let _ = process.keeper.set(keeper);
        process.tell(&ToSite::Start(settings));
        let own = Arc::downgrade(&process);
        std::thread::Builder::new()
            .name("lumen-site-in".to_owned())
            .stack_size(512 << 10)
            .spawn(move || listen(&own, inbox))?;
        Ok(process)
    }

    pub fn tell(&self, message: &ToSite) -> bool {
        self.trace("->", message);
        self.outbox.send(encode(message, &self.origins))
    }

    /// With `LUMEN_SITE_TRACE`, debug builds say what the processes say.
    fn trace(&self, way: &str, message: &dyn std::fmt::Debug) {
        static ON: OnceLock<bool> = OnceLock::new();
        let on = || std::env::var_os("LUMEN_SITE_TRACE").is_some();
        if cfg!(debug_assertions) && *ON.get_or_init(on) {
            let text = format!("{message:?}");
            if !text.starts_with("Paint") {
                let text: String = text.chars().take(400).collect();
                eprintln!("{} {way} {:?} {text}", self.partner.id(), self.site);
            }
        }
    }

    pub fn id(&self) -> u32 {
        self.partner.id()
    }

    pub fn is_over(&self) -> bool {
        self.outbox.is_closed() || lock(&self.tenants).over || self.partner.ended()
    }

    /// End it now: it hangs, or broke the rules.
    pub fn end(&self) {
        self.partner.end();
    }

    /// A new engine there, for `tenant`; `None`: the process is over.
    /// `moving`: it goes on with a window that others know.
    pub(crate) fn open(&self, tenant: Arc<dyn Tenant>, moving: Option<Moving>) -> Option<u64> {
        let tab = self.enter(tenant)?;
        let message = match moving {
            None => ToSite::Open { tab },
            Some(Moving {
                id,
                windows,
                initial,
            }) => {
                if let Some(sites) = self.sites.upgrade() {
                    frames::settle(&sites, id, tab);
                }
                ToSite::Window {
                    tab,
                    id,
                    windows,
                    initial,
                }
            }
        };
        self.tell(&message).then_some(tab)
    }

    /// … for the window that fell asleep there as `token`.
    pub fn reopen(&self, tenant: Arc<dyn Tenant>, token: u64) -> Option<u64> {
        let tab = self.enter(tenant)?;
        self.tell(&ToSite::Wake { tab, token }).then_some(tab)
    }

    /// A window sleeps there: it is needed, though it has no page.
    pub fn sleep(&self) {
        self.asleep.fetch_add(1, Ordering::Relaxed);
    }

    pub fn wake(&self) {
        self.asleep.fetch_sub(1, Ordering::Relaxed);
    }

    /// … for a frame of a page elsewhere.
    pub fn open_frame(&self, tenant: Arc<dyn Tenant>, start: FrameStart) -> Option<u64> {
        let tab = self.enter(tenant)?;
        let start = Box::new(start);
        self.tell(&ToSite::Frame { tab, start }).then_some(tab)
    }

    fn enter(&self, tenant: Arc<dyn Tenant>) -> Option<u64> {
        let mut tenants = lock(&self.tenants);
        if tenants.over {
            return None;
        }
        let engine = tenants.next;
        tenants.next += 1;
        tenants.of.insert(engine, tenant);
        tenants.empty = None;
        Some(engine)
    }

    /// `tenant` has the engine that a page opened there.
    pub fn adopt(&self, engine: u64, tenant: Arc<dyn Tenant>) {
        lock(&self.tenants).of.insert(engine, tenant);
    }

    pub fn command(&self, engine: u64, mut command: EngineCommand) -> bool {
        let tab = engine;
        match &mut command {
            EngineCommand::FilesChosen(_, files)
            | EngineCommand::FileDrag { files, .. }
            | EngineCommand::FrameDrag { files, .. } => self.lend(files),
            EngineCommand::SetSessionStorage(storage) => {
                *storage = storage.part(|key| self.stores(key));
            }
            _ => {}
        }
        let ask = self.is_waited_for(engine, &command);
        let told = self.tell(&ToSite::Command { tab, command });
        if ask {
            let command = EngineCommand::Ping;
            self.tell(&ToSite::Command { tab, command });
        }
        told
    }

    /// Whether the engine is to say that it has come as far as `command`.
    fn is_waited_for(&self, engine: u64, command: &EngineCommand) -> bool {
        let now = Instant::now();
        let mut tenants = lock(&self.tenants);
        if !tenants.of.contains_key(&engine) {
            return false;
        }
        let pulse = tenants.pulses.entry(engine);
        match command {
            EngineCommand::Input(
                InputEvent::MouseDown { .. } | InputEvent::KeyDown(_) | InputEvent::Text(_),
            )
            | EngineCommand::Navigate {
                initiator: Initiator::Browser,
                ..
            } => pulse.or_default().waits(now),
            EngineCommand::GiveUp => pulse.or_default().stops(now),
            EngineCommand::Shutdown | EngineCommand::Discard => {
                pulse.or_default().ends(now);
                false
            }
            _ => false,
        }
    }

    /// Looks after the engines that do not answer.
    pub fn check(self: &Arc<Process>) {
        let now = Instant::now();
        let mut ask = Vec::new();
        {
            let mut tenants = lock(&self.tenants);
            let tenants = &mut *tenants;
            for (engine, pulse) in &mut tenants.pulses {
                match pulse.needs(now) {
                    None => {}
                    Some(Need::Ask) => {
                        ask.extend(tenants.of.get(engine).map(|t| (*engine, Arc::clone(t))))
                    }
                    Some(Need::End) => {
                        tenants.stuck.get_or_insert(*engine);
                    }
                }
            }
        }
        if let Some(engine) = lock(&self.tenants).stuck {
            return self.end_for(engine);
        }
        for (engine, tenant) in ask {
            tenant.event(self, engine, EngineEvent::Unresponsive(true));
        }
    }

    /// End it because of one of its engines: the pages of the others are
    /// loaded again.
    pub fn end_for(&self, engine: u64) {
        lock(&self.tenants).stuck = Some(engine);
        eprintln!(
            "lumen: the process of {:?} does not answer and is ended",
            self.site
        );
        self.end();
    }

    fn beats(self: &Arc<Process>, engine: u64) {
        let asked = {
            let mut tenants = lock(&self.tenants);
            (tenants.pulses.remove(&engine)).is_some_and(|mut pulse| pulse.beats())
        };
        if asked && let Some(tenant) = self.tenant(engine) {
            tenant.event(self, engine, EngineEvent::Unresponsive(false));
        }
    }

    /// Whether the area `key` of a tab's `sessionStorage` is its site's.
    pub fn stores(&self, key: &str) -> bool {
        // (The origin, and maybe where its frame is.)
        let origin = key.split(' ').next().unwrap_or_default();
        origin != "null" && guard::speaks_for(&self.site, origin)
    }

    /// The process gets names for these files instead of their paths.
    fn lend(&self, files: &mut [SelectedFile]) {
        let mut lent = lock(&self.lent);
        for file in files.iter_mut().filter(|f| f.data.is_none()) {
            if file.path.as_os_str().is_empty() || file.is_lent() {
                continue;
            }
            let known = lent.iter().position(|path| *path == file.path);
            let number = known.unwrap_or_else(|| {
                lent.push(file.path.clone());
                lent.len() - 1
            });
            file.path = PathBuf::from(format!("{LENT}{number}"));
        }
    }

    /// Files that the process passes on, where they are. (It has only names
    /// for them, and may name no others.)
    pub(crate) fn given_back(&self, mut files: Vec<SelectedFile>) -> Vec<SelectedFile> {
        files.retain_mut(|file| {
            if !file.is_lent() {
                return file.path.as_os_str().is_empty();
            }
            let name = Url::parse(&file.path.to_string_lossy()).ok();
            let path = name.and_then(|name| self.lent(&name));
            path.map(|path| file.path = path).is_some()
        });
        files
    }

    /// The file with this name.
    fn lent(&self, name: &Url) -> Option<PathBuf> {
        let number: usize = name.as_str().strip_prefix(LENT)?.parse().ok()?;
        lock(&self.lent).get(number).cloned()
    }

    /// A document of `origin` is or may be there.
    pub fn knows(&self, origin: &str) -> bool {
        guard::speaks_for(&self.site, origin)
            || (self.all().iter())
                .filter_map(|(_, t)| t.address())
                .any(|url| url.origin().ascii_serialization() == origin)
    }

    /// Whether a document of its may ask this, in the name of `origin`.
    pub fn asks(&self, prompt: &PermissionPrompt, origin: Option<&String>) -> bool {
        prompt.id >> 32 == u64::from(self.number)
            && origin == Some(&prompt.origin)
            && self.knows(&prompt.origin)
    }

    /// The pages of `job`, whose document is `page` there, as a PDF file,
    /// with the pictures of `frames` in it.
    fn pdf(&self, page: u64, job: &PrintJob, frames: &dyn Inlay) -> Option<Vec<u8>> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let order = NEXT.fetch_add(1, Ordering::Relaxed);
        let (to, file) = channel();
        lock(&self.files).insert(order, to);
        let job = Box::new(Printed::of(job));
        let sent = self.tell(&ToSite::Pdf { order, page, job });
        // (Nobody sends any more if the process ends.)
        let file = file
            .recv()
            .ok()
            .filter(|(file, _)| sent && !file.is_empty());
        lock(&self.files).remove(&order);
        let (mut file, holes) = file?;
        for hole in holes.iter().take(MOST_HOLES) {
            fill(&mut file, hole, frames);
        }
        Some(file)
    }

    /// The list of a document of its that is to be printed.
    pub fn printed(
        self: &Arc<Process>,
        page: u64,
        job: &Printed,
        frames: Arc<dyn Inlay>,
    ) -> Arc<DisplayList> {
        let paper = Sheets {
            process: Arc::clone(self),
            page,
        };
        let inside = Arc::clone(&frames);
        let paper = Box::new(move |job: &PrintJob| paper.process.pdf(paper.page, job, &*inside));
        let view = View::of_print(page, Arc::clone(&self.easel), paper, frames);
        let look = Look {
            serial: 0,
            damage: Damage::ALL,
            backdrops: Vec::new(),
            size: job.size,
            background: job.background,
            empty: false,
            mixed: false,
        };
        view.changed(look).display_list
    }

    /// Have it store everything; [`Self::has_finished`] waits for that.
    pub fn finish(&self) {
        *lock(&self.finished.0) = false;
        self.tell(&ToSite::Finish);
    }

    pub fn has_finished(&self, until: Instant) -> bool {
        let mut done = lock(&self.finished.0);
        while !*done {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() || self.is_over() {
                return false;
            }
            let left = left.min(Duration::from_millis(100));
            let waited = self.finished.1.wait_timeout(done, left);
            done = waited.unwrap_or_else(PoisonError::into_inner).0;
        }
        true
    }

    /// The engine's tab goes on elsewhere, or not at all.
    pub fn leave(&self, engine: u64) {
        let mut tenants = lock(&self.tenants);
        tenants.of.remove(&engine);
        tenants.pulses.remove(&engine);
        if tenants.of.is_empty() {
            tenants.empty = Some(Instant::now());
        }
    }

    /// … that of a frame in a page at `top`, of another site.
    pub fn leave_frame(&self, engine: u64, top: Url) {
        {
            let mut tenants = lock(&self.tenants);
            tenants.gone.truncate(15);
            tenants.gone.push_front(top);
        }
        self.leave(engine);
    }

    /// How long it has had no engine.
    pub fn idle(&self) -> Option<Duration> {
        if self.asleep.load(Ordering::Relaxed) > 0 || !lock(&self.notes).is_empty() {
            return None;
        }
        lock(&self.tenants).empty.map(|since| since.elapsed())
    }

    /// Ask its service workers about a request for a document, as long as the
    /// result is kept.
    pub(crate) fn serve(&self, request: &Request, to: Sender<Served>) -> Option<Asked> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let asked = self.network()?.asks(id, request.clone());
        lock(&self.serving).insert(id, to);
        let mut request = Box::new(request.clone());
        request.initiator = guard::introduced(&request.initiator, &request.url, &self.site);
        self.tell(&ToSite::Serve { id, request }).then_some(asked)
    }

    /// The user used the notification `id`, or closed it.
    pub fn noted(&self, id: u64, kind: NotificationEventKind) {
        match kind {
            NotificationEventKind::Click => *lock(&self.clicked) = Some(Instant::now()),
            NotificationEventKind::Close => drop(lock(&self.notes).remove(&id)),
        }
    }

    fn wishes(self: &Arc<Process>, wish: Wish) -> bool {
        let Some(sites) = self.sites.upgrade() else {
            return true;
        };
        let used = || (*lock(&self.clicked)).is_some_and(|at| at.elapsed() < CLICKED);
        match wish {
            Wish::Notification(action) => {
                match &action {
                    NotificationAction::Show(note) => {
                        let own = note.id >> 32 == u64::from(self.number);
                        if !own || !guard::speaks_for(&self.site, &note.origin) {
                            return false;
                        }
                        lock(&self.notes).insert(note.id);
                    }
                    // (An id of another process is nobody's here.)
                    NotificationAction::Close(id) => {
                        if !lock(&self.notes).remove(id) {
                            return true;
                        }
                    }
                }
                sites.wish(self, Wish::Notification(action));
            }
            Wish::Open(request, url) => {
                if used() && matches!(url.scheme(), "http" | "https") {
                    sites.wish(self, Wish::Open(request, url));
                } else {
                    let tab = None;
                    self.tell(&ToSite::WindowOpened { request, tab, url });
                }
            }
            Wish::Focus(engine) => {
                let route = self.tenant(engine).and_then(|t| t.route());
                if let Some(route) = route.filter(|_| used()) {
                    sites.wish(self, Wish::Focus(route.tab().0));
                }
            }
        }
        true
    }

    /// The addresses of the documents there, without what follows `?`.
    pub fn shows(&self) -> Vec<String> {
        let mut all = Vec::new();
        for (_, tenant) in self.all() {
            let mut url = tenant.shows().map_or("-".to_owned(), String::from);
            let end = url.find(['?', '#']).unwrap_or(url.len());
            url.truncate(end);
            all.push(url);
        }
        all.sort();
        all
    }

    pub fn network(&self) -> Option<&Network> {
        self.network.get()
    }

    pub fn tenant(&self, engine: u64) -> Option<Arc<dyn Tenant>> {
        lock(&self.tenants).of.get(&engine).cloned()
    }

    /// `false`: it said something that nobody in its place says.
    fn heard(self: &Arc<Process>, message: FromSite) -> bool {
        self.trace("<-", &message);
        match message {
            FromSite::Event { tab, event } => {
                let event = match event {
                    EngineEvent::Pong => {
                        self.beats(tab);
                        return true;
                    }
                    // (Nobody but the user can have dropped it there.)
                    EngineEvent::OpenUrl {
                        url,
                        disposition,
                        initiator: Initiator::Browser,
                        ..
                    } if url.as_str().starts_with(LENT) => {
                        let path = self.lent(&url);
                        let Some(url) = path.and_then(|p| Url::from_file_path(p).ok()) else {
                            return false;
                        };
                        EngineEvent::OpenUrl {
                            url,
                            disposition,
                            post: None,
                            initiator: Initiator::Browser,
                        }
                    }
                    // (The user's own wish needs no click on the page.)
                    EngineEvent::External {
                        url,
                        initiator: Initiator::Browser,
                    } => {
                        let sent = self.tenant(tab).is_some_and(|t| t.was_sent_to(&url));
                        if !sent {
                            return true;
                        }
                        EngineEvent::External {
                            url,
                            initiator: Initiator::Browser,
                        }
                    }
                    EngineEvent::Inspect(news) => {
                        let sites = self.sites.upgrade();
                        if !sites.is_some_and(|s| frames::answers_for(&s, self, news.from)) {
                            return true;
                        }
                        EngineEvent::Inspect(news)
                    }
                    event if !guard::may_say(&self.site, &event) => {
                        // (Only what it was: the rest may be private.)
                        let what = format!("{event:?}");
                        let what = what.split([' ', '(', '{']).next().unwrap_or_default();
                        eprintln!("lumen: {:?} may not say {what}", self.site);
                        return false;
                    }
                    event => event,
                };
                if let Some(tenant) = self.tenant(tab) {
                    tenant.event(self, tab, event);
                }
            }
            FromSite::Paint(News::Look { tab, look }) => {
                if let Some(tenant) = self.tenant(tab) {
                    tenant.look(self, tab, look);
                }
            }
            FromSite::Paint(News::Painted { order, gaps }) => {
                // (0 is the browser's own word for "gone".)
                if order != 0 {
                    self.easel.painted(order, gaps);
                }
            }
            FromSite::Net(ask) => self.asked(ask),
            FromSite::Session { tab, key, steps } => {
                if !self.stores(&key) {
                    return false;
                }
                let route = self.tenant(tab).and_then(|t| t.route());
                if let Some(route) = route {
                    route.stored(&key, steps);
                }
            }
            FromSite::Asleep { tab, token } => {
                if let Some(tenant) = self.tenant(tab) {
                    tenant.asleep(self, tab, token);
                }
            }
            FromSite::Print { tab, page, job } => {
                if page < PRINTED || !job.is_sound() {
                    return false;
                }
                if let Some(tenant) = self.tenant(tab) {
                    tenant.prints(self, tab, page, *job);
                }
            }
            FromSite::Pdf { order, file, holes } => {
                if let Some(to) = lock(&self.files).remove(&order) {
                    let _ = to.send((file.0, holes));
                }
            }
            FromSite::Served { id, served } => {
                if let Some(to) = lock(&self.serving).remove(&id) {
                    let _ = to.send(served);
                }
            }
            FromSite::Wish(wish) => return self.wishes(wish),
            FromSite::Hold(hold) => self.holds(hold),
            FromSite::Pictured { tab, size } => self.pictured(tab, size),
            FromSite::Shot(shot) => {
                let film = lock(&self.films).get(&shot.tab).and_then(Weak::upgrade);
                return film.is_none_or(|film| film.shot(shot));
            }
            FromSite::Finished => {
                *lock(&self.finished.0) = true;
                self.finished.1.notify_all();
            }
            FromSite::Word(word) => {
                // (The last tab has closed.)
                let Some(sites) = self.sites.upgrade() else {
                    return true;
                };
                return frames::said(&sites, self, word);
            }
            FromSite::Opened(opened) => {
                let known = opened.tab < OURS && self.tenant(opened.tab).is_none();
                if !known {
                    return false;
                }
                if let Some(tenant) = self.tenant(opened.by) {
                    tenant.opened(self, *opened);
                }
            }
        }
        true
    }

    /// A page of its wants a window for a video.
    fn pictured(self: &Arc<Process>, tab: u64, size: (u32, u32)) {
        let Some(tenant) = self.tenant(tab) else {
            return;
        };
        let own = Arc::downgrade(self);
        let film = Film::new(
            (size.0.max(1), size.1.max(1)),
            Box::new(move |reel| {
                let Some(process) = own.upgrade() else { return };
                // (Its end is that of the last window, not of a later one.)
                let newer = || {
                    lock(&process.films)
                        .get(&tab)
                        .is_some_and(|f| f.strong_count() > 0)
                };
                if reel != Reel::End || !newer() {
                    process.tell(&ToSite::Reel { tab, reel });
                }
            }),
        );
        lock(&self.films).insert(tab, Arc::downgrade(&film));
        let video = PictureInPicture {
            surface: VideoSurfaceRef(film),
            size,
        };
        tenant.event(self, tab, EngineEvent::PictureInPicture(Some(video)));
    }

    /// Conversations with helper processes: `false`, if `want` is something
    /// else.
    fn talks(self: &Arc<Process>, id: u64, want: &Want) -> bool {
        /// Contexts and films at a time.
        const MOST: usize = 64;
        let answer = move |process: &Process, got| {
            process.tell(&ToSite::Net(Tell::Got { id, got }));
        };
        match *want {
            Want::HangUp(number) => {
                drop(lock(&self.loans).remove(&number));
                answer(self, Got::Done);
            }
            Want::Converse(role) => {
                let own = Arc::downgrade(self);
                // (The helper may have to start first.)
                let started = std::thread::Builder::new()
                    .name("lumen-lend".to_owned())
                    .stack_size(256 << 10)
                    .spawn(move || {
                        let Some(process) = own.upgrade() else { return };
                        let got = process.lends(role, MOST);
                        answer(&process, got.unwrap_or(Got::Nothing));
                    });
                if started.is_err() {
                    answer(self, Got::Nothing);
                }
            }
            Want::Memory(number, len) => {
                let loans = lock(&self.loans);
                let made = loans.get(&number).map(|l| l.memory(&self.partner, len));
                drop(loans);
                answer(
                    self,
                    match made {
                        Some(Ok((here, there))) => Got::Memory(here, there),
                        _ => Got::Nothing,
                    },
                );
            }
            _ => return false,
        }
        true
    }

    fn lends(&self, role: Role, most: usize) -> Option<Got> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let broker = self.sites.upgrade()?.helper(role)?;
        let (lending, [rx, tx]) = broker.lend(&self.partner).ok()?;
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let mut loans = lock(&self.loans);
        if loans.len() >= most || self.is_over() {
            return None;
        }
        loans.insert(number, lending);
        Some(Got::Pipes(number, rx, tx))
    }

    fn holds(self: &Arc<Process>, hold: Hold) {
        match hold {
            Hold::Read { id, demand } => self.shelf.read(id, demand),
            Hold::Rest { id } => self.shelf.rest(id),
            Hold::Taken { id } => self.shelf.taken(id),
            Hold::Close { id } => self.shelf.close(id),
            Hold::Focus { number } => self.shelf.focus(number),
            Hold::Share {
                tab,
                number,
                origin,
                options,
            } => {
                let shelf = Arc::downgrade(&self.shelf);
                // (Dropped without an answer, it is denied.)
                let answer = Answer::new(move |answer| {
                    if let Some(shelf) = shelf.upgrade() {
                        shelf.give(number, answer);
                    }
                });
                if !self.knows(&origin) {
                    return;
                }
                let request = display_capture::Request {
                    origin,
                    options,
                    answer,
                };
                if let Some(tenant) = self.tenant(tab) {
                    tenant.event(self, tab, EngineEvent::DisplayCapture(request));
                }
            }
            Hold::Connected { tab, on } => {
                let route = self.tenant(tab).and_then(|t| t.route());
                let mut uses = lock(&self.uses);
                match route.filter(|_| on) {
                    Some(route) => {
                        let used = rtc::InUse::new(route.tab());
                        uses.connected.insert(tab, used);
                    }
                    None => drop(uses.connected.remove(&tab)),
                }
            }
            Hold::Uses {
                tab,
                camera,
                microphone,
            } => {
                {
                    let said = &mut lock(&self.uses).said;
                    if camera || microphone {
                        said.insert(tab, (camera, microphone));
                    } else {
                        said.remove(&tab);
                    }
                }
                self.mark();
            }
        }
    }

    /// Marks the tabs that use a camera or microphone. That one is open the
    /// browser knows; for which of its pages, only the process: if it does
    /// not say, it may be any of them.
    fn mark(&self) {
        let (camera, microphone) = self.shelf.open();
        let all = self.all();
        let tabs = |said: &HashMap<u64, (bool, bool)>, uses: fn(&(bool, bool)) -> bool| {
            let users = |engine: &u64| said.get(engine).is_some_and(uses);
            let some = all.iter().any(|(engine, _)| users(engine));
            let of = all.iter().filter(|(engine, _)| !some || users(engine));
            let mut tabs: Vec<TabId> = of.filter_map(|(_, t)| Some(t.route()?.tab())).collect();
            tabs.sort_unstable_by_key(|tab| tab.0);
            tabs.dedup();
            tabs
        };
        let mut uses = lock(&self.uses);
        let mut marks = Vec::new();
        if camera {
            let tabs = tabs(&uses.said, |uses| uses.0).into_iter();
            marks.extend(tabs.map(|tab| capture_use::begin(tab, TrackKind::Video)));
        }
        if microphone {
            let tabs = tabs(&uses.said, |uses| uses.1).into_iter();
            marks.extend(tabs.map(|tab| capture_use::begin(tab, TrackKind::Audio)));
        }
        let old = std::mem::replace(&mut uses.marks, marks);
        drop(uses);
        drop(old);
    }

    fn asked(self: &Arc<Process>, ask: Ask) {
        let Some(network) = self.network.get() else {
            return;
        };
        if let Ask::Want { id, want } = ask {
            if self.talks(id, &want) {
                return;
            }
            if let Some(keeper) = self.keeper.get() {
                keeper.wanted(id, want);
            }
            return;
        }
        if let Ask::Fetch { id, request } = &ask
            && request.url.scheme() == "lumen-file"
        {
            return self.read_lent(network, *id, &request.url);
        }
        if let Ask::Fetch { request, .. } = &ask
            && Network::is_preload(request)
        {
            return network.asked(ask);
        }
        if let Ask::Fetch { id, request } = &ask
            && request.destination == Destination::Document
        {
            // One of the tabs here is on its way to it: the window said so.
            if !self.wanted(&request.url, *id) {
                let refused = lumen_common::Error::Blocked(guard::REFUSED.to_owned());
                network.answer(*id, Err(refused), None);
            }
            return;
        }
        if let Ask::Fetch { request, .. } = &ask
            && request.destination == Destination::Frame
            && let Ask::Fetch { id, request } = ask
        {
            return self.frame(network, id, *request);
        }
        network.asked(ask);
    }

    fn all(&self) -> Vec<(u64, Arc<dyn Tenant>)> {
        let tenants = lock(&self.tenants);
        let all = tenants.of.iter();
        all.map(|(e, t)| (*e, Arc::clone(t))).collect()
    }

    fn read_lent(self: &Arc<Process>, network: &Network, id: u64, name: &Url) {
        let refused = || lumen_common::Error::Blocked(guard::REFUSED.to_owned());
        let Some(path) = self.lent(name) else {
            return network.answer(id, Err(refused()), None);
        };
        let (own, url) = (Arc::downgrade(self), name.clone());
        let _ = std::thread::Builder::new()
            .name("lumen-lend".to_owned())
            .stack_size(256 << 10)
            .spawn(move || {
                let file = std::fs::read(path).map(|body| Response {
                    url,
                    status: 200,
                    headers: Vec::new(),
                    body,
                    tainting: Tainting::Basic,
                });
                let file = file.map_err(|e| lumen_common::Error::Other(e.kind().to_string()));
                if let Some(network) = own.upgrade().as_ref().and_then(|p| p.network()) {
                    network.answer(id, file, None);
                }
            });
    }

    /// Whether the document at `url` is here, or somebody fetches it, for the
    /// request `id`.
    fn wanted(self: &Arc<Process>, url: &Url, id: u64) -> bool {
        self.all()
            .iter()
            .any(|(engine, tenant)| tenant.wants(self, *engine, url, id))
    }

    /// The document of a frame. The process learns of one of another site
    /// only that it is not here.
    fn frame(self: &Arc<Process>, network: &Network, id: u64, mut request: Request) {
        let sites = self.sites.upgrade();
        let home = sites.and_then(|sites| frames::brought_home(&sites, self, &request.url));
        if let Some(document) = home {
            return network.answer(id, document.response, document.timing);
        }
        if self.wanted(&request.url, id) {
            return;
        }
        // (History of a frame that was elsewhere then.)
        let sites = self.sites.upgrade();
        let point = sites.and_then(|sites| frames::unveiled(&sites, self, &request.url));
        if let Some(point) = &point {
            request.url = without_fragment(&point.url);
        }
        // (Whoever sent the frame there may be of another site.)
        let moving = self.moving(&request.url);
        let sender = moving.and_then(|nest| nest.sent_by());
        if sender.is_some() {
            let nobody = lumen_common::Origin::new_opaque();
            request.initiator = Initiator::Origin(nobody.into());
        }
        let admitted = network.admits_frame(&mut request);
        if let Some(sender) = sender {
            request.initiator = sender;
        }
        if !admitted {
            let refused = lumen_common::Error::Blocked(guard::REFUSED.to_owned());
            return network.answer(id, Err(refused), None);
        }
        let sites = Weak::clone(&self.sites);
        let own = Arc::downgrade(self);
        let fetcher = crate::workers::Door {
            inner: network.fetcher(),
            sites,
        };
        let _ = std::thread::Builder::new()
            .name("lumen-document".to_owned())
            .stack_size(1 << 20)
            .spawn(move || {
                let response = fetcher.fetch(&request);
                let timing = fetcher.timing(&request);
                let Some(process) = own.upgrade() else { return };
                let Some(network) = process.network() else {
                    return;
                };
                let refused = violations(&request);
                let last = response.as_ref().ok().map(|r| r.url.clone());
                match last.filter(|url| !guard::keeps_frame(&process.site, url)) {
                    None => network.answer_with(id, response, timing, refused),
                    Some(last) => {
                        // (A page of its own here speaks for its site only.)
                        let inner = process.moving(&request.url).is_none();
                        let here = response.as_ref().ok().filter(|_| inner);
                        let here = here.and_then(|r| guard::stand_in(&request.url, r));
                        if let Some(here) = here {
                            return network.answer(id, Ok(here), None);
                        }
                        let document = Document { response, timing };
                        network.answer(id, process.send_away(&request.url, last, document), None);
                    }
                }
            });
    }

    /// The frame with a page of its own here that is on its way to `url`.
    fn moving(self: &Arc<Process>, url: &Url) -> Option<Arc<Nest>> {
        self.all().iter().find_map(|(_, t)| t.frame(self, url))
    }

    /// The document of a frame is of another site: what its process gets
    /// instead.
    fn send_away(
        self: &Arc<Process>,
        asked: &Url,
        last: Url,
        document: Document,
    ) -> lumen_common::Result<Response> {
        if let Some(nest) = self.moving(asked) {
            nest.goes_on(last, document);
            return Err(lumen_common::Error::Cancelled);
        }
        let number = (self.sites.upgrade())
            .and_then(|sites| frames::keep(&sites, self, last, document))
            .and_then(|n| Url::parse(&format!("{ELSEWHERE}:{n}")).ok());
        let refused = || lumen_common::Error::Blocked(guard::REFUSED.to_owned());
        Ok(Response {
            url: number.ok_or_else(refused)?,
            status: 200,
            headers: Vec::new(),
            body: Vec::new(),
            tainting: Tainting::Basic,
        })
    }

    fn lost(self: &Arc<Process>) {
        self.partner.end();
        self.shelf.clear();
        if let Some(network) = self.network.get() {
            network.hang_up();
        }
        lock(&self.loans).clear();
        lock(&self.uses).connected.clear();
        let films = std::mem::take(&mut *lock(&self.films));
        for film in films.values().filter_map(Weak::upgrade) {
            film.over();
        }
        lock(&self.files).clear();
        // (Whoever waits for its pixels waits no longer.)
        self.easel.painted(0, Vec::new());
        let (tenants, stuck): (Vec<_>, _) = {
            let mut tenants = lock(&self.tenants);
            tenants.over = true;
            tenants.pulses.clear();
            (tenants.of.drain().collect(), tenants.stuck)
        };
        for (engine, tenant) in tenants {
            let loss = match stuck {
                None => Loss::Crash,
                Some(stuck) if stuck == engine => Loss::Own,
                Some(_) => Loss::Beside,
            };
            tenant.lost(self, engine, loss);
        }
        if let Some(sites) = self.sites.upgrade() {
            frames::lost(&sites, self);
        }
    }
}

/// Frames in a printed document that get their picture.
const MOST_HOLES: usize = 256;

/// Put the page of a frame into the room it has in `file`.
fn fill(file: &mut [u8], hole: &Hole, frames: &dyn Inlay) {
    /// So often is a page asked that does not paint in time.
    const TRIES: usize = 10;
    let (width, height) = (hole.width, hole.height);
    let pixels = u64::from(width) * u64::from(height);
    let sound = (1..=4 << 20).contains(&pixels) && hole.scale > 0.0 && hole.scale < 64.0;
    let room = usize::try_from(hole.at).ok().filter(|_| sound);
    let room = room.and_then(|at| file.get_mut(at..)?.get_mut(..pixels as usize * 3));
    let Some(room) = room else { return };
    let mut picture = vec![0x00FF_FFFF; pixels as usize];
    let params = InlayParams {
        left: 0.0,
        top: 0.0,
        scale: hole.scale,
    };
    let all = [Rect::new(0.0, 0.0, width as f32, height as f32)];
    for _ in 0..TRIES {
        let mut target = FrameBufferMut {
            width,
            height,
            pixels: &mut picture,
        };
        if frames.draw(hole.frame, &mut target, &params, &all, Color::WHITE) {
            break;
        }
    }
    for (to, pixel) in room.chunks_exact_mut(3).zip(picture) {
        to.copy_from_slice(&pixel.to_be_bytes()[1..]);
    }
}

fn listen(process: &Weak<Process>, mut inbox: Inbox) {
    loop {
        let message = inbox.receive();
        let Some(process) = process.upgrade() else {
            return;
        };
        if let Ok(message) = message {
            let heard = decode(&message, &process.origins);
            if heard.is_ok_and(|message| process.heard(message)) {
                continue;
            }
            // (Nobody in its place says that: something else runs there now,
            // or a message is not written as it is read.)
            let most = if cfg!(debug_assertions) { 400 } else { 2 };
            let begin = &message[..message.len().min(most)];
            eprintln!(
                "lumen: the process of {:?} is ended for what it said: {}",
                process.site,
                begin.escape_ascii()
            );
        }
        process.lost();
        return;
    }
}
