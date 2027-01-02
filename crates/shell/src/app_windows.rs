//! Multiple browser windows (Ctrl+N, Ctrl+Shift+N, Ctrl+Shift+W, tab
//! tear-off): [`Browser`] is the winit `ApplicationHandler`; it owns every
//! window's [`App`] and routes events to them (window events by window id,
//! engine events by the window holding the tab, automation to the current
//! window). Windows of one profile share its stores; the incognito profile
//! is built on the first incognito window and dropped with the last one.
//!
//! What an incognito profile isolates: its own in-memory cookie jar,
//! HTTP memory cache, HTTP/2 connections and Alt-Svc memory (a fresh
//! `NetFetcher` without a cookie file), its own script engine (in-memory
//! `localStorage`/IndexedDB/Cache Storage, service worker registrations,
//! `BroadcastChannel`/`SharedWorker` routing), its own in-memory history
//! (and `:visited` set) and closed-tab list; it never writes the session
//! (`session.tsv`), history, cookies or site storage. Shared with normal
//! windows: bookmarks, settings, the downloads list and the downloaded
//! files, per-host zoom levels, and the process-wide compiled-script cache
//! of large public scripts (`CodeCache`, keyed by URL and text).
//!
//! A child module of `app`, so it sees `App`'s fields.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lumen_common::EngineServices;
use lumen_common::Url;
use lumen_common::capture_use;
use lumen_common::display::{DisplayListBuilder, Rasterizer};
use lumen_common::farewell;
use lumen_common::geom::Point;
use lumen_common::msg::{
    EngineCommand, EngineEvent, PictureInPicture, PictureInPictureNews, PopupShape, TabId,
    TabSpawner, WindowPlace,
};
use lumen_common::net::Initiator;
use lumen_common::permissions::PermissionStore;
use lumen_common::prefs::EnginePrefs;
use lumen_common::security::Sandbox;
use lumen_common::text::TextSystem;
use lumen_common::web_storage::SessionStorage;
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoopProxy};
use winit::window::WindowId;

use super::app_share::{self, ShareEvent};
use super::{
    App, Compaction, Options, ServiceWorkerRequest, UserEvent, app_small, automation_enabled,
};
use crate::ShellDeps;
use crate::automation::Command;
use crate::backups::Sessions;
use crate::downloads::{DownloadEvent, Downloads};
use crate::frame::FrameEvent;
use crate::history::GlobalHistory;
use crate::internal::Pages;
use crate::picture::{PictureWindow, Wish};
use crate::settings::{SavedSession, SavedStorage, SavedWindows, Settings, Startup};
use crate::sys;
use crate::tabs::{ClosedWindow, Deliver, GroupId, Moving, OpenMode, SharedHistory, Tab};
use crate::zoom::ZoomMap;

/// Have what the user writes looked over, or not.
pub(super) fn set_spelling(settings: &Settings) {
    #[cfg(windows)]
    lumen_common::spelling::install(settings.check_spelling.then(|| {
        let file = Settings::default_path().map(|p| p.with_file_name("dictionary.txt"));
        Arc::new(sys::spelling::Speller::new(
            file,
            settings.spelling_languages.clone(),
        )) as _
    }));
    #[cfg(not(windows))]
    let _ = settings;
}

/// Quitting waits at most this long for the pages.
const FAREWELL_LIMIT: Duration = Duration::from_secs(2);

/// Offset (physical px) of each further window from the first one's
/// `--position`, like a cascade.
const CASCADE: i32 = 32;

/// Closed windows remembered for Ctrl+Shift+T.
const MAX_CLOSED_WINDOWS: usize = 5;

/// From something happening to writing down what is open.
const SESSION_INTERVAL: Duration = Duration::from_secs(3);

/// When what is open is written down next.
#[derive(Default)]
struct NextSave(Option<Instant>);

impl NextSave {
    /// Something has happened, or it is time to `save` (whether that worked).
    /// When to look again.
    fn look(&mut self, now: Instant, save: impl FnOnce() -> bool) -> Option<Instant> {
        self.0 = match self.0 {
            Some(at) if at > now => Some(at),
            // (A virus scanner may hold the file for a moment, and for hours
            // nothing else may happen.)
            Some(_) if save() => None,
            _ => Some(now + SESSION_INTERVAL),
        };
        self.0
    }
}

/// What every window shares, whatever its profile.
#[derive(Clone)]
pub(super) struct Common {
    pub text: Arc<dyn TextSystem>,
    pub rasterizer: Arc<dyn Rasterizer>,
    pub painter: Arc<dyn DisplayListBuilder>,
    pub proxy: Arc<Mutex<EventLoopProxy<UserEvent>>>,
    /// Engine events into the loop (`UserEvent::Engine`).
    pub deliver: Deliver,
    pub prefs: Arc<EnginePrefs>,
    pub js_enabled: bool,
    /// A `UserEvent::VideoFrame` is queued.
    pub video_frame: Arc<AtomicBool>,
    pub downloads: Rc<RefCell<Downloads>>,
    /// What pages see of the screen, windows and tabs.
    pub shares: Rc<RefCell<app_share::Shares>>,
    /// The last windows closed (never incognito ones).
    pub closed_windows: Rc<RefCell<Vec<ClosedWindow>>>,
    /// What is open and was open before, on disk.
    pub sessions: Rc<RefCell<Sessions>>,
    /// The normal profile's engine services, the template of the
    /// incognito profile's.
    services: EngineServices,
}

/// The stores a window's tabs use: the normal profile or the incognito one.
#[derive(Clone)]
pub(super) struct Profile {
    pub incognito: bool,
    pub pages: Arc<Pages>,
    pub fetcher: Arc<lumen_net::NetFetcher>,
    pub spawner: Arc<dyn TabSpawner>,
    pub history: SharedHistory,
    pub script: Option<Arc<lumen_script::ScriptEngine>>,
    /// Autocomplete entries and saved passwords.
    pub autofill: Arc<crate::autofill::Stores>,
    pub zoom_map: Rc<RefCell<ZoomMap>>,
}

impl Profile {
    /// A fresh incognito profile over `normal`'s bookmarks and settings
    /// (see the module docs for what it isolates).
    fn incognito(normal: &Profile, common: &Common) -> Profile {
        // Permission decisions stay in memory, over the normal profile's
        // blocks (never its grants).
        let permissions = match normal.pages.permissions() {
            Some(store) => PermissionStore::incognito(&store),
            None => PermissionStore::in_memory(),
        };
        let mut fetcher = lumen_net::NetFetcher::new().with_prefs(Arc::clone(&common.prefs));
        if let Some(blocker) = normal.fetcher.blocker() {
            fetcher = fetcher.with_blocker(Arc::clone(blocker), Arc::clone(&permissions));
        }
        let fetcher = Arc::new(fetcher);
        let inner: Arc<dyn lumen_common::net::Fetcher> = fetcher.clone();
        let pages = Arc::new(normal.pages.incognito(inner));
        // No storage directory, service worker file, code cache or HTTP cache builder:
        // the engine keeps everything in memory.
        let script = normal.script.as_ref().map(|_| {
            Arc::new(
                lumen_script::ScriptEngine::new()
                    .with_permissions(permissions)
                    .with_devices(Arc::new(crate::permissions::SystemDevices)),
            )
        });
        if let Some(engine) = &script {
            WorkerHost::install(engine, true, &common.proxy);
        }
        let history = GlobalHistory::in_memory();
        let mut services = common.services.clone();
        services.fetcher = match &script {
            Some(engine) => Arc::new(lumen_script::ServiceWorkerFetcher::new(
                pages.clone(),
                engine.service_workers(),
            )),
            None => pages.clone(),
        };
        services.script = script.clone().map(|e| e as _);
        services.visited = history.visited();
        // Autocomplete entries stay in memory; saved passwords are the
        // normal profile's, only read here (no save offers in incognito).
        let autofill = Arc::new(crate::autofill::Stores {
            entries: crate::autofill::AutocompleteStore::in_memory(),
            passwords: Arc::clone(&normal.autofill.passwords),
            addresses: Arc::clone(&normal.autofill.addresses),
        });
        Profile {
            incognito: true,
            pages: Arc::clone(&pages),
            fetcher,
            spawner: crate::site_processes::spawner(services, pages, true, script.as_deref()),
            history: Rc::new(RefCell::new(history)),
            script,
            autofill,
            zoom_map: Rc::new(RefCell::new(normal.zoom_map.borrow().incognito())),
        }
    }
}

/// What a new window opens with.
pub(super) enum WindowInit {
    /// The first window: the command-line URLs, else the startup setting.
    Startup,
    /// Ctrl+N / Ctrl+Shift+N: a new-tab page.
    NewTab,
    /// A tab dragged out of another window (engine and history kept).
    Adopt(Box<Tab>),
    /// The same for a group of tabs.
    AdoptGroup(Box<Moving>),
    /// The page of a small window (`app_small`).
    Small(Box<Tab>),
    /// Tabs of the last time.
    Restore {
        session: SavedSession,
        storages: Vec<SessionStorage>,
    },
    /// Ctrl+Shift+T.
    Reopen(ClosedWindow),
    /// "Open link in new window".
    Link {
        url: Url,
        initiator: Box<Initiator>,
        sandbox: Sandbox,
    },
}

/// A window operation a window asks the [`Browser`] for.
pub(super) enum WindowRequest {
    /// Ctrl+N / Ctrl+Shift+N.
    Open {
        incognito: bool,
    },
    /// A new window for a link of a page here.
    Link {
        url: Url,
        initiator: Box<Initiator>,
        sandbox: Sandbox,
        incognito: bool,
    },
    /// A window of the last time.
    Restore {
        session: SavedSession,
        storages: Vec<SessionStorage>,
    },
    /// Ctrl+Shift+T after a window was closed.
    Reopen(ClosedWindow),
    /// Ctrl+Shift+W.
    Close,
    /// A picker for what a page may see opened: it needs every tab of the
    /// profile.
    ShareTabs,
    /// Tab `index` was dropped away from its strip (`on` that point of the
    /// desktop, in physical px): it goes to the window whose strip is there,
    /// or into a new one with its outer top-left at `at`, unless it `stays`
    /// then (it was dropped close to where it was).
    DropTab {
        index: usize,
        stays: bool,
        on: Option<(i32, i32)>,
        at: Option<(i32, i32)>,
    },
    /// The same for a whole group of tabs.
    DropGroup {
        group: GroupId,
        stays: bool,
        on: Option<(i32, i32)>,
        at: Option<(i32, i32)>,
    },
    /// A small window a page opened.
    Small {
        tab: Box<Tab>,
        shape: PopupShape,
    },
    /// A tab for an ordinary window.
    Tab(Box<Tab>),
    /// Go to a tab of another window, or close it there.
    FocusTab(TabId),
    CloseTab(TabId),
}

/// Every browser window, and the profiles behind them.
pub(super) struct Browser {
    windows: Vec<App>,
    /// The window automation commands go to: the last one created, focused
    /// or chosen with `window N`.
    current: usize,
    started: bool,
    common: Common,
    normal: Profile,
    /// Exists while an incognito window is open.
    incognito: Option<Profile>,
    /// The first window's options (later windows take its size and
    /// headless mode).
    options: Options,
    /// Windows created so far (cascade offsets).
    opened: i32,
    /// The settings every window shows (one window applying new ones makes
    /// the others follow).
    settings: Settings,
    /// Memory handed back after engines shut down.
    compaction: Compaction,
    /// The `sessionStorage` to save for the next start.
    session_storages: Option<Vec<SessionStorage>>,
    /// What is in the file of what is open.
    saved: Option<SavedWindows>,
    /// When to look whether that changed.
    session_look: NextSave,
    /// The window with a page's video.
    picture: Option<PictureWindow>,
}

impl Browser {
    /// Memory is short, and will be asked about again in a moment if this does
    /// not help: the background tab nobody used for longest is discarded.
    fn relieve(&mut self) {
        let oldest = (self.windows.iter().enumerate())
            .filter_map(|(i, w)| Some((w.tabs.longest_unused()?, i)))
            .min();
        match oldest {
            Some((_, i)) => self.windows[i].tabs.discard_longest_unused(),
            // Every handle trims the one process-wide shape cache.
            None => lumen_text::LumenTextSystem::new().trim_caches(),
        }
    }
}

/// The service workers of a profile reach the browser through its event loop.
struct WorkerHost {
    incognito: bool,
    proxy: Arc<Mutex<EventLoopProxy<UserEvent>>>,
}

impl WorkerHost {
    fn install(
        engine: &lumen_script::ScriptEngine,
        incognito: bool,
        proxy: &Arc<Mutex<EventLoopProxy<UserEvent>>>,
    ) {
        let proxy = Arc::clone(proxy);
        engine
            .service_workers()
            .set_host(Arc::new(WorkerHost { incognito, proxy }));
    }

    fn send(&self, request: ServiceWorkerRequest) {
        if let Ok(p) = self.proxy.lock() {
            let _ = p.send_event(UserEvent::ServiceWorker(self.incognito, request));
        }
    }
}

impl lumen_script::ServiceWorkerHost for WorkerHost {
    fn notification(&self, action: lumen_common::permissions::NotificationAction) {
        self.send(ServiceWorkerRequest::Notification(action));
    }

    fn open_window(&self, request: u32, url: Url) {
        self.send(ServiceWorkerRequest::Open(request, url));
    }

    fn focus(&self, tab: TabId) {
        self.send(ServiceWorkerRequest::Focus(tab));
    }
}

impl Browser {
    /// Show `tab` in its window; that window's index.
    fn focus_tab(&mut self, tab: TabId) -> Option<usize> {
        let idx = self.windows.iter().position(|w| w.tabs.has_tab(tab))?;
        self.current = idx;
        self.windows[idx].focus_tab(tab);
        Some(idx)
    }

    /// A page in window `idx` wants a window for a video, or no longer.
    fn picture_wanted(
        &mut self,
        event_loop: &ActiveEventLoop,
        idx: usize,
        by: (TabId, u64),
        wanted: Option<PictureInPicture>,
    ) {
        let Some(video) = wanted else {
            if self
                .picture
                .as_ref()
                .is_some_and(|p| (p.tab, p.epoch) == by)
            {
                self.close_picture();
            }
            return;
        };
        let before = self.picture.as_ref().map(|p| p.tab);
        if let Some(before) = before.filter(|&t| t != by.0) {
            self.picture_news(before, PictureInPictureNews::Closed { pause: false });
        }
        if let Some(picture) = &mut self.picture {
            picture.show(by, video);
        } else {
            let app = &self.windows[idx];
            let (near, headless) = (app.window_place(), self.options.headless);
            match PictureWindow::open(event_loop, by, video, near, app.scale, headless) {
                Ok(picture) => self.picture = Some(picture),
                Err(e) => {
                    self.windows[idx].show_message("The video's window could not open");
                    eprintln!("lumen: picture-in-picture: {e}");
                    self.picture_news(by.0, PictureInPictureNews::Refused);
                    return;
                }
            }
        }
        for w in &mut self.windows {
            w.tabs.set_pictured(Some(by.0));
        }
        if let Some(news) = self.picture.as_ref().map(PictureWindow::news) {
            if let PictureInPictureNews::Shown { width, height } = news {
                eprintln!("lumen-pip: open {width}x{height}");
            }
            self.picture_news(by.0, news);
        }
    }

    fn picture_news(&mut self, tab: TabId, news: PictureInPictureNews) {
        if let Some(w) = self.windows.iter_mut().find(|w| w.tabs.has_tab(tab)) {
            w.tabs.send_to(tab, EngineCommand::PictureInPicture(news));
        }
    }

    fn picture_wish(&mut self, wish: Wish) {
        let Some(picture) = &self.picture else {
            return;
        };
        let (tab, news) = (picture.tab, picture.news());
        match wish {
            Wish::Resized => self.picture_news(tab, news),
            Wish::TogglePlay => self.picture_news(tab, PictureInPictureNews::TogglePlay),
            Wish::Close | Wish::Return => {
                let pause = wish == Wish::Close;
                self.close_picture();
                self.picture_news(tab, PictureInPictureNews::Closed { pause });
                if !pause {
                    self.focus_tab(tab);
                }
            }
        }
    }

    fn close_picture(&mut self) {
        self.picture = None;
        for w in &mut self.windows {
            w.tabs.set_pictured(None);
        }
        eprintln!("lumen-pip: closed");
    }

    /// Show the video's next picture, as long as its page is there.
    fn look_at_picture(&mut self, now: Instant) -> Option<Instant> {
        let picture = self.picture.as_mut()?;
        let (tab, epoch) = (picture.tab, picture.epoch);
        let next = picture
            .look(now)
            .filter(|_| self.windows.iter().any(|w| w.tabs.is_live(tab, epoch)));
        if next.is_none() {
            self.close_picture();
        }
        next
    }

    fn automation_picture(&mut self, what: &str) {
        let Some(picture) = &mut self.picture else {
            eprintln!("lumen-pip: none");
            return;
        };
        let (word, rest) = what.split_once(' ').unwrap_or((what, ""));
        let mut numbers = rest.split(' ').filter_map(|n| n.parse::<f32>().ok());
        let pair = numbers.next().zip(numbers.next());
        let wish = match (word, pair) {
            ("capture", _) => {
                picture.capture(rest.to_owned());
                None
            }
            ("point", Some((x, y))) => {
                picture.point(Some(Point::new(x, y)));
                None
            }
            // (`point` first: the button there is pressed.)
            ("press", _) => {
                picture.press(true);
                picture.press(false)
            }
            ("resize", Some((width, height))) => {
                picture.resize(width, height);
                None
            }
            _ => {
                eprintln!("lumen-automation: pip point X Y|press|resize W H|capture PATH");
                None
            }
        };
        if let Some(wish) = wish {
            self.picture_wish(wish);
        }
    }

    /// The window that did what a service worker asked for.
    fn service_worker_request(
        &mut self,
        incognito: bool,
        request: ServiceWorkerRequest,
    ) -> Option<usize> {
        let own = |w: &App| w.incognito == incognito;
        let idx = match self.windows.get(self.current).is_some_and(own) {
            true => Some(self.current),
            false => self.windows.iter().position(own),
        };
        match request {
            ServiceWorkerRequest::Focus(tab) => return self.focus_tab(tab),
            ServiceWorkerRequest::Notification(action) => {
                self.windows[idx?].notification_action(None, &action);
            }
            ServiceWorkerRequest::Open(request, url) => {
                let tab = idx.map(|idx| {
                    let window = &mut self.windows[idx];
                    let now = Instant::now();
                    let at = window
                        .tabs
                        .open_tab(url.clone(), OpenMode::Foreground, None, now);
                    let tab = window.tabs.tabs()[at].id();
                    window.focus_tab(tab);
                    tab
                });
                let profile = match incognito {
                    true => self.incognito.as_ref(),
                    false => Some(&self.normal),
                };
                if let Some(engine) = profile.and_then(|p| p.script.as_ref()) {
                    engine.service_workers().window_opened(request, tab, &url);
                }
                if let Some(profile) = profile {
                    profile.spawner.worker_window(request, tab, &url);
                }
                self.current = idx?;
            }
        }
        idx
    }

    pub(super) fn new(
        deps: ShellDeps,
        proxy: Arc<Mutex<EventLoopProxy<UserEvent>>>,
        options: Options,
    ) -> Browser {
        let sink_proxy = Arc::clone(&proxy);
        let deliver: Deliver = Arc::new(move |tab, epoch, event| {
            if let Ok(p) = sink_proxy.lock() {
                let _ = p.send_event(UserEvent::Engine(tab, epoch, event));
            }
        });
        // Players call this on every presented frame and controls change; the
        // flag coalesces the notifications into at most one queued event.
        let video_frame = Arc::new(AtomicBool::new(false));
        let frame_flag = Arc::clone(&video_frame);
        let frame_proxy = Arc::clone(&proxy);
        deps.media.set_frame_waker(Arc::new(move || {
            if !frame_flag.swap(true, Ordering::AcqRel)
                && let Ok(p) = frame_proxy.lock()
            {
                let _ = p.send_event(UserEvent::VideoFrame);
            }
        }));
        let capture_proxy = Arc::clone(&proxy);
        capture_use::listen(move |tab, _| {
            if let Ok(p) = capture_proxy.lock() {
                let _ = p.send_event(UserEvent::Capture(tab));
            }
        });
        let trouble_proxy = Arc::clone(&proxy);
        lumen_common::trouble::listen(move |message| {
            eprintln!("lumen: {message}");
            if let Ok(p) = trouble_proxy.lock() {
                let _ = p.send_event(UserEvent::Trouble(message.to_owned()));
            }
        });
        let common = Common {
            text: Arc::clone(&deps.services.text),
            rasterizer: deps.rasterizer,
            painter: Arc::clone(&deps.services.display),
            proxy,
            deliver,
            prefs: Arc::clone(&deps.services.prefs),
            js_enabled: deps.services.script.is_some(),
            video_frame,
            downloads: Rc::new(RefCell::new(
                Downloads::default_path().map_or_else(Downloads::default, Downloads::load),
            )),
            shares: Rc::default(),
            closed_windows: Rc::default(),
            sessions: Rc::new(RefCell::new(Sessions::at(SavedSession::default_path()))),
            services: deps.services,
        };
        let autofill = Arc::new(crate::autofill::Stores {
            entries: crate::autofill::AutocompleteStore::load(
                crate::autofill::AutocompleteStore::default_path(),
            ),
            passwords: Arc::new(crate::autofill::PasswordStore::load(
                crate::autofill::PasswordStore::default_path(),
            )),
            addresses: Arc::new(crate::addresses::AddressStore::load(
                crate::addresses::AddressStore::default_path(),
            )),
        });
        deps.pages.set_autofill(Arc::clone(&autofill));
        if let Some(engine) = &deps.script {
            WorkerHost::install(engine, false, &common.proxy);
        }
        if let Some(blocker) = deps.fetcher.blocker() {
            let (prefs, proxy) = (Arc::clone(&common.prefs), Arc::clone(&common.proxy));
            // (A test run fetches them only when it asks.)
            let wanted = move || prefs.get().block_ads && !automation_enabled();
            let changed = move || {
                if let Ok(proxy) = proxy.lock() {
                    let _ = proxy.send_event(UserEvent::FilterLists);
                }
            };
            if let Err(e) = blocker.start(deps.fetcher.clone(), wanted, changed) {
                eprintln!("lumen: filter lists: {e}");
            }
        }
        let normal = Profile {
            incognito: false,
            pages: deps.pages,
            fetcher: deps.fetcher,
            spawner: deps.spawner,
            history: Rc::new(RefCell::new(deps.history)),
            script: deps.script,
            autofill,
            zoom_map: Rc::new(RefCell::new(
                ZoomMap::default_path().map_or_else(ZoomMap::default, ZoomMap::load),
            )),
        };
        set_spelling(&deps.settings);
        lumen_media::accel::enable(deps.settings.hardware_video);
        Browser {
            windows: Vec::new(),
            current: 0,
            started: false,
            common,
            normal,
            incognito: None,
            options,
            opened: 0,
            picture: None,
            settings: deps.settings,
            compaction: Compaction::default(),
            session_storages: None,
            saved: None,
            session_look: NextSave::default(),
        }
    }

    /// Create and show a window.
    fn open_window(
        &mut self,
        event_loop: &ActiveEventLoop,
        incognito: bool,
        init: WindowInit,
        at: Option<(i32, i32)>,
    ) {
        let profile = if incognito {
            self.incognito
                .get_or_insert_with(|| Profile::incognito(&self.normal, &self.common))
                .clone()
        } else {
            self.normal.clone()
        };
        let first = matches!(init, WindowInit::Startup);
        // Later windows: the current window's size; cascaded from the first
        // one's position (an OS-chosen position without one).
        let size = self
            .windows
            .get(self.current)
            .and_then(|w| {
                let g = w.gfx.as_ref()?;
                Some((
                    (f64::from(g.size.0) / w.scale).round() as u32,
                    (f64::from(g.size.1) / w.scale).round() as u32,
                ))
            })
            .or(self.options.size);
        let position = at.or_else(|| {
            self.options.position.map(|(x, y)| {
                let step = CASCADE * self.opened;
                (x + step, y + step)
            })
        });
        let options = Options {
            size,
            position,
            headless: self.options.headless,
            urls: if first {
                std::mem::take(&mut self.options.urls)
            } else {
                Vec::new()
            },
            ..Options::default()
        };
        self.show(event_loop, profile, options, init);
    }

    /// The window with the page in `tab`, which one in window `idx` opened.
    fn open_small(
        &mut self,
        event_loop: &ActiveEventLoop,
        idx: usize,
        tab: Box<Tab>,
        shape: PopupShape,
    ) {
        let opener = &self.windows[idx];
        let (scale, zoom) = (opener.scale, opener.page_zoom);
        let from = opener.window_place();
        let cascade = (f64::from(CASCADE) * scale).round() as i32;
        let wanted = app_small::place(shape, from, opener.page_viewport(), (scale, zoom), cascade);
        let area = sys::work_area(from);
        let wanted = match area {
            Some([x, y, w, h]) if shape.on_top => WindowPlace {
                x: x + w - wanted.width - cascade / 2,
                y: y + h - wanted.height - cascade / 2,
                ..wanted
            },
            _ => wanted,
        };
        let place = match area {
            Some(area) => app_small::fit(wanted, area, app_small::smallest(scale)),
            None => wanted,
        };
        let css = |v: i32| (f64::from(v) / scale).round() as u32;
        let options = Options {
            size: Some((css(place.width), css(place.height))),
            position: Some((place.x, place.y)),
            headless: self.options.headless,
            ..Options::default()
        };
        let profile = match opener.incognito {
            true => self.incognito.clone(),
            false => Some(self.normal.clone()),
        };
        if let Some(profile) = profile {
            let had = self.windows.len();
            self.show(event_loop, profile, options, WindowInit::Small(tab));
            if shape.on_top && self.windows.len() > had {
                self.windows[had].keep_on_top();
            }
        }
    }

    /// `tab` goes to the last ordinary window, or a new one.
    fn open_as_tab(&mut self, event_loop: &ActiveEventLoop, incognito: bool, tab: Box<Tab>) {
        let fits = |w: &App| !w.small && w.incognito == incognito;
        let Some(idx) = self.windows.iter().rposition(fits) else {
            self.open_window(event_loop, incognito, WindowInit::Adopt(tab), None);
            return;
        };
        let id = tab.id();
        self.windows[idx].tabs.adopt_tab(*tab, None, Instant::now());
        self.focus_tab(id);
    }

    fn show(
        &mut self,
        event_loop: &ActiveEventLoop,
        profile: Profile,
        options: Options,
        init: WindowInit,
    ) {
        let mut app = App::new(&self.common, profile, self.settings.clone(), options, init);
        match app.start(event_loop) {
            Ok(()) => {
                self.opened += 1;
                self.windows.push(app);
                self.current = self.windows.len() - 1;
                self.report_windows();
            }
            Err(e) => {
                eprintln!("lumen: {e}");
                app.tabs.shutdown_all();
                if self.windows.is_empty() {
                    event_loop.exit();
                }
            }
        }
    }

    /// Close window `idx` with all its tabs, once their pages agree; the last
    /// window exits. The
    /// session (`Startup::Continue`) is the last normal window to close;
    /// closing the last incognito window discards the incognito profile. An
    /// ordinary one can be opened again.
    fn close_window(&mut self, event_loop: &ActiveEventLoop, idx: usize) {
        // (Its pages may have something to say first.)
        if idx >= self.windows.len() || !self.windows[idx].tabs.close_window(Instant::now()) {
            return;
        }
        let mut app = self.windows.remove(idx);
        if !app.incognito && !app.small {
            if self.windows.iter().all(|w| w.incognito || w.small) {
                self.save_session(std::slice::from_ref(&app), false);
                app.fetcher.save_cookies();
            } else if let Some(window) = app.tabs.as_closed(Instant::now()) {
                let mut closed = self.common.closed_windows.borrow_mut();
                if closed.len() == MAX_CLOSED_WINDOWS {
                    closed.remove(0);
                }
                closed.push(window);
            }
        }
        app.tabs.shutdown_all();
        drop(app);
        self.window_gone(event_loop, idx);
    }

    /// The other window of the profile of window `idx` whose tab strip is at
    /// `on` of the desktop, and the place in it.
    fn strip_at(&self, idx: usize, on: (i32, i32)) -> Option<(usize, usize)> {
        let incognito = self.windows[idx].incognito;
        let mut others = self.windows.iter().enumerate();
        others.find_map(|(i, w)| {
            let fits = i != idx && w.incognito == incognito;
            let place = fits.then(|| w.place_in_strip(on)).flatten()?;
            Some((i, place))
        })
    }

    /// Tab `index` of window `idx` goes to window `to` at `position`. Whether
    /// it was the last one.
    fn give_tab(&mut self, idx: usize, index: usize, (to, position): (usize, usize)) -> bool {
        let now = Instant::now();
        self.windows[idx].tab_left();
        let from = &mut self.windows[idx].tabs;
        let tab = from.detach_tab(index, now);
        let emptied = tab.is_none();
        let Some(tab) = tab.or_else(|| from.take_only_tab(now)) else {
            return false;
        };
        let id = tab.id();
        self.windows[to].tabs.adopt_tab(tab, Some(position), now);
        self.focus_tab(id);
        emptied
    }

    /// Window `idx` has given its last tab away.
    fn remove_window(&mut self, event_loop: &ActiveEventLoop, idx: usize) {
        drop(self.windows.remove(idx));
        self.window_gone(event_loop, idx);
    }

    fn window_gone(&mut self, event_loop: &ActiveEventLoop, idx: usize) {
        if self.incognito.is_some() && !self.windows.iter().any(|w| w.incognito) {
            self.incognito = None;
            self.common.downloads.borrow_mut().forget_private();
        }
        self.report_windows();
        if self.windows.is_empty() {
            event_loop.exit();
            return;
        }
        if self.current > idx {
            self.current -= 1;
        }
        self.current = self.current.min(self.windows.len() - 1);
    }

    /// Write down what `windows` have open (`running`: Lumen goes on). At the
    /// end their `sessionStorage` is kept for [`Self::exiting`] if the next
    /// start wants it. `false`: that failed.
    fn save_session(&mut self, windows: &[App], running: bool) -> bool {
        let normal = || windows.iter().filter(|w| !w.incognito && !w.small);
        let saved = SavedWindows {
            windows: normal().map(App::saved_session).collect(),
            running,
        };
        // (Nothing to remember of the last window while others are open that
        // nobody may know of.)
        if saved.windows.is_empty() || self.saved.as_ref() == Some(&saved) {
            return true;
        }
        let written = self.common.sessions.borrow_mut().save(&saved);
        if let Err(e) = &written {
            eprintln!("lumen: session: {e}");
        } else if !running && self.settings.startup == Startup::Continue {
            let storages = normal().flat_map(|w| w.tabs.session_storages());
            self.session_storages = Some(storages.collect());
        }
        if written.is_ok() {
            self.saved = Some(saved);
        }
        written.is_ok()
    }

    /// Keep the file of what is open up to date, for when Lumen does not end
    /// properly: a while after something happened. When to look again.
    fn note_session(&mut self, now: Instant) -> Option<Instant> {
        let mut next = std::mem::take(&mut self.session_look);
        let at = next.look(now, || {
            let windows = std::mem::take(&mut self.windows);
            let written = self.save_session(&windows, true);
            self.windows = windows;
            written
        });
        self.session_look = next;
        at
    }

    /// Automation: `lumen-windows: N` whenever the window count changes.
    fn report_windows(&self) {
        if automation_enabled() {
            eprintln!("lumen-windows: {}", self.windows.len());
        }
    }

    /// Tell window `idx` which tabs there are, and have them drawn small.
    fn offer_tabs(&mut self, idx: usize) {
        let incognito = self.windows[idx].incognito;
        let same = |w: &&mut App| w.incognito == incognito;
        let tabs: Vec<_> = self
            .windows
            .iter()
            .filter(|w| w.incognito == incognito)
            .flat_map(|w| w.tabs.tabs())
            .map(|t| (t.id(), t.display_title().to_owned()))
            .collect();
        let wanted = self.windows[idx].offer_tabs(&tabs);
        for w in self.windows.iter_mut().filter(same) {
            w.preview_tabs(&wanted);
        }
    }

    fn share_event(&mut self, event: ShareEvent) -> Option<usize> {
        let shares = &self.common.shares;
        match event {
            ShareEvent::Targets(picker, _) | ShareEvent::Preview(picker, ..) => {
                for w in &mut self.windows {
                    w.picker_news(picker, &event);
                }
            }
            ShareEvent::Opened(opened) => {
                app_share::begin_share(shares, &self.common.proxy, *opened);
            }
            ShareEvent::Ended(id) => app_share::share_ended(shares, id),
            ShareEvent::Focus(tab) => return self.focus_tab(tab),
        }
        None
    }

    fn window_index(&self, id: WindowId) -> Option<usize> {
        self.windows.iter().position(|w| w.window_id() == id)
    }

    /// After window `idx` handled an event: run the window operations it
    /// asked for, and make the other windows follow its settings and
    /// bookmarks.
    fn after(&mut self, event_loop: &ActiveEventLoop, idx: usize) {
        let Some(app) = self.windows.get_mut(idx) else {
            return;
        };
        app.hand_over();
        let requests = std::mem::take(&mut app.requests);
        let bookmarks = std::mem::take(&mut app.bookmarks_changed);
        let switches = std::mem::take(&mut app.switches_changed);
        let sessions_cleared = std::mem::take(&mut app.sessions_cleared);
        let closed_cleared = std::mem::take(&mut app.closed_cleared);
        let settings = (app.settings != self.settings).then(|| app.settings.clone());
        let incognito = app.incognito;
        if let Some(settings) = settings {
            for (i, w) in self.windows.iter_mut().enumerate() {
                if i != idx {
                    w.apply_settings(settings.clone());
                }
            }
            self.settings = settings;
        }
        if bookmarks {
            for (i, w) in self.windows.iter_mut().enumerate() {
                if i != idx {
                    w.refresh_bar_items();
                    w.request_redraw();
                }
            }
        }
        if switches {
            for w in &mut self.windows {
                w.tabs.repeat_color_scheme();
            }
        }
        if sessions_cleared {
            for w in self.windows.iter().filter(|w| w.incognito == incognito) {
                w.tabs.clear_session_storage();
            }
        }
        if closed_cleared {
            let same = |w: &&mut App| w.incognito == incognito;
            for w in self.windows.iter_mut().filter(same) {
                w.forget_closed();
            }
        }
        let (mut close, mut emptied, mut close_there) = (false, false, None);
        for request in requests {
            match request {
                WindowRequest::Open { incognito } => {
                    self.open_window(event_loop, incognito, WindowInit::NewTab, None);
                }
                WindowRequest::Link {
                    url,
                    initiator,
                    sandbox,
                    incognito,
                } => {
                    let init = WindowInit::Link {
                        url,
                        initiator,
                        sandbox,
                    };
                    self.open_window(event_loop, incognito, init, None);
                }
                WindowRequest::Restore { session, storages } => {
                    let init = WindowInit::Restore { session, storages };
                    self.open_window(event_loop, incognito, init, None);
                }
                WindowRequest::Reopen(window) => {
                    self.open_window(event_loop, incognito, WindowInit::Reopen(window), None);
                }
                WindowRequest::DropTab {
                    index,
                    stays,
                    on,
                    at,
                } => match on.and_then(|on| self.strip_at(idx, on)) {
                    Some(to) => emptied |= self.give_tab(idx, index, to),
                    None if stays => {}
                    None => {
                        self.windows[idx].tab_left();
                        let tabs = &mut self.windows[idx].tabs;
                        if let Some(tab) = tabs.detach_tab(index, Instant::now()) {
                            let init = WindowInit::Adopt(Box::new(tab));
                            self.open_window(event_loop, incognito, init, at);
                        }
                    }
                },
                WindowRequest::DropGroup {
                    group,
                    stays,
                    on,
                    at,
                } => {
                    let to = on.and_then(|on| self.strip_at(idx, on));
                    let tabs = &self.windows[idx].tabs;
                    let all = tabs.group_range(group).len() == tabs.tabs().len();
                    // (A window of its own it has already.)
                    if to.is_none() && (stays || all) {
                        continue;
                    }
                    self.windows[idx].tab_left();
                    let now = Instant::now();
                    let Some(moving) = self.windows[idx].tabs.take_group(group, now) else {
                        continue;
                    };
                    match to {
                        Some((to, place)) => {
                            let w = &mut self.windows[to];
                            w.tabs.adopt_group(moving, Some(place), now);
                            let front = w.tabs.active().map(Tab::id);
                            front.and_then(|tab| self.focus_tab(tab));
                            emptied |= all;
                        }
                        None => {
                            let init = WindowInit::AdoptGroup(Box::new(moving));
                            self.open_window(event_loop, incognito, init, at);
                        }
                    }
                }
                WindowRequest::Small { tab, shape } => {
                    self.open_small(event_loop, idx, tab, shape);
                }
                WindowRequest::Tab(tab) => self.open_as_tab(event_loop, incognito, tab),
                WindowRequest::Close => close = true,
                WindowRequest::FocusTab(tab) => {
                    let _ = self.focus_tab(tab);
                }
                WindowRequest::CloseTab(tab) => close_there = Some(tab),
                WindowRequest::ShareTabs => self.offer_tabs(idx),
            }
        }
        if emptied {
            self.remove_window(event_loop, idx);
        } else if close {
            self.close_window(event_loop, idx);
        } else if let Some(tab) = close_there {
            let same = |w: &App| w.incognito == incognito && w.tabs.has_tab(tab);
            if let Some(there) = self.windows.iter().position(same) {
                self.windows[there].close_other(tab);
                self.after(event_loop, there);
            }
        }
        self.feed_searches();
    }

    /// Tell windows that search tabs what is open everywhere.
    fn feed_searches(&mut self) {
        for idx in 0..self.windows.len() {
            if self.windows[idx].search.is_none() {
                continue;
            }
            let incognito = self.windows[idx].incognito;
            let mut open = Vec::new();
            for (i, w) in self.windows.iter().enumerate() {
                if w.incognito == incognito {
                    w.searchable(i == idx, &mut open);
                }
            }
            self.windows[idx].feed_search(open);
        }
    }

    /// Window `idx` is about to edit its address: tell it of the tabs the
    /// others have open.
    fn tell_elsewhere(&mut self, idx: usize) {
        let Some(asks) = self.windows.get_mut(idx) else {
            return;
        };
        if !asks.wants_elsewhere() {
            asks.elsewhere = Vec::new();
            return;
        }
        let incognito = asks.incognito;
        let mut tabs = Vec::new();
        for (i, w) in self.windows.iter().enumerate() {
            if i != idx && w.incognito == incognito {
                w.tell_elsewhere(&mut tabs);
            }
        }
        self.windows[idx].elsewhere = tabs;
    }
}

impl ApplicationHandler<UserEvent> for Browser {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if !std::mem::replace(&mut self.started, true) {
            self.open_window(event_loop, false, WindowInit::Startup, None);
            if !self.windows.is_empty() {
                self.after(event_loop, 0);
            }
        }
    }

    fn device_event(
        &mut self,
        _event_loop: &ActiveEventLoop,
        _device: winit::event::DeviceId,
        event: winit::event::DeviceEvent,
    ) {
        if let winit::event::DeviceEvent::MouseMotion { delta: (dx, dy) } = event {
            for window in &mut self.windows {
                window.raw_mouse_motion(dx, dy);
            }
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        let idx = match event {
            UserEvent::Automation(Command::Window(n)) => {
                if n < self.windows.len() {
                    self.current = n;
                    eprintln!("lumen-window: {n}");
                } else {
                    eprintln!("lumen-automation: no window {n}");
                }
                return;
            }
            UserEvent::Automation(Command::Pip(what)) => {
                self.automation_picture(&what);
                return;
            }
            UserEvent::Automation(cmd) => {
                let idx = self.current;
                self.tell_elsewhere(idx);
                let Some(app) = self.windows.get_mut(idx) else {
                    return;
                };
                app.automation(cmd, event_loop);
                idx
            }
            UserEvent::Engine(tab, epoch, event) => {
                if let EngineEvent::EvalResult(result) = &event {
                    match result {
                        Ok(json) => eprintln!("lumen-eval: {json}"),
                        Err(e) => eprintln!("lumen-eval: error: {e}"),
                    }
                }
                let Some(idx) = self.windows.iter().position(|w| w.tabs.has_tab(tab)) else {
                    // (Or it is the page of a window's developer tools.)
                    let mut windows = self.windows.iter_mut();
                    if let Some(w) = windows.find(|w| w.tools.is_page(tab)) {
                        w.tools_event(tab, epoch, event);
                    }
                    return;
                };
                if let EngineEvent::PictureInPicture(wanted) = event {
                    if self.windows[idx].tabs.is_live(tab, epoch) {
                        self.picture_wanted(event_loop, idx, (tab, epoch), wanted);
                    }
                    return;
                }
                let to_front = matches!(event, EngineEvent::FocusWindow);
                self.windows[idx].engine_event(tab, epoch, event);
                if to_front && self.windows[idx].tabs.has_tab(tab) {
                    self.focus_tab(tab);
                }
                idx
            }
            UserEvent::Capture(tab) => {
                if let Some(w) = self.windows.iter().find(|w| w.tabs.has_tab(tab)) {
                    w.request_redraw();
                }
                return;
            }
            UserEvent::Trouble(message) => {
                // (The reason is in the consoles.)
                let what = message.split(": ").next().unwrap_or_default();
                for w in &mut self.windows {
                    w.show_message(what);
                }
                return;
            }
            UserEvent::Share(event) => {
                let Some(idx) = self.share_event(event) else {
                    return;
                };
                idx
            }
            UserEvent::VideoFrame => {
                self.common.video_frame.store(false, Ordering::Release);
                for w in &mut self.windows {
                    w.video_frame();
                }
                return;
            }
            UserEvent::Download(event) => {
                // The list is shared: one window updates it (and the
                // downloads pages), every window redraws its button.
                let current = self.current;
                if let Some(app) = self.windows.get_mut(current) {
                    app.download_event(&event);
                }
                let finished = !matches!(event, DownloadEvent::Progress { .. });
                for (i, w) in self.windows.iter_mut().enumerate() {
                    if finished && i != current {
                        w.update_downloads_page();
                    }
                    w.request_redraw();
                }
                return;
            }
            UserEvent::Paste(id, text) => {
                let Some(idx) = self.window_index(id) else {
                    return;
                };
                self.tell_elsewhere(idx);
                self.windows[idx].paste_text(&text);
                idx
            }
            UserEvent::Imported(id, applied) => {
                let idx = self.window_index(id).unwrap_or(self.current);
                let Some(app) = self.windows.get_mut(idx) else {
                    return;
                };
                app.finish_import(*applied);
                idx
            }
            UserEvent::Frame(_, FrameEvent::SessionEnding) => {
                // Windows ends Lumen without asking further.
                let windows = std::mem::take(&mut self.windows);
                self.save_session(&windows, false);
                self.windows = windows;
                self.normal.fetcher.save_cookies();
                self.common.downloads.borrow().save();
                // (Or not, if someone cancels it.)
                self.session_look = NextSave(Some(Instant::now() + Duration::from_secs(60)));
                return;
            }
            UserEvent::Frame(id, event) => {
                let Some(idx) = self.window_index(id) else {
                    return;
                };
                self.windows[idx].frame_event(event);
                idx
            }
            UserEvent::Accessibility(id, asked) => {
                let Some(idx) = self.window_index(id) else {
                    return;
                };
                match asked {
                    None => self.windows[idx].a11y_asked(),
                    Some((target, action)) => self.windows[idx].a11y_action(target, action),
                }
                idx
            }
            UserEvent::Preview(id, event) => {
                let Some(idx) = self.window_index(id) else {
                    return;
                };
                self.windows[idx].preview_event(event);
                idx
            }
            UserEvent::Print(id, event) => {
                let Some(idx) = self.window_index(id) else {
                    return;
                };
                self.windows[idx].print_event(event);
                idx
            }
            UserEvent::Notification(id, button) => {
                // The documents and workers hear it through the store; a
                // click also shows the tab that made it.
                let tab = crate::permissions::notification_event(id, button.as_deref());
                let Some(idx) = tab
                    .filter(|_| button.is_some())
                    .and_then(|tab| self.focus_tab(tab))
                else {
                    return;
                };
                idx
            }
            UserEvent::FilterLists => {
                for window in &mut self.windows {
                    window.filter_lists_changed();
                }
                self.current
            }
            UserEvent::ServiceWorker(incognito, request) => {
                let Some(idx) = self.service_worker_request(incognito, request) else {
                    return;
                };
                idx
            }
            UserEvent::SavePdf(id, tab, path) => {
                let Some(idx) = self.window_index(id) else {
                    return;
                };
                self.windows[idx].start_print(tab, false, Some(path));
                idx
            }
            UserEvent::PasswordsFile(id, asked, path) => {
                let Some(idx) = self.window_index(id) else {
                    return;
                };
                self.windows[idx].passwords_file(asked, &path);
                idx
            }
            UserEvent::SavePage(id, req, path) => {
                let Some(idx) = self.window_index(id) else {
                    return;
                };
                self.windows[idx].save_page_to(*req, path);
                idx
            }
        };
        self.after(event_loop, idx);
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        if let Some(picture) = self.picture.as_mut().filter(|p| p.id() == id) {
            let wish = picture.event(event, &*self.common.rasterizer, &*self.common.text);
            if let Some(wish) = wish {
                self.picture_wish(wish);
            }
            return;
        }
        let Some(idx) = self.window_index(id) else {
            return;
        };
        match event {
            WindowEvent::CloseRequested => {
                self.close_window(event_loop, idx);
                return;
            }
            WindowEvent::KeyboardInput { .. } => {
                self.current = idx;
                self.tell_elsewhere(idx);
            }
            WindowEvent::Focused(true) => self.current = idx,
            _ => {}
        }
        self.windows[idx].window_event(event);
        self.after(event_loop, idx);
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let now = Instant::now();
        let windows = &self.windows;
        let exists = |t| windows.iter().any(|w| w.tabs.has_tab(t));
        self.common.shares.borrow().end_lost(exists);
        let mut deadline = self.look_at_picture(now);
        let (mut live, mut live_web) = (0, 0);
        // (Pages in several windows can be connected.)
        if let [only] = &mut self.windows[..] {
            only.tabs.set_kin(Vec::new());
        } else {
            for i in 0..self.windows.len() {
                let others = self.windows.iter().enumerate().filter(|(j, _)| *j != i);
                let kin = others.flat_map(|(_, w)| w.tabs.families()).collect();
                self.windows[i].tabs.set_kin(kin);
            }
        }
        if sys::memory_is_short() {
            self.relieve();
        }
        for w in &mut self.windows {
            deadline = [deadline, w.about_to_wait(now)].into_iter().flatten().min();
            live += w.tabs.live_count() + w.tools.count();
            live_web += w.tabs.live_web_count();
            if let Some(at) = w.tabs.take_freed() {
                self.compaction.follow(at);
            }
        }
        // (The last page did not answer in time.)
        if let Some(idx) = self.windows.iter().position(|w| w.tabs.window_let_go()) {
            self.after(event_loop, idx);
        }
        if let Some(cleanup) = self.compaction.poll(now, live, live_web) {
            if cleanup.trim_text {
                // Every handle trims the one process-wide shape cache.
                lumen_text::LumenTextSystem::new().trim_caches();
            }
            // (It goes through all the heaps: not on this thread.)
            let thread = std::thread::Builder::new().name("lumen-compact".to_owned());
            let _ = thread.spawn(lumen_memory::compact_heaps);
        }
        let session = self.note_session(now);
        match [deadline, self.compaction.deadline(), session]
            .into_iter()
            .flatten()
            .min()
        {
            Some(deadline) => event_loop.set_control_flow(ControlFlow::WaitUntil(deadline)),
            None => event_loop.set_control_flow(ControlFlow::Wait),
        }
    }

    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        self.picture = None;
        let windows = std::mem::take(&mut self.windows);
        self.save_session(&windows, false);
        self.windows = windows;
        for w in &mut self.windows {
            w.tabs.shutdown_all();
        }
        self.windows.clear();
        self.common.downloads.borrow().stop_all();
        // The pages' last handlers and requests.
        farewell::wait(FAREWELL_LIMIT);
        self.normal.fetcher.save_cookies();
        let storages = self.session_storages.take();
        if let (Some(storages), Some(path)) = (storages, SavedStorage::default_path())
            && let Err(e) = SavedStorage::save(&path, &storages)
        {
            eprintln!("lumen: session storage: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What could not be written is written later, also if nothing else
    /// happens: a change was lost when something held the file just then.
    #[test]
    fn a_failed_save_is_tried_again() {
        let start = Instant::now();
        let after = |intervals: u32| start + intervals * SESSION_INTERVAL;
        let mut next = NextSave::default();
        let early = || -> bool { panic!("too early") };
        assert_eq!(next.look(start, early), Some(after(1)));
        assert_eq!(next.look(start, early), Some(after(1)));
        assert_eq!(next.look(after(1), || false), Some(after(2)));
        assert_eq!(next.look(after(2), || true), None);
        assert_eq!(next.look(after(3), early), Some(after(4)));
    }
}
