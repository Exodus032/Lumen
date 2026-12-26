//! The winit application: window, softbuffer surface, input handling,
//! keyboard routing (shortcuts / omnibox / dialog / select list / page), IME,
//! focus, theme, page zoom and drawing (chrome + page + notices + validation
//! bubble + select list + IME preedit + dialog + status bubble + the
//! blinking caret, which is redrawn alone with a damage-only present).
//! Frames that change only the page keep the chrome pixels and redraw and
//! present only the part of the page whose display items changed.

use std::cell::{Cell, RefCell};
use std::num::NonZeroU32;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lumen_common::capture_use;
use lumen_common::forms::SelectedFile;
use lumen_common::prefs::EnginePrefs;

use lumen_common::display::{DisplayItem, DisplayList, FrameBufferMut, RasterParams, Rasterizer};
use lumen_common::msg::{self, EngineEvent, InputEvent, Modifiers, MouseButton, TabId};
use lumen_common::net::Initiator;
use lumen_common::style::{Color, ColorScheme, Cursor};
use lumen_common::text::TextSystem;
use lumen_common::{Error, Point, Rect, Size, Url};
use winit::dpi::{LogicalPosition, LogicalSize};
use winit::event::{ElementState, Ime, KeyEvent, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy};
use winit::keyboard::{ModifiersState, PhysicalKey};
use winit::window::{CursorIcon, Fullscreen, Theme, Window, WindowId};

use crate::ShellDeps;
use crate::autofill::now_secs;
use crate::automation::{self, Command};
use crate::caret::{self, Caret, Overlay, PxRect};
use crate::chrome::{
    self, BarItem, ChromeLayout, ChromeView, DialogHit, DialogLayout, Fonts, Hit, LayoutOptions,
    Mark, TabView,
};
use crate::clipboard::{self, SystemClipboard};
use crate::context_menu::{self, ContextMenu, MenuAction};
use crate::dialog::{Dialog, DialogInput};
use crate::downloads::{
    self, BubbleHit, BubbleLayout, Download, DownloadEvent, DownloadState, Downloads,
};
use crate::files::{self, FileChooser, OsDrop};
use crate::find::{FindBar, FindHit, FindInput, FindLayout};
use crate::frame::{self, CaptionState};
use crate::internal::{self, Applied, BOOKMARKS_URL, ImportRequest, Pages, SETTINGS_URL};
use crate::keys::{self, Action, FindKey, KeyContext, PendingShortcut, Route};
use crate::listing::{self, DOWNLOADS_URL, DownloadRow, HISTORY_URL, ListAction};
use crate::omnibox::{self, Edit, NEW_TAB_URL, Omnibox};
use crate::popup::{PopupGeometry, PopupInput};
use crate::print::{self as printing, ActiveJob, PrintEvent, Printing, Status, Target};
use crate::settings::Settings;
use crate::suggest;
use crate::sys;
use crate::tabs::{OpenMode, Tab, TabManager};
use crate::theme::{self as themes, Theme as ChromeTheme};
use crate::zoom::{ZoomMap, ZoomStep};

// Phase 4 (PLAN.md §10.6): `App` is split by owner; these child modules add
// `impl App` blocks and see its private fields.
#[path = "app_address.rs"]
mod app_address;
#[path = "app_autofill.rs"]
mod app_autofill;
#[path = "app_frame.rs"]
mod app_frame;
#[path = "app_menus.rs"]
mod app_menus;
#[path = "app_permissions.rs"]
mod app_permissions;
#[path = "app_picker.rs"]
mod app_picker;
#[path = "app_settings.rs"]
mod app_settings;
#[path = "app_share.rs"]
mod app_share;
#[path = "app_small.rs"]
mod app_small;
#[path = "app_suggest.rs"]
mod app_suggest;
#[path = "app_windows.rs"]
mod app_windows;

use app_windows::{Browser, Common, Profile, WindowInit, WindowRequest};

/// Cookies as the fetcher takes them (the jar owns the domain rules).
fn cookies_in(cookies: &[lumen_import::Cookie]) -> Vec<lumen_net::CookieIn> {
    cookies
        .iter()
        .map(|c| lumen_net::CookieIn {
            domain: c.host.trim_start_matches('.').to_owned(),
            domain_suffixed: c.host.starts_with('.'),
            path: c.path.clone(),
            name: c.name.clone(),
            value: c.value.clone(),
            expires: c.expires,
            secure: c.secure,
            http_only: c.http_only,
            same_site: c.same_site,
        })
        .collect()
}

/// The pages an import changes, reloaded when it finishes.
fn shows_imported_data(url: &Url) -> bool {
    matches!(url.path(), "settings" | "bookmarks") && url.scheme() == "about"
}

/// A loaded page that painted no text, no image and no form widget: JS-only
/// sites serve an empty shell, so the window would otherwise be a blank white
/// rectangle. (A page whose text control has focus is never "nothing".)
fn rendered_nothing(frame: &lumen_common::msg::Frame) -> bool {
    !frame.display_list.items.iter().any(|item| match item {
        DisplayItem::Glyphs { glyphs, .. } => !glyphs.is_empty(),
        DisplayItem::Image { .. }
        | DisplayItem::Video { .. }
        | DisplayItem::Frame { .. }
        | DisplayItem::TiledImage { .. }
        | DisplayItem::PushMask { .. }
        | DisplayItem::PushMaskLayers { .. }
        | DisplayItem::PushGradientMask { .. }
        | DisplayItem::Icon { .. }
        | DisplayItem::BoxShadow { .. }
        | DisplayItem::Gradient { .. } => true,
        _ => false,
    })
}

/// Wheel scroll per line ("notch"), CSS px.
const LINE_SCROLL: f32 = 100.0;
/// How often the pointer is read while an OS file drag is over the window
/// (no pointer moves arrive meanwhile): the page's `dragover` cadence.
const OS_DRAG_POLL: Duration = Duration::from_millis(50);
/// How long pages may not lock the pointer again after Escape (Chrome).
const POINTER_LOCK_BAR: Duration = Duration::from_millis(1250);

/// A page holds the pointer (`requestPointerLock`).
struct PointerLock {
    tab: TabId,
    /// It wants the movement without the system's acceleration.
    unadjusted: bool,
}

/// How long the zoom bubble stays after a zoom change (longer while hovered).
const ZOOM_BUBBLE_TIME: Duration = Duration::from_secs(2);

/// How long [`App::show_message`] shows a message.
const MESSAGE_TIME: Duration = Duration::from_secs(15);
/// How long the downloads bubble opened by a new download stays.
const DOWNLOADS_BUBBLE_TIME: Duration = Duration::from_secs(5);
/// Interactive resizing: the viewport request to the tab engine is coalesced
/// to at most one per this interval (one 60 Hz frame), always with the latest
/// size, so a burst of `WM_SIZE`s cannot flood the engine with relayouts.
const VIEWPORT_INTERVAL: Duration = Duration::from_millis(16);
/// The last frame's pixels are kept this long after the last size change:
/// while a drag lasts each intermediate size presents a stretched copy
/// immediately; the buffer follows the engine's own layout frame.
const RESIZE_SETTLE: Duration = Duration::from_millis(300);
/// Keys held down whose press went to the page (their release follows).
const MAX_KEYS_DOWN: usize = 16;
/// From an engine shutting down to the heap compaction after it.
const COMPACT_DELAY: Duration = Duration::from_secs(2);
const DEFAULT_SIZE: (u32, u32) = (1280, 800);

/// Events posted to the winit loop from other threads.
#[derive(Debug)]
pub enum UserEvent {
    /// Engine event tagged with tab and engine epoch (routed to the window
    /// holding the tab).
    Engine(TabId, u64, EngineEvent),
    /// Clipboard text fetched for a paste into a field of that window.
    Paste(WindowId, String),
    /// A finished `about:import` run started in that window.
    Imported(WindowId, Box<Applied>),
    /// Non-client input seen by that window's subclass (frameless window).
    Frame(WindowId, frame::FrameEvent),
    /// The Save As dialog of that window chose where to save a page.
    SavePage(WindowId, Box<msg::DownloadRequest>, std::path::PathBuf),
    /// A media surface presented a new frame or controls state (coalesced:
    /// posted at most once per trailing edge of the flag).
    VideoFrame,
    /// A tab started or stopped using a camera or microphone
    /// (`capture_use`).
    Capture(TabId),
    /// Something outside of any page does not work (`lumen_common::trouble`).
    Trouble(String),
    /// Screen sharing: from its worker threads and sources (`app_share.rs`).
    Share(app_share::ShareEvent),
    /// One line of the test-only stdin automation channel
    /// (`LUMEN_AUTOMATION=1`; see `automation.rs`).
    Automation(automation::Command),
    /// Progress or outcome of a download worker.
    Download(DownloadEvent),
    /// The print dialog or a print worker of that window reports.
    Print(WindowId, PrintEvent),
    /// A notification was clicked (which button: empty for none) or closed
    /// (`None`) by the user (posted from WinRT threads; see `permissions.rs`).
    Notification(u64, Option<String>),
    /// A service worker of the normal or (`true`) the incognito profile asks
    /// for something.
    ServiceWorker(bool, ServiceWorkerRequest),
}

/// What a service worker wants of the browser.
#[derive(Debug)]
pub enum ServiceWorkerRequest {
    Notification(lumen_common::permissions::NotificationAction),
    /// `clients.openWindow()`: the request's number and the address.
    Open(u32, Url),
    /// `client.focus()`.
    Focus(TabId),
}

/// Command-line options: `lumen [--size=WxH] [--position=X,Y] [--headless]
/// [url…]`.
#[derive(Debug, Default, PartialEq)]
pub struct Options {
    pub size: Option<(u32, u32)>,
    /// Outer window position in physical desktop pixels (e.g. to open on
    /// a secondary monitor).
    pub position: Option<(i32, i32)>,
    /// `--headless`: the window exists (rendering, automation and captures
    /// work as usual) but is never shown: DWM-cloaked, no taskbar button,
    /// never activated.
    pub headless: bool,
    pub urls: Vec<String>,
}

impl Options {
    pub fn parse(args: Vec<String>) -> Options {
        let mut opts = Options::default();
        for arg in args {
            if let Some(size) = arg.strip_prefix("--size=") {
                opts.size = size
                    .split_once(['x', 'X'])
                    .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
                    .filter(|&(w, h): &(u32, u32)| w > 0 && h > 0);
            } else if let Some(pos) = arg.strip_prefix("--position=") {
                opts.position = pos
                    .split_once(',')
                    .and_then(|(x, y)| Some((x.trim().parse().ok()?, y.trim().parse().ok()?)));
            } else if arg == "--headless" {
                opts.headless = true;
            } else {
                opts.urls.push(arg);
            }
        }
        opts
    }
}

pub fn run(deps: ShellDeps, args: Vec<String>) -> lumen_common::Result<()> {
    let options = Options::parse(args);
    let event_loop = EventLoop::<UserEvent>::with_user_event()
        .build()
        .map_err(|e| Error::Other(format!("event loop: {e}")))?;
    let proxy = Arc::new(Mutex::new(event_loop.create_proxy()));
    // Test-only: line commands from stdin, posted into the winit loop. The
    // channel does not exist unless the variable is set (see `automation.rs`).
    if automation_enabled() {
        let p = proxy.clone();
        std::thread::Builder::new()
            .name("lumen-automation".into())
            .spawn(move || {
                use std::io::BufRead;
                for line in std::io::stdin().lock().lines() {
                    let Ok(line) = line else { break };
                    let line = line.trim();
                    if line.is_empty() || line.starts_with('#') {
                        continue;
                    }
                    match automation::parse(line) {
                        Ok(cmd) => {
                            let sent = p
                                .lock()
                                .map(|p| p.send_event(UserEvent::Automation(cmd)).is_ok())
                                .unwrap_or(false);
                            if !sent {
                                break;
                            }
                        }
                        Err(e) => eprintln!("lumen-automation: {e}"),
                    }
                }
            })
            .ok();
    }
    let mut browser = Browser::new(deps, proxy, options);
    event_loop
        .run_app(&mut browser)
        .map_err(|e| Error::Other(format!("event loop: {e}")))
}

struct Gfx {
    window: Rc<Window>,
    surface: softbuffer::Surface<Rc<Window>, Rc<Window>>,
    _context: softbuffer::Context<Rc<Window>>,
    size: (u32, u32),
}

/// One browser window: its tab strip, omnibox, find bars, overlays and
/// drawing. The profile's stores (fetcher, pages, history, script engine)
/// and the downloads and zoom levels are shared with the other windows
/// ([`Browser`] owns them all).
struct App {
    text: Arc<dyn TextSystem>,
    rasterizer: Arc<dyn Rasterizer>,
    pages: Arc<Pages>,
    /// The cookie jar behind `pages`, saved on exit.
    fetcher: Arc<lumen_net::NetFetcher>,
    /// The profile's script engine (site storage for "Clear browsing data").
    script: Option<Arc<lumen_script::ScriptEngine>>,
    /// An incognito window: own in-memory profile, dark chrome, no session
    /// or history writes.
    incognito: bool,
    proxy: Arc<Mutex<EventLoopProxy<UserEvent>>>,
    tabs: TabManager,
    options: Options,
    /// What the window opens with (taken by `start`).
    init: Option<WindowInit>,
    /// Window operations for the [`Browser`] (new/close window, tear-off).
    requests: Vec<WindowRequest>,
    /// The user cleared the sites' data: every window of the profile forgets
    /// its tabs' `sessionStorage`.
    sessions_cleared: bool,
    /// A left press on a tab: dragging it reorders the strip, dropping it
    /// away from the strip moves it to a new window.
    tab_drag: Option<TabDrag>,
    /// Bookmarks changed here: the other windows refresh their bars.
    bookmarks_changed: bool,
    gfx: Option<Gfx>,
    fonts: Fonts,
    omnibox: Omnibox,
    modifiers: ModifiersState,
    scale: f64,
    /// Pointer position in window CSS px.
    pointer: Option<Point>,
    /// Automation (`LUMEN_AUTOMATION=1`): print when the active load ends.
    automation_wait_load: bool,
    /// Automation: path to write with the next completed frame.
    automation_capture: Option<String>,
    hover: Hit,
    /// Chrome element under the last button press.
    pressed: Hit,
    /// A button went down on the page (its release goes to the page too).
    page_pressed: bool,
    pointer_in_page: bool,
    omnibox_drag: bool,
    cursor_icon: CursorIcon,
    /// The tab whose page holds the pointer.
    pointer_lock: Option<PointerLock>,
    /// Until when pages may not have it again: the user just took it back.
    pointer_lock_barred: Option<Instant>,
    /// The page hides the pointer (`cursor: none`).
    cursor_hidden: bool,
    window_title: String,
    viewport_dirty: bool,
    blank: DisplayList,
    /// JavaScript is on (`EngineServices.script` is set).
    js_enabled: bool,
    /// The window has OS keyboard focus.
    window_focused: bool,
    /// Physical keys whose `KeyDown` went to the page; their `KeyUp` does too.
    keys_down: Vec<PhysicalKey>,
    /// Shortcuts whose keydown went to the page first, waiting for the
    /// engine's `KeyUnhandled` (the page did not cancel them), oldest first.
    pending_shortcuts: Vec<PendingShortcut>,
    /// What the next `render` must redraw (set by the request functions).
    redraw: Cell<Redraw>,
    /// The presented frame drew an overlay (select list, IME composition)
    /// over the chrome rows, so the next frame must redraw the chrome.
    overlay_on_chrome: bool,
    /// The active page's display list as last rasterized into the buffer
    /// (shares the tab's `Arc`), and how: the base for page-only damage.
    page_shown: Option<(Arc<DisplayList>, PageShown)>,
    /// Serials of the video items in the last rasterized list, in item
    /// order, and their rects: a frame change damages only those rects.
    video_shown: Vec<VideoShown>,
    /// Frame indices of the animated images in the last rasterized list, in
    /// item order: the next frame damages only those rects.
    image_shown: Vec<ImageShown>,
    /// Serials and rects of the embedded frames in the last rasterized list:
    /// a child repaint damages only its iframe content box.
    frame_shown: Vec<FrameShown>,
    /// `LUMEN_TRACE_FRAMES`: per-key latency report on stderr.
    trace: Option<FrameTrace>,
    /// Blink state of the active tab's caret.
    caret: Caret,
    /// The caret's pixels in the window buffer.
    overlay: Overlay,
    /// IME composition string and cursor byte offset of a shell field (the
    /// find bar), shown at the caret; page fields compose in the page.
    preedit: Option<(String, Option<usize>)>,
    /// An IME composition was sent to the page and not yet ended.
    page_composing: bool,
    /// Last `set_ime_allowed` sent to the window.
    ime_allowed: bool,
    /// Last IME cursor area sent (window CSS px).
    ime_area: Option<Rect>,
    /// A left press started inside the select list (its release chooses).
    popup_pressed: bool,
    /// The open date/time/color picker.
    picker: Option<app_picker::OpenPicker>,
    /// The open context menu (right click on the page).
    context_menu: Option<ContextMenu>,
    /// A left press started inside the context menu (its release chooses).
    menu_pressed: bool,
    /// A press closed the context menu: swallow its release too.
    menu_swallow_release: bool,
    /// The active tab's find bar field has keyboard focus (while it is open).
    find_focus: bool,
    /// The find bar part under the pointer.
    find_hover: Option<FindHit>,
    /// A left press started on this find bar part (a field press drags the
    /// selection; a button acts on release over it).
    find_pressed: Option<FindHit>,
    /// Per-host page zoom (percent; `Settings::page_zoom` elsewhere), shared
    /// by every window.
    zoom_map: Rc<RefCell<ZoomMap>>,
    /// The zoom bubble is shown until this time (extended while hovered).
    zoom_bubble: Option<Instant>,
    /// A message in the place of the status bubble, until then.
    message: Option<(String, Instant)>,
    /// The pointer is on the zoom bubble's `Reset` button.
    zoom_reset_hover: bool,
    /// A press on the zoom bubble: swallow its release.
    zoom_pressed: bool,
    /// Ctrl+wheel pixel deltas not yet worth a zoom step.
    zoom_wheel: f64,
    /// Site permission prompts of this window's tabs.
    prompts: app_permissions::PromptUi,
    /// Pickers for what pages may see, and everything they see now.
    sharing: app_share::ShareUi,
    shares: Rc<RefCell<app_share::Shares>>,
    /// Autofill suggestion list and "Save password?" bubble.
    autofill: app_autofill::AutofillUi,
    /// "Save address?" offers.
    addresses: app_address::AddressUi,
    /// The omnibox's list.
    suggest: app_suggest::SuggestUi,
    /// The profile's autocomplete entries and saved passwords.
    autofill_stores: Arc<crate::autofill::Stores>,
    /// F11 borderless fullscreen.
    fullscreen: bool,
    /// A page's small window (`app_small`).
    small: bool,
    /// This session's downloads (every window's).
    downloads: Rc<RefCell<Downloads>>,
    /// The downloads bubble is open.
    downloads_open: bool,
    /// When the bubble opened by a new download closes (kept while
    /// hovered); `None` when opened from the toolbar button.
    downloads_close_at: Option<Instant>,
    /// The bubble part under the pointer.
    downloads_hover: Option<BubbleHit>,
    /// A press on this bubble part (its release acts when still over it).
    downloads_pressed: Option<BubbleHit>,
    /// How far the tab strip is scrolled, and the tab and strip that was
    /// last brought into view ([`App::show_active_tab`]).
    tab_scroll: f32,
    tab_shown: (Option<TabId>, usize, f32),
    /// Current user settings (`settings.tsv`); changed via `apply_settings`.
    settings: Settings,
    /// Engine preferences shared with every engine (`EngineServices::prefs`).
    prefs: Arc<EnginePrefs>,
    /// The resolved chrome theme (from `settings.theme` and `os_scheme`).
    theme: ChromeTheme,
    /// The OS app theme (light/dark), followed by `ThemeId::System`.
    os_scheme: ColorScheme,
    /// The window is maximized (frameless: restore glyph, no resize edges).
    maximized: bool,
    /// Bookmarks-bar items while the bar is shown.
    bar_items: Vec<BarItem>,
    /// Page zoom factor (`Settings::page_zoom`): a document CSS px is
    /// `page_zoom` window CSS px; chrome is not zoomed.
    page_zoom: f32,
    /// Hit regions last handed to the frame (`frame::set_regions`).
    hit_regions: frame::HitRegions,
    /// Old window size of a size change whose resized buffer has not been
    /// presented yet (set by `Resized`/`ScaleFactorChanged`, consumed by
    /// `render` to keep the previous frame's pixels).
    resize_from: Option<(u32, u32)>,
    /// When the last window size change arrived; the resize cache lives
    /// `RESIZE_SETTLE` past it.
    resize_at: Option<Instant>,
    /// The last fully rasterized window frame, kept across an OS resize so an
    /// intermediate size can be presented stretched without a relayout.
    resize_cache: Option<ResizeFrame>,
    /// The buffer holds a stretched copy of `resize_cache`, not the current
    /// document: the next engine frame must raster the page.
    resize_stretched: bool,
    /// The softbuffer surface has been given a size: only then may its
    /// buffer be read (`buffer_mut` panics before the first `resize`).
    surface_ready: bool,
    /// Last time the viewport was sent to the active engine (see
    /// `VIEWPORT_INTERVAL`).
    viewport_sent_at: Option<Instant>,
    /// Test automation `resize-drag` state and per-step latency samples.
    resize_drag: Option<ResizeDrag>,
    /// The file chooser (native dialog, or automation `choose-files`).
    file_chooser: FileChooser,
    /// The print job and the print status bubble.
    printing: Printing,
    /// Files dragged from the OS over the window.
    os_drop: OsDrop,
}

impl App {
    /// A window of `profile` (not shown until [`App::start`]).
    fn new(
        common: &Common,
        profile: Profile,
        settings: Settings,
        options: Options,
        init: WindowInit,
    ) -> App {
        let theme = if profile.incognito {
            themes::incognito()
        } else {
            themes::resolve(settings.theme, ColorScheme::Light)
        };
        profile.pages.set_theme(theme.clone());
        let (w, h) = options.size.unwrap_or(DEFAULT_SIZE);
        let small = matches!(init, WindowInit::Small(_));
        // Until the window exists: the chrome as laid out at this width
        // (bookmarks bar included), page zoom applied.
        let chrome_h = ChromeLayout::new(
            w as f32,
            1,
            &LayoutOptions {
                bookmarks_bar: settings.show_bookmarks_bar.then_some(0),
                downloads: false,
                incognito: profile.incognito,
                shares: common.shares.borrow().count(),
                tab_scroll: 0.0,
                offers: 0,
                small,
            },
        )
        .height;
        let zoom = settings.zoom_factor();
        let viewport = Size::new(w as f32 / zoom, (h as f32 - chrome_h).max(0.0) / zoom);
        let mut tabs = TabManager::new(
            profile.spawner,
            common.deliver.clone(),
            profile.history,
            Arc::new(SystemClipboard),
            viewport,
            zoom,
        );
        if !options.headless && !automation_enabled() {
            tabs.set_launcher(crate::sys::launch);
        }
        if small {
            tabs.set_small();
        }
        let pages = Arc::clone(&profile.pages);
        let incognito = profile.incognito;
        tabs.set_history_sink(Box::new(move |history, page| {
            if page.path() == "history" {
                pages.set_history(history.entries());
            } else if !incognito {
                pages.set_top_sites(suggest::top_sites(history.entries(), now_secs()));
            }
        }));
        App {
            text: Arc::clone(&common.text),
            rasterizer: Arc::clone(&common.rasterizer),
            pages: profile.pages,
            fetcher: profile.fetcher,
            script: profile.script,
            incognito: profile.incognito,
            proxy: Arc::clone(&common.proxy),
            tabs,
            options,
            init: Some(init),
            requests: Vec::new(),
            sessions_cleared: false,
            tab_drag: None,
            bookmarks_changed: false,
            gfx: None,
            fonts: Fonts::default(),
            omnibox: Omnibox::new(),
            modifiers: ModifiersState::empty(),
            scale: 1.0,
            pointer: None,
            automation_wait_load: false,
            automation_capture: None,
            hover: Hit::None,
            pressed: Hit::None,
            page_pressed: false,
            pointer_in_page: false,
            omnibox_drag: false,
            cursor_icon: CursorIcon::Default,
            pointer_lock: None,
            pointer_lock_barred: None,
            cursor_hidden: false,
            window_title: String::new(),
            viewport_dirty: false,
            blank: DisplayList::new(Size::ZERO, Color::WHITE),
            js_enabled: common.js_enabled,
            window_focused: false,
            keys_down: Vec::new(),
            pending_shortcuts: Vec::new(),
            redraw: Cell::new(Redraw::None),
            overlay_on_chrome: false,
            page_shown: None,
            video_shown: Vec::new(),
            image_shown: Vec::new(),
            frame_shown: Vec::new(),
            trace: std::env::var_os("LUMEN_TRACE_FRAMES").map(|_| FrameTrace::default()),
            caret: Caret::default(),
            overlay: Overlay::default(),
            preedit: None,
            page_composing: false,
            ime_allowed: false,
            ime_area: None,
            popup_pressed: false,
            picker: None,
            context_menu: None,
            menu_pressed: false,
            menu_swallow_release: false,
            find_focus: false,
            find_hover: None,
            find_pressed: None,
            zoom_map: Rc::clone(&common.zoom_map),
            zoom_bubble: None,
            message: None,
            zoom_reset_hover: false,
            zoom_pressed: false,
            zoom_wheel: 0.0,
            prompts: app_permissions::PromptUi::default(),
            sharing: app_share::ShareUi::default(),
            shares: Rc::clone(&common.shares),
            autofill: app_autofill::AutofillUi::default(),
            addresses: app_address::AddressUi::default(),
            suggest: app_suggest::SuggestUi::default(),
            autofill_stores: profile.autofill,
            fullscreen: false,
            small,
            downloads: Rc::clone(&common.downloads),
            downloads_open: false,
            downloads_close_at: None,
            downloads_hover: None,
            downloads_pressed: None,
            tab_scroll: 0.0,
            tab_shown: (None, 0, 0.0),
            settings,
            prefs: Arc::clone(&common.prefs),
            theme,
            os_scheme: ColorScheme::Light,
            maximized: false,
            bar_items: Vec::new(),
            page_zoom: zoom,
            hit_regions: frame::HitRegions::default(),
            resize_from: None,
            resize_at: None,
            resize_cache: None,
            resize_stretched: false,
            surface_ready: false,
            viewport_sent_at: None,
            resize_drag: None,
            file_chooser: FileChooser::default(),
            printing: Printing::default(),
            os_drop: OsDrop::default(),
        }
    }

    /// The default zoom level (percent) for hosts without their own.
    fn default_zoom(&self) -> u16 {
        (self.settings.zoom_factor() * 100.0).round() as u16
    }

    /// The zoom level (percent) of the active tab's host.
    fn active_zoom(&self) -> u16 {
        let default = self.default_zoom();
        self.tabs
            .active()
            .map_or(default, |t| self.zoom_map.borrow().get(t.url(), default))
    }

    /// Apply the active tab's host level (after tab switches, navigations,
    /// zoom and settings changes; checked once per event batch).
    pub(super) fn sync_zoom(&mut self) {
        self.set_page_zoom(f32::from(self.active_zoom()) / 100.0);
    }

    /// Ctrl+= / Ctrl+- / Ctrl+0 / Ctrl+wheel / `Reset`: change the active
    /// tab's host level and show the zoom bubble.
    fn zoom(&mut self, step: ZoomStep) {
        let Some(url) = self.tabs.active().map(|t| t.url().clone()) else {
            return;
        };
        let default = self.default_zoom();
        let level = self.zoom_map.borrow_mut().apply(&url, step, default);
        if automation_enabled() {
            eprintln!("lumen-zoom: {level}");
        }
        self.sync_zoom();
        self.zoom_bubble = Some(Instant::now() + ZOOM_BUBBLE_TIME);
        self.request_redraw();
    }

    /// Where the zoom bubble is drawn and its level label, while shown.
    fn zoom_bubble_layout(&self) -> Option<(chrome::ZoomBubbleLayout, String)> {
        self.zoom_bubble?;
        let (label, label_w, reset_w) =
            chrome::ZoomBubbleLayout::measure(self.active_zoom(), &*self.text, &self.fonts);
        let layout = self.layout();
        Some((
            chrome::ZoomBubbleLayout::new(layout.omnibox, layout.width, label_w, reset_w),
            label,
        ))
    }

    /// A mouse button over the zoom bubble; returns whether it was consumed
    /// (a left press on `Reset` resets the level).
    fn zoom_button(&mut self, state: ElementState, button: winit::event::MouseButton) -> bool {
        if state == ElementState::Released {
            return std::mem::take(&mut self.zoom_pressed);
        }
        let (Some((layout, _)), Some(p)) = (self.zoom_bubble_layout(), self.pointer) else {
            return false;
        };
        if !layout.rect.contains(p) {
            return false;
        }
        if button == winit::event::MouseButton::Left && layout.reset.contains(p) {
            self.zoom(ZoomStep::Reset);
        }
        self.zoom_pressed = true;
        true
    }

    /// Say `text` at the bottom of the window for a while, after what is said
    /// there already.
    pub(crate) fn show_message(&mut self, text: &str) {
        let text = match self.message.take() {
            Some((before, _)) => format!("{before}; {text}"),
            None => text.to_owned(),
        };
        self.message = Some((text, Instant::now() + MESSAGE_TIME));
        self.request_redraw();
    }

    fn expire_message(&mut self, now: Instant) {
        if self.message.as_ref().is_some_and(|(_, end)| *end <= now) {
            self.message = None;
            self.request_redraw();
        }
    }

    /// Hide the zoom bubble once its time is up (kept while hovered).
    fn expire_zoom_bubble(&mut self, now: Instant) {
        let Some(deadline) = self.zoom_bubble else {
            return;
        };
        if now < deadline {
            return;
        }
        let hovered = self
            .zoom_bubble_layout()
            .zip(self.pointer)
            .is_some_and(|((l, _), p)| l.rect.contains(p));
        if hovered {
            self.zoom_bubble = Some(now + ZOOM_BUBBLE_TIME);
        } else {
            self.zoom_bubble = None;
            self.zoom_reset_hover = false;
            self.request_redraw();
        }
    }

    /// Save `req` (any tab): a unique file in the download directory,
    /// written (and fetched, without a body) on a worker thread through the
    /// engines' fetcher; the bubble opens for a few seconds.
    fn start_download(&mut self, req: &msg::DownloadRequest) {
        let Some(dir) = downloads::download_dir(|k| std::env::var_os(k)) else {
            eprintln!("lumen: download: no download directory");
            return;
        };
        let job = self.downloads.borrow_mut().start(req, &dir);
        self.run_download(job);
    }

    /// Run a download job on a worker thread (listed, bubble shown).
    fn run_download(&mut self, job: downloads::Job) {
        if automation_enabled() {
            eprintln!("lumen-download: started {}", job.path.display());
        }
        self.update_downloads_page();
        let fetcher: Arc<dyn lumen_common::net::Fetcher> = self.pages.clone();
        let proxy = Arc::clone(&self.proxy);
        let spawned = std::thread::Builder::new()
            .name("lumen-download".into())
            .spawn(move || {
                let report = |event| {
                    if let Ok(p) = proxy.lock() {
                        let _ = p.send_event(UserEvent::Download(event));
                    }
                };
                downloads::run(job, &*fetcher, &report);
            });
        if let Err(e) = spawned {
            eprintln!("lumen: download: {e}");
        }
        self.downloads_open = true;
        self.downloads_close_at = Some(Instant::now() + DOWNLOADS_BUBBLE_TIME);
        self.request_redraw();
    }

    /// Ctrl+S: save the active page ("Webpage, HTML only"). `to`: the
    /// automation path; otherwise the native Save As dialog asks on a helper
    /// thread (its answer comes back as `UserEvent::SavePage`). Automation
    /// runs never open the dialog.
    fn save_page(&mut self, to: Option<std::path::PathBuf>) {
        let Some(req) = self
            .tabs
            .active()
            .filter(|t| t.url().as_str() != NEW_TAB_URL)
            .map(|t| downloads::save_page_request(t.url(), t.display_title()))
        else {
            return;
        };
        if let Some(path) = to {
            self.save_page_to(req, path);
            return;
        }
        self.save_as(req, ("Webpage, HTML only", "*.html"));
    }

    /// Ask on a helper thread where to save `req` (`filter`: the kind of file
    /// the dialog names).
    fn save_as(&mut self, req: msg::DownloadRequest, filter: (&'static str, &'static str)) {
        if automation_enabled() {
            eprintln!("lumen-save-page: dialog {}", req.filename);
            return;
        }
        let owner = self
            .gfx
            .as_ref()
            .map_or(0, |g| sys::window_handle(&g.window));
        let id = self.window_id();
        let proxy = Arc::clone(&self.proxy);
        let spawned = std::thread::Builder::new()
            .name("lumen-save-as".into())
            .spawn(move || {
                let dir = downloads::download_dir(|k| std::env::var_os(k));
                if let Some(path) =
                    sys::pick_save_path(owner, dir.as_deref(), &req.filename, filter)
                    && let Ok(p) = proxy.lock()
                {
                    let _ = p.send_event(UserEvent::SavePage(id, Box::new(req), path));
                }
            });
        if let Err(e) = spawned {
            eprintln!("lumen: save page: {e}");
        }
    }

    /// Write the page of `req` to `path` (a download job: listed and shown
    /// in the bubble like any download).
    fn save_page_to(&mut self, req: msg::DownloadRequest, path: std::path::PathBuf) {
        if automation_enabled() {
            eprintln!("lumen-save-page: {}", path.display());
        }
        let job = self.downloads.borrow_mut().start_at(&req, path);
        self.run_download(job);
    }

    /// This window's id (a dummy before it exists).
    fn window_id(&self) -> WindowId {
        self.gfx
            .as_ref()
            .map_or_else(WindowId::dummy, |g| g.window.id())
    }

    /// Ctrl+Shift+Delete: the "Clear browsing data" section of the settings
    /// page, in the tab already showing settings or a new one.
    fn open_clear_data(&mut self) {
        let url = Url::parse(&format!("{SETTINGS_URL}#clear")).expect("static URL");
        let open = self
            .tabs
            .tabs()
            .iter()
            .position(|t| app_settings::is_settings_page(t.url()));
        self.find_focus = false;
        self.omnibox.blur();
        match open {
            Some(idx) => {
                self.activate(idx);
                self.tabs.navigate(url);
            }
            None => {
                self.tabs
                    .open_tab(url, OpenMode::Foreground, None, Instant::now());
            }
        }
        self.request_redraw();
    }

    /// Ctrl+Shift+B: show or hide the bookmarks bar (a saved setting, so
    /// every window follows).
    fn toggle_bookmarks_bar(&mut self) {
        let mut new = self.settings.clone();
        new.show_bookmarks_bar = !new.show_bookmarks_bar;
        if let Some(path) = Settings::default_path()
            && let Err(e) = new.save(&path)
        {
            eprintln!("lumen: settings: {e}");
        }
        self.apply_settings(new);
    }

    /// Ctrl+Shift+PageUp/PageDown: move the active tab one place.
    fn move_active_tab(&mut self, right: bool) {
        let from = self.tabs.active_index();
        let to = if right {
            from + 1
        } else {
            match from.checked_sub(1) {
                Some(to) => to,
                None => return,
            }
        };
        if self.tabs.move_tab(from, to) {
            self.request_redraw();
        }
    }

    /// Ctrl+H / Ctrl+J: switch to a tab showing `page` (`about:history`,
    /// `about:downloads`), else open it in a new foreground tab.
    fn open_list_page(&mut self, page: &str) {
        let url = Url::parse(page).expect("static URL");
        let open = self
            .tabs
            .tabs()
            .iter()
            .position(|t| t.url().scheme() == "about" && t.url().path() == url.path());
        match open {
            Some(idx) => self.activate(idx),
            None => {
                self.find_focus = false;
                self.omnibox.blur();
                self.tabs
                    .open_tab(url, OpenMode::Foreground, None, Instant::now());
                self.request_redraw();
            }
        }
    }

    /// Ctrl+D / the omnibox star: bookmark the active page or remove its
    /// bookmark (the bar and open `about:bookmarks` pages follow).
    fn toggle_bookmark(&mut self) {
        let Some((url, title)) = self
            .tabs
            .active()
            .filter(|t| t.url().as_str() != NEW_TAB_URL)
            .map(|t| (t.url().to_string(), t.display_title().to_owned()))
        else {
            return;
        };
        self.pages.toggle_bookmark(&url, &title);
        self.bookmarks_changed = true;
        self.refresh_bar_items();
        self.tabs.reload_where(|t| {
            t.is_live() && t.url().scheme() == "about" && t.url().path() == "bookmarks"
        });
        self.request_redraw();
    }

    /// The page in tab `editor` changed the bookmarks: the bar, the star, other
    /// windows and the other pages showing them follow.
    fn bookmarks_edited(&mut self, editor: TabId) {
        self.bookmarks_changed = true;
        self.refresh_bar_items();
        self.tabs.reload_where(|t| {
            t.id() != editor
                && t.is_live()
                && t.url().scheme() == "about"
                && t.url().path() == "bookmarks"
        });
    }

    /// The star: `Some(bookmarked)` for the active page unless the omnibox
    /// is being edited or it is the new-tab page.
    fn star_state(&self) -> Option<bool> {
        let t = self.tabs.active()?;
        if self.omnibox.is_focused() || t.url().as_str() == NEW_TAB_URL {
            return None;
        }
        Some(self.pages.is_bookmarked(t.url().as_str()))
    }

    /// An `OpenUrl` to an `about:history` / `about:downloads` action URL
    /// from `tab` (engine `epoch`): applied only from internal documents
    /// (like settings forms), dropped from anything else; searches and
    /// plain renders pass. `true` = consumed.
    fn list_request(&mut self, tab: TabId, epoch: u64, url: &Url, post: bool) -> bool {
        if !listing::is_list_page(url) {
            return false;
        }
        let Some(action) = listing::parse_action(url) else {
            return false;
        };
        if post || !self.tabs.is_internal(tab, epoch) {
            return true;
        }
        let rerender = match action {
            ListAction::RemoveHistory { url, q } => {
                self.forget_page(&url);
                Some(listing::history_url(&q))
            }
            ListAction::ClearHistory => {
                self.tabs.history_mut().clear();
                self.sweep_icons();
                Some(listing::history_url(""))
            }
            ListAction::RemoveBookmark { url, q } => {
                self.pages.remove_bookmark(&url);
                self.bookmarks_edited(tab);
                Some(listing::bookmarks_url(&q))
            }
            ListAction::EditBookmark { url, title, to, q } => {
                // (What is typed there is typed as in the omnibox; what is no
                // address leaves the old one.)
                let to = omnibox::input_url(&to).map_or_else(|| url.clone(), String::from);
                self.pages.edit_bookmark(&url, &title, &to);
                self.bookmarks_edited(tab);
                Some(listing::bookmarks_url(&q))
            }
            ListAction::ShowDownload(id) => {
                if let Some(d) = self.downloads.borrow().items().iter().find(|d| d.id == id) {
                    downloads::show_in_folder(&d.path);
                }
                None
            }
            ListAction::ClearDownloads => {
                self.downloads.borrow_mut().clear_finished();
                self.update_downloads_page();
                None
            }
        };
        if let Some(url) = rerender {
            // Other history pages show the change too; the submitting one
            // loads in place of its entry.
            self.tabs.reload_where(|t| {
                t.id() != tab
                    && t.is_live()
                    && t.url().scheme() == "about"
                    && t.url().path() == "history"
            });
            let replace = EngineEvent::OpenUrl {
                url,
                disposition: msg::Disposition::CurrentTabReplace,
                post: None,
                initiator: Initiator::Browser,
            };
            self.tabs.handle_event(tab, epoch, replace, Instant::now());
        }
        self.request_redraw();
        true
    }

    /// Hand the downloads to `about:downloads` and reload the tabs showing
    /// it (after a download starts, ends or the list is cleared).
    fn update_downloads_page(&mut self) {
        let rows = self
            .downloads
            .borrow()
            .items()
            .iter()
            .rev()
            .map(|d| DownloadRow {
                id: d.id,
                name: d.name.clone(),
                path: d.path.clone(),
                status: d.status_text(),
                complete: d.state == DownloadState::Complete,
            })
            .collect();
        self.pages.set_downloads(rows);
        self.tabs.reload_where(|t| {
            t.is_live() && t.url().scheme() == "about" && t.url().path() == "downloads"
        });
    }

    /// A worker's report: update the list (and the button's ring).
    fn download_event(&mut self, event: &DownloadEvent) {
        let mut list = self.downloads.borrow_mut();
        let Some(d) = list.update(event) else {
            return;
        };
        if automation_enabled() {
            let path = d.path.display();
            match event {
                DownloadEvent::Complete { bytes, .. } => {
                    eprintln!("lumen-download: complete {path} {bytes}");
                }
                DownloadEvent::Failed { reason, .. } => {
                    eprintln!("lumen-download: failed {path} {reason}");
                }
                DownloadEvent::Canceled { .. } => {
                    eprintln!("lumen-download: failed {path} Canceled");
                }
                DownloadEvent::Progress { .. } => {}
            }
        }
        drop(list);
        if !matches!(event, DownloadEvent::Progress { .. }) {
            self.update_downloads_page();
        }
        self.request_redraw();
    }

    /// Where the downloads bubble is drawn, while open.
    fn downloads_layout(&self) -> Option<BubbleLayout> {
        if !self.downloads_open {
            return None;
        }
        let layout = self.layout();
        Some(BubbleLayout::new(
            layout.downloads?,
            layout.width,
            self.downloads.borrow().items().len(),
        ))
    }

    fn close_downloads(&mut self) {
        if self.downloads_open {
            self.downloads_open = false;
            self.downloads_close_at = None;
            self.downloads_hover = None;
            self.request_redraw();
        }
    }

    /// The toolbar button: open (until dismissed) or close the bubble.
    fn toggle_downloads(&mut self) {
        if self.downloads_open {
            self.close_downloads();
        } else {
            self.downloads_open = true;
            self.downloads_close_at = None;
            self.request_redraw();
        }
    }

    /// Close the bubble opened by a download once its time is up (kept
    /// while hovered).
    fn expire_downloads(&mut self, now: Instant) {
        if self.downloads_close_at.is_none_or(|at| now < at) {
            return;
        }
        let hovered = self
            .downloads_layout()
            .zip(self.pointer)
            .is_some_and(|(l, p)| l.rect.contains(p));
        if hovered {
            self.downloads_close_at = Some(now + DOWNLOADS_BUBBLE_TIME);
        } else {
            self.close_downloads();
        }
    }

    /// A mouse button with the downloads bubble open; returns whether it
    /// was consumed. Presses on the bubble act on release over the same
    /// part; a press elsewhere closes it (on the toolbar button that is the
    /// toggle, so that press is consumed; elsewhere it reaches its target).
    fn downloads_button(&mut self, state: ElementState, button: winit::event::MouseButton) -> bool {
        if state == ElementState::Released {
            let Some(pressed) = self.downloads_pressed.take() else {
                return false;
            };
            let over = self
                .downloads_layout()
                .zip(self.pointer)
                .and_then(|(l, p)| l.hit(p));
            if button == winit::event::MouseButton::Left && over == Some(pressed) {
                self.downloads_click(pressed);
            }
            return true;
        }
        let (Some(layout), Some(p)) = (self.downloads_layout(), self.pointer) else {
            return false;
        };
        if let Some(hit) = layout.hit(p) {
            self.downloads_pressed = Some(hit);
            return true;
        }
        self.close_downloads();
        if self.layout().hit(p, self.tabs.active_index()) == Hit::Downloads {
            self.downloads_pressed = Some(BubbleHit::Bubble);
            return true;
        }
        false
    }

    /// A click on the bubble: a finished row opens its file, the row
    /// button shows it in its folder or cancels the download.
    fn downloads_click(&mut self, hit: BubbleHit) {
        let opened = {
            let list = self.downloads.borrow();
            let shown = shown_downloads(&list);
            match hit {
                BubbleHit::Row(i) => shown
                    .get(i)
                    .filter(|d| d.state == DownloadState::Complete)
                    .map(|d| downloads::open_file(&d.path))
                    .is_some(),
                BubbleHit::Button(i) => {
                    if let Some(d) = shown.get(i) {
                        match d.state {
                            DownloadState::Complete => downloads::show_in_folder(&d.path),
                            DownloadState::InProgress => d.cancel(),
                            DownloadState::Failed(_) | DownloadState::Canceled => {}
                        }
                    }
                    false
                }
                BubbleHit::Bubble => false,
            }
        };
        if opened {
            self.close_downloads();
        }
    }

    /// F11: toggle borderless fullscreen on the current monitor.
    fn toggle_fullscreen(&mut self) {
        let Some(g) = &self.gfx else { return };
        self.fullscreen = g.window.fullscreen().is_none();
        g.window
            .set_fullscreen(self.fullscreen.then_some(Fullscreen::Borderless(None)));
        self.request_redraw();
    }

    /// Set the page zoom factor: the page area is laid out at
    /// `device px / (scale × zoom)` CSS px and drawn at `scale × zoom`.
    fn set_page_zoom(&mut self, zoom: f32) {
        let zoom = if zoom.is_finite() && zoom > 0.0 {
            zoom
        } else {
            1.0
        };
        if zoom != self.page_zoom {
            self.page_zoom = zoom;
            self.viewport_dirty = true;
            self.request_redraw();
        }
    }

    /// Redraw the whole window (chrome and page) on the next frame.
    fn request_redraw(&self) {
        self.request(Redraw::Full);
    }

    /// Redraw only the page area (page, its overlays, notices, dialogs) on
    /// the next frame: the chrome did not change.
    fn request_page_redraw(&self) {
        self.request(Redraw::Page);
    }

    fn request(&self, what: Redraw) {
        if what != Redraw::None
            && let Some(g) = &self.gfx
        {
            self.redraw.set(self.redraw.get().max(what));
            g.window.request_redraw();
        }
    }

    /// Send the coalesced viewport request to the active engine: at most one
    /// per [`VIEWPORT_INTERVAL`], always with the latest size, so a resize
    /// burst cannot queue relayouts in the engine.
    fn send_viewport(&mut self, now: Instant) {
        if !self.viewport_dirty || !viewport_send_due(self.viewport_sent_at, now) {
            return;
        }
        self.viewport_dirty = false;
        self.viewport_sent_at = Some(now);
        self.tabs
            .set_viewport(self.page_viewport(), self.page_scale());
        self.tabs.set_place(self.window_place());
    }

    /// When a throttled viewport request becomes due.
    fn viewport_deadline(&self) -> Option<Instant> {
        if !self.viewport_dirty {
            return None;
        }
        Some(
            self.viewport_sent_at
                .map_or_else(Instant::now, |at| at + VIEWPORT_INTERVAL),
        )
    }

    /// Drop the kept frame once a resize has settled. A buffer still holding
    /// the stretched copy (the engine's layout frame never arrived, e.g. the
    /// page is blank or the load was cancelled) is redrawn from the display
    /// list once, so the window never keeps a stretched frame.
    fn finish_resize(&mut self, now: Instant) {
        let Some(at) = self.resize_at else { return };
        if now < at + RESIZE_SETTLE {
            return;
        }
        self.resize_at = None;
        self.resize_cache = None;
        if self.resize_stretched {
            self.request_redraw();
        }
    }

    /// When the kept resize frame must be dropped.
    fn resize_deadline(&self) -> Option<Instant> {
        self.resize_cache
            .is_some()
            .then_some(self.resize_at)
            .flatten()
            .map(|at| at + RESIZE_SETTLE)
    }

    /// The window is on a display with another scaling now.
    fn set_scale(&mut self, scale: f64) {
        self.scale = scale;
        if let Some(g) = &self.gfx
            && self.resize_from.is_none()
        {
            self.resize_from = Some(g.size);
        }
        self.resize_at = Some(Instant::now());
        self.viewport_dirty = true;
        self.request_redraw();
    }

    /// Resize the window's client to `w × h` CSS px (as an OS resize does:
    /// winit then reports `Resized`).
    fn set_window_size(&self, w: u32, h: u32) {
        if let Some(g) = &self.gfx {
            let px = |v: u32| (f64::from(v) * self.scale).round() as u32;
            crate::sys::set_inner_size(&g.window, px(w), px(h));
        }
    }

    /// Test automation `resize-drag`: post the next ramp step when due and
    /// report the samples once the last size change has been presented.
    fn drive_resize_drag(&mut self, now: Instant) -> Option<Instant> {
        let drag = self.resize_drag.as_mut()?;
        if drag.next < drag.steps {
            if now < drag.due {
                return Some(drag.due);
            }
            if now >= drag.due + drag.interval {
                drag.late += 1;
            }
            let (w, h) = resize_step(drag.from, drag.to, drag.next, drag.steps);
            drag.next += 1;
            drag.due = now + drag.interval;
            if drag.next == drag.steps {
                drag.finish_at = Some(now + drag.interval * 4 + Duration::from_millis(50));
            }
            // The first step usually asks for the size already on screen: it
            // sends no `WM_SIZE`, so it must not count as a dropped frame.
            let current = self.gfx.as_ref().map(|g| {
                (
                    (f64::from(g.size.0) / self.scale).round() as u32,
                    (f64::from(g.size.1) / self.scale).round() as u32,
                )
            });
            if current == Some((w, h)) {
                return Some(drag.due);
            }
            drag.delivered += 1;
            let due = drag.due;
            self.set_window_size(w, h);
            return Some(due);
        }
        let at = drag.finish_at?;
        if now < at {
            return Some(at);
        }
        let drag = self.resize_drag.take().expect("checked above");
        drag.report();
        None
    }

    /// Record the frame just presented against the pending size changes (the
    /// `Resized` → presented latency of each `WM_SIZE`) and the drag totals.
    fn note_resize_frame(&mut self, now: Instant, started: Instant, plan: Redraw, stretched: bool) {
        let Some(drag) = &mut self.resize_drag else {
            return;
        };
        drag.presented += 1;
        while let Some(at) = drag.pending.pop_front() {
            drag.latency.push((now - at).as_secs_f64() * 1000.0);
        }
        drag.renders.push((now - started).as_secs_f64() * 1000.0);
        if stretched {
            drag.stretched += 1;
        } else if plan == Redraw::Full {
            drag.full += 1;
        }
    }

    /// Whether a visible animated image is due for its next frame, and when
    /// the next one changes (see [`image_animation_deadline`]). `None` when
    /// nothing in the active tab animates in the viewport: the event loop
    /// then stays idle.
    fn image_animation(&self, now: Instant) -> (bool, Option<Instant>) {
        if self.image_shown.is_empty() {
            return (false, None);
        }
        let Some((list, scroll)) = self
            .tabs
            .active()
            .and_then(|t| t.frame().map(|f| (&f.display_list, t.scroll())))
        else {
            return (false, None);
        };
        let size = self.page_viewport();
        let viewport = Rect::new(scroll.x, scroll.y, size.width, size.height);
        image_animation_deadline(list, &self.image_shown, viewport, now)
    }

    /// Whether the active tab's displayed list has a video item whose
    /// surface serial differs from what was last rasterized (a new frame or
    /// controls state), so a page redraw is worthwhile.
    fn video_needs_redraw(&self) -> bool {
        let Some(list) = self
            .tabs
            .active()
            .and_then(|t| t.frame())
            .map(|f| &*f.display_list)
        else {
            return false;
        };
        let mut i = 0;
        for item in &list.items {
            if let DisplayItem::Video { surface, .. } = item {
                match self.video_shown.get(i) {
                    Some(shown) if shown.serial == surface.serial() => {}
                    Some(_) => return true,
                    // Not rasterized yet: the pending frame redraw covers it.
                    None => return false,
                }
                i += 1;
            }
        }
        false
    }

    /// Height of the chrome in device px (integral, so page pixels align).
    fn chrome_px(&self) -> u32 {
        let h = self.gfx.as_ref().map_or(0, |g| g.size.1);
        ((f64::from(self.layout().height) * self.scale).round() as u32).min(h)
    }

    /// Page area top in window CSS px.
    fn page_top(&self) -> f32 {
        (self.chrome_px() as f64 / self.scale) as f32
    }

    /// The page viewport in document CSS px.
    fn page_viewport(&self) -> Size {
        let Some(g) = &self.gfx else {
            return Size::ZERO;
        };
        let s = self.page_scale();
        Size::new(
            g.size.0 as f32 / s,
            g.size.1.saturating_sub(self.chrome_px()) as f32 / s,
        )
    }

    /// Device px per document CSS px.
    fn page_scale(&self) -> f32 {
        self.scale as f32 * self.page_zoom
    }

    /// The active tab's document ↔ window mapping.
    fn page_map(&self) -> PageMap {
        PageMap {
            top: self.page_top(),
            scroll: self.tabs.active().map_or(Point::ZERO, |t| t.scroll()),
            zoom: self.page_zoom,
        }
    }

    fn layout(&self) -> ChromeLayout {
        let w = self.gfx.as_ref().map_or(0, |g| g.size.0);
        let options = LayoutOptions {
            bookmarks_bar: self
                .settings
                .show_bookmarks_bar
                .then_some(self.bar_items.len()),
            downloads: !self.downloads.borrow().is_empty(),
            incognito: self.incognito,
            shares: self.share_count(),
            tab_scroll: self.tab_scroll,
            offers: usize::from(self.shown_bubble().is_some())
                + usize::from(self.shown_address().is_some()),
            small: self.small,
        };
        ChromeLayout::new(
            (w as f64 / self.scale) as f32,
            self.tabs.tabs().len(),
            &options,
        )
    }

    /// Scroll the tab strip to the active tab when that, the number of tabs
    /// or the window's width changed; otherwise it stays where the wheel left
    /// it.
    fn show_active_tab(&mut self) {
        let layout = self.layout();
        let active = self.tabs.active_index();
        let now = (
            self.tabs.active().map(Tab::id),
            self.tabs.tabs().len(),
            layout.width,
        );
        if self.tab_shown != now {
            self.tab_shown = now;
            self.tab_scroll = layout.scroll_to_tab(active);
        }
    }

    fn url_text(&self) -> String {
        self.tabs
            .active()
            .map(|t| match self.small {
                true => app_small::address(t.url()),
                false => omnibox::display_text(t.url()),
            })
            .unwrap_or_default()
    }

    fn modifiers(&self) -> Modifiers {
        let m = self.modifiers;
        Modifiers {
            shift: m.shift_key(),
            ctrl: m.control_key(),
            alt: m.alt_key(),
            meta: m.super_key(),
        }
    }

    fn to_document(&self, p: Point) -> Point {
        self.page_map().to_document(p)
    }

    fn focus_omnibox(&mut self) {
        if self.small {
            return;
        }
        self.find_focus = false;
        let text = self.url_text();
        self.omnibox.focus(&text);
        self.request_redraw();
    }

    fn new_tab(&mut self) {
        self.find_focus = false;
        let url = Url::parse(NEW_TAB_URL).expect("static URL");
        self.tabs
            .open_tab(url, OpenMode::Foreground, None, Instant::now());
        self.omnibox.focus("");
        self.request_redraw();
    }

    fn activate(&mut self, idx: usize) {
        if idx < self.tabs.tabs().len() && idx != self.tabs.active_index() {
            self.close_context_menu();
            self.find_focus = false;
            self.find_hover = None;
            self.find_pressed = None;
            self.zoom_bubble = None;
            self.tabs.activate(idx, Instant::now());
            self.omnibox.blur();
            self.request_redraw();
        }
    }

    fn cycle_tab(&mut self, forward: bool) {
        let n = self.tabs.tabs().len();
        let cur = self.tabs.active_index();
        self.activate(if forward {
            (cur + 1) % n
        } else {
            (cur + n - 1) % n
        });
    }

    fn close_tab(&mut self, idx: usize) {
        self.as_tabs_close(|tabs| tabs.close_tab(idx, Instant::now()));
        self.request_redraw();
    }

    /// Run `f`, which may close tabs: the browser's own focus follows when
    /// the active one goes.
    fn as_tabs_close<R>(&mut self, f: impl FnOnce(&mut TabManager) -> R) -> R {
        let before = self.tabs.active().map(Tab::id);
        let result = f(&mut self.tabs);
        if before.is_some_and(|tab| !self.tabs.has_tab(tab)) {
            self.omnibox.blur();
            self.find_focus = false;
            self.find_hover = None;
            self.find_pressed = None;
            let now = self.tabs.active();
            if now.is_some_and(|t| t.url().as_str() == NEW_TAB_URL) {
                self.omnibox.focus("");
            }
            self.request_redraw();
        }
        if self.tabs.window_let_go() {
            self.requests.push(WindowRequest::Close);
        }
        result
    }

    /// Open the settings page in the active tab, or a new one when the
    /// current page is already settings-based.
    fn open_settings(&mut self) {
        match self.tabs.active() {
            Some(t) if app_settings::is_settings_page(t.url()) => self.focus_omnibox(),
            _ => {
                let url = Url::parse(SETTINGS_URL).expect("static URL");
                self.tabs
                    .open_tab(url, OpenMode::Foreground, None, Instant::now());
                self.omnibox.blur();
                self.request_redraw();
            }
        }
    }

    /// Start an `about:import` request off the UI thread; the settings page
    /// stays put and refreshes when the result arrives.
    fn start_import(&mut self, request: ImportRequest) {
        self.pages.set_running(true);
        self.tabs.reload_where(|t| shows_imported_data(t.url()));
        self.request_redraw();
        let proxy = self.proxy.clone();
        let id = self.window_id();
        std::thread::spawn(move || {
            let applied = internal::run_import(&request);
            if let Ok(p) = proxy.lock() {
                let _ = p.send_event(UserEvent::Imported(id, Box::new(applied)));
            }
        });
    }

    fn reload_or_stop(&mut self) {
        if self.tabs.active().is_some_and(|t| t.is_loading()) {
            self.tabs.stop();
        } else {
            self.tabs.reload();
        }
        self.request_redraw();
    }

    /// A page asks for the pointer or gives it back.
    fn ask_pointer_lock(&mut self, tab: TabId, wanted: Option<bool>) {
        let Some(unadjusted) = wanted else {
            self.end_pointer_lock();
            return;
        };
        let barred = self.pointer_lock_barred.is_some_and(|t| Instant::now() < t);
        let active = self.tabs.active().is_some_and(|t| t.id() == tab);
        if barred || !active || !self.window_focused || self.dialog_layout().is_some() {
            self.tabs
                .send_to(tab, msg::EngineCommand::PointerLock(false));
            return;
        }
        // (A headless window leaves the user's pointer alone.)
        if let Some(g) = self.gfx.as_ref().filter(|_| !self.options.headless) {
            use winit::window::CursorGrabMode;
            let _ = g.window.set_cursor_grab(CursorGrabMode::Confined);
            g.window.set_cursor_visible(false);
        }
        self.pointer_lock = Some(PointerLock { tab, unadjusted });
        self.center_pointer();
        self.tabs
            .send_to(tab, msg::EngineCommand::PointerLock(true));
    }

    /// Escape: the user wants the pointer.
    fn take_pointer_back(&mut self) {
        self.end_pointer_lock();
        self.pointer_lock_barred = Some(Instant::now() + POINTER_LOCK_BAR);
    }

    /// Give the pointer back to the user (nothing without a lock).
    fn end_pointer_lock(&mut self) {
        let Some(lock) = self.pointer_lock.take() else {
            return;
        };
        if let Some(g) = self.gfx.as_ref().filter(|_| !self.options.headless) {
            let _ = g
                .window
                .set_cursor_grab(winit::window::CursorGrabMode::None);
            g.window.set_cursor_visible(true);
            self.cursor_hidden = false;
            // Back to where it was.
            if let Some(p) = self.pointer {
                let at = winit::dpi::LogicalPosition::new(f64::from(p.x), f64::from(p.y));
                let _ = g.window.set_cursor_position(at);
            }
        }
        self.tabs
            .send_to(lock.tab, msg::EngineCommand::PointerLock(false));
    }

    /// The locked pointer rests in the middle, so it can go any way.
    fn center_pointer(&self) {
        if let Some(g) = self.gfx.as_ref().filter(|_| !self.options.headless) {
            let at = winit::dpi::PhysicalPosition::new(g.size.0 / 2, g.size.1 / 2);
            let _ = g.window.set_cursor_position(at);
        }
    }

    /// The pointer moved to `position` (physical px) while it is locked.
    fn locked_pointer_moved(&mut self, position: winit::dpi::PhysicalPosition<f64>) {
        let Some(g) = &self.gfx else { return };
        let (cx, cy) = (f64::from(g.size.0 / 2), f64::from(g.size.1 / 2));
        let (dx, dy) = (position.x - cx, position.y - cy);
        let raw = self.pointer_lock.as_ref().is_some_and(|l| l.unadjusted);
        if (dx == 0.0 && dy == 0.0) || self.options.headless {
            return;
        }
        self.center_pointer();
        if !raw {
            self.send_locked_move(dx / self.scale, dy / self.scale);
        }
    }

    /// Raw movement of the mouse, which a page may ask for.
    pub(crate) fn raw_mouse_motion(&mut self, dx: f64, dy: f64) {
        if !self.options.headless && self.pointer_lock.as_ref().is_some_and(|l| l.unadjusted) {
            self.send_locked_move(dx / self.scale, dy / self.scale);
        }
    }

    fn send_locked_move(&mut self, dx: f64, dy: f64) {
        let zoom = f64::from(self.page_zoom);
        self.tabs.send_input(InputEvent::LockedMove {
            dx: (dx / zoom) as f32,
            dy: (dy / zoom) as f32,
        });
    }

    /// Whether the locked pointer's tab is no longer what the user sees.
    fn check_pointer_lock(&mut self) {
        let Some(lock) = &self.pointer_lock else {
            return;
        };
        let shown = self.tabs.active().is_some_and(|t| t.id() == lock.tab);
        if !shown || !self.window_focused || self.dialog_layout().is_some() {
            self.end_pointer_lock();
        }
    }

    fn hide_cursor(&mut self, hide: bool) {
        if hide != self.cursor_hidden {
            self.cursor_hidden = hide;
            if let Some(g) = &self.gfx {
                g.window.set_cursor_visible(!hide);
            }
        }
    }

    /// Show the cursor the page asks for.
    fn apply_page_cursor(&mut self) {
        self.set_cursor(self.page_cursor());
        self.hide_cursor(
            self.tabs
                .active()
                .is_some_and(|t| t.cursor() == Cursor::None),
        );
    }

    fn set_cursor(&mut self, icon: CursorIcon) {
        self.hide_cursor(false);
        if icon != self.cursor_icon {
            self.cursor_icon = icon;
            if let Some(g) = &self.gfx {
                g.window.set_cursor(icon);
            }
        }
    }

    fn page_cursor(&self) -> CursorIcon {
        match self.tabs.active().map_or(Cursor::Auto, |t| t.cursor()) {
            Cursor::Auto | Cursor::Default => CursorIcon::Default,
            Cursor::Pointer => CursorIcon::Pointer,
            Cursor::Text => CursorIcon::Text,
            Cursor::Wait => CursorIcon::Wait,
            Cursor::Progress => CursorIcon::Progress,
            Cursor::Move => CursorIcon::Move,
            Cursor::NotAllowed => CursorIcon::NotAllowed,
            Cursor::Crosshair => CursorIcon::Crosshair,
            Cursor::Help => CursorIcon::Help,
            // Hidden by `apply_page_cursor`.
            Cursor::None => CursorIcon::Default,
            Cursor::ContextMenu => CursorIcon::ContextMenu,
            Cursor::Alias => CursorIcon::Alias,
            Cursor::Copy => CursorIcon::Copy,
            Cursor::NoDrop => CursorIcon::NoDrop,
            Cursor::Cell => CursorIcon::Cell,
            Cursor::VerticalText => CursorIcon::VerticalText,
            Cursor::AllScroll => CursorIcon::AllScroll,
            Cursor::ZoomIn => CursorIcon::ZoomIn,
            Cursor::ZoomOut => CursorIcon::ZoomOut,
            Cursor::Grab => CursorIcon::Grab,
            Cursor::Grabbing => CursorIcon::Grabbing,
            Cursor::ColResize => CursorIcon::ColResize,
            Cursor::RowResize => CursorIcon::RowResize,
            Cursor::NResize => CursorIcon::NResize,
            Cursor::EResize => CursorIcon::EResize,
            Cursor::SResize => CursorIcon::SResize,
            Cursor::WResize => CursorIcon::WResize,
            Cursor::NeResize => CursorIcon::NeResize,
            Cursor::NwResize => CursorIcon::NwResize,
            Cursor::SeResize => CursorIcon::SeResize,
            Cursor::SwResize => CursorIcon::SwResize,
            Cursor::EwResize => CursorIcon::EwResize,
            Cursor::NsResize => CursorIcon::NsResize,
            Cursor::NeswResize => CursorIcon::NeswResize,
            Cursor::NwseResize => CursorIcon::NwseResize,
        }
    }

    fn start(&mut self, event_loop: &ActiveEventLoop) -> Result<(), String> {
        let (w, h) = self.options.size.unwrap_or(DEFAULT_SIZE);
        let mut attrs = Window::default_attributes()
            .with_title("Lumen")
            .with_inner_size(LogicalSize::new(w, h));
        if let Some((x, y)) = self.options.position {
            attrs = attrs.with_position(winit::dpi::PhysicalPosition::new(x, y));
        }
        let mut attrs = frame::window_attributes(attrs);
        if self.options.headless {
            // Created hidden, cloaked, then shown: it never flashes on screen.
            attrs = attrs.with_visible(false).with_active(false);
            #[cfg(windows)]
            {
                use winit::platform::windows::WindowAttributesExtWindows;
                attrs = attrs.with_skip_taskbar(true);
            }
        }
        let window = Rc::new(
            event_loop
                .create_window(attrs)
                .map_err(|e| format!("window: {e}"))?,
        );
        if self.options.headless {
            if !crate::sys::cloak(&window) {
                return Err("--headless: the window could not be cloaked".to_owned());
            }
            window.set_visible(true);
        }
        // Nobody sees where the sound of a test run comes from.
        #[cfg(windows)]
        if !self.options.headless && !automation_enabled() {
            lumen_media::enable_sound();
        }
        let context =
            softbuffer::Context::new(window.clone()).map_err(|e| format!("softbuffer: {e}"))?;
        let surface = softbuffer::Surface::new(&context, window.clone())
            .map_err(|e| format!("softbuffer: {e}"))?;
        let proxy = self.proxy.clone();
        let id = window.id();
        frame::install(
            &window,
            Box::new(move |event| {
                if let Ok(p) = proxy.lock() {
                    let _ = p.send_event(UserEvent::Frame(id, event));
                }
            }),
        );
        let size = window.inner_size();
        self.scale = window.scale_factor();
        // A headless window is never activated; like headless Chrome its
        // page has focus (`document.hasFocus()`, focus events).
        self.window_focused = window.has_focus() || self.options.headless;
        self.maximized = window.is_maximized();
        self.os_scheme = color_scheme(window.theme());
        self.gfx = Some(Gfx {
            window,
            surface,
            _context: context,
            size: (size.width, size.height),
        });
        self.apply_settings(self.settings.clone());
        self.apply_theme();
        self.tabs
            .set_viewport(self.page_viewport(), self.page_scale());
        self.tabs.set_place(self.window_place());

        let now = Instant::now();
        match self.init.take() {
            Some(WindowInit::Startup) => {
                let urls: Vec<Url> = std::mem::take(&mut self.options.urls)
                    .iter()
                    .filter_map(|s| self.omnibox.classify(s))
                    .collect();
                if urls.is_empty() {
                    if !self.open_startup_tabs(now) {
                        self.new_tab();
                    }
                } else {
                    for (i, url) in urls.into_iter().enumerate() {
                        let mode = if i == 0 {
                            OpenMode::Foreground
                        } else {
                            OpenMode::Background
                        };
                        self.tabs.open_tab(url, mode, None, now);
                    }
                }
            }
            Some(WindowInit::Adopt(tab) | WindowInit::Small(tab)) => {
                self.tabs.adopt_tab(*tab, now);
            }
            Some(WindowInit::Link {
                url,
                initiator,
                sandbox,
            }) => self.tabs.open_link_window(url, *initiator, sandbox, now),
            Some(WindowInit::NewTab) | None => self.new_tab(),
        }
        self.request_redraw();
        Ok(())
    }

    // --- input ---------------------------------------------------------------

    /// The pointer moved to `p` with a tab pressed: past the threshold the
    /// tab follows it along the strip (other tabs make room). Whether the
    /// move was a tab drag (nothing else sees it then).
    fn drag_tab_to(&mut self, p: Point) -> bool {
        let Some(drag) = self.tab_drag else {
            return false;
        };
        if !drag.dragging
            && (p.x - drag.start.x).abs() < TAB_DRAG_START
            && (p.y - drag.start.y).abs() < TAB_DRAG_START
        {
            return false;
        }
        let mut index = drag.index;
        if p.y > -TAB_DETACH && p.y < chrome::TAB_STRIP_H + TAB_DETACH {
            let layout = self.layout();
            let target = layout
                .tabs
                .iter()
                .position(|r| p.x < r.max_x())
                .unwrap_or(layout.tabs.len().saturating_sub(1));
            if self.tabs.move_tab(index, target) {
                index = target;
                self.request_redraw();
            }
        }
        self.tab_drag = Some(TabDrag {
            index,
            dragging: true,
            ..drag
        });
        if self.hover != Hit::None {
            self.hover = Hit::None;
            self.request_redraw();
        }
        self.set_cursor(CursorIcon::Default);
        true
    }

    /// A dragged tab released at `p`: near the strip it stays where the drag
    /// put it; further away (or outside the window) it moves into a new
    /// window there, unless it is the window's only tab.
    fn drop_tab(&mut self, drag: TabDrag, p: Point) {
        let window = self.window_rect();
        let near = p.y > -TAB_DETACH
            && p.y < chrome::TAB_STRIP_H + TAB_DETACH
            && p.x >= window.x
            && p.x <= window.max_x();
        if near {
            return;
        }
        let Some(tab) = self.tabs.detach_tab(drag.index, Instant::now()) else {
            return;
        };
        // The new window's tab strip lands under the pointer.
        let at = self.gfx.as_ref().and_then(|g| {
            let origin = g.window.inner_position().ok()?;
            let s = self.scale;
            Some((
                origin.x + (f64::from(p.x - 48.0) * s) as i32,
                origin.y + (f64::from(p.y - 16.0) * s) as i32,
            ))
        });
        self.omnibox.blur();
        self.find_focus = false;
        self.requests.push(WindowRequest::TearOff {
            tab: Box::new(tab),
            at,
        });
        self.request_redraw();
    }

    fn on_pointer_move(&mut self, p: Point) {
        self.pointer = Some(p);
        if self.drag_tab_to(p) {
            return;
        }
        if !self.omnibox_drag
            && !self.page_pressed
            && let Some(icon) = self.frame_cursor(p)
        {
            self.set_cursor(icon);
            return;
        }
        if self.find_pressed == Some(FindHit::Field) {
            // Drag-selecting in the find field.
            if let Some(layout) = self.find_layout()
                && let Some(bar) = self.tabs.find()
            {
                let offset = chrome::find_field_offset_at(
                    &layout,
                    bar.field(),
                    &*self.text,
                    &self.fonts,
                    p.x,
                );
                if let Some(bar) = self.tabs.find_mut() {
                    bar.field_mut().move_to(offset, true);
                }
                self.request_page_redraw();
            }
            return;
        }
        if self.prompt_pointer(p) {
            return;
        }
        if self.share_pointer(p) {
            return;
        }
        if self.picker_pointer(p) {
            return;
        }
        if self.autofill_pointer(p) {
            return;
        }
        if let Some(layout) = self.downloads_layout()
            && layout.rect.contains(p)
            && !self.page_pressed
        {
            // The downloads bubble: row hover; nothing else gets the pointer.
            let hit = layout.hit(p);
            if hit != self.downloads_hover {
                self.downloads_hover = hit;
                self.request_redraw();
            }
            if self.pointer_in_page {
                self.pointer_in_page = false;
                self.tabs.send_input(InputEvent::MouseLeave);
            }
            if self.hover != Hit::None {
                self.hover = Hit::None;
                self.request_redraw();
            }
            self.set_cursor(CursorIcon::Default);
            return;
        }
        if self.downloads_hover.take().is_some() {
            self.request_redraw();
        }
        if let Some((layout, _)) = self.zoom_bubble_layout()
            && layout.rect.contains(p)
            && !self.page_pressed
        {
            // The zoom bubble: `Reset` hover; nothing else gets the pointer.
            let hover = layout.reset.contains(p);
            if hover != self.zoom_reset_hover {
                self.zoom_reset_hover = hover;
                self.request_redraw();
            }
            if self.pointer_in_page {
                self.pointer_in_page = false;
                self.tabs.send_input(InputEvent::MouseLeave);
            }
            if self.hover != Hit::None {
                self.hover = Hit::None;
                self.request_redraw();
            }
            self.set_cursor(CursorIcon::Default);
            return;
        }
        if self.zoom_reset_hover {
            self.zoom_reset_hover = false;
            self.request_redraw();
        }
        if self.context_menu.is_some() {
            // An open context menu: hover highlights; nothing else gets the
            // pointer.
            let window = self.window_rect();
            if let Some(menu) = &mut self.context_menu {
                let item = menu.item_at(menu.rect(window), p);
                if menu.hover(item) {
                    self.request_redraw();
                }
            }
            if self.hover != Hit::None {
                self.hover = Hit::None;
                self.request_redraw();
            }
            self.set_cursor(CursorIcon::Default);
            return;
        }
        if self.omnibox_drag {
            let offset = chrome::omnibox_offset_at(
                &self.layout(),
                &self.omnibox,
                &*self.text,
                &self.fonts,
                p.x,
            );
            self.omnibox.move_to(offset, true);
            self.request_redraw();
            return;
        }
        if let Some(g) = self.popup_geometry() {
            // An open select list: hover highlights; the page gets nothing.
            let inside = g.rect.contains(p);
            if inside || p.y >= self.page_top() {
                let row = self.tabs.popup().and_then(|pp| pp.item_at(&g, p));
                if inside
                    && let Some(popup) = self.tabs.popup_mut()
                    && popup.hover(row) == PopupInput::Changed
                {
                    self.request_page_redraw();
                }
                if self.hover != Hit::None {
                    self.hover = Hit::None;
                    self.request_redraw();
                }
                self.set_cursor(CursorIcon::Default);
                return;
            }
        }
        if let Some(layout) = self.find_layout()
            && !self.page_pressed
        {
            // The find bar: its own hover; the page does not see the pointer.
            let hit = layout.hit(p);
            if hit != self.find_hover {
                self.find_hover = hit;
                self.request_page_redraw();
            }
            if let Some(hit) = hit {
                if self.pointer_in_page {
                    self.pointer_in_page = false;
                    self.tabs.send_input(InputEvent::MouseLeave);
                }
                if self.hover != Hit::None {
                    self.hover = Hit::None;
                    self.request_redraw();
                }
                self.set_cursor(if hit == FindHit::Field {
                    CursorIcon::Text
                } else {
                    CursorIcon::Default
                });
                return;
            }
        }
        if p.y < self.page_top() && !self.page_pressed {
            if self.pointer_in_page {
                self.pointer_in_page = false;
                self.tabs.send_input(InputEvent::MouseLeave);
            }
            let hit = self.layout().hit(p, self.tabs.active_index());
            if hit != self.hover {
                self.hover = hit;
                self.request_redraw();
            }
            self.set_cursor(if hit == Hit::Omnibox {
                CursorIcon::Text
            } else {
                CursorIcon::Default
            });
        } else if let Some(layout) = self.dialog_layout() {
            // Tab-modal dialog: the blocked engine gets no pointer input.
            if self.hover != Hit::None {
                self.hover = Hit::None;
                self.request_redraw();
            }
            self.set_cursor(if layout.hit(p) == DialogHit::Field {
                CursorIcon::Text
            } else {
                CursorIcon::Default
            });
        } else {
            if self.hover != Hit::None {
                self.hover = Hit::None;
                self.request_redraw();
            }
            self.pointer_in_page = true;
            let pos = self.to_document(p);
            self.tabs.send_input(InputEvent::MouseMove { pos });
            self.apply_page_cursor();
        }
    }

    fn on_pointer_leave(&mut self) {
        if self.page_pressed || self.tab_drag.is_some_and(|d| d.dragging) {
            // A press on the page is still held (the window has mouse
            // capture): keep the last position so its release still reaches
            // the page and completes the click/drag there.
            return;
        }
        self.pointer = None;
        if self.pointer_in_page {
            self.pointer_in_page = false;
            self.tabs.send_input(InputEvent::MouseLeave);
        }
        if self.hover != Hit::None {
            self.hover = Hit::None;
            self.request_redraw();
        }
        self.hide_cursor(false);
    }

    /// The page area in window CSS px.
    fn page_rect(&self) -> Rect {
        let (w, h) = self.gfx.as_ref().map_or((0, 0), |g| g.size);
        let s = self.scale as f32;
        Rect::new(
            0.0,
            self.page_top(),
            w as f32 / s,
            h.saturating_sub(self.chrome_px()) as f32 / s,
        )
    }

    /// Geometry of the active tab's dialog, if one is shown.
    fn dialog_layout(&self) -> Option<DialogLayout> {
        let dialog = self.tabs.dialog()?;
        Some(DialogLayout::new(
            self.page_rect(),
            dialog,
            &*self.text,
            &self.fonts,
        ))
    }

    /// Execute one test-automation command (`LUMEN_AUTOMATION=1`).
    fn automation(&mut self, cmd: Command, event_loop: &ActiveEventLoop) {
        match cmd {
            Command::Move { x, y } => {
                self.automation_move(x, y);
            }
            Command::Down { x, y } => {
                self.automation_move(x, y);
                self.on_mouse_button(ElementState::Pressed, winit::event::MouseButton::Left);
            }
            Command::Up { x, y } => {
                self.automation_move(x, y);
                self.on_mouse_button(ElementState::Released, winit::event::MouseButton::Left);
            }
            Command::RightClick { x, y } => {
                self.automation_move(x, y);
                self.on_mouse_button(ElementState::Pressed, winit::event::MouseButton::Right);
                self.on_mouse_button(ElementState::Released, winit::event::MouseButton::Right);
            }
            Command::Click { x, y } => {
                self.automation_move(x, y);
                self.on_mouse_button(ElementState::Pressed, winit::event::MouseButton::Left);
                self.on_mouse_button(ElementState::Released, winit::event::MouseButton::Left);
            }
            Command::Wheel(dy) => {
                // `DY` is CSS px; one wheel line is `LINE_SCROLL` px.
                self.on_wheel(MouseScrollDelta::LineDelta(0.0, -dy / LINE_SCROLL));
            }
            Command::Key(msg::Key::Named(msg::NamedKey::Escape), _)
                if self.pointer_lock.is_some() =>
            {
                self.take_pointer_back();
            }
            Command::Key(key, held) => {
                self.sync_focus();
                let mut modifiers = self.modifiers();
                modifiers.shift |= held.shift;
                modifiers.ctrl |= held.ctrl;
                modifiers.alt |= held.alt;
                modifiers.meta |= held.meta;
                let key = match key {
                    msg::Key::Character(c) if held.shift => {
                        msg::Key::Character(c.to_ascii_uppercase())
                    }
                    key => key,
                };
                // Same routing as a real key press: shell shortcuts, then an
                // open context menu, select list, page dialog or the focused
                // find bar take the key before the page.
                if let Some(action) = keys::dom_shortcut(&key, modifiers) {
                    match keys::shortcut_route(action, self.key_context()) {
                        Route::PageFirst(action) => {
                            let event = msg::KeyEvent {
                                key,
                                modifiers,
                                repeat: false,
                            };
                            if self.page_first_shortcut(event, action) {
                                self.tabs.send_input(InputEvent::KeyUp(event));
                            }
                        }
                        _ => self.run_action(action),
                    }
                    return;
                }
                if self.omnibox.is_focused() {
                    let text = match key {
                        msg::Key::Character(c) => Some(c.to_string()),
                        _ => None,
                    };
                    self.omnibox_key(key, modifiers, text.as_deref());
                    self.request_redraw();
                    return;
                }
                if self.downloads_open
                    && key == msg::Key::Named(msg::NamedKey::Escape)
                    && modifiers == Modifiers::default()
                {
                    self.close_downloads();
                    return;
                }
                if self.context_menu.is_some() {
                    self.menu_key(key);
                    return;
                }
                if self.picker_key(&key, modifiers) {
                    return;
                }
                if self.picker_of_share() {
                    self.share_key(key, modifiers.shift);
                } else if self.tabs.popup().is_some() {
                    self.popup_key(key, modifiers);
                    if self.tabs.popup().is_none() {
                        // The page sees the release of the key that closed it.
                        self.tabs.send_input(InputEvent::KeyUp(msg::KeyEvent {
                            key,
                            modifiers,
                            repeat: false,
                        }));
                    }
                    return;
                }
                if self.tabs.dialog().is_some() {
                    let text = match key {
                        msg::Key::Character(c) => Some(c.to_string()),
                        _ => None,
                    };
                    self.dialog_key(key, modifiers, text.as_deref());
                    return;
                }
                if self.find_focused() {
                    let text = match key {
                        msg::Key::Character(c) => Some(c.to_string()),
                        _ => None,
                    };
                    self.find_key(key, modifiers, text.as_deref());
                    return;
                }
                if self.autofill_key(&key, modifiers) {
                    return;
                }
                let event = msg::KeyEvent {
                    key,
                    modifiers,
                    repeat: false,
                };
                self.tabs.send_input(InputEvent::KeyDown(event));
                // Shortcuts (Ctrl/Alt/Meta + character) type nothing.
                if let msg::Key::Character(c) = key
                    && !(modifiers.ctrl || modifiers.alt || modifiers.meta)
                {
                    self.tabs.send_input(InputEvent::Text(c));
                }
                self.tabs.send_input(InputEvent::KeyUp(event));
            }
            Command::Text(text) => {
                if self.omnibox.is_focused() {
                    self.omnibox.insert(&text, Some(&self.tabs.history()));
                    self.update_suggestions();
                    self.request_redraw();
                    return;
                }
                if self.find_focused() {
                    self.find_insert(&text);
                    return;
                }
                if self.bubble_field_insert(&text) {
                    return;
                }
                for c in text.chars().filter(|c| !c.is_control()) {
                    if self.picker_key(&msg::Key::Character(c), Modifiers::default()) {
                        continue;
                    }
                    self.tabs.send_input(InputEvent::Text(c));
                }
            }
            // The IME commands replay what winit delivers on Windows.
            Command::ImePreedit { text, cursor } => {
                self.on_ime(Ime::Preedit(text, Some((cursor, cursor))));
            }
            Command::ImeCommit(text) => {
                self.on_ime(Ime::Preedit(String::new(), None));
                self.on_ime(Ime::Commit(text));
                self.on_ime(Ime::Disabled);
            }
            Command::ImeCancel => {
                self.on_ime(Ime::Preedit(String::new(), None));
                self.on_ime(Ime::Disabled);
            }
            Command::Eval(source) => self.tabs.eval(source),
            Command::WaitLoad => {
                if self.tabs.active().is_some_and(|t| t.is_loading()) {
                    self.automation_wait_load = true;
                } else {
                    eprintln!("lumen-wait-load: done");
                }
            }
            Command::Capture(path) => {
                self.automation_capture = Some(path);
                self.request_redraw();
            }
            Command::Resize { w, h } => self.set_window_size(w, h),
            Command::Scale(scale) => self.set_scale(scale),
            Command::ResizeDrag {
                from,
                to,
                steps,
                interval_ms,
            } => {
                self.resize_drag = Some(ResizeDrag {
                    from,
                    to,
                    steps: steps.max(1),
                    interval: Duration::from_millis(u64::from(interval_ms.max(1))),
                    next: 0,
                    delivered: 0,
                    due: Instant::now(),
                    finish_at: None,
                    pending: std::collections::VecDeque::new(),
                    latency: Vec::new(),
                    renders: Vec::new(),
                    presented: 0,
                    stretched: 0,
                    full: 0,
                    late: 0,
                });
            }
            Command::Menu(label) => match self.context_menu.as_ref().and_then(|m| m.find(&label)) {
                Some(i) => {
                    if !self.activate_menu_item(i) {
                        eprintln!("lumen-automation: menu item {label} is disabled");
                    }
                }
                None => eprintln!("lumen-automation: no menu item {label}"),
            },
            Command::Print(path) => match self.tabs.active().map(|t| t.id()) {
                Some(tab) => self.start_print(tab, false, Some(path)),
                None => eprintln!("lumen-print: no active tab"),
            },
            Command::PickerPick(value) => self.automation_picker_pick(&value),
            Command::PickerClose => self.automation_picker_close(),
            Command::OmniboxList => {
                eprintln!("lumen-omnibox-list: {}", self.describe_suggestions());
            }
            Command::ChooseFiles(paths) => {
                if !self.file_chooser.answer(&paths) {
                    eprintln!("lumen-automation: no file chooser is open");
                }
            }
            Command::DropFiles { x, y, paths } => {
                let p = Point::new(x * self.page_zoom, y * self.page_zoom + self.page_top());
                let files = files::selected_files(&paths);
                self.file_drag_at(p, msg::FileDragPhase::Over, files.clone());
                self.file_drag_at(p, msg::FileDragPhase::Drop, files);
            }
            Command::SavePage(path) => self.save_page(Some(path)),
            Command::Permission(answer) => self.automation_permission(answer),
            Command::Share(what) => self.automation_share(&what),
            Command::Suggest(pick) => self.automation_suggest(pick),
            Command::SuggestDelete(row) => self.automation_suggest_delete(row),
            Command::Address(answer) => self.automation_address(answer),
            Command::AddressField(token, text) => self.automation_address_field(&token, &text),
            Command::Password(answer) => self.automation_password(answer),
            Command::PasswordUsername(text) => self.automation_password_username(&text),
            Command::PasswordReveal => self.automation_password_reveal(),
            Command::Notification(click) => match crate::permissions::newest_notification() {
                Some(id) => {
                    if let Ok(p) = self.proxy.lock() {
                        let _ = p.send_event(UserEvent::Notification(id, click));
                    }
                }
                None => eprintln!("lumen-automation: no notification"),
            },
            // Window selection is the `Browser`'s.
            Command::Window(_) => {}
            Command::Quit => event_loop.exit(),
        }
    }

    /// `EngineEvent::FileChooser`: the native dialog for the active tab
    /// (automation: a marker line and `choose-files`); a background tab's
    /// request is canceled.
    fn open_file_chooser(&mut self, tab: TabId, request: &msg::FileChooserRequest) {
        let Some((engine, active)) = self.tabs.engine_of(tab) else {
            return;
        };
        if !active {
            let _ = engine.send(msg::EngineCommand::FilesChosen(request.id, Vec::new()));
            return;
        }
        let owner = self
            .gfx
            .as_ref()
            .map_or(0, |g| sys::window_handle(&g.window));
        self.file_chooser
            .request(engine, request, owner, automation_enabled());
    }

    /// Print `tab`: Ctrl+P / the menu (`requested: false`) or its
    /// `window.print()` (`requested`: the engine waits for settings or a
    /// refusal). One job per window; a request during a job or from a
    /// background tab is refused. Interactively the print dialog opens on a
    /// helper thread and the chosen printer's paper sets the page size; in
    /// automation runs (or with `pdf`) the pages go straight to a PDF file,
    /// never through a dialog.
    fn start_print(&mut self, tab: TabId, requested: bool, pdf: Option<std::path::PathBuf>) {
        let Some((engine, active)) = self.tabs.engine_of(tab) else {
            return;
        };
        // A job whose tab closed before its pages arrived never finishes.
        if self
            .printing
            .active
            .as_ref()
            .is_some_and(|a| a.target.is_some() && self.tabs.engine_of(a.tab).is_none())
        {
            self.printing.active = None;
        }
        if self.printing.active.is_some() || (requested && !active) {
            if requested {
                let _ = engine.send(msg::EngineCommand::PrintDone);
            }
            if pdf.is_some() {
                eprintln!("lumen-print: busy");
            }
            return;
        }
        let pdf = pdf.or_else(|| {
            automation_enabled()
                .then(|| std::env::temp_dir().join(format!("lumen-print-{}.pdf", tab.0)))
        });
        if let Some(path) = pdf {
            self.printing.active = Some(ActiveJob {
                tab,
                engine: engine.clone(),
                target: Some(Target::Pdf(path)),
            });
            self.set_print_status(Status::Printing { done: 0, total: 0 }, false);
            let _ = engine.send(msg::EngineCommand::Print(printing::default_settings()));
            return;
        }
        self.printing.active = Some(ActiveJob {
            tab,
            engine: engine.clone(),
            target: None,
        });
        let owner = self
            .gfx
            .as_ref()
            .map_or(0, |g| sys::window_handle(&g.window));
        let proxy = Arc::clone(&self.proxy);
        let id = self.window_id();
        let report = move |event| {
            if let Ok(p) = proxy.lock() {
                let _ = p.send_event(UserEvent::Print(id, event));
            }
        };
        let (rasterizer, text) = (Arc::clone(&self.rasterizer), Arc::clone(&self.text));
        let spawned = std::thread::Builder::new()
            .name("lumen-print".into())
            .spawn(move || {
                printing::run_printer(owner, engine, requested, rasterizer, text, report)
            });
        if let Err(e) = spawned {
            self.print_event(PrintEvent::Failed(e.to_string()));
        }
    }

    /// `EngineEvent::PrintJob`: the dialog is closed, so the page's script
    /// goes on (`PrintDone`); the pages go to the job's printer thread or
    /// PDF writer.
    fn print_job(&mut self, tab: TabId, job: Box<msg::PrintJob>) {
        let Some(active) = self.printing.active.as_mut().filter(|a| a.tab == tab) else {
            if let Some((engine, _)) = self.tabs.engine_of(tab) {
                let _ = engine.send(msg::EngineCommand::PrintDone);
            }
            return;
        };
        let _ = active.engine.send(msg::EngineCommand::PrintDone);
        let total = job.pages.len();
        match active.target.take() {
            Some(Target::Printer(pages)) => {
                if pages.send(job).is_err() {
                    self.print_event(PrintEvent::Failed("the print thread ended".into()));
                    return;
                }
            }
            Some(Target::Pdf(path)) => {
                let proxy = Arc::clone(&self.proxy);
                let id = self.window_id();
                let report = move |event| {
                    if let Ok(p) = proxy.lock() {
                        let _ = p.send_event(UserEvent::Print(id, event));
                    }
                };
                let (rasterizer, text) = (Arc::clone(&self.rasterizer), Arc::clone(&self.text));
                let spawned = std::thread::Builder::new()
                    .name("lumen-print-pdf".into())
                    .spawn(move || {
                        if job.pages.is_empty() {
                            report(PrintEvent::Finished {
                                pages: 0,
                                path: Some(path),
                            });
                            return;
                        }
                        let progress = |done| report(PrintEvent::Progress { done, total });
                        match printing::write_pdf(&job, &path, &*rasterizer, &*text, progress) {
                            Ok(pages) => report(PrintEvent::Finished {
                                pages,
                                path: Some(path),
                            }),
                            Err(e) => {
                                report(PrintEvent::Failed(format!("{}: {e}", path.display())))
                            }
                        }
                    });
                if let Err(e) = spawned {
                    self.print_event(PrintEvent::Failed(e.to_string()));
                    return;
                }
            }
            None => {
                self.printing.active = None;
                return;
            }
        }
        self.set_print_status(Status::Printing { done: 0, total }, false);
    }

    /// A print helper thread's report.
    fn print_event(&mut self, event: PrintEvent) {
        match event {
            PrintEvent::Chosen(pages) => {
                if let Some(active) = self.printing.active.as_mut() {
                    active.target = Some(Target::Printer(pages));
                }
                self.set_print_status(Status::Printing { done: 0, total: 0 }, false);
            }
            PrintEvent::Canceled => {
                self.printing.active = None;
                self.printing.status = None;
            }
            PrintEvent::Progress { done, total } => {
                self.set_print_status(Status::Printing { done, total }, false);
            }
            PrintEvent::Finished { pages, path } => {
                self.printing.active = None;
                if automation_enabled() {
                    let to = path
                        .as_ref()
                        .map_or("printer".into(), |p| p.display().to_string());
                    eprintln!("lumen-print: {pages} pages {to}");
                }
                match path {
                    _ if pages == 0 => self.printing.status = None,
                    Some(_) => self.set_print_status(Status::Saved(pages), true),
                    None => self.set_print_status(Status::Printed(pages), true),
                }
            }
            PrintEvent::Failed(e) => {
                self.printing.active = None;
                eprintln!("lumen-print: failed: {e}");
                self.set_print_status(Status::Failed, true);
            }
        }
        self.request_redraw();
    }

    /// Show `status` in the print bubble (`linger`: hide it after a while).
    fn set_print_status(&mut self, status: Status, linger: bool) {
        let until = linger.then(|| Instant::now() + printing::STATUS_LINGER);
        self.printing.status = Some((status, until));
        self.request_redraw();
    }

    /// The pointer in window CSS px, read from the OS (OS drags deliver no
    /// pointer moves).
    fn os_cursor(&self) -> Option<Point> {
        let g = self.gfx.as_ref()?;
        let (x, y) = sys::cursor_position(&g.window)?;
        Some(Point::new((x / self.scale) as f32, (y / self.scale) as f32))
    }

    /// One OS file drag step at window point `p`: over the page it goes to
    /// the active engine in document px; elsewhere the page sees the drag
    /// leave, and a drop opens the first file in the active tab.
    fn file_drag_at(&mut self, p: Point, phase: msg::FileDragPhase, files: Vec<SelectedFile>) {
        if self.page_rect().contains(p) {
            let pos = self.to_document(p);
            self.tabs
                .send_active(msg::EngineCommand::FileDrag { phase, pos, files });
            return;
        }
        self.tabs.send_active(msg::EngineCommand::FileDrag {
            phase: msg::FileDragPhase::Leave,
            pos: Point::ZERO,
            files: Vec::new(),
        });
        if phase == msg::FileDragPhase::Drop
            && let Some(url) = files
                .first()
                .and_then(|f| Url::from_file_path(&f.path).ok())
        {
            self.tabs.navigate(url);
        }
    }

    /// Send the OS drag events collected since the last call (a burst of
    /// `HoveredFile`/`DroppedFile`, or a pointer move while a drag is over
    /// the window). Returns when to poll the pointer again.
    fn flush_os_drop(&mut self, now: Instant) -> Option<Instant> {
        if !self.os_drop.dropped.is_empty() {
            let paths = std::mem::take(&mut self.os_drop.dropped);
            self.os_drop.hovered.clear();
            let files = files::selected_files(&paths);
            if let Some(p) = self.os_cursor() {
                self.file_drag_at(p, msg::FileDragPhase::Drop, files);
            }
            self.os_drop.files.clear();
            return None;
        }
        if !self.os_drop.hovered.is_empty() {
            let paths = std::mem::take(&mut self.os_drop.hovered);
            self.os_drop.files = files::selected_files(&paths);
        }
        // (Also while the pointer rests: `dragover` repeats, as in Chrome.)
        if !self.os_drop.files.is_empty()
            && let Some(p) = self.os_cursor()
        {
            let files = self.os_drop.files.clone();
            self.file_drag_at(p, msg::FileDragPhase::Over, files);
        }
        (!self.os_drop.files.is_empty()).then(|| now + OS_DRAG_POLL)
    }

    /// The active tab's find bar has keyboard focus.
    fn find_focused(&self) -> bool {
        self.find_focus
            && !self.omnibox.is_focused()
            && self.tabs.find().is_some_and(FindBar::is_open)
    }

    /// Where the active tab's find bar is drawn, if it is open.
    fn find_layout(&self) -> Option<FindLayout> {
        let bar = self.tabs.find().filter(|b| b.is_open())?;
        let count_w = bar.label().map_or(0.0, |l| {
            chrome::find_count_width(&l, &*self.text, &self.fonts)
        });
        Some(FindLayout::new(self.page_rect(), count_w))
    }

    /// Ctrl+F: open the active tab's find bar (searching again for its last
    /// query) or refocus it, with the query selected.
    fn open_find(&mut self) {
        let Some(bar) = self.tabs.find_mut() else {
            return;
        };
        if bar.open() {
            self.tabs.find_send(true, false);
        }
        if self.omnibox.is_focused() {
            self.omnibox.blur();
        }
        if automation_enabled() {
            eprintln!("lumen-find: open");
        }
        self.find_focus = true;
        self.sync_focus();
        self.request_redraw();
    }

    /// F3 / Ctrl+G: the next or previous match (opens a closed bar).
    fn find_step(&mut self, forward: bool) {
        if self.tabs.find().is_some_and(FindBar::is_open) {
            self.tabs.find_send(forward, true);
        } else {
            self.open_find();
        }
    }

    /// Close the find bar; the page gets the focus back.
    fn close_find(&mut self) {
        if self.tabs.close_find() {
            self.find_focus = false;
            self.find_hover = None;
            self.find_pressed = None;
            self.sync_focus();
            self.request_page_redraw();
        }
    }

    /// A key while the find field has focus.
    fn find_key(&mut self, key: msg::Key, m: Modifiers, text: Option<&str>) {
        let Some(bar) = self.tabs.find_mut() else {
            return;
        };
        match bar.key(key, m, text) {
            FindInput::Search => self.tabs.find_send(true, false),
            FindInput::Step { forward } => self.tabs.find_send(forward, true),
            FindInput::Close => return self.close_find(),
            FindInput::Copy(s) => clipboard::copy(&s),
            FindInput::Cut(s) => {
                clipboard::copy(&s);
                self.tabs.find_send(true, false);
            }
            FindInput::Paste => self.paste(),
            FindInput::Edited | FindInput::Ignored => {}
        }
        self.request_page_redraw();
    }

    /// Pasted, committed (IME) or automation text for the find field.
    fn find_insert(&mut self, s: &str) {
        if self.tabs.find_mut().is_some_and(|bar| bar.insert(s)) {
            self.tabs.find_send(true, false);
        }
        self.request_page_redraw();
    }

    /// A mouse button over the open find bar; returns whether it was
    /// consumed. Presses on the bar never reach the page: the field takes
    /// focus and places the caret, buttons act on a left release over them.
    /// A press elsewhere takes the focus from the field.
    fn find_button(&mut self, state: ElementState, button: winit::event::MouseButton) -> bool {
        let pressed = state == ElementState::Pressed;
        if !pressed && let Some(hit) = self.find_pressed.take() {
            let over = self
                .find_layout()
                .zip(self.pointer)
                .and_then(|(l, p)| l.hit(p));
            if hit != FindHit::Field && over == Some(hit) {
                self.find_click(hit);
            }
            return true;
        }
        let Some(layout) = self.find_layout() else {
            return false;
        };
        let Some(p) = self.pointer else {
            return false;
        };
        let hit = layout.hit(p);
        if !pressed {
            // The release of a non-left press on the bar.
            return hit.is_some() && !self.page_pressed;
        }
        let Some(hit) = hit else {
            if self.find_focus {
                self.find_focus = false;
                self.sync_focus();
                self.request_page_redraw();
            }
            return false;
        };
        if button != winit::event::MouseButton::Left {
            return true;
        }
        if hit == FindHit::Field {
            let extend = self.modifiers().shift && self.find_focused();
            let offset = self.tabs.find().map_or(0, |bar| {
                chrome::find_field_offset_at(&layout, bar.field(), &*self.text, &self.fonts, p.x)
            });
            if let Some(bar) = self.tabs.find_mut() {
                bar.field_mut().move_to(offset, extend);
            }
            if self.omnibox.is_focused() {
                self.omnibox.blur();
                self.request_redraw();
            }
            self.find_focus = true;
            self.sync_focus();
            self.request_page_redraw();
        }
        self.find_pressed = Some(hit);
        true
    }

    /// A click on a find bar button.
    fn find_click(&mut self, hit: FindHit) {
        let has_matches = self.tabs.find().is_some_and(|b| b.matches() > 0);
        match hit {
            FindHit::Previous if has_matches => self.tabs.find_send(false, true),
            FindHit::Next if has_matches => self.tabs.find_send(true, true),
            FindHit::Close => self.close_find(),
            _ => {}
        }
    }

    /// The window in CSS px.
    fn window_rect(&self) -> Rect {
        let (w, h) = self.gfx.as_ref().map_or((0, 0), |g| g.size);
        let s = self.scale as f32;
        Rect::new(0.0, 0.0, w as f32 / s, h as f32 / s)
    }

    /// Open the context menu for `req` from `tab`'s engine at the pointer
    /// (only for the active tab without a dialog; replaces a select list).
    fn open_context_menu(&mut self, tab: TabId, req: &msg::ContextMenuRequest) {
        let Some(active) = self.tabs.active().filter(|t| t.id() == tab) else {
            return;
        };
        let Some(at) = self.pointer else { return };
        if self.tabs.dialog().is_some() {
            return;
        }
        let entries = context_menu::build_items(
            req,
            active.can_go_back(),
            active.can_go_forward(),
            omnibox::view_source_url(active.url()).is_some(),
            self.settings.search_name(),
        );
        self.open_menu(entries, at);
    }

    /// Close the context menu; whether one was open.
    fn close_context_menu(&mut self) -> bool {
        self.menu_pressed = false;
        let open = self.context_menu.take().is_some();
        if open {
            self.request_redraw();
        }
        open
    }

    /// A mouse button while the context menu is open; returns whether it was
    /// consumed. A left click on an item chooses it; a press outside closes
    /// the menu and is consumed (with its release), except a right press on
    /// the page, which opens a fresh menu there.
    fn menu_button(&mut self, state: ElementState, button: winit::event::MouseButton) -> bool {
        let pressed = state == ElementState::Pressed;
        let Some(menu) = &self.context_menu else {
            return !pressed && std::mem::take(&mut self.menu_swallow_release);
        };
        let Some(p) = self.pointer else {
            return false;
        };
        let rect = menu.rect(self.window_rect());
        let inside = rect.contains(p);
        let item = menu.item_at(rect, p);
        let left = button == winit::event::MouseButton::Left;
        if pressed {
            if inside {
                self.menu_pressed = left;
                return true;
            }
            self.close_context_menu();
            if button == winit::event::MouseButton::Right && p.y >= self.page_top() {
                return false;
            }
            self.menu_swallow_release = true;
            return true;
        }
        // Released: the release of the right press that opened the menu
        // still reaches the page.
        if self.page_pressed {
            self.page_pressed = false;
            let pos = self.to_document(p);
            let modifiers = self.modifiers();
            let b = match button {
                winit::event::MouseButton::Middle => MouseButton::Middle,
                winit::event::MouseButton::Right => MouseButton::Right,
                _ => MouseButton::Left,
            };
            self.tabs.send_input(InputEvent::MouseUp {
                pos,
                button: b,
                modifiers,
            });
        }
        let pressed_inside = std::mem::take(&mut self.menu_pressed);
        if inside
            && left
            && pressed_inside
            && let Some(i) = item
        {
            self.activate_menu_item(i);
        }
        true
    }

    /// A key while the context menu is open (everything else is blocked).
    fn menu_key(&mut self, key: msg::Key) {
        use msg::NamedKey;
        let Some(menu) = &mut self.context_menu else {
            return;
        };
        match key {
            msg::Key::Named(NamedKey::Escape) => {
                self.close_context_menu();
            }
            msg::Key::Named(k @ (NamedKey::ArrowDown | NamedKey::ArrowUp)) => {
                if menu.step(k == NamedKey::ArrowDown) {
                    self.request_redraw();
                }
            }
            msg::Key::Named(NamedKey::Enter) => match menu.highlighted() {
                Some(i) => {
                    self.activate_menu_item(i);
                }
                None => {
                    self.close_context_menu();
                }
            },
            _ => {}
        }
    }

    /// Close the menu and run enabled item `i`; `false` (menu kept) when
    /// the item is disabled.
    fn activate_menu_item(&mut self, i: usize) -> bool {
        let Some(action) = self.context_menu.as_ref().and_then(|m| m.action(i)) else {
            return false;
        };
        self.close_context_menu();
        let now = Instant::now();
        match action {
            MenuAction::Cut => self.send_shortcut('x'),
            MenuAction::Copy => self.send_shortcut('c'),
            MenuAction::Paste => self.send_shortcut('v'),
            MenuAction::SelectAll => self.send_shortcut('a'),
            MenuAction::OpenInNewTab {
                url,
                initiator,
                sandbox,
            } => self.tabs.open_link(url, *initiator, sandbox, now),
            MenuAction::CopyAddress(url) => self.tabs.copy_to_clipboard(url.as_str()),
            MenuAction::Search(query) => {
                let url = omnibox::search_url(&query, self.settings.search_template());
                self.tabs.open_tab(url, OpenMode::Foreground, None, now);
            }
            MenuAction::Back => self.run_action(Action::Back),
            MenuAction::Forward => self.run_action(Action::Forward),
            MenuAction::Reload => self.run_action(Action::Reload),
            MenuAction::ViewSource => self.run_action(Action::ViewSource),
            MenuAction::Print => self.run_action(Action::Print),
            other => self.run_menu_action(other),
        }
        true
    }

    /// What pressing Ctrl+`c` sends the page (key down and up), so page key
    /// handlers and the engine's clipboard/select-all paths run.
    fn send_shortcut(&mut self, c: char) {
        let event = msg::KeyEvent {
            key: msg::Key::Character(c),
            modifiers: Modifiers {
                ctrl: true,
                ..Modifiers::default()
            },
            repeat: false,
        };
        self.tabs.send_input(InputEvent::KeyDown(event));
        self.tabs.send_input(InputEvent::KeyUp(event));
    }

    /// Page-area CSS px → window CSS px, then the normal pointer-move path
    /// (so hover/pointer state and the page's cursor updates behave as with
    /// a real mouse).
    fn automation_move(&mut self, x: f32, y: f32) {
        let p = Point::new(x * self.page_zoom, y * self.page_zoom + self.page_top());
        if self.pointer_lock.is_some() {
            // (`x`, `y`: how far it moves.)
            self.tabs
                .send_input(InputEvent::LockedMove { dx: x, dy: y });
            return;
        }
        // Exactly what a real pointer move does (no forced redraw), so
        // automation measures real input latency.
        self.on_pointer_move(p);
    }

    fn on_mouse_button(&mut self, state: ElementState, button: winit::event::MouseButton) {
        if self.menu_button(state, button)
            || self.prompt_button(state, button)
            || self.autofill_button(state, button)
            || self.downloads_button(state, button)
            || self.zoom_button(state, button)
            || self.share_button(state, button)
            || self.picker_button(state, button)
            || self.popup_button(state, button)
            || self.find_button(state, button)
        {
            return;
        }
        use winit::event::MouseButton as W;
        let pressed = state == ElementState::Pressed;
        let button = match button {
            W::Left => MouseButton::Left,
            W::Middle => MouseButton::Middle,
            W::Right => MouseButton::Right,
            W::Back => {
                if pressed {
                    self.tabs.back();
                    self.request_redraw();
                }
                return;
            }
            W::Forward => {
                if pressed {
                    self.tabs.forward();
                    self.request_redraw();
                }
                return;
            }
            W::Other(_) => return,
        };
        let Some(p) = self.pointer else { return };
        let modifiers = self.modifiers();
        if pressed && button == MouseButton::Left && self.frame_press(p) {
            return;
        }
        if pressed {
            if p.y < self.page_top() {
                let layout = self.layout();
                let hit = layout.hit(p, self.tabs.active_index());
                self.pressed = hit;
                if matches!(hit, Hit::Caption(_)) {
                    // Pressed caption buttons are drawn darker.
                    self.request_redraw();
                }
                if button != MouseButton::Left {
                    return;
                }
                match hit {
                    Hit::Tab(i) => {
                        self.activate(i);
                        self.tab_drag = Some(TabDrag {
                            index: i,
                            start: p,
                            dragging: false,
                        });
                    }
                    Hit::Omnibox => {
                        if self.omnibox.is_focused() {
                            let offset = chrome::omnibox_offset_at(
                                &layout,
                                &self.omnibox,
                                &*self.text,
                                &self.fonts,
                                p.x,
                            );
                            self.omnibox.move_to(offset, modifiers.shift);
                            self.omnibox_drag = true;
                            self.request_redraw();
                        } else {
                            self.focus_omnibox();
                        }
                    }
                    _ => {}
                }
                if hit != Hit::Omnibox && self.omnibox.is_focused() {
                    self.omnibox.blur();
                    self.request_redraw();
                }
            } else {
                if self.omnibox.is_focused() {
                    self.omnibox.blur();
                    self.request_redraw();
                }
                if let Some(layout) = self.dialog_layout() {
                    if button == MouseButton::Left {
                        self.dialog_click(&layout, p, modifiers.shift);
                    }
                    return;
                }
                if self.tabs.bubble().is_some() {
                    self.request_page_redraw(); // the press hides the validation bubble
                }
                self.page_pressed = true;
                let pos = self.to_document(p);
                self.tabs.send_input(InputEvent::MouseDown {
                    pos,
                    button,
                    modifiers,
                });
            }
        } else {
            self.omnibox_drag = false;
            if button == MouseButton::Left
                && let Some(drag) = self.tab_drag.take()
                && drag.dragging
            {
                self.pressed = Hit::None;
                self.drop_tab(drag, p);
                return;
            }
            if self.page_pressed {
                self.page_pressed = false;
                let pos = self.to_document(p);
                self.tabs.send_input(InputEvent::MouseUp {
                    pos,
                    button,
                    modifiers,
                });
                return;
            }
            let hit = self.layout().hit(p, self.tabs.active_index());
            let pressed_hit = std::mem::take(&mut self.pressed);
            if matches!(pressed_hit, Hit::Caption(_)) {
                self.request_redraw();
            }
            if hit != pressed_hit {
                return;
            }
            match (button, hit) {
                (MouseButton::Left, Hit::CloseTab(i))
                | (MouseButton::Middle, Hit::Tab(i) | Hit::CloseTab(i)) => {
                    self.close_tab(i);
                }
                (MouseButton::Left, Hit::NewTab) => self.new_tab(),
                (MouseButton::Left, Hit::Back) => {
                    self.tabs.back();
                    self.request_redraw();
                }
                (MouseButton::Left, Hit::Forward) => {
                    self.tabs.forward();
                    self.request_redraw();
                }
                (MouseButton::Left, Hit::Reload) => self.reload_or_stop(),
                (MouseButton::Left, Hit::ShareStop(i)) => self.stop_share(i),
                (MouseButton::Left, Hit::ShareSwitch(i)) => self.switch_share(i),
                (MouseButton::Left, Hit::Menu) => self.open_app_menu(),
                (MouseButton::Left, Hit::Site) => self.open_site_info(),
                (MouseButton::Right, hit) => self.chrome_menu(hit, p),
                (MouseButton::Left, Hit::Downloads) => self.toggle_downloads(),
                (MouseButton::Left, Hit::Star) => {
                    if self.star_state().is_some() {
                        self.toggle_bookmark();
                    }
                }
                (MouseButton::Left, Hit::Caption(b)) => self.caption_click(b),
                (MouseButton::Left | MouseButton::Middle, Hit::Bookmark(i)) => {
                    self.open_bookmark(i, button == MouseButton::Middle || modifiers.ctrl);
                }
                _ => {}
            }
        }
    }

    /// A left press in the page area while the active tab shows a dialog.
    fn dialog_click(&mut self, layout: &DialogLayout, p: Point, shift: bool) {
        match layout.hit(p) {
            DialogHit::Ok => {
                if let Some(reply) = self.tabs.dialog().map(Dialog::accept) {
                    self.tabs.answer_dialog(reply);
                }
            }
            DialogHit::Cancel => self.tabs.answer_dialog(Dialog::cancel()),
            DialogHit::Field => {
                if let Some(field) = self.tabs.dialog().and_then(Dialog::field) {
                    let offset = chrome::dialog_field_offset_at(
                        layout,
                        field,
                        &*self.text,
                        &self.fonts,
                        p.x,
                    );
                    if let Some(field) = self.tabs.dialog_mut().and_then(Dialog::field_mut) {
                        field.move_to(offset, shift);
                    }
                }
            }
            DialogHit::Card | DialogHit::None => {}
        }
        self.request_page_redraw();
    }

    /// A mouse button while a select list is open; returns whether it was
    /// consumed. A press outside the list dismisses it and still acts (on
    /// the select itself the page closes the list instead of opening it
    /// again); a left release over a row chooses it. The release of the
    /// press that opened the list still reaches the page.
    fn popup_button(&mut self, state: ElementState, button: winit::event::MouseButton) -> bool {
        let Some(g) = self.popup_geometry() else {
            self.popup_pressed = false;
            return false;
        };
        let Some(p) = self.pointer else {
            return false;
        };
        let inside = g.rect.contains(p);
        let left = button == winit::event::MouseButton::Left;
        if state == ElementState::Pressed {
            if inside {
                self.popup_pressed = left;
                return true;
            }
            let anchor = self.tabs.popup().map(|pp| pp.anchor());
            if !anchor.is_some_and(|a| self.page_map().to_window(a).contains(p)) {
                self.tabs.close_popup();
            }
            self.request_redraw();
            return false;
        }
        // Released.
        if self.page_pressed {
            self.page_pressed = false;
            let pos = self.to_document(p);
            let modifiers = self.modifiers();
            let b = match button {
                winit::event::MouseButton::Middle => MouseButton::Middle,
                winit::event::MouseButton::Right => MouseButton::Right,
                _ => MouseButton::Left,
            };
            self.tabs.send_input(InputEvent::MouseUp {
                pos,
                button: b,
                modifiers,
            });
        }
        let pressed_inside = std::mem::take(&mut self.popup_pressed);
        if inside && left {
            let reply = self.tabs.popup().and_then(|pp| {
                let row = pp.item_at(&g, p)?;
                match pp.click(row) {
                    PopupInput::Reply(r) => Some(r),
                    _ => None,
                }
            });
            // A drag from the select into the list chooses on release too.
            if let Some(reply) = reply.filter(|_| pressed_inside || self.pressed == Hit::None) {
                self.tabs.answer_popup(reply);
                self.request_redraw();
            }
        }
        true
    }

    /// Where the active tab's select list is drawn (window CSS px).
    fn popup_geometry(&mut self) -> Option<PopupGeometry> {
        let map = self.page_map();
        let (w, h) = self.gfx.as_ref().map_or((0, 0), |g| g.size);
        let s = self.scale as f32;
        let window = Rect::new(0.0, 0.0, w as f32 / s, h as f32 / s);
        let text = &*self.text;
        let popup = self.tabs.popup_mut()?;
        let anchor = map.to_window(popup.anchor());
        let content_w = popup.content_width(|pp| chrome::popup_content_width(pp, text));
        Some(popup.place(anchor, window, content_w))
    }

    /// A key while the select list is open (page input is blocked).
    fn popup_key(&mut self, key: msg::Key, m: Modifiers) {
        let now = Instant::now();
        let Some(popup) = self.tabs.popup_mut() else {
            return;
        };
        match popup.key(&key, m, now) {
            PopupInput::Ignored => {}
            PopupInput::Changed => self.request_page_redraw(),
            PopupInput::Reply(reply) => {
                self.tabs.answer_popup(reply);
                self.request_page_redraw();
            }
            PopupInput::Close => {
                self.tabs.close_popup();
                self.request_page_redraw();
            }
        }
    }

    fn on_wheel(&mut self, delta: MouseScrollDelta) {
        self.close_context_menu();
        if self.pointer.is_some_and(|p| p.y < chrome::TAB_STRIP_H) {
            // More tabs than fit: the wheel moves the strip.
            let by = match delta {
                MouseScrollDelta::LineDelta(x, y) => (x + y) * chrome::STRIP_WHEEL,
                MouseScrollDelta::PixelDelta(p) => ((p.x + p.y) / self.scale) as f32,
            };
            let to = (self.tab_scroll - by).clamp(0.0, self.layout().max_tab_scroll);
            if to != self.tab_scroll {
                self.tab_scroll = to;
                self.request_redraw();
            }
            return;
        }
        if self.tabs.dialog().is_some() {
            return; // modal
        }
        if self.share_wheel(delta) {
            return;
        }
        if self.modifiers.control_key() && self.pointer.is_some_and(|p| p.y >= self.page_top()) {
            // Ctrl+wheel over the page zooms (one level per notch, per 100
            // px of smooth scrolling); the page gets no wheel event.
            let steps = match delta {
                MouseScrollDelta::LineDelta(_, y) => {
                    self.zoom_wheel = 0.0;
                    if y > 0.0 {
                        1
                    } else if y < 0.0 {
                        -1
                    } else {
                        0
                    }
                }
                MouseScrollDelta::PixelDelta(p) => {
                    self.zoom_wheel += p.y / self.scale;
                    let n = (self.zoom_wheel / 100.0).trunc();
                    self.zoom_wheel -= n * 100.0;
                    n as i32
                }
            };
            let step = if steps > 0 {
                ZoomStep::In
            } else {
                ZoomStep::Out
            };
            // The PDF viewer zooms the PDF instead (its Ctrl+= / Ctrl+-).
            if self.tabs.active().is_some_and(|t| t.pdf_viewer()) {
                let ch = if steps > 0 { '=' } else { '-' };
                let key = msg::KeyEvent {
                    key: msg::Key::Character(ch),
                    modifiers: Modifiers {
                        ctrl: true,
                        ..Modifiers::default()
                    },
                    repeat: false,
                };
                for _ in 0..steps.unsigned_abs() {
                    self.tabs.send_input(InputEvent::KeyDown(key));
                    self.tabs.send_input(InputEvent::KeyUp(key));
                }
                return;
            }
            for _ in 0..steps.unsigned_abs() {
                self.zoom(step);
            }
            return;
        }
        if self.picker_wheel(delta) {
            return;
        }
        if self.autofill_wheel(delta) {
            return;
        }
        if let Some(g) = self.popup_geometry()
            && self.pointer.is_some_and(|p| g.rect.contains(p))
        {
            let rows = match delta {
                MouseScrollDelta::LineDelta(_, y) => (-y * 3.0).round() as isize,
                MouseScrollDelta::PixelDelta(p) => {
                    (-p.y / self.scale / f64::from(g.row_h)).round() as isize
                }
            };
            if let Some(popup) = self.tabs.popup_mut()
                && popup.scroll(rows) == PopupInput::Changed
            {
                self.request_page_redraw();
            }
            return;
        }
        if self.tabs.close_popup() {
            self.request_page_redraw();
        }
        if let (Some(layout), Some(p)) = (self.find_layout(), self.pointer)
            && layout.rect.contains(p)
        {
            return; // over the find bar
        }
        // Window CSS px; the document moves `1 / zoom` as far.
        let (mut dx, mut dy) = match delta {
            MouseScrollDelta::LineDelta(x, y) => (-x * LINE_SCROLL, -y * LINE_SCROLL),
            MouseScrollDelta::PixelDelta(p) => {
                ((-p.x / self.scale) as f32, (-p.y / self.scale) as f32)
            }
        };
        (dx, dy) = (dx / self.page_zoom, dy / self.page_zoom);
        if self.modifiers.shift_key() && dx == 0.0 {
            (dx, dy) = (dy, 0.0);
        }
        // The engine decides: wheel over an iframe scrolls that frame, over
        // the page it answers with `ScrollTo`.
        if let Some(p) = self.pointer.filter(|p| p.y >= self.page_top()) {
            let pos = self.to_document(p);
            self.tabs.send_input(InputEvent::Wheel { pos, dx, dy });
            return;
        }
        if self.tabs.scroll_by(dx, dy) {
            self.request_page_redraw();
        }
    }

    /// Keep the engines' keyboard focus in sync: the page area has it while
    /// the window is focused and the omnibox is not.
    fn sync_focus(&mut self) {
        let focused = self.window_focused
            && !self.omnibox.is_focused()
            && !self.find_focused()
            && !self.bubble_field_focused();
        self.tabs.set_page_focus(focused);
    }

    /// Resolve the theme from the settings and the OS theme and apply it:
    /// the engines' `prefers-color-scheme`, the canvas of tabs without a
    /// frame yet, internal pages (open new-tab pages reload), the frame.
    fn apply_theme(&mut self) {
        let resolved = themes::resolve(self.settings.theme, self.os_scheme);
        // Pages keep the user's scheme; an incognito window's chrome (and
        // its internal pages) is always the dark incognito palette.
        self.tabs.set_color_scheme(resolved.scheme);
        let canvas = match resolved.scheme {
            ColorScheme::Dark => lumen_paint::DARK_CANVAS,
            ColorScheme::Light => Color::WHITE,
        };
        self.blank = DisplayList::new(Size::ZERO, canvas);
        let theme = if self.incognito {
            themes::incognito()
        } else {
            resolved
        };
        if theme != self.theme {
            self.pages.set_theme(theme.clone());
            self.theme = theme;
            self.tabs.reload_where(|t| t.url().as_str() == NEW_TAB_URL);
        }
        self.frame_theme_changed();
        self.request_redraw();
    }

    /// Open bookmarks-bar item `idx` here, or in a background tab.
    fn open_bookmark(&mut self, idx: usize, background: bool) {
        let Some(url) = self.bar_items.get(idx).map(|b| b.url.clone()) else {
            return;
        };
        if background {
            self.tabs
                .open_tab(url, OpenMode::Background, None, Instant::now());
        } else {
            self.tabs.navigate(url);
        }
        self.request_redraw();
    }

    /// Who has the keys right now (routing input).
    fn key_context(&self) -> KeyContext {
        KeyContext {
            omnibox_focused: self.omnibox.is_focused(),
            dialog_shown: self.tabs.dialog().is_some(),
            popup_shown: self.tabs.popup().is_some()
                || self.context_menu.is_some()
                || self.picker_of_share(),
            loading: self.tabs.active().is_some_and(|t| t.is_loading()),
            find_focused: self.find_focused(),
            fullscreen: self.fullscreen,
        }
    }

    /// A shortcut the page may override: its `keydown` goes to the active
    /// page, and `action` runs when the engine answers `KeyUnhandled` (see
    /// [`App::engine_event`]); without a live engine it runs at once.
    /// Returns whether the key went to the page (its release follows it).
    fn page_first_shortcut(&mut self, key: msg::KeyEvent, action: Action) -> bool {
        let Some(tab) = self.tabs.active().filter(|t| t.is_live()).map(|t| t.id()) else {
            self.run_action(action);
            return false;
        };
        self.sync_focus();
        let now = Instant::now();
        self.pending_shortcuts.retain(|p| p.until >= now);
        self.pending_shortcuts.push(PendingShortcut {
            tab,
            key,
            action,
            until: now + PendingShortcut::WAIT,
        });
        if let Some(trace) = &mut self.trace {
            trace.key(Instant::now());
        }
        self.tabs.send_input(InputEvent::KeyDown(key));
        true
    }

    fn on_key(&mut self, event: &KeyEvent) {
        let m = self.modifiers();
        if self.pointer_lock.is_some()
            && event.logical_key == winit::keyboard::Key::Named(winit::keyboard::NamedKey::Escape)
        {
            self.take_pointer_back();
            return;
        }
        let ctx = self.key_context();
        let text = event.text.as_deref();
        if self.downloads_open
            && event.logical_key == winit::keyboard::Key::Named(winit::keyboard::NamedKey::Escape)
            && m == Modifiers::default()
        {
            self.close_downloads();
            return;
        }
        match keys::route(&event.logical_key, m, ctx) {
            Route::Shell(action) => self.run_action(action),
            Route::PageFirst(action) => {
                // Only the keydown: a shortcut types nothing.
                let Some(key) = keys::dom_key(&event.logical_key) else {
                    return;
                };
                let key = msg::KeyEvent {
                    key,
                    modifiers: m,
                    repeat: event.repeat,
                };
                if self.page_first_shortcut(key, action)
                    && !self.keys_down.contains(&event.physical_key)
                    && self.keys_down.len() < MAX_KEYS_DOWN
                {
                    self.keys_down.push(event.physical_key);
                }
            }
            Route::Omnibox => {
                if let Some(key) = keys::dom_key_or_text(&event.logical_key, text) {
                    self.omnibox_key(key, m, text);
                    self.request_redraw();
                }
            }
            Route::Dialog => {
                if let Some(key) = keys::dom_key_or_text(&event.logical_key, text) {
                    self.dialog_key(key, m, text);
                }
            }
            Route::Popup => {
                if let Some(key) = keys::dom_key_or_text(&event.logical_key, text) {
                    if self.context_menu.is_some() {
                        self.menu_key(key);
                    } else if !self.share_key(key, m.shift) {
                        self.popup_key(key, m);
                        // The page sees the release of the key that closed it.
                        if self.tabs.popup().is_none()
                            && !self.keys_down.contains(&event.physical_key)
                            && self.keys_down.len() < MAX_KEYS_DOWN
                        {
                            self.keys_down.push(event.physical_key);
                        }
                    }
                }
            }
            Route::Find => {
                if let Some(key) = keys::dom_key_or_text(&event.logical_key, text) {
                    self.find_key(key, m, text);
                }
            }
            Route::Page => self.page_key(event, m),
        }
    }

    /// A key release: forwarded only if its press went to the page.
    fn on_key_up(&mut self, event: &KeyEvent) {
        let Some(i) = self.keys_down.iter().position(|k| *k == event.physical_key) else {
            return;
        };
        self.keys_down.swap_remove(i);
        if let Some(key) = keys::dom_key(&event.logical_key) {
            let modifiers = self.modifiers();
            self.tabs.send_input(InputEvent::KeyUp(msg::KeyEvent {
                key,
                modifiers,
                repeat: false,
            }));
        }
    }

    fn run_action(&mut self, action: Action) {
        self.close_context_menu();
        if self.too_small_for(&action) {
            return;
        }
        match action {
            Action::NewTab => self.new_tab(),
            Action::CloseTab => self.close_tab(self.tabs.active_index()),
            Action::FocusOmnibox => self.focus_omnibox(),
            Action::Reload => self.reload(),
            Action::ActivateTab(i) => self.activate(i),
            Action::ActivateLastTab => self.activate(self.tabs.tabs().len().saturating_sub(1)),
            Action::CycleTab { forward } => self.cycle_tab(forward),
            Action::Back => {
                self.tabs.back();
                self.request_redraw();
            }
            Action::Forward => {
                self.tabs.forward();
                self.request_redraw();
            }
            Action::Stop => {
                self.tabs.stop();
                self.request_redraw();
            }
            Action::Find(FindKey::Open) => self.open_find(),
            Action::Find(FindKey::Step { forward }) => self.find_step(forward),
            Action::Zoom(step) => self.zoom(step),
            Action::ReopenTab => {
                if self.tabs.reopen_closed(Instant::now()) {
                    self.omnibox.blur();
                    self.find_focus = false;
                    self.zoom_bubble = None;
                    self.request_redraw();
                }
            }
            Action::Home => {
                self.tabs
                    .navigate(Url::parse(NEW_TAB_URL).expect("static URL"));
                self.request_redraw();
            }
            Action::Fullscreen => self.toggle_fullscreen(),
            Action::History => self.open_list_page(HISTORY_URL),
            Action::Downloads => self.open_list_page(DOWNLOADS_URL),
            Action::BookmarkManager => self.open_list_page(BOOKMARKS_URL),
            Action::AppMenu => self.open_app_menu(),
            Action::NewWindow => self.requests.push(WindowRequest::Open { incognito: false }),
            Action::NewIncognitoWindow => {
                self.requests.push(WindowRequest::Open { incognito: true });
            }
            Action::CloseWindow => self.requests.push(WindowRequest::Close),
            Action::SearchOmnibox => {
                self.find_focus = false;
                self.omnibox.focus_search();
                self.request_redraw();
            }
            Action::ClearBrowsingData => self.open_clear_data(),
            Action::SavePage => self.save_page(None),
            Action::MoveTab { right } => self.move_active_tab(right),
            Action::ToggleBookmarksBar => self.toggle_bookmarks_bar(),
            Action::Bookmark => self.toggle_bookmark(),
            Action::Print => {
                if let Some(tab) = self.tabs.active().map(|t| t.id()) {
                    self.start_print(tab, false, None);
                }
            }
            Action::ViewSource => {
                // In a new foreground tab right after the current one.
                if let Some(url) = self
                    .tabs
                    .active()
                    .and_then(|t| omnibox::view_source_url(t.url()))
                {
                    let at = self.tabs.active_index() + 1;
                    self.find_focus = false;
                    self.omnibox.blur();
                    self.tabs
                        .open_tab(url, OpenMode::Foreground, Some(at), Instant::now());
                    self.request_redraw();
                }
            }
        }
    }

    fn reload(&mut self) {
        self.tabs.reload();
        self.request_redraw();
    }

    /// Fetch the clipboard off the UI thread; it arrives as `UserEvent::Paste`.
    fn paste(&self) {
        let proxy = self.proxy.clone();
        let id = self.window_id();
        std::thread::spawn(move || {
            if let Some(text) = clipboard::paste()
                && let Ok(p) = proxy.lock()
            {
                let _ = p.send_event(UserEvent::Paste(id, text));
            }
        });
    }

    fn omnibox_key(&mut self, key: msg::Key, m: Modifiers, text: Option<&str>) {
        if self.suggest_key(&key, m) {
            return;
        }
        match key {
            msg::Key::Named(msg::NamedKey::Enter) => {
                // Ctrl+Enter: www.….com; Alt+Enter: a new foreground tab.
                let target = if m.ctrl {
                    self.omnibox.ctrl_enter_target()
                } else {
                    self.omnibox.target()
                };
                if let Some(url) = target {
                    if m.alt {
                        self.tabs
                            .open_tab(url, OpenMode::Foreground, None, Instant::now());
                    } else {
                        self.tabs.navigate(url);
                    }
                }
                self.omnibox.blur();
            }
            msg::Key::Named(msg::NamedKey::Escape) => {
                let url_text = self.url_text();
                if self.omnibox.text() != url_text {
                    self.omnibox.focus(&url_text);
                } else {
                    self.omnibox.blur();
                }
            }
            msg::Key::Named(msg::NamedKey::Delete) if m.shift && !m.ctrl => {
                // Shift+Delete on the shown suggestion forgets that history
                // entry; without one it is a plain Delete.
                match self.omnibox.remove_completion() {
                    Some(url) => self.forget_page(url.as_str()),
                    None => self.omnibox.delete(),
                }
                self.update_suggestions();
            }
            _ => {
                let before = self.omnibox.text().to_owned();
                match self
                    .omnibox
                    .edit_key(key, m, text, Some(&self.tabs.history()))
                {
                    Edit::Copy(s) => clipboard::copy(&s),
                    Edit::Paste => self.paste(),
                    Edit::Handled | Edit::Unhandled => {}
                }
                if self.omnibox.text() != before {
                    self.update_suggestions();
                }
            }
        }
    }

    fn dialog_key(&mut self, key: msg::Key, m: Modifiers, text: Option<&str>) {
        let Some(dialog) = self.tabs.dialog_mut() else {
            return;
        };
        match dialog.key(key, m, text) {
            DialogInput::Reply(reply) => self.tabs.answer_dialog(reply),
            DialogInput::Copy(s) => clipboard::copy(&s),
            DialogInput::Paste => self.paste(),
            DialogInput::Edited | DialogInput::Ignored => {}
        }
        self.request_page_redraw();
    }

    /// Forward a key press to the page (`KeyDown` + committed `Text`); its
    /// scrolling default runs only if the engine answers `KeyUnhandled`.
    fn page_key(&mut self, event: &KeyEvent, m: Modifiers) {
        let Some(key) = keys::dom_key_or_text(&event.logical_key, event.text.as_deref()) else {
            return;
        };
        self.sync_focus();
        if self.picker_key(&key, m) {
            return;
        }
        if self.autofill_key(&key, m) {
            return;
        }
        if self.tabs.bubble().is_some() {
            self.request_page_redraw(); // the key hides the validation bubble
        }
        if let Some(trace) = &mut self.trace {
            trace.key(Instant::now());
        }
        self.tabs.send_input(InputEvent::KeyDown(msg::KeyEvent {
            key,
            modifiers: m,
            repeat: event.repeat,
        }));
        if !self.keys_down.contains(&event.physical_key) && self.keys_down.len() < MAX_KEYS_DOWN {
            self.keys_down.push(event.physical_key);
        }
        for c in keys::text_chars(event.text.as_deref(), m) {
            self.tabs.send_input(InputEvent::Text(c));
        }
    }

    /// An IME event. A page text field or editing host composes in the
    /// page (`Composition`/`CompositionEnd`: composition events, text
    /// underlined in place); elsewhere the composition is drawn at the
    /// caret and commits are inserted into the focused field (the omnibox,
    /// a prompt field, the find bar).
    fn on_ime(&mut self, ime: Ime) {
        match ime {
            Ime::Enabled => {}
            Ime::Preedit(s, cursor) if self.page_composing || self.ime_to_page() => {
                // winit clears the preedit before each commit: the commit
                // or the end of the composition (`Disabled`) follows.
                if !s.is_empty() {
                    self.page_composing = true;
                    self.tabs.send_input(InputEvent::Composition {
                        text: s,
                        cursor: cursor.map(|c| c.1),
                    });
                    if let Some(trace) = &mut self.trace {
                        trace.key(Instant::now());
                    }
                }
            }
            Ime::Commit(s) if self.page_composing || self.ime_to_page() => {
                self.page_composing = false;
                self.tabs
                    .send_input(InputEvent::CompositionEnd { committed: s });
                if let Some(trace) = &mut self.trace {
                    trace.key(Instant::now());
                }
            }
            Ime::Preedit(s, cursor) => {
                let next = (!s.is_empty()).then(|| (s, cursor.map(|c| c.1)));
                if next != self.preedit {
                    self.preedit = next;
                    self.request_page_redraw();
                }
            }
            Ime::Commit(s) => {
                if self.preedit.take().is_some() {
                    self.request_page_redraw();
                }
                if self.omnibox.is_focused() {
                    self.omnibox.insert(&s, Some(&self.tabs.history()));
                    self.update_suggestions();
                    self.request_redraw();
                } else if let Some(field) = self.tabs.dialog_mut().and_then(Dialog::field_mut) {
                    field.insert(&s, None);
                    self.request_redraw();
                } else if self.find_focused() {
                    self.find_insert(&s);
                } else if !self.bubble_field_insert(&s)
                    && self.tabs.popup().is_none()
                    && self.context_menu.is_none()
                {
                    for c in s.chars().filter(|c| !c.is_control()) {
                        self.tabs.send_input(InputEvent::Text(c));
                    }
                    if let Some(trace) = &mut self.trace {
                        trace.key(Instant::now());
                    }
                }
            }
            Ime::Disabled => {
                self.cancel_page_composition();
                if self.preedit.take().is_some() {
                    self.request_page_redraw();
                }
            }
        }
    }

    /// IME input goes to the page: a page text field or editing host has
    /// the caret and no browser field, dialog or popup takes keys.
    fn ime_to_page(&self) -> bool {
        !self.omnibox.is_focused()
            && self.tabs.dialog().is_none()
            && !self.find_focused()
            && self.tabs.popup().is_none()
            && self.context_menu.is_none()
            && !self.bubble_field_focused()
            && self.tabs.text_input().is_some()
    }

    /// The IME ended without a commit: cancel the page's composition.
    fn cancel_page_composition(&mut self) {
        if std::mem::take(&mut self.page_composing) {
            self.tabs.send_input(InputEvent::Composition {
                text: String::new(),
                cursor: None,
            });
        }
    }

    /// Whether the caret may blink: window and page area focused, no dialog,
    /// select list or IME composition over it.
    fn caret_active(&self) -> bool {
        self.window_focused
            && !self.omnibox.is_focused()
            && self.tabs.dialog().is_none()
            && self.tabs.popup().is_none()
            && self.context_menu.is_none()
            && !self.find_focused()
            && !self.bubble_field_focused()
            && self.preedit.is_none()
    }

    /// The page area in device px.
    fn page_px(&self) -> PxRect {
        let (w, h) = self.gfx.as_ref().map_or((0, 0), |g| g.size);
        let top = self.chrome_px();
        PxRect {
            x: 0,
            y: top,
            w,
            h: h.saturating_sub(top),
        }
    }

    /// Where (device px) and in which color the caret is drawn now, if at all.
    fn caret_px(&self, now: Instant) -> Option<(PxRect, Color)> {
        if !self.caret.visible(now) {
            return None;
        }
        let state = self.caret.state()?;
        let scroll = self.tabs.active()?.scroll();
        let rect = caret::device_rect(state, scroll, self.page_px(), self.page_scale())?;
        Some((rect, state.color))
    }

    /// Take the active tab's caret state (a tab switch or new document
    /// changes it) and whether it may blink now.
    fn update_caret_state(&mut self, now: Instant) {
        let state = self.tabs.text_input().copied();
        if self.caret.state() != state.as_ref() {
            self.caret.set(state, now);
        }
        let active = self.caret_active();
        self.caret.set_active(active, now);
    }

    /// Bring the caret overlay up to date without a full redraw: erase the
    /// drawn caret, draw the current one and present just those pixels.
    fn update_caret(&mut self, now: Instant) {
        self.update_caret_state(now);
        if self.redraw.get() != Redraw::None {
            return; // the pending redraw draws it
        }
        let want = self.caret_px(now);
        if want.map(|w| w.0) == self.overlay.drawn() {
            return;
        }
        let Some(gfx) = self.gfx.as_mut() else {
            return;
        };
        let size = gfx.window.inner_size();
        if gfx.size != (size.width, size.height) {
            self.request_redraw();
            return;
        }
        let mut buffer = match gfx.surface.buffer_mut() {
            Ok(b) if b.age() != 0 && b.len() == (size.width * size.height) as usize => b,
            _ => {
                self.request_redraw();
                return;
            }
        };
        let width = size.width;
        let mut damage = Vec::with_capacity(2);
        damage.extend(self.overlay.erase(&mut buffer, width));
        if let Some((rect, color)) = want {
            self.overlay.draw(&mut buffer, width, rect, color);
            damage.extend(self.overlay.drawn());
        }
        let damage: Vec<softbuffer::Rect> = damage.into_iter().filter_map(sb_rect).collect();
        if let Err(e) = buffer.present_with_damage(&damage) {
            eprintln!("lumen: present: {e}");
        }
    }

    /// Allow the IME only while a non-password text control of the active
    /// page has keyboard focus, and keep its candidate window at the caret.
    fn sync_ime(&mut self) {
        let state = self.tabs.text_input().copied();
        let allowed = self.window_focused
            && !self.omnibox.is_focused()
            && self.tabs.dialog().is_none()
            && self.tabs.popup().is_none()
            && state.is_some_and(|s| !s.password);
        let Some(gfx) = &self.gfx else { return };
        if allowed != self.ime_allowed {
            self.ime_allowed = allowed;
            gfx.window.set_ime_allowed(allowed);
            self.ime_area = None;
            if !allowed {
                // A page composition the IME can no longer end is canceled.
                if std::mem::take(&mut self.page_composing) {
                    self.tabs.send_input(InputEvent::Composition {
                        text: String::new(),
                        cursor: None,
                    });
                }
                if self.preedit.take().is_some() {
                    self.request_redraw();
                }
            }
        }
        let (Some(state), true) = (state, allowed) else {
            return;
        };
        let area = self.caret_window_rect(&state);
        if self.ime_area != Some(area) {
            self.ime_area = Some(area);
            gfx.window.set_ime_cursor_area(
                LogicalPosition::new(f64::from(area.x), f64::from(area.y)),
                LogicalSize::new(f64::from(area.width), f64::from(area.height)),
            );
        }
    }

    /// The caret rect of `state` in window CSS px.
    fn caret_window_rect(&self, state: &msg::TextInputState) -> Rect {
        let r = self.page_map().to_window(state.caret);
        Rect::new(r.x, r.y, r.width.max(1.0), r.height)
    }

    /// Apply a finished import: bookmarks, history, cookies, then refresh the
    /// pages that show them.
    fn finish_import(&mut self, applied: Applied) {
        let Applied { report, .. } = applied;
        let (any, _) = self.pages.apply(&report);
        if any {
            self.tabs.history_import(&report.visits);
            self.fetcher.import_cookies(&cookies_in(&report.cookies));
            self.fetcher.save_cookies();
        }
        self.bookmarks_changed = true;
        self.refresh_bar_items();
        self.tabs.reload_where(|t| shows_imported_data(t.url()));
        self.request_redraw();
    }

    // --- drawing ---------------------------------------------------------------

    fn render(&mut self) {
        // Nothing requested: the OS asked for the window (an expose).
        let requested = self.redraw.replace(Redraw::None);
        let started = Instant::now();
        self.tabs.flush_scroll();
        let now = Instant::now();
        self.update_caret_state(now);
        self.show_active_tab();
        let caret = self.caret_px(now);
        let layout = self.layout();
        let url_text = self.url_text();
        let chrome_px = self.chrome_px();
        let page_top = self.page_top();
        let page_rect = self.page_rect();
        let page_scale = self.page_scale();
        let dialog_layout = self.dialog_layout();
        let bookmarked = self.star_state();
        let share_lines = self.share_lines();
        let share_lines = share_lines
            .into_iter()
            .map(|l| (l.text, l.switch))
            .collect();
        let popup = self.popup_geometry().and_then(|g| {
            let list = chrome::build_select_popup(self.tabs.popup()?, &g, &*self.text, &self.theme);
            Some((list, g.rect))
        });
        let picker = self.picker_overlay();
        let find = self.find_layout().and_then(|layout| {
            let list = chrome::build_find_bar(
                &layout,
                self.tabs.find()?,
                self.find_focused(),
                self.find_hover,
                &*self.text,
                &self.theme,
                &self.fonts,
            );
            Some((list, layout.rect))
        });
        let downloads_bubble = self.downloads_layout().map(|layout| {
            let downloads = self.downloads.borrow();
            let list = chrome::build_downloads_bubble(
                &layout,
                &shown_downloads(&downloads),
                self.downloads_hover,
                &*self.text,
                &self.theme,
                &self.fonts,
            );
            (list, layout.rect)
        });
        let zoom_bubble = self.zoom_bubble_layout().map(|(layout, label)| {
            let list = chrome::build_zoom_bubble(
                &layout,
                &label,
                self.zoom_reset_hover,
                &*self.text,
                &self.theme,
                &self.fonts,
            );
            (list, layout.rect)
        });
        // The print status sits where the zoom bubble would (never both:
        // the zoom bubble wins while shown).
        let print_bubble = self
            .printing
            .status
            .as_ref()
            .filter(|_| zoom_bubble.is_none())
            .map(|(status, _)| {
                let layout = self.layout();
                chrome::build_print_bubble(
                    &status.text(),
                    layout.omnibox,
                    layout.width,
                    &*self.text,
                    &self.theme,
                    &self.fonts,
                )
            });
        let zoom_bubble = zoom_bubble.or(print_bubble);
        let prompt = self.prompt_overlay();
        let share = self.share_overlay();
        let autofill = self.autofill_overlays();
        let window_rect = self.window_rect();
        let menu = self.context_menu.as_ref().map(|m| {
            let rect = m.rect(window_rect);
            let list =
                chrome::build_context_menu(m, rect, &*self.text, &self.theme, &self.fonts.omnibox);
            (list, rect)
        });
        let bubble = self.tabs.bubble().map(|b| {
            chrome::build_validation_bubble(
                &b.message.text,
                self.page_map().to_window(b.message.anchor),
                page_rect,
                &*self.text,
                &self.theme,
                &self.fonts,
            )
        });
        let preedit = match (&self.preedit, self.tabs.text_input()) {
            (Some((s, cursor)), Some(state)) => Some(chrome::build_preedit(
                s,
                *cursor,
                self.caret_window_rect(state),
                window_rect,
                &*self.text,
                &self.theme,
            )),
            _ => None,
        };
        let overlay_on_chrome = bubble
            .iter()
            .chain(find.iter())
            .chain(zoom_bubble.iter())
            .chain(prompt.iter())
            .chain(autofill.iter())
            .chain(downloads_bubble.iter())
            .chain(popup.iter())
            .chain(picker.iter())
            .chain(share.iter())
            .chain(preedit.iter())
            .chain(menu.iter())
            .any(|(_, r)| r.y < page_top);
        let Some(gfx) = self.gfx.as_mut() else { return };
        let size = gfx.window.inner_size();
        let (Some(w), Some(h)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height)) else {
            return;
        };
        let (w_nz, h_nz) = (w, h);
        let (w, h) = (w.get(), h.get());
        let old_size = self.resize_from.take();
        let size_changed = old_size.is_some() || gfx.size != (w, h);
        if size_changed && !self.resize_stretched && self.surface_ready {
            // The buffer still holds the last presented frame (age 1): keep
            // its pixels before the surface is reallocated, so intermediate
            // sizes of a drag present a stretched copy instead of relaying
            // out and rasterizing the whole page on the UI thread.
            let dims = old_size.unwrap_or(gfx.size);
            let kept = if dims.0 > 0 && dims.1 > 0 {
                match gfx.surface.buffer_mut() {
                    Ok(b) if b.age() == 1 => {
                        let n = (dims.0 as usize * dims.1 as usize).min(b.len());
                        Some(ResizeFrame {
                            w: dims.0,
                            h: dims.1,
                            pixels: b[..n].to_vec(),
                        })
                    }
                    _ => None,
                }
            } else {
                None
            };
            if let Some(kept) = kept {
                self.resize_cache = Some(kept);
            }
        }
        gfx.size = (w, h);
        if let Err(e) = gfx.surface.resize(w_nz, h_nz) {
            eprintln!("lumen: surface resize: {e}");
            return;
        }
        self.surface_ready = true;
        let mut buffer = match gfx.surface.buffer_mut() {
            Ok(b) => b,
            Err(e) => {
                eprintln!("lumen: surface buffer: {e}");
                return;
            }
        };
        let plan = redraw_plan(
            requested,
            buffer.age(),
            overlay_on_chrome || self.overlay_on_chrome,
            h > chrome_px,
        );
        // A new size presents the last frame at once (stretched, fresh
        // chrome); the page follows with the engine's own layout frame. A
        // later full redraw while still between layouts keeps that stretched
        // page rather than rasterizing the whole list on the UI thread.
        let blit = plan == Redraw::Full && size_changed && self.resize_cache.is_some();
        let stretched =
            blit || (plan == Redraw::Full && self.resize_stretched && self.resize_cache.is_some());
        if blit {
            let cache = self.resize_cache.as_ref().expect("checked above");
            blit_stretched(cache, &mut buffer, w, h);
            self.overlay.forget();
            self.page_shown = None;
            self.video_shown.clear();
            self.image_shown.clear();
            self.frame_shown.clear();
            self.resize_stretched = true;
        }
        self.overlay_on_chrome = overlay_on_chrome;
        let scale = self.scale as f32;
        let active = self.tabs.active();

        // Chrome: only when it may have changed (or the buffer lost it).
        if plan == Redraw::Full {
            let tab_icons = app_suggest::tab_icons(&self.tabs, &self.pages);
            let bookmark_icons = app_suggest::bookmark_icons(&self.bar_items, &self.pages);
            let tab_titles: Vec<TabView<'_>> = self
                .tabs
                .tabs()
                .iter()
                .zip(&tab_icons)
                .map(|(t, icon)| {
                    let used = capture_use::of(t.id());
                    TabView {
                        title: t.display_title(),
                        icon: Mark::of(t.url(), icon.as_ref()),
                        loading: t.is_loading(),
                        audible: t.audible(),
                        capturing: used.camera || used.microphone,
                        sharing: used.display,
                    }
                })
                .collect();
            let view = ChromeView {
                tabs: tab_titles,
                active: self.tabs.active_index(),
                can_back: active.is_some_and(|t| t.can_go_back()),
                can_forward: active.is_some_and(|t| t.can_go_forward()),
                loading: active.is_some_and(|t| t.is_loading()),
                omnibox: &self.omnibox,
                url_text: &url_text,
                connection: active.map_or(crate::menus::Connection::Browser, |t| {
                    crate::menus::Connection::of(t.url())
                }),
                hover: self.hover,
                theme: &self.theme,
                caption: CaptionState {
                    hover: match self.hover {
                        Hit::Caption(b) => Some(b),
                        _ => None,
                    },
                    pressed: match self.pressed {
                        Hit::Caption(b) => Some(b),
                        _ => None,
                    },
                    maximized: self.maximized,
                    active: self.window_focused,
                },
                bookmarks: &self.bar_items,
                bookmark_icons: &bookmark_icons,
                download_progress: self.downloads.borrow().progress(),
                downloads_open: self.downloads_open,
                bookmarked,
                shares: share_lines,
            };
            let chrome_list = chrome::build_chrome(&layout, &view, &*self.text, &self.fonts);
            let mut regions = frame::HitRegions::from_layout(&layout, self.scale);
            regions.fullscreen = self.fullscreen;
            if regions != self.hit_regions {
                frame::set_regions(&gfx.window, &regions);
                self.hit_regions = regions;
            }
            let params = RasterParams {
                dest: Rect::new(0.0, 0.0, w as f32, chrome_px as f32),
                scroll: Point::ZERO,
                scale,
                fixed_offset: Point::ZERO,
            };
            let mut target = FrameBufferMut {
                width: w,
                height: h,
                pixels: &mut buffer,
            };
            self.rasterizer
                .rasterize(&chrome_list, &*self.text, &mut target, &params);
            drop(chrome_list);

            // Taskbar / Alt+Tab title (not drawn).
            let app_name = if self.incognito {
                "Lumen (Incognito)"
            } else {
                "Lumen"
            };
            let title = active.map_or("", |t| t.display_title());
            let current = match title {
                "" => self.window_title == app_name,
                t => {
                    self.window_title
                        .strip_suffix(app_name)
                        .and_then(|s| s.strip_suffix(" - "))
                        == Some(t)
                }
            };
            if !current {
                self.window_title = if title.is_empty() {
                    app_name.to_owned()
                } else {
                    format!("{title} - {app_name}")
                };
                gfx.window.set_title(&self.window_title);
            }
        }
        let chrome_done = Instant::now();

        // Page: when only the page changed, only what differs from the
        // rasterized list (plus the caret) is redrawn and presented.
        let mut damage: Vec<PxRect> = Vec::new();
        if stretched {
            // The buffer already shows the previous frame stretched, with
            // fresh chrome; the page area waits for the engine's frame.
        } else if h > chrome_px {
            let dest = PxRect {
                x: 0,
                y: chrome_px,
                w,
                h: h - chrome_px,
            };
            let frame = active.and_then(|t| t.frame().map(|f| (&f.display_list, t.scroll())));
            let (list, scroll) = frame.map_or((&self.blank, Point::ZERO), |(l, s)| (&**l, s));
            // A blank page gets an explanation instead of a white rectangle.
            let notice = active.filter(|tab| {
                matches!(tab.url().scheme(), "http" | "https")
                    && tab.frame().is_some_and(rendered_nothing)
                    && self.tabs.text_input().is_none()
            });
            let status = active
                .and_then(|t| t.hovered_link())
                .map(|link| link.as_str())
                .or(self.message.as_ref().map(|(text, _)| text.as_str()));
            let shown = PageShown {
                scroll,
                scale: page_scale,
                dest,
                overlays: notice.is_some()
                    || status.is_some()
                    || bubble.is_some()
                    || popup.is_some()
                    || picker.is_some()
                    || share.is_some()
                    || menu.is_some()
                    || find.is_some()
                    || zoom_bubble.is_some()
                    || prompt.is_some()
                    || !autofill.is_empty()
                    || downloads_bubble.is_some()
                    || preedit.is_some()
                    || dialog_layout.is_some(),
            };
            let region = match (&self.page_shown, frame) {
                (Some((old_list, old)), Some((new_list, _)))
                    if plan == Redraw::Page && *old == shown && !shown.overlays =>
                {
                    let damage = union_damage(
                        union_damage(
                            list_damage(old_list, new_list),
                            video_damage(&self.video_shown, list),
                        ),
                        image_damage(&self.image_shown, list, Instant::now()),
                    );
                    page_region(
                        union_damage(damage, frame_damage(&self.frame_shown, list)),
                        &shown,
                    )
                }
                _ => Some(dest),
            };
            if region == Some(dest) {
                self.overlay.forget();
            } else {
                // The rest of the page stays: restore what the caret hid.
                damage.extend(self.overlay.erase(&mut buffer, w));
            }
            let mut target = FrameBufferMut {
                width: w,
                height: h,
                pixels: &mut buffer,
            };
            if let Some(r) = region {
                let params = RasterParams {
                    dest: Rect::new(r.x as f32, r.y as f32, r.w as f32, r.h as f32),
                    scroll: Point::new(
                        scroll.x + (r.x - dest.x) as f32 / page_scale,
                        scroll.y + (r.y - dest.y) as f32 / page_scale,
                    ),
                    scale: page_scale,
                    fixed_offset: Point::new(
                        (r.x - dest.x) as f32 / page_scale,
                        (r.y - dest.y) as f32 / page_scale,
                    ),
                };
                self.rasterizer
                    .rasterize(list, &*self.text, &mut target, &params);
                damage.push(r);
            }
            self.page_shown = frame.map(|(l, _)| (Arc::clone(l), shown));
            self.video_shown = video_serials(list);
            self.image_shown = image_serials(list, Instant::now());
            self.frame_shown = frame_serials(list);
            let raster = |target: &mut FrameBufferMut<'_>, list: &DisplayList, rect: Rect| {
                draw_at(&*self.rasterizer, &*self.text, target, list, rect, scale);
            };
            if let Some(tab) = notice {
                let (list, rect) = chrome::build_page_notice(
                    tab.display_title(),
                    tab.url().as_str(),
                    self.js_enabled,
                    page_rect,
                    &*self.text,
                    &self.theme,
                    &self.fonts,
                );
                raster(&mut target, &list, rect);
            }

            // Status bubble.
            if let Some(status) = status {
                let (list, rect) = chrome::build_status_bubble(
                    status,
                    page_rect,
                    &*self.text,
                    &self.theme,
                    &self.fonts,
                );
                raster(&mut target, &list, rect);
            }

            // Validation bubble, select list and IME composition, then the
            // tab-modal dialog on top of everything in the page area.
            for (list, rect) in bubble
                .iter()
                .chain(find.iter())
                .chain(zoom_bubble.iter())
                .chain(prompt.iter())
                .chain(autofill.iter())
                .chain(downloads_bubble.iter())
                .chain(popup.iter())
                .chain(picker.iter())
                .chain(share.iter())
                .chain(preedit.iter())
                .chain(menu.iter())
            {
                raster(&mut target, list, *rect);
            }
            if let (Some(dl), Some(dialog)) = (&dialog_layout, self.tabs.dialog()) {
                let focused = !self.omnibox.is_focused();
                let list = chrome::build_dialog(
                    dl,
                    dialog,
                    focused,
                    &*self.text,
                    &self.theme,
                    &self.fonts,
                );
                raster(&mut target, &list, dl.rect);
            }
        } else {
            self.overlay.forget();
            self.page_shown = None;
            self.video_shown.clear();
            self.image_shown.clear();
            self.frame_shown.clear();
        }
        // The caret last, over everything (it is only shown when no dialog,
        // list or composition covers the page), with the pixels it hides
        // saved for blinking.
        if let Some((rect, color)) = caret {
            self.overlay.draw(&mut buffer, w, rect, color);
            damage.extend(self.overlay.drawn());
        }
        let drawn = Instant::now();
        let page_px: u64 = damage.iter().map(|r| u64::from(r.w) * u64::from(r.h)).sum();
        if let Some(path) = self.automation_capture.take() {
            write_png(&buffer, w, h, &path);
        }
        let presented = match plan {
            Redraw::Page => {
                let rects: Vec<softbuffer::Rect> = damage.into_iter().filter_map(sb_rect).collect();
                buffer.present_with_damage(&rects)
            }
            Redraw::Full | Redraw::None => buffer.present(),
        };
        if let Err(e) = presented {
            eprintln!("lumen: present: {e}");
        }
        let presented_at = Instant::now();
        if let Some(trace) = &mut self.trace {
            trace.presented(plan, page_px, [started, chrome_done, drawn, presented_at]);
        }
        self.note_resize_frame(presented_at, started, plan, stretched);
        if !stretched {
            // The buffer shows the current document again.
            self.resize_stretched = false;
        }
    }
}

/// Events and idle work of one window, dispatched by the [`Browser`].
impl App {
    /// A media surface changed: redraw if this window shows it.
    fn video_frame(&mut self) {
        if self.video_needs_redraw() {
            self.request_page_redraw();
        }
    }

    /// An engine event of one of this window's tabs.
    fn engine_event(&mut self, tab: TabId, epoch: u64, event: EngineEvent) {
        if self.automation_wait_load
            && self.tabs.active().is_some_and(|t| t.id() == tab)
            && matches!(
                event,
                EngineEvent::LoadFinished | EngineEvent::LoadFailed { .. } | EngineEvent::Stayed
            )
        {
            self.automation_wait_load = false;
            eprintln!("lumen-wait-load: done");
        }
        if let EngineEvent::KeyUnhandled(key) = &event {
            // The page let the shortcut through: the browser acts. (Answers
            // come in order; the page kept what was pressed before.)
            let now = Instant::now();
            let pending = &mut self.pending_shortcuts;
            let answered = pending
                .iter()
                .enumerate()
                .find_map(|(i, p)| Some((i, p.answer(tab, key, now)?)));
            if let Some((i, action)) = answered {
                pending.drain(..=i);
                self.run_action(action);
                return;
            }
        }
        if self.page_places(tab, epoch, &event) {
            return;
        }
        let memory_view = self.settings_engine_event(&event);
        if let EngineEvent::OpenUrl { url, post, .. } = &event
            && (self.list_request(tab, epoch, url, post.is_some())
                || self.settings_request(tab, epoch, url, post.is_some()))
        {
            return;
        }
        if let EngineEvent::OpenUrl {
            url,
            disposition,
            post: None,
            ..
        } = &event
            && let Some(request) = ImportRequest::parse(url)
        {
            // Only from an internal page, so a web page cannot spam
            // imports by linking to `about:import`.
            if self.tabs.is_internal(tab, epoch)
                && matches!(
                    *disposition,
                    lumen_common::msg::Disposition::CurrentTab
                        | lumen_common::msg::Disposition::CurrentTabReplace
                )
            {
                self.start_import(request);
                return;
            }
        }
        if let EngineEvent::OpenUrl {
            url,
            post: None,
            initiator: Initiator::Browser,
            ..
        } = &event
            && url.as_str() == SETTINGS_URL
        {
            // Settings links stay a same-tab navigation, but do not
            // stack history entries while already on the page.
            if self.tabs.active().map(|t| t.url().as_str()) != Some(SETTINGS_URL) {
                self.tabs.navigate(url.clone());
            }
            return;
        }
        if let EngineEvent::FindReply { matches, active } = &event
            && automation_enabled()
        {
            eprintln!("lumen-find: {active}/{matches}");
        }
        if let EngineEvent::Download(req) = &event {
            // Saved here; the tab then drops the navigation it was.
            if self.tabs.may_download(tab, epoch, req.gesture) {
                self.start_download(req);
            } else {
                eprintln!(
                    "lumen: download: {}: the page already started one without the user",
                    req.filename
                );
            }
        }
        if let EngineEvent::ContextMenu(req) = &event {
            self.open_context_menu(tab, req);
            return;
        }
        if self.share_event(tab, &event) {
            return;
        }
        if self.permission_event(tab, &event) {
            return;
        }
        if self.icon_event(tab, epoch, &event) || self.autofill_event(tab, &event) {
            return;
        }
        if self.picker_event(tab, &event) {
            return;
        }
        if let EngineEvent::FileChooser(req) = &event {
            self.open_file_chooser(tab, req);
            return;
        }
        if let EngineEvent::PrintRequest = &event {
            self.start_print(tab, true, None);
            return;
        }
        if let EngineEvent::PrintJob(job) = event {
            self.print_job(tab, job);
            return;
        }
        if self.context_menu.is_some()
            && self.tabs.active().is_some_and(|t| t.id() == tab)
            && matches!(
                event,
                EngineEvent::LoadStarted { .. }
                    | EngineEvent::NavigationCommitted { .. }
                    | EngineEvent::SelectPopup(Some(_))
                    | EngineEvent::Dialog(_)
            )
        {
            self.close_context_menu();
        }
        let cursor_event = matches!(event, EngineEvent::CursorChanged(_));
        let text_input = matches!(event, EngineEvent::TextInput(_));
        let frame = matches!(event, EngineEvent::FrameReady(_));
        let redraw = engine_redraw(&event);
        let pointer = match event {
            EngineEvent::PointerLock(wanted) if self.tabs.is_live(tab, epoch) => Some(wanted),
            _ => None,
        };
        // (A new document has not asked for it.)
        let gone = matches!(event, EngineEvent::LoadStarted { .. })
            && self.pointer_lock.as_ref().is_some_and(|l| l.tab == tab);
        let dialog = (matches!(event, EngineEvent::Dialog(_)) || self.tabs.dialog().is_none())
            && automation_enabled();
        let now = Instant::now();
        let handled = match event {
            EngineEvent::CloseAnswer(_) => {
                self.as_tabs_close(|tabs| tabs.handle_event(tab, epoch, event, now))
            }
            _ => self.tabs.handle_event(tab, epoch, event, now),
        };
        if dialog && let Some(shown) = self.tabs.dialog() {
            eprintln!("lumen-dialog: {}", shown.title());
        }
        if let Some(wanted) = pointer {
            self.ask_pointer_lock(tab, wanted);
        } else if gone {
            self.end_pointer_lock();
        }
        if memory_view {
            self.update_memory_view();
        }
        if handled {
            if text_input {
                // Caret moves cost only an overlay update; every
                // `TextInput` restarts the blink's "on" phase.
                let now = Instant::now();
                self.caret.set(self.tabs.text_input().copied(), now);
                if let Some(trace) = &mut self.trace {
                    trace.text_input(self.tabs.text_input().is_some());
                }
                self.update_caret(now);
            } else {
                self.request(redraw);
            }
            if frame && let Some(trace) = &mut self.trace {
                trace.frame();
            }
        }
        if cursor_event && self.pointer_in_page {
            self.apply_page_cursor();
        }
    }

    /// Clipboard text arrived for this window's focused field.
    fn paste_text(&mut self, text: &str) {
        let text = text.trim_end_matches(['\r', '\n']);
        if self.omnibox.is_focused() {
            self.omnibox.insert(text, None);
            self.update_suggestions();
        } else if let Some(field) = self.tabs.dialog_mut().and_then(Dialog::field_mut) {
            field.insert(text, None);
        } else if self.find_focused() {
            self.find_insert(text);
        } else {
            self.bubble_field_insert(text);
        }
        self.request_redraw();
    }

    /// A window event of this window (`CloseRequested` is the `Browser`'s).
    fn window_event(&mut self, event: WindowEvent) {
        self.frame_window_event(&event);
        match event {
            WindowEvent::CloseRequested => {}
            WindowEvent::Resized(size) => {
                let now = Instant::now();
                if let Some(g) = &self.gfx
                    && g.size != (size.width, size.height)
                    && self.resize_from.is_none()
                {
                    // The buffer keeps the old surface's frame until `render`
                    // resizes it: remember exactly which size that is.
                    self.resize_from = Some(g.size);
                }
                if let Some(g) = &mut self.gfx {
                    g.size = (size.width, size.height);
                }
                self.resize_at = Some(now);
                self.close_context_menu();
                if let Some(drag) = &mut self.resize_drag {
                    drag.pending.push_back(now);
                }
                self.viewport_dirty = true;
                self.request_redraw();
            }
            WindowEvent::Moved(_) => self.viewport_dirty = true,
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => self.set_scale(scale_factor),
            WindowEvent::ModifiersChanged(m) => self.modifiers = m.state(),
            WindowEvent::CursorMoved { position, .. } if self.pointer_lock.is_some() => {
                self.locked_pointer_moved(position);
            }
            WindowEvent::CursorMoved { position, .. } => {
                let s = self.scale;
                self.on_pointer_move(Point::new((position.x / s) as f32, (position.y / s) as f32));
            }
            WindowEvent::CursorLeft { .. } if self.pointer_lock.is_some() => {}
            WindowEvent::CursorLeft { .. } => self.on_pointer_leave(),
            WindowEvent::MouseInput { state, button, .. } => self.on_mouse_button(state, button),
            WindowEvent::MouseWheel { delta, .. } => self.on_wheel(delta),
            WindowEvent::KeyboardInput { event, .. } => match event.state {
                ElementState::Pressed => self.on_key(&event),
                ElementState::Released => self.on_key_up(&event),
            },
            WindowEvent::Focused(focused) => {
                self.window_focused = focused || self.options.headless;
                if !focused {
                    // Releases now go to another window.
                    self.keys_down.clear();
                    // Window deactivation dismisses a select list or menu.
                    if self.tabs.close_popup()
                        | self.close_context_menu()
                        | self.close_suggestions()
                        | self.close_picker()
                        | self.close_list()
                    {
                        self.request_redraw();
                    }
                }
                self.sync_focus();
            }
            WindowEvent::Ime(ime) => self.on_ime(ime),
            WindowEvent::ThemeChanged(theme) => {
                self.os_scheme = color_scheme(Some(theme));
                self.apply_theme();
            }
            WindowEvent::RedrawRequested => self.render(),
            // One event per path; the burst is sent in `about_to_wait`.
            WindowEvent::HoveredFile(path) => self.os_drop.hovered.push(path),
            WindowEvent::DroppedFile(path) => self.os_drop.dropped.push(path),
            WindowEvent::HoveredFileCancelled => {
                self.os_drop.hovered.clear();
                if !std::mem::take(&mut self.os_drop.files).is_empty() {
                    self.tabs.send_active(msg::EngineCommand::FileDrag {
                        phase: msg::FileDragPhase::Leave,
                        pos: Point::ZERO,
                        files: Vec::new(),
                    });
                }
            }
            _ => {}
        }
    }

    /// Work before the event loop waits; returns when this window next
    /// needs to run.
    fn about_to_wait(&mut self, now: Instant) -> Option<Instant> {
        // The active tab's host zoom (tab switches and navigations happen
        // all over), then at most one viewport relayout per frame, always the
        // latest size; the deadline below schedules the trailing edge when
        // throttled.
        self.check_pointer_lock();
        self.sync_zoom();
        self.send_viewport(now);
        self.expire_zoom_bubble(now);
        self.expire_message(now);
        self.expire_downloads(now);
        self.sweep_prompts();
        self.sync_shares(now);
        self.sweep_autofill();
        if self.printing.expire(now) {
            self.request_redraw();
        }
        self.finish_resize(now);
        // Omnibox focus changes happen all over the input code; one check
        // per event batch keeps `SetFocus` in step with them.
        self.sync_focus();
        if self.tabs.expire_bubble(now) {
            self.request_page_redraw();
        }
        self.sync_ime();
        self.update_caret(now);
        // Animated images (GIFs) need a repaint at their next frame change
        // only while visible; the same check keeps idle pages idle.
        let (image_due, image_next) = self.image_animation(now);
        if image_due {
            self.request_page_redraw();
        }
        let tick = self.as_tabs_close(|tabs| tabs.tick(now));
        let drag = self.drive_resize_drag(now);
        let os_drag = self.flush_os_drop(now);
        [
            tick,
            image_next,
            self.caret.next_toggle(now),
            self.tabs.bubble().map(|b| b.deadline()),
            self.zoom_bubble,
            self.message.as_ref().map(|(_, end)| *end),
            self.printing.deadline(),
            self.downloads_close_at,
            drag,
            os_drag,
            self.viewport_deadline(),
            self.resize_deadline(),
        ]
        .into_iter()
        .flatten()
        .min()
    }
}

/// The downloads bubble's rows: the newest downloads first.
fn shown_downloads(list: &Downloads) -> Vec<&Download> {
    list.items()
        .iter()
        .rev()
        .take(downloads::MAX_ROWS)
        .collect()
}

/// A left press on tab `index` (moved along while dragging) at window
/// point `start`; `dragging` once it moved past the threshold.
#[derive(Clone, Copy, Debug)]
struct TabDrag {
    index: usize,
    start: Point,
    dragging: bool,
}

/// Pointer travel (CSS px) before a pressed tab starts dragging.
const TAB_DRAG_START: f32 = 4.0;
/// How far below the tab strip (CSS px) a dragged tab may be dropped and
/// still stay in its window; further away it moves to a new window.
const TAB_DETACH: f32 = 40.0;

/// The test-only automation channel is on (`LUMEN_AUTOMATION`): print its
/// status lines.
fn automation_enabled() -> bool {
    std::env::var_os("LUMEN_AUTOMATION").is_some()
}

/// The engines' color scheme for an OS theme (unknown → light).
fn color_scheme(theme: Option<Theme>) -> ColorScheme {
    match theme {
        Some(Theme::Dark) => ColorScheme::Dark,
        Some(Theme::Light) | None => ColorScheme::Light,
    }
}

/// What a frame redraws (ordered: a bigger request includes a smaller one).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
enum Redraw {
    /// Nothing requested.
    #[default]
    None,
    /// The page area only (page, notices, bubbles, select list, dialog,
    /// caret); the chrome pixels in the buffer stay.
    Page,
    /// Chrome and page.
    Full,
}

/// Write the softbuffer framebuffer (`0x00RRGGBB`) as an RGB PNG (test
/// automation `capture`; the harness otherwise uses PrintWindow).
fn write_png(pixels: &[u32], w: u32, h: u32, path: &str) {
    let file = match std::fs::File::create(path) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("lumen-capture: {path}: {e}");
            return;
        }
    };
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), w, h);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = match encoder.write_header() {
        Ok(w) => w,
        Err(e) => {
            eprintln!("lumen-capture: {path}: {e}");
            return;
        }
    };
    let mut rgb = Vec::with_capacity((w as usize * h as usize) * 3);
    for &px in pixels.iter().take(w as usize * h as usize) {
        rgb.extend_from_slice(&[(px >> 16) as u8, (px >> 8) as u8, px as u8]);
    }
    match writer.write_image_data(&rgb) {
        Ok(()) => eprintln!("lumen-capture: {path}"),
        Err(e) => eprintln!("lumen-capture: {path}: {e}"),
    }
}

/// What a frame actually redraws, given what the app `requested` since the
/// last one (`None`: the OS asked, e.g. after an expose), the buffer's
/// `age` (1 = it holds the last presented frame; 0 = undefined, e.g. after a
/// resize), whether an overlay covers the chrome rows in this or the last
/// frame, and whether the window has a page area at all. A page-only frame
/// presents only the page rows.
fn redraw_plan(requested: Redraw, age: u8, overlay_on_chrome: bool, has_page: bool) -> Redraw {
    match requested {
        Redraw::Page if age == 1 && !overlay_on_chrome && has_page => Redraw::Page,
        _ => Redraw::Full,
    }
}

/// The redraw an engine event of the active tab needs once `TabManager`
/// took it: frames, scrolling and page-area overlays leave the chrome alone;
/// navigation, titles, loading state and history change it.
/// (`TextInput` moves only the caret overlay and is handled separately.)
fn engine_redraw(event: &EngineEvent) -> Redraw {
    match event {
        EngineEvent::FrameReady(_)
        | EngineEvent::ScrollTo(_)
        | EngineEvent::LinkHovered(_)
        | EngineEvent::KeyUnhandled(_)
        | EngineEvent::DragOperation(_)
        | EngineEvent::Dialog(_)
        | EngineEvent::SelectPopup(_)
        | EngineEvent::Picker(_)
        | EngineEvent::ValidationMessage(_)
        | EngineEvent::TextInput(_)
        | EngineEvent::FindReply { .. } => Redraw::Page,
        EngineEvent::CursorChanged(_)
        | EngineEvent::Console(_)
        | EngineEvent::SetClipboard(_)
        | EngineEvent::RequestPaste
        | EngineEvent::FileChooser(_)
        | EngineEvent::PermissionPrompt(_)
        | EngineEvent::DisplayCapture(_)
        | EngineEvent::Notification(_)
        | EngineEvent::ContextMenu(_)
        | EngineEvent::PrintRequest
        | EngineEvent::PrintJob(_)
        | EngineEvent::Memory(_)
        | EngineEvent::PdfViewer
        | EngineEvent::Autofill(_)
        // (Handled before: `App::icon_event`.)
        | EngineEvent::SiteIcon(_)
        | EngineEvent::ScrollRestoration(_)
        | EngineEvent::WindowsCut
        | EngineEvent::DocumentOrigin(_)
        | EngineEvent::NavigationEntry { .. }
        | EngineEvent::NavigationState { .. }
        | EngineEvent::Guarded(_)
        | EngineEvent::CopiedSession(_)
        | EngineEvent::NextWindow { .. }
        | EngineEvent::PlaceWindow(_)
        | EngineEvent::Asleep(_)
        | EngineEvent::EvalResult(_) => Redraw::None,
        // The tab-strip speaker: chrome changes only when the state flips,
        // which `TabManager` reports via `handled`.
        EngineEvent::AudioPlaying(_) => Redraw::Full,
        EngineEvent::PointerLock(_) => Redraw::None,
        EngineEvent::LoadStarted { .. }
        | EngineEvent::NavigationCommitted { .. }
        | EngineEvent::TitleChanged(_)
        | EngineEvent::LoadFinished
        | EngineEvent::LoadFailed { .. }
        | EngineEvent::OpenUrl { .. }
        | EngineEvent::External { .. }
        | EngineEvent::OpenSandboxed { .. }
        | EngineEvent::OpenPopup { .. }
        | EngineEvent::Download(_)
        | EngineEvent::CloseWindow
        | EngineEvent::FocusWindow
        | EngineEvent::CloseAnswer(_)
        | EngineEvent::Stayed
        | EngineEvent::HistoryUpdate { .. }
        | EngineEvent::HistoryTraverse(_)
        | EngineEvent::Exited => Redraw::Full,
    }
}

/// The page area's mapping between window CSS px and document CSS px: the
/// area starts at window y `top`, shows the document from `scroll`, and a
/// document px is `zoom` window px (page zoom; the chrome is not zoomed).
#[derive(Clone, Copy, Debug, PartialEq)]
struct PageMap {
    top: f32,
    scroll: Point,
    zoom: f32,
}

impl PageMap {
    /// The document point under window point `p`.
    fn to_document(self, p: Point) -> Point {
        Point::new(
            p.x / self.zoom + self.scroll.x,
            (p.y - self.top) / self.zoom + self.scroll.y,
        )
    }

    /// Where document rect `r` is shown, in window CSS px.
    fn to_window(self, r: Rect) -> Rect {
        Rect::new(
            (r.x - self.scroll.x) * self.zoom,
            self.top + (r.y - self.scroll.y) * self.zoom,
            r.width * self.zoom,
            r.height * self.zoom,
        )
    }
}

/// Rasterize `list`, laid out in window CSS px, into window rect `rect`.
fn draw_at(
    rasterizer: &dyn Rasterizer,
    text: &dyn TextSystem,
    target: &mut FrameBufferMut<'_>,
    list: &DisplayList,
    rect: Rect,
    scale: f32,
) {
    let dest = Rect::new(
        (rect.x * scale).round(),
        (rect.y * scale).round(),
        (rect.width * scale).round(),
        (rect.height * scale).round(),
    );
    let params = RasterParams {
        dest,
        scroll: rect.origin(),
        scale,
        fixed_offset: Point::ZERO,
    };
    rasterizer.rasterize(list, text, target, &params);
}

/// `LUMEN_TRACE_FRAMES=1`: one stderr line per presented frame (what it
/// redrew and where the time went), plus the latency from a key typed into
/// the page to the first frame presented after the engine's next
/// `FrameReady` (PLAN.md §10.7 "key → presented").
#[derive(Debug, Default)]
struct FrameTrace {
    key: Option<Instant>,
    frame: bool,
    text_input: bool,
}

impl FrameTrace {
    fn key(&mut self, now: Instant) {
        if self.key.is_none() {
            self.key = Some(now);
            self.frame = false;
        }
    }

    /// The active page's focused text control appeared or went away.
    fn text_input(&mut self, on: bool) {
        if on != self.text_input {
            self.text_input = on;
            eprintln!("lumen-trace: text-input {}", if on { "on" } else { "off" });
        }
    }

    fn frame(&mut self) {
        self.frame = self.key.is_some();
    }

    /// A frame was presented: `plan`, page device px redrawn, and the times
    /// it started, finished the chrome, finished drawing, presented.
    fn presented(&mut self, plan: Redraw, page_px: u64, at: [Instant; 4]) {
        let ms = |a: Instant, b: Instant| b.duration_since(a).as_secs_f64() * 1000.0;
        let key = match (self.frame, self.key) {
            (true, Some(key)) => {
                self.key = None;
                self.frame = false;
                format!(" key→present {:.1} ms", ms(key, at[3]))
            }
            _ => String::new(),
        };
        eprintln!(
            "lumen-trace: frame {plan:?} {:.1} ms (chrome {:.1}, page {:.1}, present {:.1}) page_px {page_px}{key}",
            ms(at[0], at[3]),
            ms(at[0], at[1]),
            ms(at[1], at[2]),
            ms(at[2], at[3]),
        );
    }
}

/// Giving memory back after engines shut down: a closed or discarded tab's
/// engine frees its document on its own thread, and the allocator keeps much
/// of it committed until compacted (PLAN.md §10.8 P4-Shell (c)). When the
/// live-engine count drops, a cleanup runs `COMPACT_DELAY` later; also after
/// loads and hidden tabs ([`TabManager::take_freed`]).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Compaction {
    /// Live engines at the last poll.
    live: usize,
    /// When the pending cleanup runs.
    at: Option<Instant>,
}

/// What a cleanup does besides compacting the heaps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Cleanup {
    /// Drop the shared text-shaping cache (4–8 MB after a long article):
    /// only when no live web engine remains, since internal pages shape
    /// little and live web pages would re-shape everything.
    trim_text: bool,
}

impl Compaction {
    /// Note `live` engines (`live_web` of them web pages) at `now`; returns
    /// the cleanup due now, if any.
    fn poll(&mut self, now: Instant, live: usize, live_web: usize) -> Option<Cleanup> {
        if live < self.live {
            self.at = Some(now + COMPACT_DELAY);
        }
        self.live = live;
        self.at.filter(|&at| at <= now).map(|_| {
            self.at = None;
            Cleanup {
                trim_text: live_web == 0,
            }
        })
    }

    /// When `poll` must run next for a pending cleanup.
    fn deadline(&self) -> Option<Instant> {
        self.at
    }

    /// Pages let go of memory until `at`; a cleanup after that.
    fn follow(&mut self, at: Instant) {
        self.at = Some(self.at.map_or(at, |t| t.max(at)));
    }
}

/// Pixels of a presented window frame (physical px, `0x00RRGGBB`), kept
/// across an OS size change so the next intermediate size can present a
/// stretched copy of the last frame without any layout or page raster.
struct ResizeFrame {
    w: u32,
    h: u32,
    pixels: Vec<u32>,
}

/// Test automation `resize-drag`: the ramp of window sizes an interactive
/// resize delivers, one every `interval`, and the frame latencies it saw.
struct ResizeDrag {
    from: (u32, u32),
    to: (u32, u32),
    steps: u32,
    interval: Duration,
    /// Steps posted so far.
    next: u32,
    /// Steps that asked for a size different from the current one.
    delivered: u32,
    /// When the next step is due.
    due: Instant,
    /// When the last step has been posted: report after this.
    finish_at: Option<Instant>,
    /// Size changes the window delivered with no presented frame yet (the
    /// `Resized` → present latency of each `WM_SIZE`).
    pending: std::collections::VecDeque<Instant>,
    /// `size change → presented frame`, ms, one per delivered size change.
    latency: Vec<f64>,
    /// Time the UI thread spent in `render` per presented frame, ms.
    renders: Vec<f64>,
    presented: u32,
    /// Frames presented as a stretched copy of the last frame.
    stretched: u32,
    /// Frames that rasterized the page (chrome included) wholesale.
    full: u32,
    /// Steps whose posting was ≥ one interval late (the UI thread was busy).
    late: u32,
}

impl ResizeDrag {
    /// Print the per-step samples and percentiles for the harness.
    fn report(&self) {
        let mut latency = self.latency.clone();
        latency.sort_by(f64::total_cmp);
        let mut renders = self.renders.clone();
        renders.sort_by(f64::total_cmp);
        let dropped = self.delivered.saturating_sub(latency.len() as u32);
        eprintln!(
            "lumen-resize: steps {} delivered {} presented {} dropped {} latency p50 {:.1} ms p95 {:.1} ms max {:.1} ms",
            self.steps,
            self.delivered,
            self.presented,
            dropped,
            percentile(&latency, 0.50),
            percentile(&latency, 0.95),
            percentile(&latency, 1.0),
        );
        eprintln!(
            "lumen-resize: render p50 {:.1} ms p95 {:.1} ms max {:.1} ms (UI thread per frame); stretched {} full {} late_steps {}",
            percentile(&renders, 0.50),
            percentile(&renders, 0.95),
            percentile(&renders, 1.0),
            self.stretched,
            self.full,
            self.late,
        );
        let samples: Vec<String> = latency.iter().map(|ms| format!("{ms:.1}")).collect();
        eprintln!("lumen-resize: samples {}", samples.join(" "));
        eprintln!("lumen-resize: done");
    }
}

/// One step of the linear resize ramp (inclusive endpoints).
fn resize_step(from: (u32, u32), to: (u32, u32), i: u32, steps: u32) -> (u32, u32) {
    if steps <= 1 {
        return to;
    }
    let t = f64::from(i) / f64::from(steps - 1);
    let lerp = |a: u32, b: u32| (f64::from(a) + (f64::from(b) - f64::from(a)) * t).round() as u32;
    (lerp(from.0, to.0), lerp(from.1, to.1))
}

/// Present `src` scaled (nearest neighbour, no allocation) to `dw`×`dh`,
/// clipping to the destination buffer.
fn blit_stretched(src: &ResizeFrame, dst: &mut [u32], dw: u32, dh: u32) {
    let (sw, sh) = (src.w as usize, src.h as usize);
    let (dw, dh) = (dw as usize, dh as usize);
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 || src.pixels.len() < sw * sh {
        return;
    }
    let rows = dh.min(dst.len() / dw);
    if sw == dw {
        let cols = dw;
        for y in 0..rows {
            let sy = y * sh / dh;
            dst[y * dw..y * dw + cols].copy_from_slice(&src.pixels[sy * sw..sy * sw + cols]);
        }
        return;
    }
    let step = ((sw as u64) << 16) / dw as u64;
    for y in 0..rows {
        let sy = (y * sh / dh).min(sh - 1);
        let srow = &src.pixels[sy * sw..sy * sw + sw];
        let drow = &mut dst[y * dw..y * dw + dw];
        let mut sx = 0u64;
        for px in drow {
            *px = srow[((sx >> 16) as usize).min(sw - 1)];
            sx += step;
        }
    }
}

/// Percentile of a sorted sample list (empty → 0).
fn percentile(sorted: &[f64], p: f64) -> f64 {
    match sorted.len() {
        0 => 0.0,
        n => sorted[(((n - 1) as f64) * p).round() as usize],
    }
}

/// Whether the coalesced viewport request is due: at most one per
/// `VIEWPORT_INTERVAL`, always with the latest size.
fn viewport_send_due(last: Option<Instant>, now: Instant) -> bool {
    last.is_none_or(|last| now >= last + VIEWPORT_INTERVAL)
}

/// How the page area was last rasterized; page-only damage needs the same.
#[derive(Clone, Copy, Debug, PartialEq)]
struct PageShown {
    scroll: Point,
    /// Device px per document px.
    scale: f32,
    /// The page area in device px.
    dest: PxRect,
    /// Notices, bubbles, select list, IME composition or a dialog were
    /// drawn over the page.
    overlays: bool,
}

/// A video item as last rasterized: its document rect, whether it sits in
/// fixed content, and its surface serial.
#[derive(Clone, Copy, Debug, PartialEq)]
struct VideoShown {
    rect: Rect,
    fixed: bool,
    serial: u64,
}

/// The video items of `list`, in item order, with their current serials.
fn video_serials(list: &DisplayList) -> Vec<VideoShown> {
    let mut out = Vec::new();
    let mut fixed_depth = 0u32;
    for item in &list.items {
        match item {
            DisplayItem::PushFixed => fixed_depth += 1,
            DisplayItem::PopFixed => fixed_depth = fixed_depth.saturating_sub(1),
            DisplayItem::Video { rect, surface, .. } => out.push(VideoShown {
                rect: *rect,
                fixed: fixed_depth > 0,
                serial: surface.serial(),
            }),
            _ => {}
        }
    }
    out
}

/// The area of `list`'s video items whose surface serial differs from what
/// was last rasterized (`shown`, in item order). A frame change needs no
/// new display list, so [`list_damage`] sees nothing.
fn video_damage(shown: &[VideoShown], list: &DisplayList) -> ListDamage {
    let mut damage = ListDamage::None;
    let mut i = 0;
    let mut fixed_depth = 0u32;
    for item in &list.items {
        match item {
            DisplayItem::PushFixed => fixed_depth += 1,
            DisplayItem::PopFixed => fixed_depth = fixed_depth.saturating_sub(1),
            DisplayItem::Video { rect, surface, .. } => {
                if let Some(old) = shown.get(i)
                    && old.serial != surface.serial()
                {
                    let d = if fixed_depth > 0 {
                        ListDamage::Fixed(*rect)
                    } else {
                        ListDamage::Rect(*rect)
                    };
                    damage = union_damage(damage, d);
                }
                i += 1;
            }
            _ => {}
        }
    }
    damage
}

/// An animated image item as last rasterized: the rect to repaint when its
/// frame changes, whether it sits in fixed content, which image, and the frame
/// index drawn then.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ImageShown {
    rect: Rect,
    fixed: bool,
    id: usize,
    frame: usize,
}

/// The rect an `Image`/`TiledImage` item paints (its content or background
/// area) and its pixels.
fn animated_image_item(item: &DisplayItem) -> Option<(Rect, &lumen_common::image::ImageRef)> {
    match item {
        DisplayItem::Image { rect, image, .. } => Some((*rect, image)),
        DisplayItem::TiledImage { image, tiling, .. } => Some((tiling.area, image)),
        _ => None,
    }
}

/// Visit every animated image in `list`, including images of embedded frames
/// (in display-list order, so callers can match entries by index).
///
/// `viewport` is the visible region of `list`'s document (document coords);
/// `visible_parent` whether the frame containing `list` is on screen;
/// `damage` the rect a change inside `list` must repaint (the outermost
/// frame's rect; `None` for a top-level item repainting itself); `fixed`
/// whether `list` is inside viewport-fixed content.
fn walk_animated_images(
    list: &DisplayList,
    viewport: Option<Rect>,
    visible_parent: bool,
    damage: Option<Rect>,
    fixed: bool,
    visit: &mut dyn FnMut(Rect, bool, bool, usize, &lumen_common::image::AnimatedImage),
) {
    let mut depth = 0u32;
    for item in &list.items {
        match item {
            DisplayItem::PushFixed => {
                depth += 1;
                continue;
            }
            DisplayItem::PopFixed => {
                depth = depth.saturating_sub(1);
                continue;
            }
            _ => {}
        }
        let fixed_here = fixed || depth > 0;
        let frame = match item {
            DisplayItem::Frame { rect, content } => Some((*rect, content)),
            _ => None,
        };
        let item_rect = animated_image_item(item).map(|(rect, _)| rect);
        let item_rect = frame.map(|(rect, _)| rect).or(item_rect);
        let on_screen = visible_parent
            && (fixed_here
                || match (viewport, item_rect) {
                    (Some(viewport), Some(rect)) => rect.intersects(&viewport),
                    _ => true,
                });
        if let Some((rect, image)) = animated_image_item(item) {
            if let Some(animation) = &image.animation {
                visit(
                    damage.unwrap_or(rect),
                    fixed_here,
                    on_screen,
                    Arc::as_ptr(image) as usize,
                    animation,
                );
            }
            continue;
        }
        if let Some((rect, content)) = frame {
            let (child, scroll, size) = content.snapshot();
            let Some(child) = child else { continue };
            // An image inside the frame repaints the frame (the outermost
            // one: nested frame rects are in their own document's space).
            let area = Some(damage.unwrap_or(rect));
            let inner_viewport = Rect::new(scroll.x, scroll.y, size.width, size.height);
            walk_animated_images(
                &child,
                Some(inner_viewport),
                on_screen,
                area,
                fixed_here,
                visit,
            );
        }
    }
}

/// The animated-image items of `list`, in item order, with the frame they
/// show at `now` (starts each animation's clock: a decoded image nobody has
/// shown does not run).
fn image_serials(list: &DisplayList, now: Instant) -> Vec<ImageShown> {
    let mut out = Vec::new();
    walk_animated_images(
        list,
        None,
        true,
        None,
        false,
        &mut |rect, fixed, _, id, animation| {
            out.push(ImageShown {
                rect,
                fixed,
                id,
                frame: animation.frame_index_at(now),
            });
        },
    );
    out
}

/// The area of `list`'s animated images whose frame at `now` differs from
/// what was rasterized (`shown`, in item order). A frame change needs no new
/// display list, so [`list_damage`] sees nothing.
fn image_damage(shown: &[ImageShown], list: &DisplayList, now: Instant) -> ListDamage {
    let mut damage = ListDamage::None;
    let mut i = 0;
    walk_animated_images(
        list,
        None,
        true,
        None,
        false,
        &mut |rect, fixed, _, id, animation| {
            if let Some(old) = shown.get(i)
                && (old.id != id || old.frame != animation.frame_index_at(now))
            {
                let d = if fixed {
                    ListDamage::Fixed(rect)
                } else {
                    ListDamage::Rect(rect)
                };
                damage = union_damage(damage, d);
            }
            i += 1;
        },
    );
    damage
}

/// The next time an animated image visible in `viewport` (document space)
/// changes frame, and whether one is already due: the shell repaints only
/// then, so off-screen and finished animations cost nothing. `shown` holds
/// what was rasterized last frame.
fn image_animation_deadline(
    list: &DisplayList,
    shown: &[ImageShown],
    viewport: Rect,
    now: Instant,
) -> (bool, Option<Instant>) {
    let mut due = false;
    let mut next: Option<Instant> = None;
    let mut i = 0;
    walk_animated_images(
        list,
        Some(viewport),
        true,
        None,
        false,
        &mut |_, _, visible, id, animation| {
            let index = i;
            i += 1;
            if !visible {
                return;
            }
            let frame = animation.frame_index_at(now);
            if let Some(old) = shown.get(index)
                && (old.id != id || old.frame != frame)
            {
                due = true;
            }
            if let Some(change) = animation.next_change(now) {
                next = Some(next.map_or(change, |n| n.min(change)));
            }
        },
    );
    (due, next)
}

/// A frame item as last rasterized: its document rect, whether it sits in
/// fixed content, and its live content serial.
#[derive(Clone, Copy, Debug, PartialEq)]
struct FrameShown {
    rect: Rect,
    fixed: bool,
    serial: u64,
}

/// The frame items of `list`, in item order, with their current serials.
fn frame_serials(list: &DisplayList) -> Vec<FrameShown> {
    let mut out = Vec::new();
    let mut fixed_depth = 0u32;
    for item in &list.items {
        match item {
            DisplayItem::PushFixed => fixed_depth += 1,
            DisplayItem::PopFixed => fixed_depth = fixed_depth.saturating_sub(1),
            DisplayItem::Frame { rect, content } => out.push(FrameShown {
                rect: *rect,
                fixed: fixed_depth > 0,
                serial: content.serial(),
            }),
            _ => {}
        }
    }
    out
}

/// The area of `list`'s frame items whose live content serial differs from
/// what was last rasterized (a child repaint; the parent list `Arc` is the
/// same, so [`list_damage`] sees nothing).
fn frame_damage(shown: &[FrameShown], list: &DisplayList) -> ListDamage {
    let mut damage = ListDamage::None;
    let mut i = 0;
    let mut fixed_depth = 0u32;
    for item in &list.items {
        match item {
            DisplayItem::PushFixed => fixed_depth += 1,
            DisplayItem::PopFixed => fixed_depth = fixed_depth.saturating_sub(1),
            DisplayItem::Frame { rect, content } => {
                if let Some(old) = shown.get(i)
                    && old.serial != content.serial()
                {
                    let d = if fixed_depth > 0 {
                        ListDamage::Fixed(*rect)
                    } else {
                        ListDamage::Rect(*rect)
                    };
                    damage = union_damage(damage, d);
                }
                i += 1;
            }
            _ => {}
        }
    }
    damage
}

/// The union of two damages; mixed fixed/document rects redraw everything
/// (their coordinate spaces differ).
fn union_damage(a: ListDamage, b: ListDamage) -> ListDamage {
    match (a, b) {
        (ListDamage::All, _) | (_, ListDamage::All) => ListDamage::All,
        (ListDamage::None, d) | (d, ListDamage::None) => d,
        (ListDamage::Rect(x), ListDamage::Rect(y)) => ListDamage::Rect(x.union(&y)),
        (ListDamage::Fixed(x), ListDamage::Fixed(y)) => ListDamage::Fixed(x.union(&y)),
        (ListDamage::Rect(_), ListDamage::Fixed(_))
        | (ListDamage::Fixed(_), ListDamage::Rect(_)) => ListDamage::All,
    }
}

/// What differs between two display lists of a page.
#[derive(Clone, Copy, Debug, PartialEq)]
enum ListDamage {
    /// Pixel-identical.
    None,
    /// Only pixels inside this document rect may differ (scrolled content).
    Rect(Rect),
    /// Only pixels inside this **viewport** rect may differ (fixed content;
    /// the scroll offset does not move it).
    Fixed(Rect),
    /// Unknown: redraw everything.
    All,
}

/// Where `new` may draw differently from `old`: the items between their
/// common prefix and common suffix, in both lists, bounded. Clip/mask
/// scopes opened or closed in that range add their area (the unchanged
/// items inside them may be clipped differently). O(items), no allocation
/// beyond the clip stack.
fn list_damage(old: &DisplayList, new: &DisplayList) -> ListDamage {
    if old.background != new.background {
        return ListDamage::All;
    }
    let (a, b) = (&old.items, &new.items);
    let n = a.len().min(b.len());
    // Areas of the clip/mask scopes open after the common prefix.
    let mut open: Vec<Rect> = Vec::new();
    // Areas of the filter layers among them: a change inside one repaints
    // the whole layer (blur and shadows reach past the changed items, and
    // the filter needs all of its content).
    let mut filters: Vec<(usize, Rect)> = Vec::new();
    let mut fixed_depth = 0u32;
    let mut prefix = 0;
    while prefix < n && a[prefix] == b[prefix] {
        match &a[prefix] {
            item @ (DisplayItem::PushClip { .. }
            | DisplayItem::PushMask { .. }
            | DisplayItem::PushMaskLayers { .. }
            | DisplayItem::PushGradientMask { .. }
            | DisplayItem::PushTextMask { .. }
            | DisplayItem::PushFilter { .. }
            | DisplayItem::PushClipPolygon { .. }) => {
                if matches!(item, DisplayItem::PushFilter { .. }) {
                    filters.push((open.len(), scope_area(item)));
                }
                open.push(scope_area(item));
            }
            DisplayItem::PopClip => {
                open.pop();
                filters.retain(|&(depth, _)| depth < open.len());
            }
            DisplayItem::PushFixed => fixed_depth += 1,
            DisplayItem::PopFixed => fixed_depth = fixed_depth.saturating_sub(1),
            _ => {}
        }
        prefix += 1;
    }
    if prefix == a.len() && prefix == b.len() {
        return ListDamage::None;
    }
    let mut suffix = 0;
    while suffix < n - prefix && a[a.len() - 1 - suffix] == b[b.len() - 1 - suffix] {
        suffix += 1;
    }
    let mut damage: Option<Rect> = filters.iter().map(|&(_, r)| r).reduce(|a, b| a.union(&b));
    for middle in [&a[prefix..a.len() - suffix], &b[prefix..b.len() - suffix]] {
        let mut stack = open.clone();
        for item in middle {
            let r = match item {
                item @ (DisplayItem::PushClip { .. }
                | DisplayItem::PushMask { .. }
                | DisplayItem::PushMaskLayers { .. }
                | DisplayItem::PushGradientMask { .. }
                | DisplayItem::PushTextMask { .. }
                | DisplayItem::PushFilter { .. }
                | DisplayItem::PushClipPolygon { .. }) => {
                    let r = scope_area(item);
                    stack.push(r);
                    Some(r)
                }
                DisplayItem::PopClip => match stack.pop() {
                    Some(r) => Some(r),
                    None => return ListDamage::All,
                },
                // Fixed items paint at the viewport; their document bounds
                // do not map through the scroll offset.
                DisplayItem::PushFixed | DisplayItem::PopFixed => return ListDamage::All,
                item => item_bounds(item),
            };
            if let Some(r) = r {
                damage = Some(damage.map_or(r, |d| d.union(&r)));
            }
        }
    }
    // A `backdrop-filter` reads what is painted under it: a change there
    // repaints the whole filtered box.
    if let Some(d) = damage {
        let mut grown = d;
        let mut depth = 0u32;
        for item in &new.items {
            match item {
                DisplayItem::PushFixed => depth += 1,
                DisplayItem::PopFixed => depth = depth.saturating_sub(1),
                DisplayItem::BackdropFilter { rect, .. } => {
                    if (depth > 0) != (fixed_depth > 0) {
                        // Different coordinate spaces: be safe.
                        return ListDamage::All;
                    }
                    if rect.intersects(&grown) {
                        grown = grown.union(rect);
                    }
                }
                _ => {}
            }
        }
        damage = Some(grown);
    }
    match damage {
        None => ListDamage::None,
        // The changed items lie in fixed content: viewport coordinates.
        Some(r) if fixed_depth > 0 => ListDamage::Fixed(r),
        Some(r) => ListDamage::Rect(r),
    }
}

/// Ink bounds of a glyph run (an em around the pen positions).
fn glyph_bounds(font_size: f32, glyphs: &[lumen_common::layout::PositionedGlyph]) -> Option<Rect> {
    let first = glyphs.first()?;
    let (mut x0, mut y0, mut x1, mut y1) = (first.x, first.y, first.x, first.y);
    for g in glyphs {
        x0 = x0.min(g.x);
        x1 = x1.max(g.x);
        y0 = y0.min(g.y);
        y1 = y1.max(g.y);
    }
    let em = font_size.abs().max(1.0);
    Some(Rect::new(
        x0 - em,
        y0 - 1.5 * em,
        x1 - x0 + 3.0 * em,
        y1 - y0 + 2.5 * em,
    ))
}

/// The area a clip, mask or filter scope can paint in.
fn scope_area(item: &DisplayItem) -> Rect {
    match item {
        DisplayItem::PushClip { rect, .. } => *rect,
        DisplayItem::PushMask { tiling, .. } | DisplayItem::PushGradientMask { tiling, .. } => {
            tiling.area
        }
        DisplayItem::PushMaskLayers { layers } => layers
            .iter()
            .map(|l| l.tiling.area)
            .reduce(|a, b| a.union(&b))
            .unwrap_or(Rect::ZERO),
        DisplayItem::PushFilter { ops, bounds } => match ops.last() {
            // Drawn elsewhere than its items say.
            Some(lumen_common::style::FilterOp::Map(map)) => {
                bounds.union(&map.apply_bounds(bounds))
            }
            _ => *bounds,
        },
        DisplayItem::PushClipPolygon { points } => points
            .iter()
            .map(|p| Rect::new(p.x, p.y, 0.0, 0.0))
            .reduce(|a, b| a.union(&b))
            .unwrap_or(Rect::ZERO),
        DisplayItem::PushTextMask { runs } => runs
            .iter()
            .filter_map(|r| glyph_bounds(r.font_size, &r.glyphs))
            .reduce(|a, b| a.union(&b))
            .unwrap_or(Rect::ZERO),
        _ => Rect::ZERO,
    }
}

/// Document-space bounds of a drawing item (generous for glyphs, whose
/// outlines are not known here: one em left, two right, 1.5 em above and
/// one below the baselines).
fn item_bounds(item: &DisplayItem) -> Option<Rect> {
    match item {
        DisplayItem::Rect { rect, .. }
        | DisplayItem::BackdropFilter { rect, .. }
        | DisplayItem::Border { rect, .. }
        | DisplayItem::Image { rect, .. }
        | DisplayItem::Video { rect, .. }
        | DisplayItem::Frame { rect, .. }
        | DisplayItem::Icon { rect, .. } => Some(*rect),
        DisplayItem::Decoration(run) => Some(run.bounds()),
        DisplayItem::TiledImage { tiling, .. } => Some(tiling.area),
        DisplayItem::Gradient { tiling, .. } => Some(tiling.area),
        DisplayItem::TextShadow {
            run, offset, blur, ..
        } => {
            let r = glyph_bounds(run.font_size, &run.glyphs)?;
            let pad = blur.abs() * 1.5;
            Some(Rect::new(
                r.x + offset.x - pad,
                r.y + offset.y - pad,
                r.width + 2.0 * pad,
                r.height + 2.0 * pad,
            ))
        }
        DisplayItem::Glyphs {
            font_size, glyphs, ..
        } => glyph_bounds(*font_size, glyphs),
        DisplayItem::PushClip { .. }
        | DisplayItem::PushMask { .. }
        | DisplayItem::PushMaskLayers { .. }
        | DisplayItem::PushGradientMask { .. }
        | DisplayItem::PushTextMask { .. }
        | DisplayItem::PushFilter { .. }
        | DisplayItem::PushClipPolygon { .. }
        | DisplayItem::PopClip
        | DisplayItem::PushFixed
        | DisplayItem::PopFixed => None,
        DisplayItem::BoxShadow {
            rect,
            offset,
            blur,
            spread,
            ..
        } => {
            let pad = spread.max(0.0) + 3.0 * blur.abs().max(0.0);
            Some(Rect::new(
                rect.x + offset.x - pad,
                rect.y + offset.y - pad,
                rect.width + 2.0 * pad,
                rect.height + 2.0 * pad,
            ))
        }
    }
}

/// The device rect of the page area to redraw for `damage` (document px)
/// on a page shown as `shown`: rounded outwards plus 2 px for antialiasing,
/// clipped to the page area. `None` = nothing to redraw.
fn page_region(damage: ListDamage, shown: &PageShown) -> Option<PxRect> {
    let (r, scroll) = match damage {
        ListDamage::None => return None,
        ListDamage::All => return Some(shown.dest),
        ListDamage::Rect(r) => (r, shown.scroll),
        ListDamage::Fixed(r) => (r, Point::ZERO),
    };
    let (s, d) = (shown.scale, shown.dest);
    let x0 = ((r.x - scroll.x) * s).floor() - 2.0 + d.x as f32;
    let y0 = ((r.y - scroll.y) * s).floor() - 2.0 + d.y as f32;
    let x1 = ((r.max_x() - scroll.x) * s).ceil() + 2.0 + d.x as f32;
    let y1 = ((r.max_y() - scroll.y) * s).ceil() + 2.0 + d.y as f32;
    let x0 = x0.max(d.x as f32);
    let y0 = y0.max(d.y as f32);
    let x1 = x1.min((d.x + d.w) as f32);
    let y1 = y1.min((d.y + d.h) as f32);
    (x1 > x0 && y1 > y0).then_some(PxRect {
        x: x0 as u32,
        y: y0 as u32,
        w: (x1 - x0) as u32,
        h: (y1 - y0) as u32,
    })
}

/// A device rect as softbuffer damage (`None` if empty).
fn sb_rect(r: PxRect) -> Option<softbuffer::Rect> {
    Some(softbuffer::Rect {
        x: r.x,
        y: r.y,
        width: NonZeroU32::new(r.w)?,
        height: NonZeroU32::new(r.h)?,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use super::*;

    #[test]
    fn options() {
        let o = Options::parse(vec![
            "--size=1920x1080".into(),
            "--position=1950,-20".into(),
            "--headless".into(),
            "example.com".into(),
            "foo bar".into(),
        ]);
        assert_eq!(
            o,
            Options {
                size: Some((1920, 1080)),
                position: Some((1950, -20)),
                headless: true,
                urls: vec!["example.com".into(), "foo bar".into()]
            }
        );
        assert_eq!(Options::parse(vec!["--size=0x5".into()]).size, None);
        assert_eq!(Options::parse(vec!["--position=1,x".into()]).position, None);
    }

    #[test]
    fn viewport_requests_coalesce_to_one_per_frame() {
        let t0 = Instant::now();
        assert!(viewport_send_due(None, t0), "first change is sent at once");
        let sent = Some(t0);
        assert!(!viewport_send_due(sent, t0 + Duration::from_millis(5)));
        assert!(!viewport_send_due(
            sent,
            t0 + VIEWPORT_INTERVAL - Duration::from_millis(1)
        ));
        assert!(
            viewport_send_due(sent, t0 + VIEWPORT_INTERVAL),
            "the trailing size is always sent"
        );
    }

    #[test]
    fn resize_ramp_reaches_both_endpoints() {
        let (from, to) = ((800, 600), (1200, 900));
        assert_eq!(resize_step(from, to, 0, 5), from);
        assert_eq!(resize_step(from, to, 4, 5), to);
        assert_eq!(resize_step((0, 0), (100, 200), 1, 3), (50, 100));
        // A one-step ramp goes straight to the target.
        assert_eq!(resize_step(from, to, 0, 1), to);
    }

    #[test]
    fn stretched_presentation_scales_the_last_frame() {
        let frame = |w, h, pixels: &[u32]| ResizeFrame {
            w,
            h,
            pixels: pixels.to_vec(),
        };
        let src = frame(2, 2, &[1, 2, 3, 4]);
        let mut dst = [0u32; 16];
        blit_stretched(&src, &mut dst, 4, 4);
        assert_eq!(dst, [1, 1, 2, 2, 1, 1, 2, 2, 3, 3, 4, 4, 3, 3, 4, 4]);

        // Downscale picks nearest columns, same size is a plain copy.
        let row = frame(4, 1, &[10, 20, 30, 40]);
        let mut small = [0u32; 2];
        blit_stretched(&row, &mut small, 2, 1);
        assert_eq!(small, [10, 30]);
        let mut same = [0u32; 4];
        blit_stretched(&row, &mut same, 4, 1);
        assert_eq!(same, [10, 20, 30, 40]);

        // A destination smaller than the frame's rows is clipped, not a panic.
        let mut short = [0u32; 3];
        blit_stretched(&src, &mut short, 3, 4);
        assert_eq!(short, [1, 1, 2]);
    }

    #[test]
    fn page_zoom_maps_window_points_to_the_document() {
        // 2× zoom, page area from window y 80, scrolled to (0, 50).
        let map = PageMap {
            top: 80.0,
            scroll: Point::new(0.0, 50.0),
            zoom: 2.0,
        };
        assert_eq!(
            map.to_document(Point::new(100.0, 200.0)),
            Point::new(50.0, 110.0)
        );
        let back = map.to_window(Rect::new(50.0, 110.0, 10.0, 20.0));
        assert_eq!(back, Rect::new(100.0, 200.0, 20.0, 40.0));
        // Without zoom it is the plain offset.
        let plain = PageMap { zoom: 1.0, ..map };
        assert_eq!(
            plain.to_document(Point::new(100.0, 200.0)),
            Point::new(100.0, 170.0)
        );
    }

    #[test]
    fn page_zoom_scales_the_caret_device_rect() {
        let state = msg::TextInputState {
            caret: Rect::new(10.0, 20.0, 1.0, 16.0),
            color: Color::rgb(0, 0, 0),
            clip: Rect::new(0.0, 0.0, 500.0, 500.0),
            show_caret: true,
            password: false,
        };
        let page = PxRect {
            x: 0,
            y: 120,
            w: 1920,
            h: 960,
        };
        // Window scale 1.5 × zoom 2: 3 device px per document px.
        let r = caret::device_rect(&state, Point::new(0.0, 10.0), page, 1.5 * 2.0).unwrap();
        assert_eq!(
            r,
            PxRect {
                x: 30,
                y: 120 + 30,
                w: 3,
                h: 48
            }
        );
        // Same place as the window mapping (CSS px × scale).
        let map = PageMap {
            top: 120.0 / 1.5,
            scroll: Point::new(0.0, 10.0),
            zoom: 2.0,
        };
        let w = map.to_window(state.caret);
        assert_eq!((w.x * 1.5, w.y * 1.5), (r.x as f32, r.y as f32));
    }

    #[test]
    fn page_only_changes_skip_the_chrome() {
        use Redraw::{Full, None, Page};
        assert_eq!(redraw_plan(Page, 1, false, true), Page);
        assert_eq!(redraw_plan(Full, 1, false, true), Full);
        assert_eq!(redraw_plan(None, 1, false, true), Full, "OS expose");
        assert_eq!(redraw_plan(Page, 0, false, true), Full, "buffer lost");
        assert_eq!(redraw_plan(Page, 1, true, true), Full, "overlay on chrome");
        assert_eq!(redraw_plan(Page, 1, false, false), Full, "no page area");
        // Requests accumulate to the larger one.
        assert_eq!(Page.max(Full), Full);
        assert_eq!(None.max(Page), Page);
    }

    #[test]
    fn engine_events_redraw_only_what_they_change() {
        let frame = msg::Frame {
            display_list: Arc::new(DisplayList::new(Size::ZERO, Color::WHITE)),
            document_size: Size::ZERO,
            generation: 1,
        };
        assert_eq!(engine_redraw(&EngineEvent::FrameReady(frame)), Redraw::Page);
        assert_eq!(
            engine_redraw(&EngineEvent::ScrollTo(Point::ZERO)),
            Redraw::Page
        );
        assert_eq!(engine_redraw(&EngineEvent::LinkHovered(None)), Redraw::Page);
        assert_eq!(
            engine_redraw(&EngineEvent::CursorChanged(Cursor::Text)),
            Redraw::None
        );
        assert_eq!(
            engine_redraw(&EngineEvent::TitleChanged("t".into())),
            Redraw::Full
        );
        assert_eq!(engine_redraw(&EngineEvent::LoadFinished), Redraw::Full);
        // The tab-strip speaker lives in the chrome.
        assert_eq!(
            engine_redraw(&EngineEvent::AudioPlaying(true)),
            Redraw::Full
        );
    }

    fn rect_item(x: f32, y: f32, w: f32, h: f32) -> DisplayItem {
        DisplayItem::Rect {
            rect: Rect::new(x, y, w, h),
            color: Color::rgb(1, 2, 3),
            radii: lumen_common::display::CornerRadii::ZERO,
        }
    }

    fn list(items: Vec<DisplayItem>) -> DisplayList {
        DisplayList {
            items,
            size: Size::new(800.0, 2000.0),
            background: Color::WHITE,
        }
    }

    #[test]
    fn list_damage_bounds_the_changed_items() {
        let base = vec![
            rect_item(0.0, 0.0, 800.0, 50.0),
            rect_item(10.0, 100.0, 20.0, 20.0),
            rect_item(0.0, 1000.0, 800.0, 50.0),
        ];
        let old = list(base.clone());
        assert_eq!(list_damage(&old, &old.clone()), ListDamage::None);
        // One item changed in place: old ∪ new bounds.
        let mut changed = base.clone();
        changed[1] = rect_item(40.0, 100.0, 20.0, 30.0);
        assert_eq!(
            list_damage(&old, &list(changed)),
            ListDamage::Rect(Rect::new(10.0, 100.0, 50.0, 30.0))
        );
        // An insertion does not damage the shifted unchanged items.
        let mut inserted = base.clone();
        inserted.insert(2, rect_item(300.0, 300.0, 10.0, 10.0));
        assert_eq!(
            list_damage(&old, &list(inserted)),
            ListDamage::Rect(Rect::new(300.0, 300.0, 10.0, 10.0))
        );
        // A new background repaints everything.
        let mut dark = old.clone();
        dark.background = Color::rgb(0, 0, 0);
        assert_eq!(list_damage(&old, &dark), ListDamage::All);
    }

    #[test]
    fn list_damage_repaints_a_whole_filter_layer() {
        let filter = DisplayItem::PushFilter {
            ops: vec![lumen_common::style::FilterOp::Blur(4.0)].into(),
            bounds: Rect::new(0.0, 0.0, 200.0, 100.0),
        };
        let old = list(vec![
            filter.clone(),
            rect_item(10.0, 10.0, 20.0, 20.0),
            DisplayItem::PopClip,
            rect_item(0.0, 500.0, 10.0, 10.0),
        ]);
        let mut items = old.items.clone();
        items[1] = rect_item(10.0, 10.0, 20.0, 30.0);
        assert_eq!(
            list_damage(&old, &list(items)),
            ListDamage::Rect(Rect::new(0.0, 0.0, 200.0, 100.0))
        );
        // A change after the layer closed is not widened.
        let mut items = old.items.clone();
        items[3] = rect_item(0.0, 500.0, 10.0, 20.0);
        assert_eq!(
            list_damage(&old, &list(items)),
            ListDamage::Rect(Rect::new(0.0, 500.0, 10.0, 20.0))
        );
    }

    #[test]
    fn list_damage_marks_fixed_content_as_a_viewport_rect() {
        let old = list(vec![
            rect_item(0.0, 0.0, 800.0, 50.0),
            DisplayItem::PushFixed,
            rect_item(10.0, 10.0, 100.0, 20.0),
            DisplayItem::PopFixed,
            rect_item(0.0, 1000.0, 800.0, 50.0),
        ]);
        let mut items = old.items.clone();
        items[2] = rect_item(10.0, 10.0, 100.0, 30.0);
        assert_eq!(
            list_damage(&old, &list(items)),
            ListDamage::Fixed(Rect::new(10.0, 10.0, 100.0, 30.0)),
            "fixed content is not mapped through the scroll offset"
        );
    }

    #[test]
    fn list_damage_covers_changed_clip_scopes() {
        let clip = |x: f32| DisplayItem::PushClip {
            rect: Rect::new(x, 0.0, 100.0, 100.0),
            radii: lumen_common::display::CornerRadii::ZERO,
        };
        let inner = rect_item(500.0, 500.0, 10.0, 10.0);
        // The clip moved: the unchanged item inside may be clipped
        // differently, within the old and new clip areas.
        let old = list(vec![clip(0.0), inner.clone(), DisplayItem::PopClip]);
        let new = list(vec![clip(50.0), inner.clone(), DisplayItem::PopClip]);
        assert_eq!(
            list_damage(&old, &new),
            ListDamage::Rect(Rect::new(0.0, 0.0, 150.0, 100.0))
        );
        // A scope from the common prefix closed earlier: its area counts.
        let a = rect_item(20.0, 20.0, 5.0, 5.0);
        let old = list(vec![
            clip(0.0),
            a.clone(),
            inner.clone(),
            DisplayItem::PopClip,
        ]);
        let new = list(vec![
            clip(0.0),
            a.clone(),
            DisplayItem::PopClip,
            inner.clone(),
        ]);
        match list_damage(&old, &new) {
            ListDamage::Rect(r) => {
                assert!(r.contains(Point::new(0.0, 0.0)) && r.contains(Point::new(505.0, 505.0)));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn page_region_maps_document_damage_to_device_px() {
        let shown = PageShown {
            scroll: Point::new(0.0, 100.0),
            scale: 2.0,
            dest: PxRect {
                x: 0,
                y: 152,
                w: 1600,
                h: 900,
            },
            overlays: false,
        };
        assert_eq!(page_region(ListDamage::None, &shown), None);
        assert_eq!(page_region(ListDamage::All, &shown), Some(shown.dest));
        // (10, 110) document → (20, 152 + 20) device, 2 px margin.
        assert_eq!(
            page_region(ListDamage::Rect(Rect::new(10.0, 110.0, 5.0, 5.0)), &shown),
            Some(PxRect {
                x: 18,
                y: 170,
                w: 14,
                h: 14
            })
        );
        // Scrolled out of view: nothing to draw; clipped to the page area.
        assert_eq!(
            page_region(ListDamage::Rect(Rect::new(0.0, 0.0, 10.0, 10.0)), &shown),
            None
        );
        assert_eq!(
            page_region(
                ListDamage::Rect(Rect::new(-50.0, 95.0, 100.0, 10.0)),
                &shown
            )
            .map(|r| (r.x, r.y)),
            Some((0, 152))
        );
    }

    #[test]
    fn compaction_runs_after_engines_shut_down_and_trims_text_only_without_web_pages() {
        let t0 = Instant::now();
        let mut c = Compaction::default();
        assert_eq!(c.poll(t0, 3, 2), None, "engines starting: nothing");
        assert_eq!(c.deadline(), None);
        // A web tab closes: cleanup 2 s later, another web page still live.
        assert_eq!(c.poll(t0, 2, 1), None);
        assert_eq!(c.deadline(), Some(t0 + COMPACT_DELAY));
        assert_eq!(c.poll(t0 + Duration::from_secs(1), 2, 1), None);
        assert_eq!(
            c.poll(t0 + COMPACT_DELAY, 2, 1),
            Some(Cleanup { trim_text: false })
        );
        assert_eq!(c.deadline(), None, "runs once");
        assert_eq!(c.poll(t0 + COMPACT_DELAY * 2, 2, 1), None);
        // The last web tab closes; only the new-tab page is left.
        let t1 = t0 + COMPACT_DELAY * 3;
        assert_eq!(c.poll(t1, 1, 0), None);
        assert_eq!(
            c.poll(t1 + COMPACT_DELAY, 1, 0),
            Some(Cleanup { trim_text: true })
        );
        // A web page loaded again before the cleanup: the cache stays.
        assert_eq!(c.poll(t1 + COMPACT_DELAY * 2, 0, 0), None);
        assert_eq!(
            c.poll(t1 + COMPACT_DELAY * 3, 1, 1),
            Some(Cleanup { trim_text: false })
        );
        // A page finished loading, another one a second later: once.
        let t2 = t1 + COMPACT_DELAY * 4;
        c.follow(t2);
        c.follow(t2 + Duration::from_secs(1));
        assert_eq!(c.poll(t2, 1, 1), None);
        assert_eq!(
            c.poll(t2 + Duration::from_secs(1), 1, 1),
            Some(Cleanup { trim_text: false })
        );
        assert_eq!(c.deadline(), None);
    }

    fn video_item(rect: Rect, surface: lumen_common::media::VideoSurfaceRef) -> DisplayItem {
        DisplayItem::Video {
            rect,
            surface,
            poster: None,
            fit: lumen_common::style::ObjectFit::Fill,
            position: (
                lumen_common::style::LengthPercentage::Px(0.0),
                lumen_common::style::LengthPercentage::Px(0.0),
            ),
            opacity: 1.0,
            controls: lumen_common::media::ControlsBar::None,
        }
    }

    /// A 1×1 animated image with one solid frame per delay (`plays` 0 =
    /// endless).
    fn animated_test_image(delays_ms: &[u64], plays: u32) -> lumen_common::image::ImageRef {
        use lumen_common::image::{AnimatedImage, AnimationFrame, DecodedImage, FrameDisposal};
        let frames = delays_ms
            .iter()
            .enumerate()
            .map(|(i, ms)| {
                AnimationFrame::new(
                    0,
                    0,
                    1,
                    1,
                    vec![i as u8, 0, 0, 255],
                    Duration::from_millis(*ms),
                    FrameDisposal::Keep,
                )
            })
            .collect();
        let animation = AnimatedImage::new(1, 1, frames, plays).expect("animation");
        Arc::new(DecodedImage {
            width: 1,
            height: 1,
            pixels: vec![0, 0, 0, 255],
            vector: None,
            stored: None,
            natural_size: true,
            inner: None,
            animation: Some(Arc::new(animation)),
            origin_clean: true,
            partial: false,
            turned: None,
        })
    }

    #[test]
    fn animated_images_repaint_only_visible_frame_changes() {
        let image = animated_test_image(&[100, 100], 0);
        let rect = Rect::new(10.0, 100.0, 20.0, 20.0);
        let items = vec![DisplayItem::Image {
            rect,
            image: image.clone(),
            fit: lumen_common::style::ObjectFit::Fill,
            position: (Default::default(), Default::default()),
            opacity: 1.0,
        }];
        let list = list(items);
        let t0 = Instant::now();
        let shown = image_serials(&list, t0);
        assert_eq!(shown.len(), 1);
        let visible = Rect::new(0.0, 0.0, 800.0, 600.0);
        assert_eq!(
            image_animation_deadline(&list, &shown, visible, t0),
            (false, Some(t0 + Duration::from_millis(100))),
            "frame 0 is current; the next change is in 100 ms"
        );
        assert_eq!(
            image_animation_deadline(&list, &shown, Rect::new(0.0, 1000.0, 800.0, 600.0), t0),
            (false, None),
            "an off-screen animation schedules nothing"
        );
        let later = t0 + Duration::from_millis(100);
        assert_eq!(
            image_animation_deadline(&list, &shown, visible, later),
            (true, Some(later + Duration::from_millis(100))),
            "the second frame is due"
        );
        assert_eq!(image_damage(&shown, &list, later), ListDamage::Rect(rect));
        assert_eq!(image_damage(&shown, &list, t0), ListDamage::None);
    }

    #[test]
    fn finished_animations_stop_requesting_repaints() {
        let image = animated_test_image(&[100, 100], 1);
        let list = list(vec![DisplayItem::TiledImage {
            image: image.clone(),
            tiling: lumen_common::display::ImageTiling {
                area: Rect::new(0.0, 0.0, 10.0, 10.0),
                tile: Rect::new(0.0, 0.0, 10.0, 10.0),
                repeat_x: false,
                repeat_y: false,
            },
            opacity: 1.0,
        }]);
        let visible = Rect::new(0.0, 0.0, 800.0, 600.0);
        let t0 = Instant::now();
        let shown = image_serials(&list, t0);
        let end = t0 + Duration::from_millis(200);
        assert_eq!(
            image_animation_deadline(&list, &shown, visible, end),
            (true, None),
            "the last frame is due once, and no further change follows"
        );
        let shown = image_serials(&list, end);
        assert_eq!(
            image_animation_deadline(&list, &shown, visible, end + Duration::from_secs(5)),
            (false, None)
        );
    }

    #[test]
    fn video_serial_change_damages_only_the_video_rect() {
        let still = Arc::new(lumen_common::fakes::StillSurface::new(None, Some((2, 1))));
        let surface = lumen_common::media::VideoSurfaceRef(still.clone());
        let rect = Rect::new(10.0, 20.0, 320.0, 180.0);
        let video = video_item(rect, surface);
        let shown_list = list(vec![rect_item(0.0, 0.0, 800.0, 50.0), video.clone()]);
        let shown = video_serials(&shown_list);
        assert_eq!(video_damage(&shown, &shown_list), ListDamage::None);

        still.serial.store(1, Ordering::Relaxed);
        assert_eq!(video_damage(&shown, &shown_list), ListDamage::Rect(rect));
        // The same list `Arc`: `list_damage` alone sees nothing, and the
        // combined damage is exactly the video rect.
        assert_eq!(
            union_damage(
                list_damage(&shown_list, &shown_list),
                video_damage(&shown, &shown_list)
            ),
            ListDamage::Rect(rect)
        );

        // Inside `position: fixed`: the damage is in viewport coordinates.
        let fixed = list(vec![
            DisplayItem::PushFixed,
            video.clone(),
            DisplayItem::PopFixed,
        ]);
        let shown = video_serials(&fixed);
        still.serial.store(2, Ordering::Relaxed);
        assert_eq!(video_damage(&shown, &fixed), ListDamage::Fixed(rect));
    }

    #[test]
    fn rendered_nothing_accepts_a_video_item() {
        let still = Arc::new(lumen_common::fakes::StillSurface::new(None, Some((2, 1))));
        let frame = msg::Frame {
            display_list: Arc::new(list(vec![video_item(
                Rect::new(0.0, 0.0, 320.0, 180.0),
                lumen_common::media::VideoSurfaceRef(still),
            )])),
            document_size: Size::new(800.0, 600.0),
            generation: 1,
        };
        assert!(!rendered_nothing(&frame));
        let blank = msg::Frame {
            display_list: Arc::new(list(Vec::new())),
            generation: 1,
            ..frame
        };
        assert!(rendered_nothing(&blank));
    }
}
