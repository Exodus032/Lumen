//! Tab model and lifecycle: tab order, the active tab, per-tab navigation
//! state, engine spawning/discarding and engine-event handling (including
//! script-driven session history, dialogs, console, unhandled keys and the
//! form-control protocol: caret state, select popup, validation bubble,
//! clipboard, POST navigations). No windowing here, so the whole thing is
//! testable with a fake [`TabSpawner`].
//!
//! A discarded tab keeps only its snapshot — session history (URLs, titles,
//! scroll offsets, kept POST bodies), title and scroll — and is respawned +
//! reloaded (always with GET) when it is activated again. A pending dialog
//! does not survive discarding (the engine is told "cancelled" before
//! `Shutdown`).

use std::cell::{Ref, RefCell, RefMut};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use lumen_common::capture_use;
use lumen_common::display::DisplayItem;
use lumen_common::external;
use lumen_common::fetch::check_local;
use lumen_common::image::ImageRef;
use lumen_common::msg::{
    ConsoleLevel, ConsoleMessage, CookieWindowEvent, DialogKind, DialogReply, Disposition,
    EngineCommand, EngineEvent, EventSink, Frame, InputEvent, KeyEvent, LoadKind, OpenedWindow,
    PopupShape, PostData, SessionEntry, SleepingWindow, TabId, TabMemory, TabSpawner,
    TextInputState, WindowPlace,
};
use lumen_common::net::{Destination, Initiator, is_internal_page};
use lumen_common::rtc;
use lumen_common::security::Sandbox;
use lumen_common::style::{ColorScheme, Cursor};
use lumen_common::web_storage::SessionStorage;
use lumen_common::{Error, Origin, Point, Rect, Size, Url};

use crate::bubble::Bubble;
use crate::clipboard::Clipboard;
use crate::dialog::Dialog;
use crate::discard::{self, FEWEST, Live, MOST_HIDDEN, Rules, TabActivity};
use crate::external::{Launcher, report};
use crate::find::FindBar;
use crate::footprint::{self, Footprint};
use crate::history::GlobalHistory;
use crate::keys::{self, Scroll};
use crate::last_picture::{self, LastPicture};
use crate::omnibox::NEW_TAB_URL;
use crate::popup::Popup;
use crate::session::SessionHistory;
use crate::settings::{SavedSession, SavedTab};

#[path = "tab_groups.rs"]
mod tab_groups;
pub use tab_groups::{Group, GroupColor, GroupId, Moving};

/// From the end of a load to when its garbage was collected and pictures out
/// of sight let go of their pixels; the same for a tab that was hidden.
const FREED_AFTER_LOAD: Duration = Duration::from_secs(5);
const FREED_AFTER_HIDING: Duration = Duration::from_secs(7);

/// Delivers an engine event tagged with the tab and the engine *epoch* (one
/// per spawn), so events from a discarded engine can be told apart from its
/// successor's. Called on engine threads; must not block.
pub type Deliver = Arc<dyn Fn(TabId, u64, EngineEvent) + Send + Sync>;

/// Global history shared by the windows of one profile (every normal
/// window; an incognito profile has its own in-memory one).
pub type SharedHistory = Rc<RefCell<GlobalHistory>>;

struct EpochSink {
    epoch: u64,
    deliver: Deliver,
}

impl EventSink for EpochSink {
    fn send(&self, tab: TabId, event: EngineEvent) {
        (self.deliver)(tab, self.epoch, event);
    }
}

/// How [`TabManager::open_tab`] treats the new tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenMode {
    /// Activate and load.
    Foreground,
    /// Load in the background if a live-engine slot is free, else stay
    /// unloaded (snapshot only) until activated.
    Background,
}

/// What waits for the user to answer a question of the shell's own.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Question {
    /// Reload the current entry (`history.go(0)` too).
    Reload(LoadKind),
    /// Move `delta` entries (back/forward) onto an entry with a kept body.
    Traverse(i32),
    /// "Open <program>?": the address, and when the dialog appeared.
    Launch(String, Instant),
    /// "Page unresponsive".
    Unresponsive,
}

/// The navigation in flight: sent to the engine, not committed yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pending {
    None,
    /// The user's or the browser's own (typed, bookmark, back, reload).
    User,
    /// The page's (link, `location`, the opener).
    Page,
}

/// A tab as it was before a navigation its page may refuse
/// ([`EngineEvent::Stayed`]).
#[derive(Debug)]
struct Before {
    session: SessionHistory,
    title: String,
    nav_target: Option<Url>,
    nav_state_origin: Option<Origin>,
    accepting: bool,
    loading: bool,
    pending: Pending,
    pending_entry: bool,
    pending_scroll: Option<Point>,
    awaiting_first_frame: bool,
}

/// The page is asked whether its tab may close ([`EngineCommand::AskClose`]).
#[derive(Clone, Copy, Debug)]
struct Closing {
    /// When the tab closes without an answer; `None` while the user decides.
    until: Option<Instant>,
}

/// A press of Enter or a click this soon after "Open <program>?" appeared was
/// not meant for it.
const TOO_SOON: Duration = Duration::from_millis(500);

/// How long a page may take to say whether its tab may close.
const CLOSE_WAIT: Duration = Duration::from_millis(1500);

/// Input this recent waits for a script that has run for long.
const SLOW_INPUT: Duration = Duration::from_secs(20);

/// One tab. While live it owns an engine command channel; the rest is the
/// snapshot that survives discarding.
#[derive(Debug)]
pub struct Tab {
    id: TabId,
    engine: Option<Sender<EngineCommand>>,
    epoch: u64,
    session: SessionHistory,
    title: String,
    /// Its engine tells of its document, and what it told last.
    listened: bool,
    a11y: Option<Arc<lumen_common::a11y::Tree>>,
    /// Its document's icon (`Some(None)`: it has none); `None`: not known
    /// yet.
    icon: Option<Option<ImageRef>>,
    /// The address of the icon the engine fetches.
    icon_wanted: Option<Url>,
    loading: bool,
    /// The engine reported audible playback (`EngineEvent::AudioPlaying`).
    audible: bool,
    /// The user does not want to hear it.
    muted: bool,
    /// Kept at the start of the strip, as its icon only.
    pinned: bool,
    group: Option<GroupId>,
    /// Its group is folded away.
    folded_since: Option<Instant>,
    /// Only the visible tab, and one a page watches, keeps its display list.
    frame: Option<Frame>,
    /// A page is shown this tab: it goes on as if visible.
    watched: bool,
    scroll: Point,
    /// Scroll to restore (back/forward, reload, respawn) while loading.
    pending_scroll: Option<Point>,
    /// A navigation was sent and its first frame has not arrived yet.
    awaiting_first_frame: bool,
    hovered_link: Option<Url>,
    cursor: Cursor,
    last_used: Instant,
    hidden_since: Option<Instant>,
    sent_viewport: Option<(Size, f32)>,
    /// URL of the last `Navigate` sent.
    nav_target: Option<Url>,
    /// The Navigation API state the page gave the navigation to this URL.
    next_nav_state: Option<(Url, Arc<str>)>,
    /// The origin the state of the entry being loaded is for.
    nav_state_origin: Option<Origin>,
    /// The document the engine shows ([`Entry::document`]); 0: none, or an
    /// error page.
    document: u64,
    /// Events belong to the navigation to `nav_target`: false from sending
    /// `Navigate` until its `LoadStarted` (or, for a same-document fragment
    /// navigation, its `NavigationCommitted`), so late events of a superseded
    /// load are ignored.
    accepting: bool,
    /// Committed URL not yet written to global history (waits for a title).
    pending_visit: Option<Url>,
    /// A JavaScript dialog waiting for the user (the engine is blocked).
    dialog: Option<Dialog>,
    /// Last `SetFocus` sent to the current engine.
    sent_focus: Option<bool>,
    /// Last `ScrollPosition` sent for the current document.
    sent_scroll: Option<Point>,
    /// The engine was shut down to save memory; the next load tells the page.
    discarded: bool,
    /// The focused text control's caret (`TextInput`), current document only.
    text_input: Option<TextInputState>,
    /// The open `<select>` drop-down.
    popup: Option<Popup>,
    /// The shown validation bubble.
    bubble: Option<Bubble>,
    /// Find in page: bar state, query and counts.
    find: FindBar,
    /// A document was committed in this tab (a tab opened only for a
    /// download has none and closes itself).
    committed: bool,
    /// URL of the document the live engine shows, whatever the tab is
    /// navigating to; `None` before the first one.
    committed_url: Option<Url>,
    /// That is an error page.
    failed: bool,
    /// Lumen answered its cookie window.
    cookies_rejected: bool,
    /// It shows something that came over `http`, or might have
    /// ([`EngineEvent::InsecureContent`]).
    insecure: bool,
    /// A script of its page runs and runs: whether to ask the user about it.
    slow: Option<bool>,
    /// The last click or key for the page.
    last_input: Option<Instant>,
    /// That document's origin: who the tab is for messages, dialogs and
    /// windows it opens (opaque without a document and for error pages).
    origin: Origin,
    pending: Pending,
    /// Restrictions of the sandboxed frame that opened the tab.
    sandbox: Sandbox,
    /// The current session entry was appended by the navigation in flight
    /// (dropped again when that navigation becomes a download).
    pending_entry: bool,
    /// The page started a download by itself since the user last interacted
    /// with it.
    auto_download: bool,
    /// The page has asked for another program; not again until the user
    /// interacts with it.
    asked_program: bool,
    /// `dialog` is the shell's "Resend form data?" confirm for this.
    question: Option<Question>,
    /// Body for the first load of a tab opened by a POST submission that
    /// could not load yet (background tab without a free engine slot).
    deferred_post: Option<Arc<PostData>>,
    /// The current document is one of the browser's own pages
    /// ([`is_internal_page`]; not `about:blank`, which belongs to whoever
    /// opened it), so its `OpenUrl`s may reach privileged handlers
    /// (settings, imports; PLAN.md §10.5). Decided at commit: `pushState`
    /// cannot change it, and a document's events are ordered before the
    /// next document's commit.
    internal: bool,
    /// Last `EngineEvent::Memory` of the current engine (phase 4).
    memory: Option<TabMemory>,
    /// The same for a page and the windows it opened, which can reach each
    /// other.
    family: u64,
    /// It shows the empty document a window opens with: what replaces that
    /// takes its entry.
    empty: bool,
    /// The user has clicked or typed in the page since its entry is the
    /// current one ([`Entry::skipped`](crate::session::Entry::skipped)).
    used: bool,
    /// The current document is the built-in PDF viewer
    /// (`EngineEvent::PdfViewer`): Ctrl+wheel zooms the PDF.
    pdf_viewer: bool,
    session_storage: SessionStorage,
    /// What the tab the page opens next starts with
    /// ([`EngineEvent::CopiedSession`]).
    copied_session: Option<SessionStorage>,
    /// The name and shape of the window its page opens next.
    next_window: Option<(String, Option<PopupShape>)>,
    /// The page was discarded, but its window is known to others.
    sleeping: Option<SleepingWindow>,
    /// The page wants to be asked before it is left.
    guarded: bool,
    /// The user entered something there ([`EngineEvent::Entered`]).
    entered: bool,
    /// What it showed when it was left.
    left: Option<LastPicture>,
    /// That stands in for the page since it was opened again.
    stand_in: Option<StandIn>,
    before: Option<Box<Before>>,
    closing: Option<Closing>,
    /// The page let its tab go, as the whole window closes.
    let_go: bool,
}

impl Tab {
    pub(crate) fn new(id: TabId, url: Url, now: Instant) -> Tab {
        Tab {
            id,
            engine: None,
            epoch: 0,
            session: SessionHistory::new(url),
            title: String::new(),
            loading: false,
            audible: false,
            muted: false,
            pinned: false,
            group: None,
            folded_since: None,
            icon: None,
            icon_wanted: None,
            frame: None,
            scroll: Point::ZERO,
            pending_scroll: None,
            awaiting_first_frame: false,
            hovered_link: None,
            cursor: Cursor::Auto,
            last_used: now,
            hidden_since: Some(now),
            watched: false,
            sent_viewport: None,
            nav_target: None,
            next_nav_state: None,
            nav_state_origin: None,
            document: 0,
            accepting: true,
            pending_visit: None,
            dialog: None,
            sent_focus: None,
            sent_scroll: None,
            discarded: false,
            text_input: None,
            popup: None,
            bubble: None,
            find: FindBar::default(),
            committed: false,
            committed_url: None,
            failed: false,
            cookies_rejected: false,
            insecure: false,
            slow: None,
            last_input: None,
            origin: Origin::new_opaque(),
            pending: Pending::None,
            sandbox: Sandbox::NONE,
            auto_download: false,
            asked_program: false,
            pending_entry: false,
            question: None,
            deferred_post: None,
            internal: false,
            memory: None,
            listened: false,
            a11y: None,
            family: id.0,
            empty: false,
            used: false,
            pdf_viewer: false,
            session_storage: SessionStorage::default(),
            copied_session: None,
            next_window: None,
            sleeping: None,
            guarded: false,
            entered: false,
            left: None,
            stand_in: None,
            before: None,
            closing: None,
            let_go: false,
        }
    }

    /// A navigation of the document that is shown is about to be sent: keep
    /// what comes back if the page refuses it.
    fn remember(&mut self) {
        if !self.guarded || !self.is_live() || self.before.is_some() {
            return;
        }
        self.before = Some(Box::new(Before {
            session: self.session.clone(),
            title: self.title.clone(),
            nav_target: self.nav_target.clone(),
            nav_state_origin: self.nav_state_origin.clone(),
            accepting: self.accepting,
            loading: self.loading,
            pending: self.pending,
            pending_entry: self.pending_entry,
            pending_scroll: self.pending_scroll,
            awaiting_first_frame: self.awaiting_first_frame,
        }));
    }

    /// The page refused the navigation: everything is as before.
    fn stay(&mut self) {
        self.dialog = None;
        let Some(before) = self.before.take() else {
            // (It began to object just now.)
            self.loading = false;
            self.pending = Pending::None;
            if std::mem::take(&mut self.pending_entry) {
                self.session.pop();
            }
            return;
        };
        let Before {
            session,
            title,
            nav_target,
            nav_state_origin,
            accepting,
            loading,
            pending,
            pending_entry,
            pending_scroll,
            awaiting_first_frame,
        } = *before;
        self.session = session;
        self.title = title;
        self.nav_target = nav_target;
        self.nav_state_origin = nav_state_origin;
        self.accepting = accepting;
        self.loading = loading;
        self.pending = pending;
        self.pending_entry = pending_entry;
        self.pending_scroll = pending_scroll;
        self.awaiting_first_frame = awaiting_first_frame;
    }

    pub fn id(&self) -> TabId {
        self.id
    }

    /// The current document is the built-in PDF viewer.
    pub fn pdf_viewer(&self) -> bool {
        self.pdf_viewer
    }

    /// The URL the tab shows (omnibox, bookmarks, zoom): of its document,
    /// or where the user is taking it. A page navigating the tab does not
    /// get to show the target's address over its own content: until the
    /// target commits, the page's stays.
    pub fn url(&self) -> &Url {
        match &self.committed_url {
            Some(url) if self.pending != Pending::User => url,
            _ => &self.session.current().url,
        }
    }

    /// The page shows something somebody on the way may have changed.
    pub fn shows_insecure(&self) -> bool {
        self.insecure
    }

    /// It shows that its page did not load (but not for its certificate: then
    /// there is a site).
    pub fn failed(&self) -> bool {
        self.failed
    }

    /// Lumen refused what the page's cookie window asked for.
    pub fn cookies_rejected(&self) -> bool {
        self.cookies_rejected
    }

    /// A new tab nothing was done with.
    pub fn is_untouched(&self) -> bool {
        self.url().as_str() == NEW_TAB_URL
            && !self.session.can_go_back()
            && !self.session.can_go_forward()
    }

    /// What opens this tab again at the next start.
    pub fn saved(&self) -> SavedTab {
        SavedTab {
            url: self.url().clone(),
            initiator: self.session.current().initiator.clone(),
            sandbox: self.sandbox,
            title: self.title.clone(),
            pinned: self.pinned,
            group: None,
        }
    }

    /// The page is about to add an entry after the current one.
    fn leave_entry(&mut self) {
        self.session.current_mut().skipped = !std::mem::take(&mut self.used);
    }

    /// The engine is gone, and with it the document's identity.
    fn forget_document(&mut self) {
        self.committed_url = None;
        self.failed = false;
        self.cookies_rejected = false;
        self.insecure = false;
        self.slow = None;
        self.origin = Origin::new_opaque();
        self.pending = Pending::None;
        self.internal = false;
        self.guarded = false;
        self.entered = false;
        self.before = None;
        self.closing = None;
    }

    #[cfg(test)]
    pub fn title(&self) -> &str {
        &self.title
    }

    /// Whether the engine reported audible playback (tab-strip speaker).
    pub fn audible(&self) -> bool {
        self.audible
    }

    pub fn muted(&self) -> bool {
        self.muted
    }

    pub fn pinned(&self) -> bool {
        self.pinned
    }

    /// The icon of its document; `None`: not known (yet).
    pub fn icon(&self) -> Option<&Option<ImageRef>> {
        self.icon.as_ref()
    }

    /// Title for the tab strip / window: page title, else "New Tab", else
    /// the URL without its scheme.
    pub fn display_title(&self) -> &str {
        if self.url().scheme() == "view-source" {
            // Like Chrome: a source view is titled by its URL.
            self.url().as_str()
        } else if !self.title.is_empty() {
            &self.title
        } else if self.url().as_str() == NEW_TAB_URL {
            "New Tab"
        } else {
            // (The tab has no room for what all addresses have.)
            let url = self.url().as_str();
            let rest = url.strip_prefix("https://").or(url.strip_prefix("http://"));
            rest.map_or(url, |r| {
                let r = r.strip_prefix("www.").unwrap_or(r);
                r.strip_suffix('/')
                    .filter(|h| !h.contains('/'))
                    .unwrap_or(r)
            })
        }
    }

    /// When it was in front last, or opened; `None`: it sleeps since the
    /// session it is from was opened again.
    pub fn last_used(&self) -> Option<Instant> {
        let loaded = self.is_live() || self.session.current().document != 0;
        loaded.then_some(self.last_used)
    }

    pub fn is_loading(&self) -> bool {
        self.loading
    }

    pub fn is_live(&self) -> bool {
        self.engine.is_some()
    }

    pub fn frame(&self) -> Option<&Frame> {
        self.frame.as_ref()
    }

    pub fn scroll(&self) -> Point {
        self.scroll
    }

    /// The document as assistive technology sees it
    /// ([`TabManager::listen_a11y`]).
    pub fn a11y(&self) -> Option<Arc<lumen_common::a11y::Tree>> {
        self.a11y.clone().filter(|t| !t.nodes.is_empty())
    }

    pub fn hovered_link(&self) -> Option<&Url> {
        self.hovered_link.as_ref()
    }

    pub fn cursor(&self) -> Cursor {
        self.cursor
    }

    #[cfg(test)]
    pub fn session(&self) -> &SessionHistory {
        &self.session
    }

    /// The last memory report of this tab's current document (`None`:
    /// discarded, navigated since, or no report yet).
    pub fn memory(&self) -> Option<&TabMemory> {
        self.memory.as_ref()
    }

    pub fn can_go_back(&self) -> bool {
        self.session.can_go_back()
    }

    pub fn can_go_forward(&self) -> bool {
        self.session.can_go_forward()
    }

    /// Close the select's list without a pick; the select still takes the
    /// item the keyboard moved to. Returns whether a list was open.
    fn close_popup(&mut self) -> bool {
        let Some(popup) = self.popup.take() else {
            return false;
        };
        self.send(EngineCommand::SelectPopupReply {
            index: popup.moved_to(),
            click: false,
        });
        true
    }

    /// "Page unresponsive", if it is and nobody asked yet; whether it asks.
    fn ask_unresponsive(&mut self) -> bool {
        if self.slow != Some(true) || self.dialog.is_some() {
            return false;
        }
        self.slow = Some(false);
        self.dialog = Some(Dialog::unresponsive());
        self.question = Some(Question::Unresponsive);
        true
    }

    fn send(&mut self, cmd: EngineCommand) {
        if let Some(tx) = &self.engine
            && tx.send(cmd).is_err()
        {
            // Engine thread is gone; respawn on next use.
            self.engine = None;
            self.loading = false;
        }
    }

    /// The next frame of the page.
    fn take_frame(&mut self, frame: Frame, viewport: Size) {
        self.frame = Some(frame);
        let target = if std::mem::take(&mut self.awaiting_first_frame) {
            self.pending_scroll.unwrap_or(Point::ZERO)
        } else {
            self.pending_scroll.unwrap_or(self.scroll)
        };
        self.scroll = self.clamp(target, viewport);
    }

    fn clamp(&self, p: Point, viewport: Size) -> Point {
        let Some(frame) = &self.frame else {
            return Point::new(p.x.max(0.0), p.y.max(0.0));
        };
        let max_x = (frame.document_size.width - viewport.width).max(0.0);
        let max_y = (frame.document_size.height - viewport.height).max(0.0);
        Point::new(p.x.clamp(0.0, max_x), p.y.clamp(0.0, max_y))
    }
}

/// A [`LastPicture`] shown in place of a page that loads again.
#[derive(Debug, Default)]
struct StandIn {
    /// When the page had a first frame.
    since: Option<Instant>,
    /// Its latest one.
    next: Option<Frame>,
}

/// Whether `frame` has something to read at `target`.
fn is_there(frame: &Frame, target: Point, viewport: Size) -> bool {
    let view = Rect::new(target.x, target.y, viewport.width, viewport.height);
    frame.document_size.height + 1.0 >= view.max_y()
        && frame.display_list.items.iter().any(|item| {
            let DisplayItem::Glyphs { glyphs, .. } = item else {
                return false;
            };
            let first = glyphs.first();
            first.is_some_and(|g| (view.y..view.max_y()).contains(&g.y))
        })
}

/// Owns all tabs. Indices refer to tab-strip order.
pub struct TabManager {
    /// See `set_pictured`.
    pictured: Option<TabId>,
    spawner: Arc<dyn TabSpawner>,
    deliver: Deliver,
    tabs: Vec<Tab>,
    /// Those with tabs here, in no order.
    groups: Vec<Group>,
    active: usize,
    next_epoch: u64,
    viewport: Size,
    scale: f32,
    history: SharedHistory,
    live: Live,
    footprint: Footprint,
    hidden_timeout: Duration,
    /// When pages will have let go of much memory ([`Self::take_freed`]).
    freed: Option<Instant>,
    /// The window still shows this tab, which was left.
    leaving: Option<TabId>,
    /// The window's page area has keyboard focus (window focused, omnibox not).
    page_focus: bool,
    /// OS light/dark preference, sent to every engine.
    color_scheme: ColorScheme,
    /// Copy for `SetClipboard`, read (on a helper thread) for `RequestPaste`.
    clipboard: Arc<dyn Clipboard>,
    /// Recently closed tabs, oldest first (Ctrl+Shift+T pops the last).
    closed: Vec<ClosedTab>,
    /// The window closes once every page has let its tab go.
    closing_window: bool,
    /// A page's small window: it has one tab and closes with it.
    small: bool,
    /// Where the window is, for the pages.
    place: WindowPlace,
    /// Small windows its pages opened, for the browser to make.
    outgoing: Vec<(Tab, PopupShape)>,
    /// [`Tab::family`] of the pages in the other windows.
    kin: Vec<u64>,
    launcher: Launcher,
    /// Hands the history to `about:history` and `about:newtab` right before
    /// such a page loads
    /// (it renders on the tab thread from that copy).
    history_sink: Option<HistorySink>,
}

/// See [`TabManager::set_history_sink`].
type HistorySink = Box<dyn Fn(&GlobalHistory, &Url)>;

/// Closed tabs remembered for Ctrl+Shift+T.
const MAX_CLOSED: usize = 10;

/// A closed tab: its back/forward history and where it was in the strip.
pub struct ClosedTab {
    session: SessionHistory,
    session_storage: SessionStorage,
    sandbox: Sandbox,
    pinned: bool,
    group: Option<Group>,
    index: usize,
    pub at: Instant,
}

impl ClosedTab {
    pub fn url(&self) -> &Url {
        &self.session.current().url
    }

    /// What its page was called, or its address.
    pub fn title(&self) -> &str {
        match self.session.current().title.trim() {
            "" => self.url().as_str(),
            title => title,
        }
    }
}

/// A closed window, for Ctrl+Shift+T like a closed tab.
pub struct ClosedWindow {
    tabs: Vec<ClosedTab>,
    active: usize,
    pub at: Instant,
}

impl ClosedWindow {
    pub fn tabs(&self) -> &[ClosedTab] {
        &self.tabs
    }

    /// The tab that was shown.
    pub fn active(&self) -> Option<&ClosedTab> {
        self.tabs.get(self.active)
    }
}

impl TabManager {
    /// `viewport` is the page area in CSS px. No tabs exist until
    /// [`TabManager::open_tab`].
    pub fn new(
        spawner: Arc<dyn TabSpawner>,
        deliver: Deliver,
        history: SharedHistory,
        clipboard: Arc<dyn Clipboard>,
        viewport: Size,
        scale: f32,
    ) -> TabManager {
        TabManager {
            pictured: None,
            spawner,
            deliver,
            tabs: Vec::new(),
            groups: Vec::new(),
            active: 0,
            next_epoch: 1,
            viewport,
            scale,
            history,
            live: Live::Memory,
            footprint: Footprint::new(TabId::fresh().0),
            hidden_timeout: Duration::MAX,
            freed: None,
            leaving: None,
            page_focus: false,
            color_scheme: ColorScheme::Light,
            clipboard,
            closed: Vec::new(),
            closing_window: false,
            small: false,
            place: WindowPlace::default(),
            outgoing: Vec::new(),
            kin: Vec::new(),
            launcher: report,
            history_sink: None,
        }
    }

    /// Another manager with the same surroundings, but `history` and engines
    /// of its own kind: for the developer tools' page.
    pub(crate) fn beside(
        &self,
        spawner: impl FnOnce(Arc<dyn TabSpawner>) -> Arc<dyn TabSpawner>,
        history: SharedHistory,
        viewport: Size,
        scale: f32,
    ) -> TabManager {
        let mut other = TabManager::new(
            spawner(Arc::clone(&self.spawner)),
            Arc::clone(&self.deliver),
            history,
            Arc::clone(&self.clipboard),
            viewport,
            scale,
        );
        other.set_color_scheme(self.color_scheme);
        other
    }

    pub fn tabs(&self) -> &[Tab] {
        &self.tabs
    }

    /// Whether tab `id` is in this manager (window).
    pub fn has_tab(&self, id: TabId) -> bool {
        self.tabs.iter().any(|t| t.id == id)
    }

    pub fn active_index(&self) -> usize {
        self.active
    }

    pub fn active(&self) -> Option<&Tab> {
        self.tabs.get(self.active)
    }

    /// Where the engines of these tabs come from.
    pub fn spawner(&self) -> Arc<dyn TabSpawner> {
        Arc::clone(&self.spawner)
    }

    pub fn history(&self) -> Ref<'_, GlobalHistory> {
        self.history.borrow()
    }

    /// Global history for "Clear browsing data" (phase 4).
    pub fn history_mut(&mut self) -> RefMut<'_, GlobalHistory> {
        self.history.borrow_mut()
    }

    /// The history handle, for another window of the same profile.
    #[cfg(test)]
    pub fn shared_history(&self) -> SharedHistory {
        Rc::clone(&self.history)
    }

    /// Merge visits imported from another browser into global history.
    pub fn history_import(&mut self, visits: &[lumen_import::Visit]) {
        self.history.borrow_mut().import(visits);
    }

    pub fn live_count(&self) -> usize {
        self.tabs.iter().filter(|t| t.is_live()).count()
    }

    /// When the memory that finished loads and hidden tabs free is worth
    /// giving back to Windows, once.
    pub fn take_freed(&mut self) -> Option<Instant> {
        self.freed.take()
    }

    /// Live engines showing web content (not an `about:` page such as the
    /// new-tab, settings or bookmarks page).
    pub fn live_web_count(&self) -> usize {
        self.tabs
            .iter()
            .filter(|t| t.is_live() && t.url().scheme() != "about")
            .count()
    }

    /// Insert a tab at `position` (default: end) and return its index.
    pub fn open_tab(
        &mut self,
        url: Url,
        mode: OpenMode,
        position: Option<usize>,
        now: Instant,
    ) -> usize {
        let sandbox = Sandbox::NONE;
        self.open_tab_with(
            url,
            mode,
            position,
            now,
            None,
            Initiator::Browser,
            sandbox,
            None,
        )
    }

    /// Open the tabs of `session` (not empty) after those of this window. Only the
    /// active one loads while the cap on live engines is one.
    /// `storages`: their `sessionStorage`, as far as it was saved.
    pub fn open_session(
        &mut self,
        session: SavedSession,
        storages: Vec<SessionStorage>,
        now: Instant,
    ) {
        let SavedSession {
            tabs,
            active,
            groups,
        } = session;
        let before = self.tabs.len();
        let storages = Some(storages).filter(|s| s.len() == tabs.len());
        let mut storages = storages.into_iter().flatten();
        let mut tabs: Vec<(SavedTab, Option<SessionStorage>)> =
            tabs.into_iter().map(|tab| (tab, storages.next())).collect();
        let mut pinned = Vec::new();
        let mut grouped = Vec::new();
        let mut open = |(tab, storage): (SavedTab, _), mode, position| {
            let (initiator, sandbox) = (tab.initiator, tab.sandbox);
            let idx = self.open_tab_with(
                tab.url, mode, position, now, None, initiator, sandbox, storage,
            );
            let opened = &mut self.tabs[idx];
            if !opened.is_live() {
                opened.title = tab.title;
            }
            if tab.pinned {
                pinned.push(opened.id);
            }
            grouped.extend(tab.group.map(|n| (opened.id, n)));
        };
        open(tabs.remove(active), OpenMode::Foreground, None);
        for (i, tab) in tabs.into_iter().enumerate() {
            let position = if i < active { i } else { i + 1 };
            open(tab, OpenMode::Background, Some(before + position));
        }
        for idx in 0..self.tabs.len() {
            if pinned.contains(&self.tabs[idx].id) {
                self.pin(idx, true);
            }
        }
        if !groups.is_empty() {
            self.group_again(&groups, &grouped);
        }
    }

    /// Open one tab of an earlier session, in front.
    pub fn open_saved(&mut self, tab: SavedTab, now: Instant) {
        self.open_tab_with(
            tab.url,
            OpenMode::Foreground,
            None,
            now,
            None,
            tab.initiator,
            tab.sandbox,
            None,
        );
    }

    /// [`TabManager::open_tab`] for a navigation that may be a POST, from a
    /// page, and into a sandboxed tab; `session_storage`: a copy of the
    /// opener's.
    #[allow(clippy::too_many_arguments)]
    fn open_tab_with(
        &mut self,
        url: Url,
        mode: OpenMode,
        position: Option<usize>,
        now: Instant,
        post: Option<Arc<PostData>>,
        initiator: Initiator,
        sandbox: Sandbox,
        session_storage: Option<SessionStorage>,
    ) -> usize {
        let id = TabId::fresh();
        // (A `javascript:` URL needs a document to run in: a new tab has
        // none.)
        let mut elsewhere = None;
        let url = if url.scheme() == "javascript" {
            Url::parse("about:blank").expect("static URL")
        } else if external::is_external(&url) {
            // (From the command line, say.)
            elsewhere = Some(url);
            Url::parse(NEW_TAB_URL).expect("static URL")
        } else {
            url
        };
        let mut tab = Tab::new(id, url, now);
        tab.session.current_mut().initiator = initiator;
        tab.sandbox = sandbox;
        tab.deferred_post = post;
        tab.session_storage = session_storage.unwrap_or_default();
        let idx = self.insert_tab(tab, mode, position, now);
        if let Some(url) = elsewhere {
            self.ask_launch(idx, &url, &Initiator::Browser);
        }
        idx
    }

    /// Ctrl+Shift+T: reopen the most recently closed tab (with its
    /// back/forward history) where it was, in the foreground; whether one
    /// was left.
    pub fn reopen_closed(&mut self, now: Instant) -> bool {
        self.reopen_closed_at(0, now)
    }

    /// The same for the `n`th of [`TabManager::closed_tabs`].
    pub fn reopen_closed_at(&mut self, n: usize, now: Instant) -> bool {
        let Some(at) = self.closed.len().checked_sub(n + 1) else {
            return false;
        };
        let closed = self.closed.remove(at);
        let id = TabId::fresh();
        let mut tab = Tab::new(id, closed.session.current().url.clone(), now);
        tab.session = closed.session;
        tab.session_storage = closed.session_storage;
        tab.sandbox = closed.sandbox;
        tab.pinned = closed.pinned;
        // Back into its group, which may be gone by now.
        let place = match closed.group {
            Some(group) => {
                let id = self.bring_group(Group {
                    folded: false,
                    ..group
                });
                tab.group = Some(id);
                let range = self.group_range(id);
                match range.is_empty() {
                    true => closed.index,
                    false => closed.index.clamp(range.start, range.end),
                }
            }
            None => closed.index,
        };
        self.insert_tab(tab, OpenMode::Foreground, Some(place), now);
        true
    }

    /// The tabs that can be opened again, the last one first.
    pub fn closed_tabs(&self) -> impl Iterator<Item = &ClosedTab> {
        self.closed.iter().rev()
    }

    /// When the last tab was closed that Ctrl+Shift+T opens.
    pub fn last_closed(&self) -> Option<Instant> {
        self.closed.last().map(|c| c.at)
    }

    /// "Clear browsing data": no closed tab comes back.
    pub fn forget_closed(&mut self) {
        self.closed.clear();
    }

    /// What this window has open, to have it again; `None`: only empty tabs.
    pub fn as_closed(&self, now: Instant) -> Option<ClosedWindow> {
        if self.tabs.iter().all(Tab::is_untouched) {
            return None;
        }
        let closed = |(index, t): (usize, &Tab)| {
            let mut session = t.session.clone();
            session.current_mut().scroll = t.scroll;
            ClosedTab {
                session,
                session_storage: t.session_storage.copy(),
                sandbox: t.sandbox,
                pinned: t.pinned,
                group: t.group.and_then(|id| self.group(id)).cloned(),
                index,
                at: now,
            }
        };
        Some(ClosedWindow {
            tabs: self.tabs.iter().enumerate().map(closed).collect(),
            active: self.active,
            at: now,
        })
    }

    /// Open a closed window's tabs in this empty one. (The active one last:
    /// only that loads.)
    pub fn reopen_window(&mut self, window: ClosedWindow, now: Instant) {
        let live = std::mem::replace(&mut self.live, Live::AtMost(0));
        for closed in window.tabs {
            let url = closed.session.current().url.clone();
            let mut tab = Tab::new(TabId::fresh(), url, now);
            tab.session = closed.session;
            tab.session_storage = closed.session_storage;
            tab.sandbox = closed.sandbox;
            tab.pinned = closed.pinned;
            if let Some(group) = closed.group {
                tab.folded_since = group.folded.then_some(now);
                tab.group = Some(self.bring_group(group));
            }
            self.insert_tab(tab, OpenMode::Background, None, now);
        }
        self.live = live;
        self.active = window.active.min(self.tabs.len().saturating_sub(1));
        self.activate(self.active, now);
    }

    /// Close an untouched tab that made room for others.
    pub fn discard_blank(&mut self, id: TabId, now: Instant) {
        if let Some(idx) = self.tabs.iter().position(|t| t.id == id)
            && self.tabs.len() > 1
        {
            self.remove_tab(idx, now, false);
        }
    }

    /// Whether Ctrl+Shift+T has a tab to open.
    pub fn can_reopen(&self) -> bool {
        !self.closed.is_empty()
    }

    /// A second tab right of tab `idx` with its page, back/forward list and a
    /// copy of its `sessionStorage`, in the foreground.
    pub fn duplicate(&mut self, idx: usize, now: Instant) {
        let Some(t) = self.tabs.get_mut(idx) else {
            return;
        };
        let scroll = t.scroll;
        t.session.current_mut().scroll = scroll;
        let (session, sandbox, pinned) = (t.session.clone(), t.sandbox, t.pinned);
        let group = t.group;
        let session_storage = t.session_storage.copy();
        let id = TabId::fresh();
        let mut tab = Tab::new(id, session.current().url.clone(), now);
        tab.session = session;
        tab.session_storage = session_storage;
        tab.sandbox = sandbox;
        tab.pinned = pinned;
        tab.group = group;
        self.insert_tab(tab, OpenMode::Foreground, Some(idx + 1), now);
    }

    /// Whether the active tab's page (`initiator`) may open `url` at all.
    pub fn may_open(&self, initiator: &Initiator, url: &Url) -> bool {
        self.active()
            .is_some_and(|t| !refused(t.id, initiator, url))
    }

    /// The first tab of a window opened for a link.
    pub fn open_link_window(
        &mut self,
        url: Url,
        initiator: Initiator,
        sandbox: Sandbox,
        now: Instant,
    ) {
        self.open_tab_with(
            url,
            OpenMode::Foreground,
            None,
            now,
            None,
            initiator,
            sandbox,
            None,
        );
    }

    /// Open a link of the active tab's page, or of a frame in it, in a new
    /// background tab: for the document of `initiator`, with the
    /// restrictions `sandbox`.
    pub fn open_link(&mut self, url: Url, initiator: Initiator, sandbox: Sandbox, now: Instant) {
        let Some(t) = self.active() else { return };
        if external::is_external(&url) {
            self.tabs[self.active].asked_program = false;
            self.ask_launch(self.active, &url, &initiator);
        } else if !refused(t.id, &initiator, &url) {
            let (place, group) = (self.end_of_group(self.active), t.group);
            let idx = self.open_tab_with(
                url,
                OpenMode::Background,
                place,
                now,
                None,
                initiator,
                sandbox,
                None,
            );
            self.join(idx, group);
        }
    }

    /// Insert `tab` at `position` (default: end) and return its index.
    fn insert_tab(
        &mut self,
        mut tab: Tab,
        mode: OpenMode,
        position: Option<usize>,
        now: Instant,
    ) -> usize {
        let pins = self.pins();
        let idx = position.unwrap_or(self.tabs.len());
        let idx = match tab.pinned {
            true => idx.min(pins),
            false => idx.clamp(pins, self.tabs.len()),
        };
        // (Between two tabs of a group there is nothing else.)
        tab.group = self.group_around(idx).or(tab.group);
        if !self.tabs.is_empty() && idx <= self.active {
            self.active += 1;
        }
        self.tabs.insert(idx, tab);
        if self.tabs.len() == 1 {
            self.active = 0;
        }
        match mode {
            OpenMode::Foreground => self.activate(idx, now),
            OpenMode::Background => {
                let (rules, _) = self.rules(now);
                if self.live_count() < rules.most {
                    let post = self.tabs[idx].deferred_post.take();
                    self.load_current(idx, LoadKind::Normal, None, post);
                }
            }
        }
        idx
    }

    /// How many tabs are pinned (they come first).
    pub fn pins(&self) -> usize {
        self.tabs.iter().take_while(|t| t.pinned).count()
    }

    /// Pin tab `idx`, or let it go: it moves to where the pinned ones end.
    pub fn pin(&mut self, idx: usize, pinned: bool) {
        if self.tabs.get(idx).is_none_or(|t| t.pinned == pinned) {
            return;
        }
        let active = self.tabs[self.active].id;
        let mut tab = self.tabs.remove(idx);
        tab.pinned = pinned;
        tab.group = None;
        tab.folded_since = None;
        let pins = self.pins();
        self.tabs.insert(pins, tab);
        self.active = self.tabs.iter().position(|t| t.id == active).unwrap_or(0);
        self.drop_empty_groups();
    }

    /// Assistive technology reads the active tab, and only that one.
    pub fn listen_a11y(&mut self) {
        let active = self.active;
        for (i, t) in self.tabs.iter_mut().enumerate() {
            let on = i == active;
            if t.listened != on && t.engine.is_some() {
                t.listened = on;
                t.a11y = None;
                t.send(EngineCommand::Accessibility(on));
            }
        }
    }

    /// Assistive technology did `action` with node `target` of the page.
    pub fn a11y_action(&mut self, target: u64, action: lumen_common::a11y::Action) {
        if let Some(t) = self.tabs.get_mut(self.active) {
            t.send(EngineCommand::AccessibilityAction { target, action });
        }
    }

    /// Have tab `idx` play unheard, or not.
    pub fn mute(&mut self, idx: usize, muted: bool) {
        if let Some(t) = self.tabs.get_mut(idx) {
            t.muted = muted;
            t.send(EngineCommand::Mute(muted));
        }
    }

    /// Take tab `idx` out of this window, engine and all, to move it into
    /// another one ([`TabManager::adopt_tab`]); the neighbour becomes active
    /// as when closing it. `None` for the window's only tab (the window
    /// itself would move) or a bad index.
    pub fn detach_tab(&mut self, idx: usize, now: Instant) -> Option<Tab> {
        if idx >= self.tabs.len() || self.tabs.len() < 2 {
            return None;
        }
        if idx == self.active {
            self.hide(idx, now);
        }
        let mut tab = self.tabs.remove(idx);
        tab.closing = None;
        tab.let_go = false;
        tab.group = None;
        tab.folded_since = None;
        self.drop_empty_groups();
        if idx < self.active {
            self.active -= 1;
        } else if idx == self.active {
            self.active = self.neighbour(idx);
            self.show_front();
            self.show(self.active, now);
        }
        Some(tab)
    }

    /// The only tab of a window that closes for it.
    pub fn take_only_tab(&mut self, now: Instant) -> Option<Tab> {
        if self.tabs.len() != 1 {
            return None;
        }
        self.hide(0, now);
        self.active = 0;
        let tab = self.tabs.pop();
        self.groups.clear();
        tab.map(|tab| Tab { group: None, ..tab })
    }

    /// Add a tab taken from another window at `position` (default: the end of
    /// the strip), in the foreground (its engine keeps running; it gets this window's
    /// viewport and focus state).
    pub fn adopt_tab(&mut self, mut tab: Tab, position: Option<usize>, now: Instant) -> usize {
        tab.hidden_since.get_or_insert(now);
        tab.sent_focus = None;
        if self.place != WindowPlace::default() {
            tab.send(EngineCommand::SetWindowPlace(self.place));
        }
        self.insert_tab(tab, OpenMode::Foreground, position, now)
    }

    /// Make tab `idx` the visible one.
    pub fn activate(&mut self, idx: usize, now: Instant) {
        if idx >= self.tabs.len() {
            return;
        }
        if idx != self.active {
            self.hide(self.active, now);
            self.active = idx;
        }
        self.show_front();
        self.show(idx, now);
        self.enforce(now);
    }

    fn hide(&mut self, idx: usize, now: Instant) {
        let Some(t) = self.tabs.get_mut(idx) else {
            return;
        };
        t.session.current_mut().scroll = t.scroll;
        t.close_popup();
        t.bubble = None;
        t.left = None;
        let shows = t.frame.is_some() && !t.awaiting_first_frame && t.stand_in.is_none();
        if shows && !t.internal && !t.watched {
            t.left = Some(LastPicture::default());
            self.leaving = Some(t.id);
        }
        t.stand_in = None;
        // (`blur` comes before `visibilitychange`, as in Chrome.)
        if t.sent_focus == Some(true) {
            t.sent_focus = Some(false);
            t.send(EngineCommand::SetFocus(false));
        }
        if !t.watched {
            t.send(EngineCommand::SetVisible(false));
        }
        if !t.watched {
            t.frame = None;
        }
        t.hovered_link = None;
        t.hidden_since = Some(now);
        self.footprint.ask_soon();
        self.freed = Some(now + FREED_AFTER_HIDING);
    }

    fn show(&mut self, idx: usize, now: Instant) {
        let (viewport, scale) = (self.viewport, self.scale);
        let t = &mut self.tabs[idx];
        t.last_used = now;
        let was_hidden = t.hidden_since.take().is_some();
        if t.is_live() {
            if t.sent_viewport != Some((viewport, scale)) {
                t.sent_viewport = Some((viewport, scale));
                t.send(EngineCommand::Resize { viewport, scale });
            }
            if was_hidden && !t.watched {
                t.send(EngineCommand::SetVisible(true));
            }
            self.sync_focus(idx);
        }
        self.revive(idx);
        self.stand_in(idx);
    }

    /// Keep exactly `tabs` going although they may be hidden: pages are shown
    /// them.
    pub fn set_watched(&mut self, tabs: &[TabId], now: Instant) {
        let (viewport, scale) = (self.viewport, self.scale);
        for idx in 0..self.tabs.len() {
            let hidden = idx != self.active;
            let t = &mut self.tabs[idx];
            let watched = tabs.contains(&t.id);
            if t.watched == watched {
                continue;
            }
            t.watched = watched;
            if !hidden {
                continue;
            }
            if t.is_live() && watched && t.sent_viewport != Some((viewport, scale)) {
                t.sent_viewport = Some((viewport, scale));
                t.send(EngineCommand::Resize { viewport, scale });
            }
            t.send(EngineCommand::SetVisible(watched));
            if watched {
                self.revive(idx);
            } else {
                t.frame = None;
                t.hidden_since = Some(now);
            }
        }
    }

    /// Load a tab without an engine.
    fn revive(&mut self, idx: usize) {
        if !self.tabs[idx].is_live() {
            // A tab opened by a POST that never loaded posts now; a
            // respawned discarded tab reloads its entry with GET.
            let entry = self.tabs[idx].session.current();
            let (kind, restore) = match entry.document {
                0 => (LoadKind::Normal, None),
                _ => (LoadKind::Traverse, entry.restore()),
            };
            let post = self.tabs[idx].deferred_post.take();
            self.load_current(idx, kind, restore, post);
        }
    }

    /// Show what tab `idx` showed when it was left until its page sends a
    /// frame: hidden ones keep none.
    fn stand_in(&mut self, idx: usize) {
        let t = &mut self.tabs[idx];
        let Some(last) = t.left.take().filter(|_| t.frame.is_none()) else {
            return;
        };
        if let Some((frame, scroll)) = last.frame() {
            t.frame = Some(frame);
            t.scroll = scroll;
            t.stand_in = Some(StandIn::default());
        }
    }

    /// The tab that was left since the last call, and where its picture goes.
    pub fn take_leaving(&mut self) -> Option<(TabId, LastPicture)> {
        let id = self.leaving.take()?;
        let left = self.tabs.iter().find(|t| t.id == id)?.left.clone()?;
        Some((id, left))
    }

    /// The page itself is shown from now on, as far as it is.
    fn end_stand_in(&mut self, idx: usize) -> bool {
        let viewport = self.viewport;
        let t = &mut self.tabs[idx];
        let waiting = t.stand_in.as_mut().and_then(|s| s.next.take());
        let Some(frame) = waiting else {
            return false;
        };
        t.stand_in = None;
        t.take_frame(frame, viewport);
        true
    }

    /// Send `SetFocus` to tab `idx`'s engine if its keyboard focus changed:
    /// only the active tab can have it, and only while the page area has it.
    fn sync_focus(&mut self, idx: usize) {
        let focused = idx == self.active && self.page_focus;
        let t = &mut self.tabs[idx];
        if t.is_live() && t.sent_focus != Some(focused) {
            t.sent_focus = Some(focused);
            t.send(EngineCommand::SetFocus(focused));
        }
    }

    /// Whether the page area has keyboard focus (window focused and the
    /// omnibox not); the active engine gets `SetFocus` when this changes.
    pub fn set_page_focus(&mut self, focused: bool) {
        self.page_focus = focused;
        if self.active < self.tabs.len() {
            self.sync_focus(self.active);
        }
    }

    /// The OS light/dark preference; every live engine gets `SetColorScheme`
    /// when it changes, new ones right after spawning.
    pub fn set_color_scheme(&mut self, scheme: ColorScheme) {
        if scheme == self.color_scheme {
            return;
        }
        self.color_scheme = scheme;
        self.repeat_color_scheme();
    }

    /// Whether pages are to be dark changed, for all or for a site: every
    /// engine looks again when it hears the scheme.
    pub fn repeat_color_scheme(&mut self) {
        let scheme = self.color_scheme;
        for t in &mut self.tabs {
            t.send(EngineCommand::SetColorScheme(scheme));
        }
    }

    /// Send the active tab's scroll offset if it changed since the last call
    /// (the shell calls this once per drawn frame). Waits for the document's
    /// first frame, so a new document never sees the previous one's offset.
    pub fn flush_scroll(&mut self) {
        let Some(t) = self.tabs.get_mut(self.active) else {
            return;
        };
        if t.is_live()
            && t.frame.is_some()
            && !t.awaiting_first_frame
            && t.sent_scroll != Some(t.scroll)
        {
            t.sent_scroll = Some(t.scroll);
            t.send(EngineCommand::ScrollPosition(t.scroll));
        }
    }

    /// The active tab's pending JavaScript dialog, shown while it is active.
    pub fn dialog(&self) -> Option<&Dialog> {
        self.active().and_then(|t| t.dialog.as_ref())
    }

    pub fn dialog_mut(&mut self) -> Option<&mut Dialog> {
        self.tabs
            .get_mut(self.active)
            .and_then(|t| t.dialog.as_mut())
    }

    /// Close the active tab's dialog with `reply`: a page dialog unblocks its
    /// engine; the shell's "Resend form data?" re-posts on OK.
    pub fn answer_dialog(&mut self, reply: DialogReply) {
        let idx = self.active;
        let Some(t) = self.tabs.get_mut(idx) else {
            return;
        };
        if reply.accepted
            && matches!(t.question, Some(Question::Launch(_, at)) if at.elapsed() < TOO_SOON)
        {
            return;
        }
        if t.dialog.take().is_none() {
            return;
        }
        if let Some(closing) = &mut t.closing {
            closing.until = Some(Instant::now() + CLOSE_WAIT);
        }
        match t.question.take() {
            None => t.send(EngineCommand::DialogReply(reply)),
            Some(Question::Unresponsive) if reply.accepted => t.slow = Some(false),
            Some(Question::Unresponsive) => t.send(EngineCommand::GiveUp),
            Some(_) if !reply.accepted => {}
            Some(Question::Reload(kind)) => {
                t.remember();
                t.session.current_mut().scroll = t.scroll;
                let entry = t.session.current();
                let (restore, post) = (entry.restore(), entry.post.clone());
                self.load_current(idx, kind, restore, post);
            }
            Some(Question::Launch(url, _)) => (self.launcher)(&url),
            Some(Question::Traverse(delta)) => {
                t.remember();
                t.session.current_mut().scroll = t.scroll;
                if let Some(e) = t.session.go(delta) {
                    let (restore, post) = (e.restore(), e.post.clone());
                    self.load_current(idx, LoadKind::Traverse, restore, post);
                }
            }
        }
    }

    /// How addresses for other programs are opened, instead of only saying
    /// so ([`report`]).
    pub fn set_launcher(&mut self, launcher: Launcher) {
        self.launcher = launcher;
    }

    /// The page of `initiator` in tab `idx` asks to open `url` in another
    /// program (the engine let it, [`EngineEvent::External`]): ask the user.
    fn ask_launch(&mut self, idx: usize, url: &Url, initiator: &Initiator) -> bool {
        let t = &mut self.tabs[idx];
        let note = |text: String| {
            let level = ConsoleLevel::Error;
            let message = ConsoleMessage {
                level,
                text,
                source: None,
            };
            eprintln!("{}", console_line(t.id, &message));
            false
        };
        let typed = matches!(initiator, Initiator::Browser);
        let gesture = typed || (idx == self.active && !t.asked_program);
        if let Some(why) = external::refusal(url, gesture, Sandbox::NONE) {
            return note(why);
        }
        let Some(program) = crate::external::program(url.scheme()) else {
            return note(external::unregistered(url.scheme()));
        };
        let Some(address) = external::launchable(url).filter(|_| t.dialog.is_none()) else {
            return false;
        };
        let host = match initiator {
            Initiator::Origin(source) => match &source.origin {
                Origin::Tuple(_, host, _) => Some(host.to_string()),
                Origin::Opaque(_) => None,
            },
            Initiator::Browser | Initiator::LocalFile => None,
        };
        t.asked_program = !typed;
        t.dialog = Some(Dialog::open_program(&program, host.as_deref()));
        t.question = Some(Question::Launch(address, Instant::now()));
        t.close_popup();
        t.bubble = None;
        idx == self.active
    }

    /// Show "Resend form data?" on tab `idx` for `resend` (a pending page
    /// dialog is cancelled: the navigation would cancel it anyway).
    fn ask_resend(&mut self, idx: usize, resend: Question) {
        let t = &mut self.tabs[idx];
        if t.dialog.is_some() && t.question.is_none() {
            t.send(EngineCommand::DialogReply(Dialog::cancel()));
        }
        t.dialog = Some(Dialog::resend_form());
        t.question = Some(resend);
        t.close_popup();
        t.bubble = None;
    }

    /// The active tab's caret state (its focused text control), while it
    /// shows a frame.
    pub fn text_input(&self) -> Option<&TextInputState> {
        self.active()
            .filter(|t| t.frame.is_some())
            .and_then(|t| t.text_input.as_ref())
    }

    /// The active tab's open `<select>` list.
    pub fn popup(&self) -> Option<&Popup> {
        self.active().and_then(|t| t.popup.as_ref())
    }

    /// Call `sink` with the history before every load of `about:history` or
    /// `about:newtab` (and which it is).
    pub fn set_history_sink(&mut self, sink: HistorySink) {
        self.history_sink = Some(sink);
    }

    /// The active tab's find bar (open or not).
    pub fn find(&self) -> Option<&FindBar> {
        self.tabs.get(self.active).map(|t| &t.find)
    }

    pub fn find_mut(&mut self) -> Option<&mut FindBar> {
        self.tabs.get_mut(self.active).map(|t| &mut t.find)
    }

    /// Send the active tab's query: a new search (`next` false; an empty
    /// query clears) or a step to the next/previous match (`next`).
    pub fn find_send(&mut self, forward: bool, next: bool) {
        let Some(t) = self.tabs.get_mut(self.active) else {
            return;
        };
        if !t.find.is_open() || (next && t.find.query().is_empty()) {
            return;
        }
        let query = t.find.query().to_owned();
        t.send(EngineCommand::Find {
            query,
            forward,
            next,
        });
    }

    /// Close the active tab's find bar (highlights go, the active match
    /// becomes the selection); whether it was open.
    pub fn close_find(&mut self) -> bool {
        let Some(t) = self.tabs.get_mut(self.active) else {
            return false;
        };
        let was = t.find.close();
        if was {
            t.send(EngineCommand::StopFind);
        }
        was
    }

    /// Put `text` on the system clipboard (context menu "Copy link address").
    pub fn copy_to_clipboard(&self, text: &str) {
        self.clipboard.copy(text);
    }

    pub fn popup_mut(&mut self) -> Option<&mut Popup> {
        self.tabs
            .get_mut(self.active)
            .and_then(|t| t.popup.as_mut())
    }

    /// Close the active tab's list: the user picked `index` in it.
    pub fn answer_popup(&mut self, index: Option<usize>) {
        if let Some(t) = self.tabs.get_mut(self.active)
            && t.popup.take().is_some()
        {
            t.send(EngineCommand::SelectPopupReply { index, click: true });
        }
    }

    /// Close the active tab's list without a pick. Returns whether a list
    /// was open.
    pub fn close_popup(&mut self) -> bool {
        self.tabs
            .get_mut(self.active)
            .is_some_and(|t| t.close_popup())
    }

    /// The active tab's validation bubble.
    pub fn bubble(&self) -> Option<&Bubble> {
        self.active().and_then(|t| t.bubble.as_ref())
    }

    /// Hide the active tab's bubble if its time is up; returns whether it did.
    pub fn expire_bubble(&mut self, now: Instant) -> bool {
        match self.tabs.get_mut(self.active) {
            Some(t) if t.bubble.as_ref().is_some_and(|b| b.expired(now)) => {
                t.bubble = None;
                true
            }
            _ => false,
        }
    }

    /// Run the shell's default action for a key the active page did not
    /// consume (scrolling keys); returns whether the view moved.
    pub fn key_default(&mut self, key: &KeyEvent) -> bool {
        let scroll = self.active().map_or(Point::ZERO, |t| t.scroll);
        match keys::scroll_for(key, self.viewport.height) {
            Some(Scroll::By(dx, dy)) => self.scroll_by(dx, dy),
            Some(Scroll::Top) => self.scroll_to(Point::new(scroll.x, 0.0)),
            Some(Scroll::Bottom) => self.scroll_to(Point::new(scroll.x, f32::MAX)),
            None => false,
        }
    }

    /// Close tab `idx`, now or once its page agrees; the right neighbour
    /// (else left) becomes active. Closing the last tab opens a new-tab page.
    pub fn close_tab(&mut self, idx: usize, now: Instant) {
        if idx < self.tabs.len() && self.may_close(idx, now) {
            self.remove_tab(idx, now, true);
        }
    }

    /// Whether tab `idx` may close right now. A page that listens to
    /// `beforeunload` is asked ([`EngineEvent::CloseAnswer`]).
    fn may_close(&mut self, idx: usize, now: Instant) -> bool {
        let t = &mut self.tabs[idx];
        if !t.is_live() || !t.guarded || t.let_go {
            return true;
        }
        if t.closing.is_none() {
            // (Its script waits for the answer to another dialog.)
            if t.dialog.take().is_some() && t.question.take().is_none() {
                t.send(EngineCommand::DialogReply(Dialog::cancel()));
            }
            t.closing = Some(Closing {
                until: Some(now + CLOSE_WAIT),
            });
            t.send(EngineCommand::AskClose);
        }
        false
    }

    /// The page in tab `idx` answered [`EngineCommand::AskClose`], or did not
    /// in time (`go`).
    fn close_answered(&mut self, idx: usize, go: bool, now: Instant) {
        let t = &mut self.tabs[idx];
        if t.closing.take().is_none() {
            return;
        }
        if !self.closing_window {
            if go {
                self.remove_tab(idx, now, true);
            }
        } else if go {
            t.let_go = true;
            self.ask_tabs(now);
        } else {
            self.closing_window = false;
            for t in &mut self.tabs {
                t.let_go = false;
            }
        }
    }

    /// Ask the next page that wants to be asked; whether there is none.
    fn ask_tabs(&mut self, now: Instant) -> bool {
        (0..self.tabs.len()).all(|idx| self.may_close(idx, now))
    }

    /// The window closes: whether it may right now. If not, the pages are
    /// asked one after the other, and [`TabManager::window_let_go`] tells.
    pub fn close_window(&mut self, now: Instant) -> bool {
        self.closing_window = true;
        self.ask_tabs(now)
    }

    /// The user asked to close the window, and by now every page agreed.
    pub fn window_let_go(&self) -> bool {
        self.closing_window
            && self
                .tabs
                .iter()
                .all(|t| t.let_go || !t.guarded || !t.is_live())
    }

    /// The `sessionStorage` of the tabs, in the order of the strip.
    pub fn session_storages(&self) -> Vec<SessionStorage> {
        self.tabs
            .iter()
            .map(|t| t.session_storage.clone())
            .collect()
    }

    /// "Clear browsing data": the `sessionStorage` of the open tabs and of
    /// those that can be reopened.
    pub fn clear_session_storage(&self) {
        let open = self.tabs.iter().map(|t| &t.session_storage);
        let closed = self.closed.iter().map(|t| &t.session_storage);
        open.chain(closed).for_each(SessionStorage::clear);
    }

    /// Close tab `idx`; `remember` keeps it for Ctrl+Shift+T.
    fn remove_tab(&mut self, idx: usize, now: Instant, remember: bool) {
        if idx >= self.tabs.len() {
            return;
        }
        self.shutdown_tab(idx, EngineCommand::Shutdown);
        let group = self.tabs[idx].group.and_then(|id| self.group(id)).cloned();
        let mut tab = self.tabs.remove(idx);
        self.drop_empty_groups();
        // Remembered for Ctrl+Shift+T unless it never left the new-tab page.
        let blank = tab.is_untouched();
        if remember && !blank {
            tab.session.current_mut().scroll = tab.scroll;
            if self.closed.len() == MAX_CLOSED {
                self.closed.remove(0);
            }
            self.closed.push(ClosedTab {
                session: tab.session,
                session_storage: tab.session_storage,
                sandbox: tab.sandbox,
                pinned: tab.pinned,
                group,
                index: idx,
                at: now,
            });
        }
        if self.tabs.is_empty() && self.small {
            self.active = 0;
            self.closing_window = true;
            return;
        }
        if self.tabs.is_empty() {
            self.active = 0;
            let url = Url::parse(NEW_TAB_URL).expect("static URL");
            self.open_tab(url, OpenMode::Foreground, None, now);
            return;
        }
        if idx < self.active {
            self.active -= 1;
        } else if idx == self.active {
            self.active = self.neighbour(idx);
            self.show_front();
            self.show(self.active, now);
        }
        self.enforce(now);
    }

    /// The window belongs to one page ([`PopupShape`]).
    pub fn set_small(&mut self) {
        self.small = true;
    }

    /// The small windows pages opened since: a tab each, for a window of its
    /// own.
    pub fn take_outgoing(&mut self) -> Vec<(Tab, PopupShape)> {
        std::mem::take(&mut self.outgoing)
    }

    /// Tabs a small window has no room for.
    pub fn take_extra(&mut self, now: Instant) -> Option<Tab> {
        if !self.small || self.tabs.len() < 2 {
            return None;
        }
        self.detach_tab(self.tabs.len() - 1, now)
    }

    /// Where the window is.
    pub fn set_place(&mut self, place: WindowPlace) {
        if std::mem::replace(&mut self.place, place) != place {
            for t in &mut self.tabs {
                t.send(EngineCommand::SetWindowPlace(place));
            }
        }
    }

    /// The pages are to hear of it again.
    pub fn forget_place(&mut self) {
        self.place = WindowPlace::default();
    }

    /// Which pages the live ones here are connected with.
    pub fn families(&self) -> impl Iterator<Item = u64> + '_ {
        self.tabs.iter().filter(|t| t.is_live()).map(|t| t.family)
    }

    /// Those of the other windows, which keep theirs here from being
    /// discarded.
    pub fn set_kin(&mut self, kin: Vec<u64>) {
        self.kin = kin;
    }

    /// The page in tab `at` opened `window`: a foreground tab after it, or a
    /// small window of the given `shape`, which goes to `url`.
    #[allow(clippy::too_many_arguments)]
    fn adopt_window(
        &mut self,
        window: &OpenedWindow,
        shape: Option<PopupShape>,
        url: Option<Url>,
        post: Option<Arc<PostData>>,
        at: usize,
        initiator: Initiator,
        sandbox: Sandbox,
        now: Instant,
    ) {
        let idx = match shape {
            Some(_) => self.tabs.len(),
            None => (at + 1).min(self.tabs.len()),
        };
        if idx <= self.active {
            self.active += 1;
        }
        // `open("javascript:…")` runs in the window's empty document.
        let (url, script) = match url {
            Some(url) if url.scheme() == "javascript" => {
                (None, Some(to_page(url, initiator.clone())))
            }
            url => (url, None),
        };
        let blank = Url::parse("about:blank").expect("static URL");
        let mut tab = Tab::new(window.tab, url.clone().unwrap_or(blank), now);
        tab.session.current_mut().initiator = initiator;
        tab.family = self.tabs[at].family;
        tab.group = self.tabs[at].group.filter(|_| shape.is_none());
        tab.empty = true;
        tab.sandbox = sandbox;
        if let Some(copy) = self.tabs[at].copied_session.take() {
            tab.session_storage = copy;
        }
        tab.nav_target = Some(tab.session.current().url.clone());
        tab.awaiting_first_frame = true;
        self.tabs.insert(idx, tab);
        let viewport = self.viewport;
        if let Some(shape) = shape {
            self.viewport = shape.page(viewport);
        }
        self.start_engine(idx, Some(window));
        self.viewport = viewport;
        if shape.is_none() {
            self.activate(idx, now);
        }
        if url.is_some() {
            self.load_current(idx, LoadKind::Normal, None, post);
        } else {
            let t = &mut self.tabs[idx];
            t.session.current_mut().renew_document();
            t.nav_target = Some(t.session.current().url.clone());
        }
        if let Some(script) = script {
            self.tabs[idx].send(script);
        }
        if let Some(shape) = shape {
            self.send_out(idx, shape);
        }
    }

    /// Tab `idx`, the last one, gets a window of its own.
    fn send_out(&mut self, idx: usize, shape: PopupShape) {
        let tab = self.tabs.remove(idx);
        self.outgoing.push((tab, shape));
    }

    /// Open a tab for a page of tab `at` that will not know it.
    #[allow(clippy::too_many_arguments)]
    fn open_apart(
        &mut self,
        at: usize,
        url: Url,
        mode: OpenMode,
        post: Option<Arc<PostData>>,
        initiator: Initiator,
        sandbox: Sandbox,
        now: Instant,
    ) {
        let copy = self.tabs[at].copied_session.take();
        let (name, shape) = self.tabs[at].next_window.take().unwrap_or_default();
        let (mode, place) = match shape {
            Some(_) => (OpenMode::Background, self.tabs.len()),
            None => (mode, at + 1),
        };
        let group = self.tabs[at].group.filter(|_| shape.is_none());
        let idx = self.open_tab_with(url, mode, Some(place), now, post, initiator, sandbox, copy);
        self.join(idx, group);
        if !self.tabs[idx].is_live() && shape.is_some() {
            let post = self.tabs[idx].deferred_post.take();
            self.load_current(idx, LoadKind::Normal, None, post);
        }
        if !name.is_empty() {
            self.tabs[idx].send(EngineCommand::SetWindowName(name));
        }
        if let Some(shape) = shape {
            self.send_out(idx, shape);
        }
    }

    /// Navigate the active tab to `url` (new session-history entry).
    pub fn navigate(&mut self, url: Url) {
        if !self.tabs.is_empty() {
            self.tabs[self.active].auto_download = false;
            self.tabs[self.active].asked_program = false;
            self.navigate_tab(self.active, url, None, Initiator::Browser);
        }
    }

    /// Whether `tab`'s page may start a download now: when the user asked
    /// for it, or once until the user interacts with the page again (Chrome
    /// asks before more).
    pub fn may_download(&mut self, tab: TabId, epoch: u64, gesture: bool) -> bool {
        self.tabs
            .iter_mut()
            .find(|t| t.id == tab && t.epoch == epoch)
            .is_some_and(|t| gesture || !std::mem::replace(&mut t.auto_download, true))
    }

    fn navigate_tab(
        &mut self,
        idx: usize,
        url: Url,
        post: Option<Arc<PostData>>,
        initiator: Initiator,
    ) {
        let t = &mut self.tabs[idx];
        if url.scheme() == "javascript" {
            // Not a navigation: the engine runs it in the document it
            // shows, if that has the initiator's origin. It must not enter
            // the session history, from where Back would run it elsewhere.
            t.send(to_page(url, initiator));
            return;
        }
        if external::is_external(&url) {
            t.send(to_page(url, initiator));
            return;
        }
        if t.empty {
            return self.navigate_tab_replace(idx, url, post, initiator);
        }
        let pending = Pending::by(&initiator);
        t.remember();
        t.session.current_mut().scroll = t.scroll;
        if pending == Pending::Page {
            t.leave_entry();
        }
        let appended = if post.is_some() {
            t.session.push_post(url);
            true
        } else {
            t.session.push(url)
        };
        t.session.current_mut().initiator = initiator;
        self.load_current(idx, LoadKind::Normal, None, post);
        self.tabs[idx].pending_entry = appended;
        self.tabs[idx].pending = pending;
    }

    /// `location.replace()`: load `url` in place of the current entry.
    fn navigate_tab_replace(
        &mut self,
        idx: usize,
        url: Url,
        post: Option<Arc<PostData>>,
        initiator: Initiator,
    ) {
        if external::is_external(&url) {
            self.tabs[idx].send(to_page(url, initiator));
            return;
        }
        let pending = Pending::by(&initiator);
        self.tabs[idx].remember();
        let session = &mut self.tabs[idx].session;
        session.replace_current(url);
        session.current_mut().initiator = initiator;
        self.load_current(idx, LoadKind::Normal, None, post);
        self.tabs[idx].pending = pending;
    }

    /// Reload every tab satisfying `pred` (they show data that just
    /// changed), keeping scroll offsets. Loads with GET.
    pub fn reload_where(&mut self, pred: impl Fn(&Tab) -> bool) -> bool {
        let mut reloaded = false;
        for idx in 0..self.tabs.len() {
            if !pred(&self.tabs[idx]) {
                continue;
            }
            let t = &mut self.tabs[idx];
            t.remember();
            t.session.current_mut().scroll = t.scroll;
            let restore = t.session.current().restore();
            self.load_current(idx, LoadKind::Reload, restore, None);
            reloaded = true;
        }
        reloaded
    }

    pub fn back(&mut self) {
        let back = self.active().and_then(|t| t.session.back());
        if let Some(delta) = back {
            self.traverse(self.active, delta);
        }
    }

    pub fn forward(&mut self) {
        self.traverse(self.active, 1);
    }

    /// Move tab `idx` by `delta` session-history entries (`history.go`);
    /// `0` reloads, out of range does nothing. Loading an entry with a kept
    /// POST body asks "Resend form data?" first.
    fn traverse(&mut self, idx: usize, delta: i32) {
        let Some(t) = self.tabs.get_mut(idx) else {
            return;
        };
        if delta == 0 {
            self.reload_tab(idx, LoadKind::ScriptReload);
            return;
        }
        match t.session.peek(delta) {
            None => {}
            Some(e) if e.post.is_some() && e.document != t.document => {
                self.ask_resend(idx, Question::Traverse(delta));
            }
            Some(_) => {
                t.remember();
                t.session.current_mut().scroll = t.scroll;
                if let Some(e) = t.session.go(delta) {
                    let restore = e.restore();
                    self.load_current(idx, LoadKind::Traverse, restore, None);
                }
            }
        }
    }

    /// Reload the active tab, keeping the scroll offset (a page produced by a
    /// POST asks "Resend form data?" first).
    pub fn reload(&mut self, kind: LoadKind) {
        if self.active < self.tabs.len() {
            self.reload_tab(self.active, kind);
        }
    }

    /// Reload tab `idx` like [`TabManager::reload`].
    pub fn reload_at(&mut self, idx: usize) {
        if idx < self.tabs.len() {
            self.reload_tab(idx, LoadKind::Reload);
        }
    }

    fn reload_tab(&mut self, idx: usize, kind: LoadKind) {
        let t = &mut self.tabs[idx];
        t.session.current_mut().scroll = t.scroll;
        if t.session.current().post.is_some() && t.is_live() {
            self.ask_resend(idx, Question::Reload(kind));
        } else {
            t.remember();
            let restore = t.session.current().restore();
            self.load_current(idx, kind, restore, None);
        }
    }

    /// Stop the active tab's load (also dismisses its dialog: the engine
    /// answers a pending dialog "cancelled" on `Stop`).
    pub fn stop(&mut self) {
        if let Some(t) = self.tabs.get_mut(self.active) {
            t.send(EngineCommand::Stop);
            t.loading = false;
            t.pending_scroll = None;
            t.dialog = None;
            t.question = None;
        }
    }

    /// (Re)load the current session entry of tab `idx`, spawning its engine
    /// if needed; `post`: as a POST with this body (kept in the entry when
    /// small). `Navigate` also cancels a pending dialog engine-side.
    fn load_current(
        &mut self,
        idx: usize,
        kind: LoadKind,
        restore: Option<Point>,
        post: Option<Arc<PostData>>,
    ) {
        self.ensure_live(idx);
        let t = &mut self.tabs[idx];
        t.pending_entry = false;
        let entry = t.session.current_mut();
        // Within the document, its POST body stays with the entry.
        if kind != LoadKind::Traverse || post.is_some() || entry.document != t.document {
            entry.set_post(post.as_ref());
        }
        if kind == LoadKind::Normal {
            entry.renew_document();
        }
        let url = entry.url.clone();
        // `location.reload()` is the page's own navigation (a `data:` page
        // has no origin to make it with, `about:blank` its creator's).
        if kind == LoadKind::ScriptReload
            && !matches!(entry.url.scheme(), "data" | "blob" | "about")
        {
            entry.initiator = Initiator::of(&entry.url);
        }
        let initiator = entry.initiator.clone();
        if url.scheme() == "about"
            && matches!(url.path(), "history" | "newtab")
            && let Some(sink) = &self.history_sink
        {
            sink(&self.history.borrow(), &url);
        }
        if !entry.title.is_empty() {
            t.title = entry.title.clone();
        }
        t.nav_target = Some(url.clone());
        t.pending = Pending::User;
        t.accepting = false;
        t.loading = true;
        t.pending_scroll = restore;
        t.awaiting_first_frame = true;
        t.hovered_link = None;
        t.dialog = None;
        t.question = None;
        t.popup = None; // the page drops its open list on navigation
        t.bubble = None;
        // (Any other navigation drops it, e.g. the user's.)
        t.nav_state_origin = None;
        if let Some((to, state)) = t.next_nav_state.take()
            && kind == LoadKind::Normal
            && matches!(initiator, Initiator::Origin(_))
            && to == url
            && url.origin() == t.origin
        {
            t.session.current_mut().nav.state = Some(state);
            t.nav_state_origin = Some(t.origin.clone());
        }
        let entry = SessionEntry {
            discarded: std::mem::take(&mut t.discarded) && kind == LoadKind::Traverse,
            ..t.session.message()
        };
        t.send(EngineCommand::SetSessionEntry(entry));
        t.send(EngineCommand::Navigate {
            url,
            kind,
            post,
            initiator,
        });
    }

    fn ensure_live(&mut self, idx: usize) {
        if !self.tabs[idx].is_live() {
            self.start_engine(idx, None);
        }
    }

    /// Give tab `idx` an engine: that of `window`, or a new one.
    fn start_engine(&mut self, idx: usize, window: Option<&OpenedWindow>) {
        // (A window comes to the front.)
        let visible = idx == self.active || window.is_some();
        let (viewport, scale) = (self.viewport, self.scale);
        let t = &mut self.tabs[idx];
        t.epoch = self.next_epoch;
        self.next_epoch += 1;
        t.memory = None;
        let sink = Arc::new(EpochSink {
            epoch: t.epoch,
            deliver: self.deliver.clone(),
        });
        t.engine = Some(match window {
            Some(window) => window.attach(sink),
            None => match t.sleeping.take() {
                Some(window) => self.spawner.wake(&window, t.id, sink),
                None => self.spawner.spawn(t.id, sink),
            },
        });
        t.document = 0;
        t.forget_document();
        t.frame = None;
        t.dialog = None;
        t.question = None;
        t.sent_focus = None;
        t.sent_scroll = None;
        t.listened = false;
        t.a11y = None;
        t.text_input = None;
        t.popup = None;
        t.bubble = None;
        t.sent_viewport = Some((viewport, scale));
        t.send(EngineCommand::Resize { viewport, scale });
        t.send(EngineCommand::SetSessionStorage(t.session_storage.clone()));
        if t.sandbox != Sandbox::NONE {
            t.send(EngineCommand::SetSandbox(t.sandbox));
        }
        t.send(EngineCommand::SetColorScheme(self.color_scheme));
        if self.place != WindowPlace::default() && window.is_none() {
            t.send(EngineCommand::SetWindowPlace(self.place));
        }
        if !visible && !t.watched {
            t.send(EngineCommand::SetVisible(false));
        }
        if t.muted {
            t.send(EngineCommand::Mute(true));
        }
        self.sync_focus(idx);
    }

    /// End tab `idx`'s engine with `end` (`Shutdown` or `Discard`), keeping
    /// its snapshot. A pending dialog is answered "cancelled" first.
    fn shutdown_tab(&mut self, idx: usize, end: EngineCommand) {
        self.flush_visit(idx);
        let t = &mut self.tabs[idx];
        t.session.current_mut().scroll = t.scroll;
        if t.dialog.take().is_some() && t.question.take().is_none() {
            t.send(EngineCommand::DialogReply(Dialog::cancel()));
        }
        if let Some(tx) = t.engine.take() {
            let _ = tx.send(end);
        }
        t.frame = None;
        t.loading = false;
        t.audible = false;
        t.awaiting_first_frame = false;
        t.pending_scroll = None;
        t.sent_viewport = None;
        t.hovered_link = None;
        t.nav_target = None;
        t.forget_document();
        t.text_input = None;
        t.popup = None;
        t.bubble = None;
    }

    /// Shut down every engine (window closing).
    pub fn shutdown_all(&mut self) {
        for idx in 0..self.tabs.len() {
            self.shutdown_tab(idx, EngineCommand::Shutdown);
        }
    }

    fn flush_visit(&mut self, idx: usize) {
        let t = &mut self.tabs[idx];
        if let Some(url) = t.pending_visit.take() {
            self.history.borrow_mut().add_visit(&url, &t.title);
        }
    }

    /// New page-area size (CSS px) and device scale; the active engine gets
    /// `Resize` now, hidden ones when shown.
    pub fn set_viewport(&mut self, viewport: Size, scale: f32) {
        self.viewport = viewport;
        self.scale = scale;
        if let Some(t) = self.tabs.get_mut(self.active)
            && t.is_live()
            && t.sent_viewport != Some((viewport, scale))
        {
            t.sent_viewport = Some((viewport, scale));
            t.send(EngineCommand::Resize { viewport, scale });
            t.scroll = t.clamp(t.scroll, viewport);
        }
        for t in &mut self.tabs {
            if t.watched && t.is_live() && t.sent_viewport != Some((viewport, scale)) {
                t.sent_viewport = Some((viewport, scale));
                t.send(EngineCommand::Resize { viewport, scale });
            }
        }
    }

    /// Scroll the active tab by a delta (CSS px); returns whether it moved.
    pub fn scroll_by(&mut self, dx: f32, dy: f32) -> bool {
        match self.active() {
            Some(t) => self.scroll_to(t.scroll.offset(dx, dy)),
            None => false,
        }
    }

    /// Scroll the active tab to `p` (clamped); returns whether it moved. A
    /// user scroll closes the select list and the validation bubble.
    pub fn scroll_to(&mut self, p: Point) -> bool {
        let viewport = self.viewport;
        if self.active < self.tabs.len() {
            self.end_stand_in(self.active);
        }
        let Some(t) = self.tabs.get_mut(self.active) else {
            return false;
        };
        let p = t.clamp(p, viewport);
        t.pending_scroll = None;
        let moved = p != t.scroll;
        t.scroll = p;
        if moved {
            t.close_popup();
            t.bubble = None;
        }
        moved
    }

    /// The command channel of `tab`'s live engine and whether the tab is
    /// the active one (the file chooser answers its engine directly).
    pub fn engine_of(&self, tab: TabId) -> Option<(Sender<EngineCommand>, bool)> {
        let (i, t) = self.tabs.iter().enumerate().find(|(_, t)| t.id == tab)?;
        Some((t.engine.clone()?, i == self.active))
    }

    /// The engine `tab` has now, and its number.
    pub(crate) fn engine_now(&self, tab: TabId) -> Option<(u64, Sender<EngineCommand>)> {
        let t = self.tabs.iter().find(|t| t.id == tab)?;
        Some((t.epoch, t.engine.clone()?))
    }

    /// The active tab is shown, or hidden with the window's other content.
    pub(crate) fn set_shown(&mut self, shown: bool) {
        self.send_active(EngineCommand::SetVisible(shown));
    }

    /// Send `cmd` to the active tab's engine (OS file drags).
    pub fn send_active(&mut self, cmd: EngineCommand) {
        if let Some(t) = self.tabs.get_mut(self.active) {
            t.send(cmd);
        }
    }

    /// Evaluate `source` in the active tab's main realm (test automation;
    /// answered with `EngineEvent::EvalResult`, printed by the shell).
    pub fn eval(&mut self, source: String) {
        if let Some(t) = self.tabs.get_mut(self.active) {
            t.send(EngineCommand::Eval { source });
        }
    }

    /// Forward page input (pointer events in document coordinates, keys) to
    /// the active engine. A key press, typed text or button press hides the
    /// validation bubble.
    pub fn send_input(&mut self, event: InputEvent) {
        if let Some(t) = self.tabs.get_mut(self.active) {
            if matches!(
                event,
                InputEvent::KeyDown(_) | InputEvent::Text(_) | InputEvent::MouseDown { .. }
            ) {
                t.bubble = None;
                t.auto_download = false;
                t.asked_program = false;
                t.used = true;
                t.last_input = Some(Instant::now());
                t.ask_unresponsive();
            }
            t.send(EngineCommand::Input(event));
        }
    }

    /// Whether `epoch` is `tab`'s current engine.
    pub fn is_live(&self, tab: TabId, epoch: u64) -> bool {
        self.tabs
            .iter()
            .any(|t| t.id == tab && t.epoch == epoch && t.is_live())
    }

    /// The tab with the video that has a window of its own, which goes on.
    pub fn set_pictured(&mut self, tab: Option<TabId>) {
        self.pictured = tab;
    }

    pub fn send_to(&mut self, tab: TabId, command: EngineCommand) {
        if let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab) {
            t.send(command);
        }
    }

    /// The page of `tab`'s engine `epoch` and the address of the icon being
    /// fetched for it.
    pub fn icon_state(&self, tab: TabId, epoch: u64) -> Option<(Url, Option<Url>)> {
        let t = self
            .tabs
            .iter()
            .find(|t| t.id == tab && t.epoch == epoch && t.is_live())?;
        Some((t.committed_url.clone()?, t.icon_wanted.clone()))
    }

    /// `tab` shows `icon` from now on, while the one at `wanted` is on its
    /// way (`None`: that is all). Whether what is shown changes.
    pub fn set_icon(&mut self, tab: TabId, icon: Option<ImageRef>, wanted: Option<Url>) -> bool {
        let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab) else {
            return false;
        };
        let waits = wanted.is_some();
        t.icon_wanted = wanted;
        // (Until it is here the old one stays.)
        if waits && icon.is_none() {
            return false;
        }
        t.icon = Some(icon);
        true
    }

    /// Whether `tab`'s current engine (`epoch`) shows one of the shell's own
    /// `about:` documents (see `Tab::internal`): only those may use the
    /// privileged `about:settings?…`/`about:import?…` bridge.
    pub fn is_internal(&self, tab: TabId, epoch: u64) -> bool {
        self.tabs
            .iter()
            .any(|t| t.id == tab && t.epoch == epoch && t.is_live() && t.internal)
    }

    /// How many tabs stay live, and the hidden-tab timeout (phase 4
    /// settings); applied at the next [`TabManager::tick`].
    pub fn set_discard_policy(&mut self, live: Live, hidden_timeout: Duration) {
        self.live = live;
        self.hidden_timeout = hidden_timeout;
    }

    /// Ask every live engine for an `EngineEvent::Memory` report.
    pub fn request_memory(&mut self) {
        for t in &mut self.tabs {
            t.send(EngineCommand::ReportMemory);
        }
    }

    /// Apply the discard policy; returns when to call again (hidden timeout).
    pub fn tick(&mut self, now: Instant) -> Option<Instant> {
        self.enforce(now);
        let deadline = |t: &Tab| t.closing.and_then(|c| c.until);
        while let Some(idx) = self
            .tabs
            .iter()
            .position(|t| deadline(t).is_some_and(|until| until <= now))
        {
            // Its script does not come to an end.
            self.close_answered(idx, true, now);
        }
        let closing = self.tabs.iter().filter_map(deadline).min();
        // The page behind a last picture has had its time.
        let patience = |t: &Tab| {
            let stand_in = t.stand_in.as_ref()?;
            stand_in.next.as_ref()?;
            Some(stand_in.since? + last_picture::PATIENCE)
        };
        let shows = self.tabs.get(self.active).and_then(patience);
        let shows = shows.filter(|at| *at > now || !self.end_stand_in(self.active));
        let discard = discard::next_deadline(&self.activities(), self.hidden_timeout);
        // With more live tabs than the fewest: does memory still allow it?
        let looks = self.live == Live::Memory && self.live_count() > FEWEST;
        let look = looks.then(|| now + footprint::LOOK);
        (closing.into_iter().chain(discard))
            .chain(look)
            .chain(shows)
            .min()
    }

    fn activities(&self) -> Vec<TabActivity> {
        self.tabs
            .iter()
            .enumerate()
            .map(|(i, t)| TabActivity {
                id: t.id,
                live: t.is_live(),
                visible: i == self.active || self.kin.contains(&t.family),
                last_used: t.last_used,
                hidden_since: if i == self.active || self.kin.contains(&t.family) {
                    None
                } else {
                    t.hidden_since
                },
                needed: t.audible
                    || self.pictured == Some(t.id)
                    || t.entered
                    || capture_use::of(t.id).any()
                    || rtc::in_use(t.id),
                folded_since: t.folded_since,
                family: t.family,
                bytes: 0,
            })
            .collect()
    }

    /// The policy now, and what each tab takes.
    fn rules(&mut self, now: Instant) -> (Rules, Vec<TabActivity>) {
        let mut tabs = self.activities();
        let mut rules = Rules {
            most: FEWEST,
            budget: u64::MAX,
            timeout: self.hidden_timeout,
        };
        match self.live {
            Live::AtMost(most) => rules.most = most,
            Live::Memory => {
                let memory = self.footprint.memory(now);
                let live = |t: &&mut TabActivity| t.live;
                let told: Vec<Option<u64>> = (self.tabs.iter())
                    .filter(|t| t.is_live())
                    .map(|t| t.memory.as_ref().map(TabMemory::total))
                    .collect();
                let real = self.footprint.real(&told);
                for (tab, bytes) in tabs.iter_mut().filter(live).zip(real) {
                    tab.bytes = bytes;
                }
                let hidden = tabs.iter().filter(|t| t.live && !t.visible);
                let mine = hidden.fold((0, 0), |sum, t| (sum.0 + t.bytes, sum.1 + 1));
                let others = self.footprint.share(mine);
                if !memory.is_short() {
                    rules.most = (1 + MOST_HIDDEN).saturating_sub(others.1).max(FEWEST);
                    rules.budget = memory.budget().saturating_sub(others.0);
                }
            }
        }
        (rules, tabs)
    }

    fn enforce(&mut self, now: Instant) {
        if self.live == Live::Memory && self.live_count() > FEWEST && self.footprint.asks(now) {
            self.request_memory();
        }
        let (rules, tabs) = self.rules(now);
        self.discard(&discard::tabs_to_discard(&tabs, now, &rules));
    }

    fn discard(&mut self, tabs: &[TabId]) {
        for id in tabs {
            if let Some(idx) = self.tabs.iter().position(|t| t.id == *id) {
                self.shutdown_tab(idx, EngineCommand::Discard);
                self.tabs[idx].discarded = true;
            }
        }
    }

    /// When the background tab that would go first was used.
    pub fn longest_unused(&self) -> Option<Instant> {
        discard::longest_unused(&self.activities()).map(|(used, _)| used)
    }

    /// Memory is short: that tab goes.
    pub fn discard_longest_unused(&mut self) {
        if let Some((_, tabs)) = discard::longest_unused(&self.activities()) {
            self.discard(&tabs);
        }
    }

    /// Handle one engine event; returns whether the window needs a redraw.
    pub fn handle_event(
        &mut self,
        tab: TabId,
        epoch: u64,
        event: EngineEvent,
        now: Instant,
    ) -> bool {
        let Some(idx) = self.tabs.iter().position(|t| t.id == tab) else {
            return false;
        };
        let visible = idx == self.active;
        let viewport = self.viewport;
        let t = &mut self.tabs[idx];
        if t.epoch != epoch {
            return false; // from a discarded engine
        }
        if !t.is_live() {
            // (Other pages may still know the window of a discarded one.)
            match event {
                EngineEvent::Asleep(window) if t.discarded => {
                    t.sleeping = Some(window);
                    return false;
                }
                EngineEvent::OpenUrl {
                    disposition: Disposition::CurrentTab | Disposition::CurrentTabReplace,
                    ..
                }
                | EngineEvent::FocusWindow
                | EngineEvent::CloseWindow
                    if t.sleeping.is_some() => {}
                _ => return false,
            }
        }
        match event {
            EngineEvent::LoadStarted { url } => {
                t.accepting = same_document(Some(&url), t.nav_target.as_ref());
                if t.accepting {
                    t.loading = true;
                    t.before = None;
                }
                return visible;
            }
            EngineEvent::Stayed => {
                t.stay();
                return true;
            }
            EngineEvent::Guarded(guarded) => {
                t.guarded = guarded;
                return false;
            }
            // (Loads again when it is looked at. One that can be seen shows
            // what happened.)
            EngineEvent::OutOfMemory => {
                let in_window = idx == self.active || self.kin.contains(&t.family);
                if !in_window {
                    self.discard(&[tab]);
                }
                return false;
            }
            EngineEvent::Entered => {
                t.entered = true;
                return false;
            }
            EngineEvent::CookieWindow(CookieWindowEvent::Rejected) => {
                t.cookies_rejected = true;
                if std::env::var_os("LUMEN_AUTOMATION").is_some() {
                    eprintln!("lumen-cookie-window: rejected");
                }
                return false;
            }
            EngineEvent::CopiedSession(storage) => {
                t.copied_session = Some(storage);
                return false;
            }
            EngineEvent::NextWindow { name, shape } => {
                t.next_window = Some((name, shape));
                return false;
            }
            EngineEvent::CloseAnswer(go) => {
                self.close_answered(idx, go, now);
                return true;
            }
            // The document that is there asks before it goes, whatever comes
            // next.
            EngineEvent::Dialog(request) if matches!(request.kind, DialogKind::Leave { .. }) => {
                t.question = None;
                t.dialog = Some(Dialog::new(request, String::new()));
                t.close_popup();
                if let Some(closing) = &mut t.closing {
                    // (The user has to see what the tab waits for.)
                    closing.until = None;
                    self.activate(idx, now);
                    return true;
                }
                return visible;
            }
            _ => {}
        }
        let mut fragment = false;
        if let EngineEvent::NavigationCommitted { url } = &event
            && !t.accepting
            && same_document(Some(url), t.nav_target.as_ref())
        {
            // Same-document navigation: commit (+ ScrollTo, also when
            // back/forward restore the entry's offset) only, no
            // LoadStarted/LoadFinished and no new frame.
            fragment = true;
            t.accepting = true;
            t.before = None;
            t.loading = false;
            t.awaiting_first_frame = false;
            t.pending_scroll = None;
        }
        if !t.accepting
            && matches!(
                event,
                EngineEvent::NavigationCommitted { .. }
                    | EngineEvent::TitleChanged(_)
                    | EngineEvent::FrameReady(_)
                    | EngineEvent::LoadFinished
                    | EngineEvent::LoadFailed { .. }
                    | EngineEvent::ScrollTo(_)
                    | EngineEvent::HistoryUpdate { .. }
                    | EngineEvent::ScrollRestoration(_)
                    | EngineEvent::HistoryTraverse(_)
                    | EngineEvent::NavigationEntry { .. }
                    | EngineEvent::NavigationState { .. }
                    | EngineEvent::KeyUnhandled(_)
                    | EngineEvent::Dialog(_)
                    | EngineEvent::SelectPopup(Some(_))
                    | EngineEvent::ValidationMessage(Some(_))
            )
        {
            // From the document being replaced. A dropped `Dialog` is
            // answered by the engine itself: the `Navigate` already queued
            // behind it cancels the dialog (and drops an open select list).
            return false;
        }
        if t.pending != Pending::None {
            // The old document lives until the new one commits: it scrolls
            // and repaints, but the session entry is the new one's already.
            match &event {
                EngineEvent::TitleChanged(_)
                | EngineEvent::HistoryUpdate { .. }
                | EngineEvent::ScrollRestoration(_)
                | EngineEvent::HistoryTraverse(_) => return false,
                EngineEvent::FrameReady(frame) => {
                    if (visible || t.watched) && t.stand_in.is_none() {
                        t.frame = Some(frame.clone());
                        t.scroll = t.clamp(t.scroll, viewport);
                    }
                    return visible;
                }
                EngineEvent::ScrollTo(p) => {
                    t.scroll = t.clamp(*p, viewport);
                    return visible;
                }
                _ => {}
            }
        }
        match event {
            EngineEvent::LoadStarted { .. }
            | EngineEvent::Stayed
            | EngineEvent::Guarded(_)
            | EngineEvent::OutOfMemory
            | EngineEvent::Entered
            | EngineEvent::CookieWindow(_)
            | EngineEvent::CopiedSession(_)
            | EngineEvent::NextWindow { .. }
            | EngineEvent::CloseAnswer(_) => unreachable!("handled above"),
            // (The window's business; and of a live tab nothing sleeps.)
            EngineEvent::PlaceWindow(_) | EngineEvent::Asleep(_) => false,
            EngineEvent::NavigationCommitted { url } => {
                self.flush_visit(idx);
                let t = &mut self.tabs[idx];
                t.committed = true;
                t.empty &= url.as_str() == "about:blank";
                if !fragment {
                    t.cookies_rejected = false;
                    t.used = false;
                }
                t.committed_url = Some(url.clone());
                t.pending = Pending::None;
                t.pending_entry = false;
                let entry = t.session.current_mut();
                if fragment {
                    entry.url = url.clone();
                    entry.title = t.title.clone();
                    entry.document = t.document;
                    entry.nav.origin = Some(t.origin.clone());
                } else {
                    if t.nav_state_origin.take().is_some_and(|o| o != url.origin()) {
                        entry.nav.state = None; // redirected away
                    }
                    t.document = entry.document;
                    // (`DocumentOrigin` follows when it is another.)
                    entry.nav.origin = Some(url.origin());
                    if entry.url != url {
                        // Redirected: a POST that ends elsewhere was turned
                        // into a GET (303) or must not be re-posted unasked.
                        entry.url = url.clone();
                        entry.post = None;
                    }
                    // A new document has no title until it sends one (its
                    // `TitleChanged` comes before its first frame); a
                    // reload or history entry must not keep an old one.
                    entry.title.clear();
                    t.title.clear();
                    t.origin = url.origin();
                    t.internal = is_internal_page(&url);
                    t.insecure = false;
                    t.memory = None; // measured the previous document
                    t.audible = false; // the previous document's sound stopped
                    t.sent_scroll = None; // a new document starts unscrolled
                    t.text_input = None; // … without a focused control
                    t.popup = None;
                    t.bubble = None;
                    t.pdf_viewer = false; // until the engine says otherwise
                    t.icon = None;
                    t.icon_wanted = None;
                    t.guarded = false;
                    t.entered = false;
                }
                t.pending_visit = Some(url);
                true
            }
            EngineEvent::InsecureContent => !std::mem::replace(&mut t.insecure, true),
            EngineEvent::DocumentOrigin(origin) => {
                t.session.current_mut().nav.origin = Some(origin.clone());
                t.origin = origin;
                false
            }
            EngineEvent::Unresponsive(true) => {
                // Asked when the user does something with it.
                t.slow = Some(true);
                let waits = t.last_input.is_some_and(|at| now - at < SLOW_INPUT);
                visible && waits && t.ask_unresponsive()
            }
            EngineEvent::Unresponsive(false) => {
                t.slow = None;
                let asked = matches!(t.question, Some(Question::Unresponsive));
                if asked {
                    t.dialog = None;
                    t.question = None;
                }
                asked
            }
            // (The window's.)
            EngineEvent::AllowCertificate { .. } | EngineEvent::BackToSafety => false,
            EngineEvent::PdfViewer => {
                t.pdf_viewer = true;
                false
            }
            // (The window's own: `App::icon_event`.)
            EngineEvent::SiteIcon(_) => false,
            EngineEvent::TitleChanged(title) => {
                t.title = title.clone();
                t.session.current_mut().title = title;
                self.flush_visit(idx);
                true
            }
            EngineEvent::FrameReady(frame) => {
                if !visible && !t.watched {
                    return false;
                }
                if t.frame
                    .as_ref()
                    .is_some_and(|f| f.generation > frame.generation)
                {
                    return false;
                }
                if let Some(stand_in) = &mut t.stand_in {
                    let target = t.pending_scroll.unwrap_or(Point::ZERO);
                    let since = *stand_in.since.get_or_insert(now);
                    // (A page that was there all the time is as it was.)
                    let waits = t.awaiting_first_frame
                        && t.loading
                        && !is_there(&frame, target, viewport)
                        && now.saturating_duration_since(since) < last_picture::PATIENCE;
                    if waits {
                        // (What comes into view there loads meanwhile.)
                        let most = frame.document_size.height - viewport.height;
                        let at = Point::new(target.x, target.y.min(most).max(0.0));
                        stand_in.next = Some(frame);
                        if t.sent_scroll.replace(at) != Some(at) {
                            t.send(EngineCommand::ScrollPosition(at));
                        }
                        return false;
                    }
                    t.stand_in = None;
                }
                t.take_frame(frame, viewport);
                visible
            }
            EngineEvent::LoadFinished => {
                self.freed = Some(Instant::now() + FREED_AFTER_LOAD);
                self.end_stand_in(idx);
                let t = &mut self.tabs[idx];
                let id = t.id;
                t.loading = false;
                t.pending_scroll = None;
                if t.find.is_open() && !t.find.query().is_empty() {
                    // The new document: refresh highlights and counts.
                    let query = t.find.query().to_owned();
                    t.send(EngineCommand::Find {
                        query,
                        forward: true,
                        next: false,
                    });
                }
                self.flush_visit(idx);
                log_load("finished", id);
                true
            }
            EngineEvent::LoadFailed {
                error: Error::Cancelled,
                ..
            } => {
                // Stopped by the user: no error page, keep the last frame,
                // which is still the previous entry's.
                let id = t.id;
                t.before = None;
                t.loading = false;
                t.pending_scroll = None;
                t.pending = Pending::None;
                if std::mem::take(&mut t.pending_entry) {
                    t.session.pop();
                }
                self.flush_visit(idx);
                log_load("failed", id);
                true
            }
            EngineEvent::LoadFailed { url, error } => {
                // An error page: shown for `url`, but nobody's document.
                t.forget_document();
                t.memory = None;
                t.audible = false;
                t.text_input = None;
                t.popup = None;
                t.bubble = None;
                t.pdf_viewer = false;
                t.committed_url = Some(url);
                t.failed = !matches!(error, Error::Certificate(_));
                t.pending_entry = false;
                t.document = 0;
                t.loading = false;
                t.pending_scroll = None;
                t.pending_visit = None; // don't pollute autocomplete with typos
                log_load("failed", t.id);
                true
            }
            EngineEvent::LinkHovered(url) => {
                t.hovered_link = url;
                visible
            }
            EngineEvent::CursorChanged(cursor) => {
                t.cursor = cursor;
                visible
            }
            EngineEvent::OpenUrl {
                url,
                disposition,
                post,
                initiator,
            } => {
                // (Pages run their own `javascript:` URLs themselves.)
                if url.scheme() == "javascript" || refused(tab, &initiator, &url) {
                    return false;
                }
                let mode = match disposition {
                    Disposition::CurrentTab => {
                        self.navigate_tab(idx, url, post, initiator);
                        return true;
                    }
                    Disposition::CurrentTabReplace => {
                        self.navigate_tab_replace(idx, url, post, initiator);
                        return true;
                    }
                    // (No tab for what is not shown in one.)
                    _ if external::is_external(&url) => {
                        t.copied_session = None;
                        return self.ask_launch(idx, &url, &initiator);
                    }
                    Disposition::NewBackgroundTab => OpenMode::Background,
                    Disposition::NewForegroundTab => OpenMode::Foreground,
                };
                let sandbox = t.sandbox;
                self.open_apart(idx, url, mode, post, initiator, sandbox, now);
                true
            }
            EngineEvent::External { url, initiator } => self.ask_launch(idx, &url, &initiator),
            EngineEvent::OpenSandboxed {
                url,
                disposition,
                post,
                initiator,
                sandbox,
            } => {
                if url.scheme() == "javascript" || refused(tab, &initiator, &url) {
                    return false;
                }
                if external::is_external(&url) {
                    t.copied_session = None;
                    return self.ask_launch(idx, &url, &initiator);
                }
                let mode = match disposition {
                    Disposition::NewBackgroundTab => OpenMode::Background,
                    _ => OpenMode::Foreground,
                };
                let sandbox = sandbox | t.sandbox;
                self.open_apart(idx, url, mode, post, initiator, sandbox, now);
                true
            }
            EngineEvent::OpenPopup {
                window,
                shape,
                url,
                post,
                initiator,
                sandbox,
            } => {
                // (Without a tab the window closes again.)
                if url.as_ref().is_some_and(|u| refused(tab, &initiator, u)) {
                    t.copied_session = None;
                    return false;
                }
                self.adopt_window(&window, shape, url, post, idx, initiator, sandbox, now);
                true
            }
            EngineEvent::CloseWindow => {
                // (Its page is hidden first, as in Chrome.)
                if t.sent_focus.take() == Some(true) {
                    t.send(EngineCommand::SetFocus(false));
                }
                t.send(EngineCommand::SetVisible(false));
                self.remove_tab(idx, now, true);
                true
            }
            EngineEvent::FocusWindow => {
                self.activate(idx, now);
                true
            }
            EngineEvent::WindowsCut => {
                t.family = TabId::fresh().0;
                false
            }
            EngineEvent::ScrollTo(p) => {
                t.awaiting_first_frame = false;
                if t.loading {
                    t.pending_scroll = Some(p);
                }
                // (It may lie below the end of the frame here: what was added
                // to the page and scrolled to comes with the next one.)
                t.scroll = Point::new(p.x.max(0.0), p.y.max(0.0));
                visible
            }
            EngineEvent::EvalResult(_) => false,
            EngineEvent::Exited => {
                // Unrequested exit: the next activation respawns it.
                t.engine = None;
                t.forget_document();
                t.loading = false;
                t.frame = None;
                t.dialog = None;
                t.question = None;
                t.text_input = None;
                t.popup = None;
                t.bubble = None;
                visible
            }
            EngineEvent::Pong => false,
            EngineEvent::PageLost => {
                // Like one discarded; the one in sight is loaded at once.
                self.shutdown_tab(idx, EngineCommand::Shutdown);
                self.tabs[idx].discarded = true;
                if visible {
                    self.show(idx, now);
                }
                visible
            }
            EngineEvent::HistoryUpdate {
                url,
                replace,
                state,
            } => {
                // pushState/replaceState/fragment: same document, new URL,
                // no load. None carries a body: replaceState on a POST
                // result is how pages avoid the resubmission prompt on
                // reload.
                t.committed_url = Some(url.clone());
                t.session.current_mut().scroll = t.scroll;
                if replace {
                    let entry = t.session.current_mut();
                    entry.url = url;
                    entry.post = None;
                    entry.state = state;
                } else {
                    t.leave_entry();
                    t.session.push_state(url.clone(), &t.title, state);
                    self.flush_visit(idx);
                    self.tabs[idx].pending_visit = Some(url);
                }
                visible
            }
            EngineEvent::ScrollRestoration(manual) => {
                t.session.current_mut().manual_scroll = manual;
                false
            }
            EngineEvent::NavigationEntry {
                index,
                key,
                id,
                state,
            } => {
                t.session.set_nav(index, key, id, state);
                false
            }
            EngineEvent::NavigationState { url, state } => {
                t.next_nav_state = Some((url, state));
                false
            }
            EngineEvent::HistoryTraverse(delta) => {
                self.traverse(idx, delta);
                let t = &mut self.tabs[idx];
                if t.pending == Pending::User {
                    t.pending = Pending::Page;
                }
                true
            }
            EngineEvent::KeyUnhandled(key) => {
                visible && t.dialog.is_none() && self.key_default(&key)
            }
            EngineEvent::Console(message) => {
                eprintln!("{}", console_line(tab, &message));
                false
            }
            // (The app's: `app_tools`.)
            EngineEvent::Inspect(_) | EngineEvent::Tools(_) => false,
            EngineEvent::Dialog(request) => {
                // "example.com says"; file:/data:/about: pages: "This page says".
                let origin = match &t.origin {
                    Origin::Tuple(_, host, _) => host.to_string(),
                    Origin::Opaque(_) => "This page".to_owned(),
                };
                // A page dialog takes over from a pending "Resend form data?"
                // (the user can reload again).
                t.question = None;
                t.dialog = Some(Dialog::new(request, origin));
                t.close_popup();
                visible
            }
            EngineEvent::TextInput(state) => {
                t.text_input = state;
                visible
            }
            EngineEvent::SelectPopup(Some(popup)) => {
                if visible && t.dialog.is_none() {
                    t.popup = Some(Popup::new(popup));
                } else {
                    // Hidden tabs and tab-modal dialogs: dismissed at once.
                    t.send(EngineCommand::SelectPopupReply {
                        index: None,
                        click: false,
                    });
                }
                visible
            }
            EngineEvent::SelectPopup(None) => t.close_popup() && visible,
            // The window's autofill glue (`app_autofill`) consumes these.
            // (The others are between frames.)
            EngineEvent::Autofill(_)
            | EngineEvent::DragOperation(_)
            | EngineEvent::FrameFocused
            | EngineEvent::WheelPassed { .. } => false,
            // … and the picker glue (`app_picker`) these.
            EngineEvent::Picker(_) => false,
            EngineEvent::ValidationMessage(Some(message)) => {
                if visible {
                    t.bubble = Some(Bubble::new(message, now));
                }
                visible
            }
            EngineEvent::ValidationMessage(None) => t.bubble.take().is_some() && visible,
            EngineEvent::SetClipboard(text) => {
                // Copy/cut need user input, which only the active tab gets.
                if visible {
                    self.clipboard.copy(&text);
                }
                false
            }
            // Opened (or ignored) by the app, which owns the menu.
            EngineEvent::ContextMenu(_) => false,
            // Printing belongs to the app (one job per window).
            EngineEvent::PrintRequest | EngineEvent::PrintJob(_) => false,
            // Saved by the app; here the tab forgets the navigation that
            // became the download (the current document stays).
            EngineEvent::Download(req) => {
                if req.body.is_none() {
                    return false; // an `<a download>` link: no navigation
                }
                if std::mem::take(&mut t.pending_entry) && t.session.pop() {
                    // The back/forward entry it had added goes; the omnibox
                    // shows the current document's URL again.
                    return visible;
                }
                if !t.committed && !t.session.can_go_back() && !t.session.can_go_forward() {
                    // Opened only for the download: closes itself.
                    self.remove_tab(idx, now, false);
                    return true;
                }
                false
            }
            EngineEvent::FindReply { matches, active } => t.find.reply(matches, active) && visible,
            // Opened (or refused) by the app, which owns the window.
            EngineEvent::FileChooser(_) => false,
            // Prompts and notifications belong to the app.
            EngineEvent::PermissionPrompt(_)
            | EngineEvent::DisplayCapture(_)
            | EngineEvent::Notification(_) => false,
            EngineEvent::RequestPaste => {
                // Read on a helper thread (PowerShell takes a few hundred
                // ms) and answer the requesting engine directly; if the tab
                // was closed or discarded meanwhile, its channel is gone and
                // the text is dropped.
                if visible && let Some(tx) = t.engine.clone() {
                    let clipboard = self.clipboard.clone();
                    std::thread::spawn(move || {
                        let text = clipboard.paste().unwrap_or_default();
                        let _ = tx.send(EngineCommand::Paste(text));
                    });
                }
                false
            }
            EngineEvent::AudioPlaying(on) => {
                let changed = t.audible != on;
                t.audible = on;
                changed
            }
            // (The window answers.)
            EngineEvent::PointerLock(_)
            | EngineEvent::Fullscreen(_)
            | EngineEvent::PictureInPicture(_) => false,
            // Phase 4 (PLAN.md §10.4): kept for `about:settings` "About".
            EngineEvent::Accessibility(tree) => {
                let t = &mut self.tabs[idx];
                if t.listened {
                    t.a11y = Some(tree);
                }
                idx == self.active
            }
            EngineEvent::Memory(memory) => {
                self.tabs[idx].memory = Some(memory);
                false
            }
        }
    }
}

/// One stderr marker per finished/failed load when `LUMEN_LOG_LOAD` is set.
/// The site harness (`examples/sites.ps1`) waits for it before its settle
/// delay, so captures happen after the document's load event instead of at a
/// fixed time from window creation (slow pages never settle otherwise).
fn log_load(outcome: &str, tab: TabId) {
    if std::env::var_os("LUMEN_LOG_LOAD").is_some() {
        eprintln!("lumen-load: tab {} {outcome}", tab.0);
    }
}

/// Whether the page of `tab` asked for a URL it may not open (local files,
/// the browser's own pages); reported like a console message of the page.
fn refused(tab: TabId, initiator: &Initiator, url: &Url) -> bool {
    let Err(error) = check_local(initiator, url, Destination::Document) else {
        return false;
    };
    let message = ConsoleMessage {
        level: ConsoleLevel::Error,
        text: error.to_string(),
        source: None,
    };
    eprintln!("{}", console_line(tab, &message));
    true
}

/// One stderr line for a console message: `[tab N] level: text (url:line)`.
pub fn console_line(tab: TabId, m: &ConsoleMessage) -> String {
    let level = match m.level {
        ConsoleLevel::Debug => "debug",
        ConsoleLevel::Log => "log",
        ConsoleLevel::Info => "info",
        ConsoleLevel::Warn => "warn",
        ConsoleLevel::Error => "error",
    };
    match &m.source {
        Some((url, line)) => format!("[tab {}] {level}: {} ({url}:{line})", tab.0, m.text),
        None => format!("[tab {}] {level}: {}", tab.0, m.text),
    }
}

impl Pending {
    fn by(initiator: &Initiator) -> Pending {
        match initiator {
            Initiator::Browser => Pending::User,
            Initiator::LocalFile | Initiator::Origin(_) => Pending::Page,
        }
    }
}

/// A navigation the page deals with itself (a `javascript:` URL, the address
/// of another program): nothing of it gets into the tab's history.
fn to_page(url: Url, initiator: Initiator) -> EngineCommand {
    EngineCommand::Navigate {
        url,
        kind: LoadKind::Normal,
        post: None,
        initiator,
    }
}

fn same_document(a: Option<&Url>, b: Option<&Url>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.as_str().split('#').next() == b.as_str().split('#').next(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc::{self, Receiver};

    use lumen_common::display::DisplayList;
    use lumen_common::msg::{DialogKind, DialogRequest, Key, Modifiers, MouseButton, NamedKey};

    use crate::dialog::DialogInput;
    use lumen_common::style::Color;

    type Log = Arc<Mutex<Vec<(TabId, EngineCommand)>>>;

    /// Engine thread that answers `Navigate` with a canned successful load.
    #[derive(Default)]
    struct FakeSpawner {
        log: Log,
        spawns: AtomicUsize,
    }

    fn frame(generation: u64) -> Frame {
        Frame {
            display_list: Arc::new(DisplayList::new(Size::new(800.0, 3000.0), Color::WHITE)),
            document_size: Size::new(800.0, 3000.0),
            generation,
        }
    }

    impl TabSpawner for FakeSpawner {
        fn spawn(&self, tab: TabId, sink: Arc<dyn EventSink>) -> Sender<EngineCommand> {
            self.spawns.fetch_add(1, Ordering::SeqCst);
            let (tx, rx) = mpsc::channel::<EngineCommand>();
            let log = self.log.clone();
            std::thread::spawn(move || {
                let mut generation = 0;
                let mut visible = true;
                let mut loaded = false;
                for cmd in rx {
                    log.lock().unwrap().push((tab, cmd.clone()));
                    match cmd {
                        // Runs in the document, not a navigation.
                        EngineCommand::Navigate { url, .. } if url.scheme() == "javascript" => {}
                        // The page asks the user (the test plays it).
                        EngineCommand::Navigate { url, .. }
                            if url.host_str() == Some("asks.test") => {}
                        // A server that never answers.
                        EngineCommand::Navigate { url, .. }
                            if url.host_str() == Some("slow.test") =>
                        {
                            sink.send(tab, EngineEvent::LoadStarted { url });
                        }
                        EngineCommand::Navigate { url, .. } => {
                            sink.send(tab, EngineEvent::LoadStarted { url: url.clone() });
                            sink.send(tab, EngineEvent::NavigationCommitted { url: url.clone() });
                            let title = format!("Title {}", url.host_str().unwrap_or("?"));
                            sink.send(tab, EngineEvent::TitleChanged(title));
                            loaded = true;
                            if visible {
                                generation += 1;
                                sink.send(tab, EngineEvent::FrameReady(frame(generation)));
                            }
                            sink.send(tab, EngineEvent::LoadFinished);
                        }
                        EngineCommand::SetVisible(v) => {
                            visible = v;
                            if v && loaded {
                                generation += 1;
                                sink.send(tab, EngineEvent::FrameReady(frame(generation)));
                            }
                        }
                        EngineCommand::Input(InputEvent::MouseUp { modifiers, .. }) => {
                            let disposition = match (modifiers.ctrl, modifiers.shift) {
                                (true, true) => Disposition::NewForegroundTab,
                                (true, false) => Disposition::NewBackgroundTab,
                                _ => Disposition::CurrentTab,
                            };
                            let url = Url::parse("https://link.test/").unwrap();
                            sink.send(
                                tab,
                                EngineEvent::OpenUrl {
                                    url,
                                    disposition,
                                    post: None,
                                    initiator: lumen_common::net::Initiator::Browser,
                                },
                            );
                        }
                        // A tiny "script": `!` opens a prompt, other keys
                        // are not consumed.
                        EngineCommand::Input(InputEvent::KeyDown(k)) => {
                            if k.key == Key::Character('!') {
                                let request = DialogRequest {
                                    kind: DialogKind::Prompt,
                                    message: "name?".into(),
                                    default_text: "anon".into(),
                                };
                                sink.send(tab, EngineEvent::Dialog(request));
                            } else {
                                sink.send(tab, EngineEvent::KeyUnhandled(k));
                            }
                        }
                        EngineCommand::DialogReply(r) => {
                            let title = format!("reply {} {:?}", r.accepted, r.text);
                            sink.send(tab, EngineEvent::TitleChanged(title));
                        }
                        EngineCommand::Shutdown | EngineCommand::Discard => {
                            sink.send(tab, EngineEvent::Exited);
                            break;
                        }
                        _ => {}
                    }
                }
            });
            tx
        }
    }

    type Events = Receiver<(TabId, u64, EngineEvent)>;

    struct Harness {
        mgr: TabManager,
        rx: Events,
        spawner: Arc<FakeSpawner>,
        clipboard: Arc<FakeClipboard>,
        now: Instant,
    }

    /// Records copies; pastes `content`.
    #[derive(Default)]
    struct FakeClipboard {
        copied: Mutex<Vec<String>>,
        content: Mutex<Option<String>>,
    }

    impl Clipboard for FakeClipboard {
        fn copy(&self, text: &str) {
            self.copied.lock().unwrap().push(text.to_owned());
        }

        fn paste(&self) -> Option<String> {
            self.content.lock().unwrap().clone()
        }
    }

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    fn harness() -> Harness {
        let spawner = Arc::new(FakeSpawner::default());
        let clipboard = Arc::new(FakeClipboard::default());
        let (tx, rx) = mpsc::channel();
        let deliver: Deliver = Arc::new(move |tab, epoch, ev| {
            let _ = tx.send((tab, epoch, ev));
        });
        let mut mgr = TabManager::new(
            spawner.clone(),
            deliver,
            Rc::new(RefCell::new(GlobalHistory::in_memory())),
            clipboard.clone(),
            Size::new(800.0, 600.0),
            1.0,
        );
        mgr.set_discard_policy(Live::AtMost(3), Duration::from_secs(600));
        Harness {
            mgr,
            rx,
            clipboard,
            spawner,
            now: Instant::now(),
        }
    }

    impl Harness {
        /// Handle engine events until `done` holds (5 s timeout).
        fn pump_until(&mut self, mut done: impl FnMut(&TabManager) -> bool) {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !done(&self.mgr) {
                let left = deadline.saturating_duration_since(Instant::now());
                let (tab, epoch, ev) = self
                    .rx
                    .recv_timeout(left)
                    .expect("timed out waiting for engine events");
                self.mgr.handle_event(tab, epoch, ev, self.now);
            }
        }

        /// Wait until the active tab finished loading and shows a frame.
        fn loaded(&mut self) {
            self.pump_until(|m| {
                m.active()
                    .is_some_and(|t| !t.is_loading() && t.frame().is_some())
            });
        }

        fn open(&mut self, url: &str, mode: OpenMode) -> usize {
            self.now += Duration::from_secs(1);
            self.mgr.open_tab(u(url), mode, None, self.now)
        }

        fn activate(&mut self, idx: usize) {
            self.now += Duration::from_secs(1);
            self.mgr.activate(idx, self.now);
        }

        fn commands(&self, tab: TabId) -> Vec<EngineCommand> {
            self.spawner
                .log
                .lock()
                .unwrap()
                .iter()
                .filter(|(t, _)| *t == tab)
                .map(|(_, c)| c.clone())
                .collect()
        }

        /// Whether the engine of `tab` received `cmd` (waits up to 5 s for
        /// the engine thread to log it).
        fn saw(&self, tab: TabId, cmd: &EngineCommand) -> bool {
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                if self.commands(tab).contains(cmd) {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            false
        }

        /// The page in tab `at` opens a window, with a fake engine.
        fn window(&mut self, at: usize, url: Option<&str>, initiator: Initiator) {
            let tab = TabId::fresh();
            let (tx, rx) = mpsc::channel();
            let (window, sink) = OpenedWindow::new(tab, tx);
            if url.is_none_or(|url| url.starts_with("javascript:")) {
                let url = u("about:blank");
                sink.send(tab, EngineEvent::NavigationCommitted { url });
                sink.send(tab, EngineEvent::FrameReady(frame(0)));
            }
            let engine = self.spawner.spawn(tab, sink);
            std::thread::spawn(move || rx.into_iter().all(|cmd| engine.send(cmd).is_ok()));
            let event = EngineEvent::OpenPopup {
                window,
                shape: None,
                url: url.map(u),
                post: None,
                initiator,
                sandbox: Sandbox::NONE,
            };
            page_event(self, at, event);
        }

        fn hosts(&self) -> Vec<String> {
            self.mgr
                .tabs()
                .iter()
                .map(|t| t.url().host_str().unwrap_or("").to_owned())
                .collect()
        }
    }

    fn click(ctrl: bool, shift: bool) -> InputEvent {
        InputEvent::MouseUp {
            pos: Point::new(10.0, 10.0),
            button: MouseButton::Left,
            modifiers: Modifiers {
                ctrl,
                shift,
                ..Modifiers::default()
            },
        }
    }

    /// Windows pages open run already: they get a tab in front, and close or
    /// come to the front as their pages say.
    #[test]
    fn opened_windows_get_tabs() {
        let mut h = harness();
        h.open("https://app.test/", OpenMode::Foreground);
        h.loaded();
        h.window(
            0,
            Some("https://auth.test/login"),
            site("https://app.test/"),
        );
        h.loaded();
        assert_eq!(h.hosts(), ["app.test", "auth.test"]);
        assert_eq!(h.mgr.active_index(), 1, "the window opens in front");
        assert!(
            !h.mgr.tabs()[1].can_go_back(),
            "no entry for its empty page"
        );
        page_event(&mut h, 0, EngineEvent::FocusWindow);
        assert_eq!(h.mgr.active_index(), 0);
        page_event(&mut h, 1, EngineEvent::CloseWindow);
        assert_eq!(h.hosts(), ["app.test"]);
        // One that stays empty takes the entry of its first page.
        h.window(0, None, site("https://app.test/"));
        assert_eq!(h.mgr.tabs()[1].url().as_str(), "about:blank");
        let goes = page_opens(
            "https://b.test/",
            Disposition::CurrentTab,
            "https://app.test/",
        );
        page_event(&mut h, 1, goes);
        h.loaded();
        assert_eq!(h.mgr.tabs()[1].session.entries().len(), 1);
        assert_eq!(h.hosts(), ["app.test", "b.test"]);
    }

    /// The browser's Back passes by entries whose page went on by itself.
    #[test]
    fn back_skips_pages_nobody_used() {
        let mut h = harness();
        h.open("https://a.test/", OpenMode::Foreground);
        h.loaded();
        h.mgr.send_input(key_down(Key::Character('x')));
        for (from, to) in [
            ("https://a.test/", "https://b.test/"),
            ("https://b.test/", "https://c.test/"),
        ] {
            page_event(&mut h, 0, page_opens(to, Disposition::CurrentTab, from));
            h.loaded();
        }
        h.mgr.back();
        h.loaded();
        assert_eq!(h.hosts(), ["a.test"]);
        assert!(!h.mgr.tabs()[0].can_go_back());
    }

    fn site(url: &str) -> Initiator {
        Initiator::of(&u(url))
    }

    /// An event of the page in tab `idx`.
    fn page_event(h: &mut Harness, idx: usize, event: EngineEvent) -> bool {
        let (tab, epoch) = (h.mgr.tabs()[idx].id(), h.mgr.tabs()[idx].epoch);
        h.mgr.handle_event(tab, epoch, event, h.now)
    }

    /// What the page in tab `idx` sends when it opens `url` itself.
    fn page_opens(url: &str, disposition: Disposition, from: &str) -> EngineEvent {
        EngineEvent::OpenUrl {
            url: u(url),
            disposition,
            post: None,
            initiator: site(from),
        }
    }

    /// Until a navigation commits, the tab is still the page that started
    /// it: for the address it shows, messages, dialogs and the windows it
    /// opens. Only the user sees where they are going right away.
    #[test]
    fn a_page_navigating_away_keeps_its_own_identity() {
        let mut h = harness();
        h.open("https://slow.test/", OpenMode::Foreground);
        page_event(
            &mut h,
            0,
            EngineEvent::LoadStarted {
                url: u("https://slow.test/"),
            },
        );
        page_event(
            &mut h,
            0,
            EngineEvent::NavigationCommitted {
                url: u("https://slow.test/"),
            },
        );
        page_event(&mut h, 0, EngineEvent::LoadFinished);
        while h.rx.try_recv().is_ok() {}
        page_event(
            &mut h,
            0,
            page_opens(
                "https://evil.test/",
                Disposition::CurrentTab,
                "https://slow.test/",
            ),
        );
        assert_eq!(h.mgr.tabs()[0].url().as_str(), "https://slow.test/");
        h.loaded();
        h.pump_until(|m| m.tabs()[0].url().as_str() == "https://evil.test/");
        h.window(0, Some("https://friend.test/"), site("https://evil.test/"));
        h.loaded();

        let origin = |h: &Harness, idx: usize| h.mgr.tabs()[idx].origin.ascii_serialization();
        let slow = |m: &TabManager| m.tabs()[0].nav_target == Some(u("https://slow.test/"));
        let still_evil = |h: &mut Harness| {
            h.pump_until(|m| slow(m) && m.tabs()[0].accepting);
            assert_eq!(h.mgr.tabs()[0].url().as_str(), "https://evil.test/");
            assert_eq!(origin(h, 0), "https://evil.test");
            page_event(
                h,
                0,
                EngineEvent::Dialog(DialogRequest {
                    kind: DialogKind::Alert,
                    message: "Your password?".into(),
                    default_text: String::new(),
                }),
            );
            let dialog = h.mgr.tabs[0].dialog.take().unwrap();
            assert_eq!(dialog.title(), "evil.test says");
        };
        // `location = …`
        page_event(
            &mut h,
            0,
            page_opens(
                "https://slow.test/",
                Disposition::CurrentTab,
                "https://evil.test/",
            ),
        );
        still_evil(&mut h);
        // Stopped: the entry of the page never reached is gone too.
        page_event(
            &mut h,
            0,
            EngineEvent::LoadFailed {
                url: u("https://slow.test/"),
                error: Error::Cancelled,
            },
        );
        assert_eq!(h.mgr.tabs()[0].url().as_str(), "https://evil.test/");
        assert_eq!(
            h.mgr.tabs()[0].session.current().url,
            u("https://evil.test/")
        );
        // `history.back()` into the other site's entry.
        page_event(&mut h, 0, EngineEvent::HistoryTraverse(-1));
        still_evil(&mut h);
        page_event(
            &mut h,
            0,
            EngineEvent::NavigationCommitted {
                url: u("https://slow.test/"),
            },
        );
        assert_eq!(h.mgr.tabs()[0].url().as_str(), "https://slow.test/");
        assert_eq!(origin(&h, 0), "https://slow.test");
        page_event(&mut h, 0, EngineEvent::LoadFinished);

        // The user's own navigation shows at once, but changes nothing
        // about who the page is. An error page is nobody.
        h.mgr.close_tab(1, h.now);
        h.window(0, Some("https://friend.test/"), site("https://slow.test/"));
        h.loaded();
        h.mgr.navigate(u("https://slow.test/login"));
        assert_eq!(h.mgr.tabs()[1].url().as_str(), "https://slow.test/login");
        assert_eq!(origin(&h, 1), "https://friend.test");
        h.pump_until(|m| m.tabs()[1].accepting);
        page_event(
            &mut h,
            1,
            EngineEvent::LoadFailed {
                url: u("https://slow.test/login"),
                error: Error::Timeout,
            },
        );
        assert_eq!(h.mgr.tabs()[1].url().as_str(), "https://slow.test/login");
        assert_eq!(origin(&h, 1), "null");
    }

    /// A `javascript:` URL is handed to the engine showing the document,
    /// with who asked (the engine compares origins), and never becomes a
    /// session entry: Back would run it in whatever document is there then.
    #[test]
    fn javascript_urls_never_enter_the_session_history() {
        let mut h = harness();
        h.open("https://app.test/", OpenMode::Foreground);
        h.loaded();
        let script = u("javascript:alert(1)");
        h.window(0, Some("javascript:alert(1)"), site("https://app.test/"));
        h.loaded();
        let popup = h.mgr.tabs()[1].id();
        assert_eq!(h.mgr.tabs()[1].url().as_str(), "about:blank");
        let from_app = to_page(script.clone(), site("https://app.test/"));
        assert!(
            h.saw(popup, &from_app),
            "runs in the popup's blank document"
        );
        for url in ["https://first.test/", "https://bank.test/"] {
            h.mgr.send_input(key_down(Key::Character('x')));
            page_event(
                &mut h,
                1,
                page_opens(url, Disposition::CurrentTab, "https://app.test/"),
            );
            h.pump_until(|m| m.tabs()[1].url().as_str() == url);
            h.loaded();
        }
        h.pump_until(|m| m.tabs()[1].url().as_str() == "https://bank.test/");
        h.loaded();
        // From a page to its own tab it does not even come back.
        let event = page_opens(
            script.as_str(),
            Disposition::CurrentTab,
            "https://bank.test/",
        );
        assert!(!page_event(&mut h, 1, event));
        // The user's (typed, a bookmarklet).
        h.mgr.navigate(script.clone());
        assert!(h.saw(popup, &to_page(script.clone(), Initiator::Browser)));
        let urls: Vec<&str> = h.mgr.tabs()[1]
            .session
            .entries()
            .iter()
            .map(|e| e.url.as_str())
            .collect();
        assert_eq!(urls, ["https://first.test/", "https://bank.test/"]);
        assert_eq!(h.mgr.tabs()[1].url().as_str(), "https://bank.test/");
        let runs = |h: &Harness| {
            h.commands(popup)
                .iter()
                .filter(|c| matches!(c, EngineCommand::Navigate { url, .. } if *url == script))
                .count()
        };
        assert_eq!(runs(&h), 2);
        h.mgr.back();
        h.loaded();
        h.mgr.forward();
        h.loaded();
        assert_eq!(runs(&h), 2);
    }

    /// Shell privileges: the browser's own pages only, not `about:blank`
    /// (script runs there) nor the error page after one of them.
    /// Back, forward and reload repeat a navigation as the one who made it:
    /// a blank page is its creator's again, and the browser's own pages
    /// open from a site's `history.back()` without making the site one.
    #[test]
    fn traversals_keep_the_entries_initiators() {
        let mut h = harness();
        h.open("https://app.test/", OpenMode::Foreground);
        h.loaded();
        h.window(0, Some("about:blank#1"), site("https://app.test/"));
        h.loaded();
        let id = h.mgr.tabs()[1].id();
        let privileged = |h: &Harness| h.mgr.is_internal(id, h.mgr.tabs()[1].epoch);
        let blank = |kind| EngineCommand::Navigate {
            url: u("about:blank#1"),
            kind,
            post: None,
            initiator: site("https://app.test/"),
        };
        page_event(&mut h, 1, EngineEvent::HistoryTraverse(0));
        h.loaded();
        assert!(h.eventually(|h| h.saw(id, &blank(LoadKind::ScriptReload))));

        page_event(
            &mut h,
            1,
            page_opens(
                "https://evil.test/",
                Disposition::CurrentTab,
                "https://app.test/",
            ),
        );
        h.loaded();
        page_event(&mut h, 1, EngineEvent::HistoryTraverse(-1));
        h.loaded();
        assert!(h.eventually(|h| h.saw(id, &blank(LoadKind::Traverse))));
        assert_eq!(h.mgr.tabs()[1].url().as_str(), "about:blank#1");
        assert!(!privileged(&h));

        h.mgr.navigate(u("about:settings"));
        h.loaded();
        h.mgr.navigate(u("https://evil.test/"));
        h.loaded();
        page_event(&mut h, 1, EngineEvent::HistoryTraverse(-1));
        assert!(!privileged(&h), "not before it commits");
        assert_eq!(h.mgr.tabs()[1].committed_url, Some(u("https://evil.test/")));
        h.loaded();
        assert!(privileged(&h));
        page_event(&mut h, 1, EngineEvent::HistoryTraverse(1));
        assert!(privileged(&h), "still the settings page");
        h.loaded();
        assert!(!privileged(&h));
    }

    #[test]
    fn only_the_browsers_own_pages_are_privileged() {
        let mut h = harness();
        let internal = |h: &Harness, idx: usize| {
            let t = &h.mgr.tabs()[idx];
            h.mgr.is_internal(t.id(), t.epoch)
        };
        h.open("https://app.test/", OpenMode::Foreground);
        h.loaded();
        h.window(0, None, site("https://app.test/"));
        h.loaded();
        assert!(!internal(&h, 1), "about:blank of a page");
        h.mgr.navigate(u("about:settings"));
        h.loaded();
        assert!(internal(&h, 1));
        // (A page cannot take a tab there.)
        for from in [0, 1] {
            let to = ["about:settings", "about:history"][from];
            let event = page_opens(to, Disposition::CurrentTab, "https://app.test/");
            page_event(&mut h, from, event);
        }
        assert_eq!(h.mgr.tabs()[0].url().as_str(), "https://app.test/");
        assert_eq!(h.mgr.tabs()[1].url().as_str(), "about:settings");
        h.mgr.navigate(u("https://slow.test/"));
        h.pump_until(|m| m.tabs()[1].accepting && m.tabs()[1].is_loading());
        assert!(internal(&h, 1), "still the settings page");
        page_event(
            &mut h,
            1,
            EngineEvent::LoadFailed {
                url: u("https://slow.test/"),
                error: Error::Timeout,
            },
        );
        assert!(!internal(&h, 1), "an error page");
    }

    #[test]
    fn insecure_pictures_are_remembered_as_long_as_their_page() {
        let mut h = harness();
        h.open("https://a.test/", OpenMode::Foreground);
        h.loaded();
        assert!(!h.mgr.tabs()[0].shows_insecure());
        assert!(page_event(&mut h, 0, EngineEvent::InsecureContent));
        assert!(!page_event(&mut h, 0, EngineEvent::InsecureContent));
        assert!(h.mgr.tabs()[0].shows_insecure());
        h.mgr.navigate(u("https://a.test/next"));
        h.loaded();
        assert!(!h.mgr.tabs()[0].shows_insecure());
    }

    /// A tab opened from a sandboxed frame keeps the frame's sandbox: so do
    /// the tabs it opens, and it when it is closed and reopened.
    #[test]
    fn tabs_from_sandboxed_frames_stay_sandboxed() {
        let mut h = harness();
        h.open("https://app.test/", OpenMode::Foreground);
        h.loaded();
        let sandbox = Sandbox::parse("allow-scripts allow-popups");
        page_event(
            &mut h,
            0,
            EngineEvent::OpenSandboxed {
                url: u("https://app.test/user"),
                disposition: Disposition::NewForegroundTab,
                post: None,
                initiator: Initiator::Origin(Origin::new_opaque().into()),
                sandbox,
            },
        );
        h.loaded();
        page_event(&mut h, 1, EngineEvent::DocumentOrigin(Origin::new_opaque()));
        let sandboxed = |h: &Harness, idx: usize| {
            let commands = h.commands(h.mgr.tabs()[idx].id());
            let at = |f: &dyn Fn(&EngineCommand) -> bool| commands.iter().position(f);
            let set = at(&|c| *c == EngineCommand::SetSandbox(sandbox));
            set.is_some() && set < at(&|c| matches!(c, EngineCommand::Navigate { .. }))
        };
        assert!(sandboxed(&h, 1), "set before anything loads");
        page_event(
            &mut h,
            1,
            page_opens(
                "https://app.test/2",
                Disposition::NewForegroundTab,
                "https://app.test/",
            ),
        );
        h.loaded();
        assert!(sandboxed(&h, 2));
        h.mgr.close_tab(2, h.now);
        assert!(h.mgr.reopen_closed(h.now));
        h.loaded();
        assert_eq!(h.mgr.tabs()[2].url().as_str(), "https://app.test/2");
        assert!(sandboxed(&h, 2));
        assert!(!sandboxed(&h, 0));

        // At the next start they are what they were: the user opened the
        // first tab only.
        let saved = SavedSession {
            active: 1,
            ..h.mgr.saved()
        };
        let mut h = harness();
        let storages: Vec<SessionStorage> = (0..3).map(|_| SessionStorage::default()).collect();
        h.mgr.open_session(saved, storages.clone(), h.now);
        assert_eq!(h.mgr.session_storages(), storages, "each tab its own");
        assert_eq!(h.mgr.active_index(), 1);
        for idx in 0..3 {
            h.activate(idx);
            h.loaded();
        }
        let opened = |idx: usize| {
            let tab = &h.mgr.tabs()[idx];
            let navigate = h.commands(tab.id()).into_iter().find_map(|c| match c {
                EngineCommand::Navigate { url, initiator, .. } => Some((url, initiator)),
                _ => None,
            });
            navigate.expect("loads")
        };
        assert_eq!(opened(0), (u("https://app.test/"), Initiator::Browser));
        let (url, initiator) = opened(1);
        assert_eq!(url, u("https://app.test/user"));
        assert!(matches!(initiator, Initiator::Origin(o) if !o.is_tuple()));
        let (url, initiator) = opened(2);
        assert_eq!(url, u("https://app.test/2"));
        assert_eq!(initiator, Initiator::of(&u("https://app.test/")));
        assert_eq!([0, 1, 2].map(|i| sandboxed(&h, i)), [false, true, true]);
    }

    /// "Open link in new tab" is a navigation of the document the link is
    /// in, a sandboxed frame here, not of the tab's.
    #[test]
    fn links_opened_from_the_menu_belong_to_their_document() {
        let mut h = harness();
        h.open("https://app.test/", OpenMode::Foreground);
        h.loaded();
        let sandbox = Sandbox::parse("allow-scripts");
        let frame = Initiator::Origin(Origin::new_opaque().into());
        h.mgr
            .open_link(u("https://app.test/user"), frame.clone(), sandbox, h.now);
        h.activate(1);
        h.loaded();
        let commands = h.commands(h.mgr.tabs()[1].id());
        assert!(commands.contains(&EngineCommand::SetSandbox(sandbox)));
        assert!(commands.iter().any(
            |c| matches!(c, EngineCommand::Navigate { initiator, .. } if *initiator == frame)
        ));
        // A local page's frame shows web content: no way to local files.
        h.open("file:///C:/a.html", OpenMode::Foreground);
        h.loaded();
        for url in ["file:///C:/b.html", "about:settings"] {
            h.mgr.open_link(u(url), frame.clone(), Sandbox::NONE, h.now);
        }
        assert_eq!(h.mgr.tabs().len(), 3);
    }

    #[test]
    fn live_web_count_ignores_internal_pages() {
        let mut h = harness();
        h.open("about:newtab", OpenMode::Foreground);
        h.loaded();
        h.open("https://a.test/", OpenMode::Foreground);
        h.loaded();
        assert_eq!((h.mgr.live_count(), h.mgr.live_web_count()), (2, 1));
        h.mgr.close_tab(1, h.now);
        assert_eq!(
            (h.mgr.live_count(), h.mgr.live_web_count()),
            (1, 0),
            "only the new-tab page is left"
        );
    }

    #[test]
    fn tab_model_open_activate_close() {
        let mut h = harness();
        h.open("https://a.test/", OpenMode::Foreground);
        h.loaded();
        h.open("https://b.test/", OpenMode::Foreground);
        h.loaded();
        h.now += Duration::from_secs(1);
        let c = h
            .mgr
            .open_tab(u("https://c.test/"), OpenMode::Background, Some(1), h.now);
        assert_eq!(c, 1);
        assert_eq!(h.hosts(), ["a.test", "c.test", "b.test"]);
        assert_eq!(
            h.mgr.active_index(),
            2,
            "active tab keeps its identity when a tab is inserted before it"
        );
        assert_eq!(h.mgr.tabs()[1].display_title(), "c.test");
        assert!(
            h.mgr.tabs()[1].is_live(),
            "a free live slot: background tab loads"
        );
        h.pump_until(|m| m.tabs()[1].title() == "Title c.test");
        assert!(
            h.mgr.tabs()[1].frame().is_none(),
            "hidden tabs keep no frame"
        );
        let a = h.mgr.tabs()[0].id();
        assert!(h.saw(a, &EngineCommand::SetVisible(false)));

        h.activate(1);
        h.loaded();
        assert_eq!(h.mgr.active().unwrap().title(), "Title c.test");

        // Closing the active tab activates its right neighbour.
        h.now += Duration::from_secs(1);
        h.mgr.close_tab(1, h.now);
        assert_eq!(h.hosts(), ["a.test", "b.test"]);
        assert_eq!(h.mgr.active_index(), 1);
        h.loaded();
        assert_eq!(h.mgr.active().unwrap().url().as_str(), "https://b.test/");

        // Closing a tab left of the active one keeps the active tab.
        h.mgr.close_tab(0, h.now);
        assert_eq!(h.mgr.active_index(), 0);
        assert_eq!(h.hosts(), ["b.test"]);
        assert!(h.saw(a, &EngineCommand::Shutdown));

        // Closing the last tab opens a new-tab page.
        h.mgr.close_tab(0, h.now);
        assert_eq!(h.mgr.tabs().len(), 1);
        assert_eq!(h.mgr.active().unwrap().url().as_str(), NEW_TAB_URL);
        assert_eq!(h.mgr.active().unwrap().display_title(), "New Tab");
        h.loaded();
    }

    fn leave(reload: bool) -> EngineEvent {
        EngineEvent::Dialog(DialogRequest {
            kind: DialogKind::Leave { reload },
            message: String::new(),
            default_text: String::new(),
        })
    }

    /// Two entries (a, b), at b, whose page listens to `beforeunload`.
    fn guarded() -> Harness {
        let mut h = harness();
        h.open("https://asks.test/", OpenMode::Foreground);
        h.mgr.navigate(u("https://a.test/"));
        h.loaded();
        h.mgr.navigate(u("https://b.test/"));
        h.loaded();
        page_event(&mut h, 0, EngineEvent::Guarded(true));
        h
    }

    #[test]
    fn who_stays_on_a_page_keeps_its_entry() {
        let mut h = guarded();
        for way in ["address bar", "link", "back"] {
            match way {
                "address bar" => h.mgr.navigate(u("https://asks.test/")),
                "link" => {
                    let link = page_opens(
                        "https://asks.test/",
                        Disposition::CurrentTab,
                        "https://b.test/",
                    );
                    page_event(&mut h, 0, link);
                }
                _ => {
                    // (`a.test` answers; what it says is of no interest.)
                    h.mgr.back();
                    while h.rx.recv_timeout(Duration::from_millis(200)).is_ok() {}
                }
            }
            page_event(&mut h, 0, leave(false));
            assert!(h.mgr.dialog().is_some(), "{way}");
            h.mgr.answer_dialog(Dialog::cancel());
            page_event(&mut h, 0, EngineEvent::Stayed);
            let t = h.mgr.active().unwrap();
            assert_eq!(t.url().as_str(), "https://b.test/", "{way}");
            assert_eq!(t.title(), "Title b.test", "{way}");
            assert!(!t.is_loading() && t.dialog.is_none(), "{way}");
            assert!(t.can_go_back() && !t.can_go_forward(), "{way}");
        }
        // The page is as alive as before.
        page_event(&mut h, 0, EngineEvent::TitleChanged("still here".into()));
        assert_eq!(h.mgr.active().unwrap().title(), "still here");
    }

    thread_local! {
        static LAUNCHED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    #[test]
    fn the_user_decides_about_other_programs() {
        let mut h = harness();
        h.open("https://a.test/", OpenMode::Foreground);
        h.loaded();
        h.mgr
            .set_launcher(|url| LAUNCHED.with_borrow_mut(|l| l.push(url.to_owned())));
        let launched = || LAUNCHED.with_borrow_mut(std::mem::take);
        let asks = |h: &mut Harness, url: &str, from: Initiator| {
            let event = EngineEvent::External {
                url: u(url),
                initiator: from,
            };
            page_event(h, 0, event);
            h.mgr
                .dialog()
                .map(|d| (d.title().to_owned(), d.message().to_owned()))
        };
        let answer = |h: &mut Harness, accepted| {
            // (The dialog has been there for a while.)
            if let Some(Question::Launch(_, at)) = &mut h.mgr.tabs[h.mgr.active].question {
                *at -= TOO_SOON;
            }
            let text = None;
            h.mgr.answer_dialog(DialogReply { accepted, text });
        };
        let a = || {
            let Initiator::Origin(mut source) = site("https://a.test/") else {
                unreachable!()
            };
            source.gesture = true;
            Initiator::Origin(source)
        };
        let shown = asks(&mut h, "mailto:a@b.c?subject=x y", a()).unwrap();
        let wants = "a.test wants to open this application.";
        assert_eq!(shown, ("Open mailto program?".into(), wants.into()));
        // A key held down does not answer.
        let yes = DialogReply {
            accepted: true,
            text: None,
        };
        h.mgr.answer_dialog(yes);
        assert!(h.mgr.dialog().is_some() && launched().is_empty());
        // One at a time.
        page_event(
            &mut h,
            0,
            EngineEvent::External {
                url: u("tel:1"),
                initiator: a(),
            },
        );
        answer(&mut h, true);
        assert_eq!(launched(), ["mailto:a@b.c?subject=x%20y"]);
        // Again only after the user did something.
        assert_eq!(asks(&mut h, "tel:1", a()), None);
        h.mgr.send_input(click(false, false));
        h.mgr.send_input(key_down(Key::Character('x')));
        assert!(asks(&mut h, "tel:1", a()).is_some());
        answer(&mut h, false);
        // Nothing opens it, or nothing should.
        for url in ["nosuch:x", "search-ms:x", "c:/a.exe"] {
            h.mgr.send_input(key_down(Key::Character('x')));
            assert_eq!(asks(&mut h, url, a()), None, "{url}");
        }
        assert!(launched().is_empty());

        // Typed: the page is asked first, the tab stays what it is.
        let entries = h.mgr.active().unwrap().session.clone();
        h.mgr.navigate(u("tel:1"));
        let id = h.active_id();
        assert!(h.eventually(|h| h.saw(id, &to_page(u("tel:1"), Initiator::Browser))));
        assert_eq!(h.mgr.active().unwrap().session, entries);
        assert!(!h.mgr.active().unwrap().is_loading());
        let (_, message) = asks(&mut h, "tel:1", Initiator::Browser).unwrap();
        assert_eq!(message, "This address opens in another application.");
        answer(&mut h, true);
        assert_eq!(launched(), ["tel:1"]);

        // New windows for them never appear.
        h.mgr.send_input(key_down(Key::Character('x')));
        let window = page_opens("tel:2", Disposition::NewForegroundTab, "https://a.test/");
        page_event(&mut h, 0, window);
        assert!(h.mgr.dialog().is_some());
        answer(&mut h, true);
        h.mgr.send_input(key_down(Key::Character('x')));
        let blank = page_opens("tel:3", Disposition::NewForegroundTab, "https://a.test/");
        page_event(&mut h, 0, blank);
        answer(&mut h, true);
        assert_eq!(launched(), ["tel:2", "tel:3"]);
        assert_eq!(h.mgr.tabs().len(), 1);

        // A page nobody sees asks for nothing.
        h.open("https://b.test/", OpenMode::Foreground);
        h.loaded();
        assert_eq!(asks(&mut h, "tel:1", a()), None);
        h.activate(0);
        assert!(h.mgr.dialog().is_none());
    }

    #[test]
    fn a_page_is_asked_before_its_tab_closes() {
        let mut h = guarded();
        h.open("https://c.test/", OpenMode::Foreground);
        h.loaded();
        let (now, id) = (h.now, h.mgr.tabs()[0].id());
        let asked = |h: &Harness| h.count(id, |c| *c == EngineCommand::AskClose);
        for _ in 0..2 {
            // (Once, however often the user clicks.)
            h.mgr.close_tab(0, now);
            h.mgr.close_tab(0, now);
            assert_eq!(h.mgr.tabs().len(), 2);
            page_event(&mut h, 0, leave(false));
            assert_eq!(h.mgr.active_index(), 0, "the user sees what is asked");
            // The user takes their time.
            h.mgr.tick(now + 10 * CLOSE_WAIT);
            assert_eq!(h.mgr.tabs().len(), 2);
            h.mgr.answer_dialog(Dialog::cancel());
            page_event(&mut h, 0, EngineEvent::CloseAnswer(false));
            assert_eq!(h.mgr.tabs().len(), 2);
        }
        assert!(h.eventually(|h| asked(h) == 2));
        h.mgr.close_tab(0, now);
        page_event(&mut h, 0, EngineEvent::CloseAnswer(true));
        assert_eq!(h.mgr.tabs().len(), 1);

        // A page whose script hangs does not hold its tab.
        page_event(&mut h, 0, EngineEvent::Guarded(true));
        h.mgr.close_tab(0, now);
        assert!(h.mgr.tick(now).is_some_and(|at| at <= now + CLOSE_WAIT));
        h.mgr.tick(now + CLOSE_WAIT);
        assert!(
            !h.mgr
                .tabs()
                .iter()
                .any(|t| t.url().as_str() == "https://c.test/")
        );
    }

    #[test]
    fn a_window_closes_when_every_page_agrees() {
        let mut h = guarded();
        h.open("https://c.test/", OpenMode::Foreground);
        h.loaded();
        h.open("https://d.test/", OpenMode::Foreground);
        h.loaded();
        page_event(&mut h, 2, EngineEvent::Guarded(true));
        let now = h.now;
        assert!(!h.mgr.close_window(now));
        page_event(&mut h, 0, EngineEvent::CloseAnswer(true));
        assert!(!h.mgr.window_let_go());
        page_event(&mut h, 2, EngineEvent::CloseAnswer(false));
        assert!(!h.mgr.window_let_go());
        assert_eq!(h.mgr.tabs().len(), 3, "none is gone if one stays");
        // The next time everybody is asked again.
        assert!(!h.mgr.close_window(now));
        page_event(&mut h, 0, EngineEvent::CloseAnswer(true));
        page_event(&mut h, 2, EngineEvent::CloseAnswer(true));
        assert!(h.mgr.window_let_go());
    }

    #[test]
    fn session_storage_goes_with_its_tab() {
        let given = |h: &Harness, idx: usize| h.mgr.tabs()[idx].session_storage.id();
        let mut h = harness();
        h.open("https://a.test/", OpenMode::Foreground);
        h.loaded();
        let (now, a) = (h.now, given(&h, 0));
        let tab = h.mgr.tabs()[0].id();
        let gets = |h: &Harness, id| {
            h.count(
                tab,
                |c| matches!(c, EngineCommand::SetSessionStorage(s) if s.id() == id),
            )
        };
        assert!(h.eventually(|h| gets(h, a) == 1));
        // Discarded and opened again: the same.
        h.open("https://b.test/", OpenMode::Foreground);
        h.loaded();
        assert_ne!(given(&h, 1), a);
        h.mgr.shutdown_tab(0, EngineCommand::Discard);
        h.activate(0);
        h.loaded();
        assert!(h.eventually(|h| gets(h, a) == 2));
        // Closed and reopened.
        h.mgr.close_tab(0, now);
        assert!(h.mgr.reopen_closed(now));
        assert_eq!(given(&h, 0), a);
        // Its page died: the next one gets the same.
        page_event(&mut h, 0, EngineEvent::Exited);
        assert!(!h.mgr.tabs()[0].is_live());
        assert_eq!(given(&h, 0), a);
        // "Clear browsing data" reaches open and closed tabs.
        let storages = h.mgr.session_storages();
        for storage in &storages {
            storage.write("https://a.test", |area| area.set("k", "v").unwrap());
        }
        h.mgr.close_tab(0, now);
        h.mgr.clear_session_storage();
        assert!(storages.iter().all(SessionStorage::is_empty));
    }

    #[test]
    fn closed_tabs_reopen_newest_first_with_history() {
        let mut h = harness();
        h.open("https://a.test/", OpenMode::Foreground);
        h.loaded();
        h.mgr.navigate(u("https://b.test/"));
        h.loaded();
        h.open("https://c.test/", OpenMode::Foreground);
        h.loaded();
        let now = h.now;
        h.mgr.close_tab(0, now); // a → b
        h.mgr.close_tab(0, now); // c; a blank new tab replaces it
        assert_eq!(h.mgr.tabs().len(), 1);
        h.mgr.close_tab(0, now); // the blank new tab is not remembered
        assert!(h.mgr.reopen_closed(now));
        assert_eq!(h.mgr.active().unwrap().url().as_str(), "https://c.test/");
        assert!(h.mgr.reopen_closed(now));
        let t = h.mgr.active().unwrap();
        assert_eq!(t.url().as_str(), "https://b.test/");
        assert!(t.can_go_back(), "back/forward history comes back");
        assert_eq!(h.mgr.active_index(), 0, "at its old strip position");
        assert!(!h.mgr.reopen_closed(now));
    }

    #[test]
    fn navigation_back_forward_and_scroll_restore() {
        let mut h = harness();
        h.open("https://a.test/", OpenMode::Foreground);
        h.loaded();
        let tab = h.mgr.active().unwrap().id();
        let cmds = h.commands(tab);
        assert!(
            matches!(cmds[0], EngineCommand::Resize { .. }),
            "Resize before Navigate: {cmds:?}"
        );
        assert!(matches!(cmds[1], EngineCommand::SetSessionStorage(_)));
        assert_eq!(
            cmds[2..4],
            [
                EngineCommand::SetColorScheme(ColorScheme::Light),
                EngineCommand::SetFocus(false)
            ],
            "scheme and focus right after spawning"
        );
        assert!(matches!(cmds[4], EngineCommand::SetSessionEntry(_)));
        assert!(matches!(cmds[5], EngineCommand::Navigate { .. }));
        assert_eq!(h.mgr.active().unwrap().title(), "Title a.test");

        h.mgr.navigate(u("https://b.test/"));
        h.loaded();
        assert!(h.mgr.scroll_by(0.0, 500.0));
        assert!(h.mgr.scroll_by(0.0, 1e6));
        assert_eq!(
            h.mgr.active().unwrap().scroll(),
            Point::new(0.0, 2400.0),
            "clamped to document - viewport"
        );
        h.mgr.scroll_to(Point::new(0.0, 500.0));
        assert!(!h.mgr.scroll_by(-10.0, 0.0), "clamped at x = 0");

        h.mgr.back();
        h.loaded();
        let t = h.mgr.active().unwrap();
        assert_eq!(
            (t.url().as_str(), t.scroll()),
            ("https://a.test/", Point::ZERO)
        );
        assert!(t.can_go_forward() && !t.can_go_back());

        h.mgr.forward();
        h.loaded();
        let t = h.mgr.active().unwrap();
        assert_eq!(
            (t.url().as_str(), t.scroll()),
            ("https://b.test/", Point::new(0.0, 500.0))
        );

        h.mgr.navigate(u("https://c.test/"));
        h.loaded();
        h.mgr.back();
        h.loaded();
        h.mgr.navigate(u("https://d.test/"));
        h.loaded();
        let urls: Vec<_> = h
            .mgr
            .active()
            .unwrap()
            .session()
            .entries()
            .iter()
            .map(|e| e.url.host_str().unwrap().to_owned())
            .collect();
        assert_eq!(
            urls,
            ["a.test", "b.test", "d.test"],
            "new navigation drops the forward branch"
        );

        h.mgr.reload(LoadKind::Reload);
        h.loaded();
        assert!(h.commands(tab).contains(&EngineCommand::Navigate {
            url: u("https://d.test/"),
            kind: LoadKind::Reload,
            post: None,
            initiator: lumen_common::net::Initiator::Browser,
        }));

        let history = h.mgr.history();
        let hist: Vec<_> = history
            .entries()
            .iter()
            .map(|e| (e.url.as_str(), e.title.as_str()))
            .collect();
        assert!(
            hist.contains(&("https://a.test/", "Title a.test")),
            "{hist:?}"
        );
        assert!(hist.contains(&("https://c.test/", "Title c.test")));
        drop(history);
        assert_eq!(
            h.mgr
                .history()
                .entries()
                .iter()
                .find(|e| e.url == "https://b.test/")
                .unwrap()
                .visits,
            3
        );
    }

    #[test]
    fn an_answered_cookie_window_is_told_of_its_page_only() {
        let mut h = harness();
        h.open("https://a.test/", OpenMode::Foreground);
        h.loaded();
        assert!(!h.mgr.tabs()[0].cookies_rejected());
        page_event(
            &mut h,
            0,
            EngineEvent::CookieWindow(CookieWindowEvent::Rejected),
        );
        assert!(h.mgr.tabs()[0].cookies_rejected());
        h.mgr.navigate(Url::parse("https://b.test/").unwrap());
        h.loaded();
        assert!(!h.mgr.tabs()[0].cookies_rejected());
    }

    #[test]
    fn a_hidden_page_without_memory_loads_again_when_shown() {
        let mut h = harness();
        for i in 0..2 {
            h.open(&format!("https://t{i}.test/"), OpenMode::Foreground);
            h.loaded();
        }
        page_event(&mut h, 1, EngineEvent::OutOfMemory);
        assert!(h.mgr.tabs()[1].is_live(), "shows what happened");
        page_event(&mut h, 0, EngineEvent::OutOfMemory);
        assert!(!h.mgr.tabs()[0].is_live());
        assert_eq!(h.mgr.longest_unused(), None, "nothing left to discard");
        h.activate(0);
        h.loaded();
        assert_eq!(h.mgr.tabs()[0].title(), "Title t0.test");
        assert!(h.mgr.longest_unused().is_some());
        h.mgr.discard_longest_unused();
        assert!(h.mgr.tabs()[0].is_live() && !h.mgr.tabs()[1].is_live());
    }

    #[test]
    fn live_engine_cap_discards_lru_and_restores_snapshot() {
        let mut h = harness();
        h.open("https://t0.test/", OpenMode::Foreground);
        h.loaded();
        h.mgr.scroll_to(Point::new(0.0, 700.0));
        for i in 1..5 {
            h.open(&format!("https://t{i}.test/"), OpenMode::Foreground);
            h.loaded();
        }
        let live: Vec<bool> = h.mgr.tabs().iter().map(Tab::is_live).collect();
        assert_eq!(
            live,
            [false, false, true, true, true],
            "active + 2 most recently used stay live"
        );
        let t0 = &h.mgr.tabs()[0];
        assert_eq!(
            (t0.title(), t0.url().as_str()),
            ("Title t0.test", "https://t0.test/")
        );
        assert!(h.saw(t0.id(), &EngineCommand::Discard));
        assert_eq!(h.spawner.spawns.load(Ordering::SeqCst), 5);

        h.activate(0);
        h.loaded();
        assert_eq!(
            h.spawner.spawns.load(Ordering::SeqCst),
            6,
            "respawned on activation"
        );
        let t0 = h.mgr.active().unwrap();
        assert_eq!(
            t0.scroll(),
            Point::new(0.0, 700.0),
            "scroll restored after reload"
        );
        assert_eq!(t0.title(), "Title t0.test");
        let discarded: Vec<bool> = h
            .commands(t0.id())
            .iter()
            .filter_map(|c| match c {
                EngineCommand::SetSessionEntry(entry) => Some(entry.discarded),
                _ => None,
            })
            .collect();
        assert_eq!(discarded, [false, true], "`document.wasDiscarded`");
        let live: Vec<bool> = h.mgr.tabs().iter().map(Tab::is_live).collect();
        assert_eq!(live, [true, false, false, true, true]);
        assert_eq!(h.mgr.live_count(), 3);

        // Background tabs beyond the cap don't spawn engines.
        h.open("https://bg.test/", OpenMode::Background);
        assert!(!h.mgr.tabs()[5].is_live());
        assert_eq!(h.spawner.spawns.load(Ordering::SeqCst), 6);

        // What the user entered keeps its tab, until it shows another page.
        page_event(&mut h, 0, EngineEvent::Entered);
        for i in [3, 4, 2] {
            h.activate(i);
            h.loaded();
        }
        let live: Vec<bool> = h.mgr.tabs()[..5].iter().map(Tab::is_live).collect();
        assert_eq!(live, [true, false, true, false, true]);
    }

    /// Hidden tabs stay as memory allows, and few when the computer is short
    /// of it.
    #[test]
    fn memory_decides_how_many_tabs_stay() {
        use crate::footprint::Memory;
        const GB: u64 = 1 << 30;
        fn plenty() -> Memory {
            Memory {
                total: 16 * GB,
                free: 8 * GB,
                commit_left: 8 * GB,
                low: false,
            }
        }
        fn short() -> Memory {
            Memory {
                low: true,
                ..plenty()
            }
        }
        let live = |h: &Harness| -> Vec<usize> {
            let tabs = h.mgr.tabs().iter().enumerate();
            tabs.filter(|(_, t)| t.is_live()).map(|(i, _)| i).collect()
        };
        let mut h = harness();
        h.mgr.set_discard_policy(Live::Memory, Duration::MAX);
        h.mgr.footprint = Footprint::with(u64::MAX - 9, plenty);
        for i in 0..6 {
            h.open(&format!("https://t{i}.test/"), OpenMode::Foreground);
            h.loaded();
            h.now += Duration::from_secs(10);
        }
        assert_eq!(live(&h), [0, 1, 2, 3, 4, 5]);
        assert!(h.mgr.tick(h.now).is_some(), "it looks again");
        // Each of 200 MB: three hidden ones fit.
        for i in 0..6 {
            let report = TabMemory {
                dom: 200 << 20,
                ..TabMemory::default()
            };
            page_event(&mut h, i, EngineEvent::Memory(report));
        }
        h.mgr.tick(h.now);
        assert_eq!(live(&h), [2, 3, 4, 5]);
        h.mgr.footprint = Footprint::with(u64::MAX - 9, short);
        h.mgr.tick(h.now);
        assert_eq!(live(&h), [3, 4, 5]);
        assert_eq!(h.mgr.tick(h.now), None, "nothing to look for");
    }

    /// A discarded tab shows what it showed until its page is there again.
    #[test]
    fn the_last_picture_stands_in_for_a_discarded_tab() {
        let mut h = harness();
        h.open("https://a.test/", OpenMode::Foreground);
        h.loaded();
        h.mgr.scroll_to(Point::new(0.0, 700.0));
        h.open("https://b.test/", OpenMode::Foreground);
        let (id, picture) = h.mgr.take_leaving().unwrap();
        assert_eq!(id, h.mgr.tabs()[0].id());
        assert!(h.mgr.take_leaving().is_none());
        picture.keep(vec![0xFF; 80 * 60], 80, 1.0, Point::new(0.0, 700.0));
        picture.wait();
        h.loaded();
        h.mgr.shutdown_tab(0, EngineCommand::Discard);
        h.mgr.tabs[0].discarded = true;
        h.activate(0);
        let shown = |h: &Harness| {
            let tab = h.mgr.active().unwrap();
            let list = &tab.frame().unwrap().display_list;
            let picture = matches!(list.items[..], [DisplayItem::Image { .. }]);
            (picture, tab.scroll())
        };
        let there = Point::new(0.0, 700.0);
        assert_eq!(shown(&h), (true, there));
        h.loaded();
        assert_eq!(shown(&h), (false, there));
        // One that is still there shows it until its next frame.
        h.activate(1);
        h.loaded();
        let (_, picture) = h.mgr.take_leaving().unwrap();
        picture.keep(vec![0xFF; 80 * 60], 80, 1.0, there);
        picture.wait();
        h.activate(0);
        assert_eq!(shown(&h), (true, there));
        h.pump_until(|m| m.active().unwrap().stand_in.is_none());
        assert_eq!(shown(&h), (false, there));
    }

    #[test]
    fn hidden_timeout_discards() {
        let mut h = harness();
        h.open("https://a.test/", OpenMode::Foreground);
        h.loaded();
        h.open("https://b.test/", OpenMode::Foreground);
        h.loaded();
        let hidden_at = h.now;
        assert_eq!(
            h.mgr.tick(h.now + Duration::from_secs(300)),
            Some(hidden_at + Duration::from_secs(600))
        );
        assert!(h.mgr.tabs()[0].is_live());
        assert_eq!(h.mgr.tick(h.now + Duration::from_secs(601)), None);
        assert!(!h.mgr.tabs()[0].is_live());
        assert!(
            h.mgr.tabs()[1].is_live(),
            "the visible tab is never discarded"
        );
    }

    /// A tab a page is shown goes on while hidden: it stays visible to its
    /// page, keeps its frames and follows the window's size.
    #[test]
    fn a_watched_tab_goes_on_while_hidden() {
        let mut h = harness();
        h.open("https://a.test/", OpenMode::Foreground);
        h.loaded();
        h.open("https://b.test/", OpenMode::Foreground);
        h.loaded();
        let a = h.mgr.tabs().len() - 2;
        let id = h.mgr.tabs()[a].id();
        assert!(h.mgr.tabs()[a].frame().is_none());
        h.mgr.set_watched(&[id], h.now);
        h.pump_until(|m| m.tabs()[a].frame().is_some());
        // In front and behind again: the page notices nothing.
        h.activate(a);
        h.activate(a + 1);
        assert!(h.mgr.tabs()[a].frame().is_some());
        h.mgr.set_watched(&[], h.now);
        assert!(h.mgr.tabs()[a].frame().is_none());
        // (Marks the end of what was said.)
        h.mgr.set_watched(&[id], h.now);
        let told = || {
            let all = h.commands(id).into_iter();
            all.filter_map(|c| match c {
                EngineCommand::SetVisible(v) => Some(v),
                _ => None,
            })
            .collect::<Vec<_>>()
        };
        let until = Instant::now() + Duration::from_secs(60);
        while told().len() < 4 {
            assert!(Instant::now() < until, "{:?}", told());
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(told(), [false, true, false, true]);
    }

    #[test]
    fn a_tab_in_a_call_is_never_discarded() {
        use lumen_common::tracks::TrackKind;
        let mut h = harness();
        h.open("https://a.test/", OpenMode::Foreground);
        h.loaded();
        let call = capture_use::begin(h.mgr.tabs()[0].id(), TrackKind::Audio);
        h.open("https://b.test/", OpenMode::Foreground);
        h.loaded();
        h.mgr.tick(h.now + Duration::from_secs(601));
        assert!(h.mgr.tabs()[0].is_live());
        // Without a microphone, connected to a peer.
        let peer = rtc::InUse::new(h.mgr.tabs()[0].id());
        drop(call);
        h.mgr.tick(h.now + Duration::from_secs(602));
        assert!(h.mgr.tabs()[0].is_live());
        drop(peer);
        h.mgr.tick(h.now + Duration::from_secs(603));
        assert!(!h.mgr.tabs()[0].is_live());
    }

    #[test]
    fn open_url_dispositions() {
        let mut h = harness();
        h.open("https://a.test/", OpenMode::Foreground);
        h.loaded();
        h.mgr.send_input(click(false, false));
        h.pump_until(|m| m.active().unwrap().url().as_str() == "https://link.test/");
        h.loaded();
        assert_eq!(h.mgr.active().unwrap().session().entries().len(), 2);

        h.mgr.send_input(click(true, false));
        h.pump_until(|m| m.tabs().len() == 2);
        assert_eq!(h.mgr.active_index(), 0, "background tab");
        h.pump_until(|m| m.tabs()[1].title() == "Title link.test");
        assert!(
            h.mgr.tabs()[1].is_live() && h.mgr.tabs()[1].frame().is_none(),
            "hidden tabs keep no frame"
        );

        h.mgr.send_input(click(true, true));
        h.pump_until(|m| m.tabs().len() == 3);
        assert_eq!(
            h.mgr.active_index(),
            1,
            "foreground tab opens right of the opener"
        );
        h.loaded();
    }

    #[test]
    fn stale_events_ignored() {
        let mut h = harness();
        h.open("https://a.test/", OpenMode::Foreground);
        h.loaded();
        let t = h.mgr.active().unwrap();
        let (id, epoch) = (t.id(), t.epoch);
        assert!(!h.mgr.handle_event(
            id,
            epoch + 100,
            EngineEvent::TitleChanged("old engine".into()),
            h.now
        ));
        assert_eq!(h.mgr.active().unwrap().title(), "Title a.test");
        // A superseded load's events are dropped.
        h.mgr.handle_event(
            id,
            epoch,
            EngineEvent::LoadStarted {
                url: u("https://other.test/"),
            },
            h.now,
        );
        h.mgr.handle_event(
            id,
            epoch,
            EngineEvent::NavigationCommitted {
                url: u("https://other.test/"),
            },
            h.now,
        );
        assert_eq!(h.mgr.active().unwrap().url().as_str(), "https://a.test/");
    }

    /// The page being left repaints and scrolls until the new one commits,
    /// but its title and history belong to an entry that is not current.
    #[test]
    fn the_old_page_shows_until_the_next_one_commits() {
        let mut h = harness();
        h.open("https://a.test/", OpenMode::Foreground);
        h.loaded();
        let generation = |h: &Harness| h.mgr.active().unwrap().frame().unwrap().generation;
        h.mgr.navigate(u("https://b.test/"));
        let started = EngineEvent::LoadStarted {
            url: u("https://b.test/"),
        };
        page_event(&mut h, 0, started);
        assert!(page_event(&mut h, 0, EngineEvent::FrameReady(frame(50))));
        assert_eq!(generation(&h), 50);
        page_event(&mut h, 0, EngineEvent::ScrollTo(Point::new(0.0, 300.0)));
        assert_eq!(h.mgr.active().unwrap().scroll().y, 300.0);
        page_event(&mut h, 0, EngineEvent::TitleChanged("old".into()));
        assert_ne!(h.mgr.active().unwrap().session().current().title, "old");
        let committed = EngineEvent::NavigationCommitted {
            url: u("https://b.test/"),
        };
        page_event(&mut h, 0, committed);
        page_event(&mut h, 0, EngineEvent::FrameReady(frame(51)));
        assert_eq!(h.mgr.active().unwrap().scroll(), Point::ZERO);
    }

    #[test]
    fn recommitted_document_without_title_drops_the_old_one() {
        // Reload (or back/forward to a stored entry) of a document that no
        // longer has a `<title>`: the engine commits the same URL and sends
        // no `TitleChanged`.
        let mut h = harness();
        h.open("https://a.test/", OpenMode::Foreground);
        h.loaded();
        let t = h.mgr.active().unwrap();
        let (id, epoch) = (t.id(), t.epoch);
        assert_eq!(t.title(), "Title a.test");
        let url = u("https://a.test/");
        h.mgr.handle_event(
            id,
            epoch,
            EngineEvent::LoadStarted { url: url.clone() },
            h.now,
        );
        h.mgr
            .handle_event(id, epoch, EngineEvent::NavigationCommitted { url }, h.now);
        let t = h.mgr.active().unwrap();
        assert_eq!(t.title(), "");
        assert_eq!(t.session().current().title, "");
        h.mgr
            .handle_event(id, epoch, EngineEvent::TitleChanged("New".into()), h.now);
        assert_eq!(h.mgr.active().unwrap().title(), "New");
    }

    #[test]
    fn fragment_navigation_and_superseded_load() {
        let mut h = harness();
        h.open("https://a.test/", OpenMode::Foreground);
        h.loaded();
        let t = h.mgr.active().unwrap();
        let (id, epoch) = (t.id(), t.epoch);

        // Same-document fragment navigation: only NavigationCommitted + ScrollTo
        // (fed by hand; the fake engine's own reply is never pumped).
        h.mgr.navigate(u("https://a.test/#sec"));
        h.mgr.handle_event(
            id,
            epoch,
            EngineEvent::NavigationCommitted {
                url: u("https://a.test/#sec"),
            },
            h.now,
        );
        h.mgr.handle_event(
            id,
            epoch,
            EngineEvent::ScrollTo(Point::new(0.0, 900.0)),
            h.now,
        );
        let t = h.mgr.active().unwrap();
        assert!(!t.is_loading(), "fragment navigation has no LoadFinished");
        assert_eq!(t.scroll(), Point::new(0.0, 900.0));
        assert_eq!(t.title(), "Title a.test", "same document keeps its title");
        assert_eq!(t.session().entries().len(), 2);
        // Both entries belong to one document: back/forward tell the engine
        // the offset to restore (it answers with `ScrollTo`).
        let document = h.mgr.active().unwrap().session().current().document;
        let mut entry = SessionEntry {
            document,
            length: 2,
            ..SessionEntry::default()
        };
        h.mgr.back();
        entry.nav = h.mgr.active().unwrap().session().message().nav;
        assert!(h.saw(id, &EngineCommand::SetSessionEntry(entry.clone())));
        let commit = EngineEvent::NavigationCommitted {
            url: u("https://a.test/"),
        };
        h.mgr.handle_event(id, epoch, commit, h.now);
        assert!(!h.mgr.active().unwrap().is_loading());
        h.mgr.forward();
        entry.index = 1;
        entry.nav = h.mgr.active().unwrap().session().message().nav;
        entry.scroll = Point::new(0.0, 900.0);
        assert!(h.saw(id, &EngineCommand::SetSessionEntry(entry)));
        let commit = EngineEvent::NavigationCommitted {
            url: u("https://a.test/#sec"),
        };
        h.mgr.handle_event(id, epoch, commit, h.now);

        // A superseded load's cancellation and late frame are ignored.
        h.mgr.navigate(u("https://b.test/"));
        let cancelled = EngineEvent::LoadFailed {
            url: u("https://a.test/#sec"),
            error: Error::Cancelled,
        };
        assert!(!h.mgr.handle_event(id, epoch, cancelled, h.now));
        assert!(
            !h.mgr
                .handle_event(id, epoch, EngineEvent::FrameReady(frame(99)), h.now)
        );
        assert!(h.mgr.active().unwrap().is_loading());

        // Stop: the engine's Cancelled keeps the last frame and ends loading.
        h.mgr.handle_event(
            id,
            epoch,
            EngineEvent::LoadStarted {
                url: u("https://b.test/"),
            },
            h.now,
        );
        h.mgr.stop();
        let cancelled = EngineEvent::LoadFailed {
            url: u("https://b.test/"),
            error: Error::Cancelled,
        };
        h.mgr.handle_event(id, epoch, cancelled, h.now);
        let t = h.mgr.active().unwrap();
        assert!(!t.is_loading() && t.frame().is_some());
    }

    const NO_MODS: Modifiers = Modifiers {
        shift: false,
        ctrl: false,
        alt: false,
        meta: false,
    };

    fn key_down(key: Key) -> InputEvent {
        InputEvent::KeyDown(KeyEvent {
            key,
            modifiers: NO_MODS,
            repeat: false,
        })
    }

    impl Harness {
        fn count(&self, tab: TabId, pred: impl Fn(&EngineCommand) -> bool) -> usize {
            self.commands(tab).iter().filter(|c| pred(c)).count()
        }

        fn active_ids(&self) -> (TabId, u64) {
            let t = self.mgr.active().unwrap();
            (t.id(), t.epoch)
        }

        /// Whether `done` holds within 5 s (engine threads log asynchronously).
        fn eventually(&self, done: impl Fn(&Harness) -> bool) -> bool {
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                if done(self) {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            false
        }
    }

    #[test]
    fn focus_color_scheme_and_scroll_position() {
        let mut h = harness();
        h.mgr.set_color_scheme(ColorScheme::Dark);
        h.mgr.set_page_focus(true);
        h.open("https://a.test/", OpenMode::Foreground);
        h.loaded();
        let (a, _) = h.active_ids();
        let cmds = h.commands(a);
        assert!(matches!(cmds[1], EngineCommand::SetSessionStorage(_)));
        assert_eq!(
            cmds[2..4],
            [
                EngineCommand::SetColorScheme(ColorScheme::Dark),
                EngineCommand::SetFocus(true)
            ]
        );

        // ScrollPosition: after the first frame, only on change, once per flush.
        h.mgr.flush_scroll();
        h.mgr.flush_scroll();
        assert!(h.mgr.scroll_by(0.0, 100.0));
        h.mgr.flush_scroll();
        h.mgr.flush_scroll();
        assert!(h.saw(a, &EngineCommand::ScrollPosition(Point::new(0.0, 100.0))));
        let positions = |h: &Harness| h.count(a, |c| matches!(c, EngineCommand::ScrollPosition(_)));
        assert_eq!(positions(&h), 2, "0 for the new document, then 100");
        // A new document gets its offset again, even if unchanged.
        h.mgr.reload(LoadKind::Reload);
        h.mgr.flush_scroll();
        h.loaded();
        h.mgr.flush_scroll();
        assert!(h.eventually(|h| positions(h) == 3), "{:?}", h.commands(a));

        // Omnibox focus / window blur.
        h.mgr.set_page_focus(false);
        assert!(h.saw(a, &EngineCommand::SetFocus(false)));
        h.mgr.set_page_focus(false);
        h.mgr.set_page_focus(true);
        // A new foreground tab takes the focus from the old one.
        h.open("https://b.test/", OpenMode::Foreground);
        h.loaded();
        let (b, _) = h.active_ids();
        assert!(h.saw(b, &EngineCommand::SetFocus(true)));
        assert!(
            h.eventually(|h| h.count(a, |c| *c == EngineCommand::SetFocus(false)) == 2),
            "omnibox blur, then hidden"
        );
        assert!(!h.commands(b).contains(&EngineCommand::SetFocus(false)));

        // Theme changes reach every live engine, once.
        h.mgr.set_color_scheme(ColorScheme::Light);
        h.mgr.set_color_scheme(ColorScheme::Light);
        for tab in [a, b] {
            assert!(h.saw(tab, &EngineCommand::SetColorScheme(ColorScheme::Light)));
            assert_eq!(
                h.count(tab, |c| *c
                    == EngineCommand::SetColorScheme(ColorScheme::Light)),
                1
            );
        }
    }

    #[test]
    fn unhandled_keys_scroll_the_active_tab() {
        let mut h = harness();
        h.open("https://a.test/", OpenMode::Foreground);
        h.loaded();
        let (a, epoch) = h.active_ids();
        h.mgr.send_input(key_down(Key::Named(NamedKey::PageDown)));
        h.pump_until(|m| m.active().unwrap().scroll() != Point::ZERO);
        assert_eq!(h.mgr.active().unwrap().scroll(), Point::new(0.0, 525.0));
        h.mgr.send_input(key_down(Key::Named(NamedKey::End)));
        h.pump_until(|m| m.active().unwrap().scroll().y > 525.0);
        assert_eq!(h.mgr.active().unwrap().scroll(), Point::new(0.0, 2400.0));
        // Keys without a default and keys from a hidden tab do nothing.
        let unhandled = |k| {
            EngineEvent::KeyUnhandled(KeyEvent {
                key: k,
                modifiers: NO_MODS,
                repeat: false,
            })
        };
        assert!(
            !h.mgr
                .handle_event(a, epoch, unhandled(Key::Character('x')), h.now)
        );
        h.open("https://b.test/", OpenMode::Foreground);
        h.loaded();
        let home = unhandled(Key::Named(NamedKey::Home));
        assert!(!h.mgr.handle_event(a, epoch, home, h.now));
        assert_eq!(h.mgr.active().unwrap().scroll(), Point::ZERO);
    }

    #[test]
    fn dialog_round_trip_pending_and_cancel_on_close() {
        let mut h = harness();
        h.open("https://a.test/", OpenMode::Foreground);
        h.loaded();
        let (a, epoch_a) = h.active_ids();
        h.mgr.send_input(key_down(Key::Character('!')));
        h.pump_until(|m| m.dialog().is_some());
        let d = h.mgr.dialog_mut().unwrap();
        assert_eq!((d.title(), d.message()), ("a.test says", "name?"));
        assert_eq!(
            d.key(Key::Character('B'), NO_MODS, Some("B")),
            DialogInput::Edited
        );
        let DialogInput::Reply(reply) = d.key(Key::Named(NamedKey::Enter), NO_MODS, None) else {
            panic!("Enter answers");
        };
        h.mgr.answer_dialog(reply);
        assert!(h.mgr.dialog().is_none());
        h.pump_until(|m| m.active().unwrap().title() == "reply true Some(\"B\")");

        // A dialog of a hidden tab stays pending until the tab is shown.
        h.open("https://b.test/", OpenMode::Foreground);
        h.loaded();
        let alert = EngineEvent::Dialog(DialogRequest {
            kind: DialogKind::Alert,
            message: "hi".into(),
            default_text: String::new(),
        });
        assert!(!h.mgr.handle_event(a, epoch_a, alert.clone(), h.now));
        assert!(h.mgr.dialog().is_none());
        h.activate(0);
        assert_eq!(h.mgr.dialog().unwrap().kind(), DialogKind::Alert);
        // Closing the tab answers "cancelled" before shutting the engine down.
        h.mgr.close_tab(0, h.now);
        assert!(h.saw(a, &EngineCommand::Shutdown));
        let cmds = h.commands(a);
        let n = cmds.len();
        assert_eq!(
            cmds[n - 2..],
            [
                EngineCommand::DialogReply(DialogReply {
                    accepted: false,
                    text: None
                }),
                EngineCommand::Shutdown
            ]
        );

        // Navigating away drops the dialog (the engine cancels it), and a
        // dialog from the document being replaced is ignored.
        let (b, epoch_b) = h.active_ids();
        assert!(h.mgr.handle_event(b, epoch_b, alert.clone(), h.now));
        h.mgr.navigate(u("https://c.test/"));
        assert!(h.mgr.dialog().is_none());
        assert!(!h.mgr.handle_event(b, epoch_b, alert, h.now));
        assert!(h.mgr.dialog().is_none());
        h.loaded();
    }

    #[test]
    fn script_history_events() {
        let mut h = harness();
        h.open("https://a.test/", OpenMode::Foreground);
        h.loaded();
        let (id, epoch) = h.active_ids();
        let push = EngineEvent::HistoryUpdate {
            url: u("https://a.test/p1"),
            replace: false,
            state: Some("1".into()),
        };
        assert!(h.mgr.handle_event(id, epoch, push, h.now));
        let hosts = |h: &Harness| -> Vec<String> {
            let s = h.mgr.active().unwrap().session();
            s.entries()
                .iter()
                .map(|e| e.url.path().to_owned())
                .collect()
        };
        assert_eq!(hosts(&h), ["/", "/p1"]);
        let t = h.mgr.active().unwrap();
        assert_eq!(t.url().as_str(), "https://a.test/p1");
        assert_eq!(t.title(), "Title a.test", "same document, same title");
        assert!(!t.is_loading());
        let replace = EngineEvent::HistoryUpdate {
            url: u("https://a.test/p2"),
            replace: true,
            state: Some("2".into()),
        };
        h.mgr.handle_event(id, epoch, replace, h.now);
        assert_eq!(hosts(&h), ["/", "/p2"]);
        h.mgr
            .handle_event(id, epoch, EngineEvent::ScrollRestoration(true), h.now);
        let entry = h.mgr.active().unwrap().session().message();
        assert_eq!(entry.state.as_deref(), Some("2"));
        assert!(entry.manual_scroll);
        let navigations =
            |h: &Harness| h.count(id, |c| matches!(c, EngineCommand::Navigate { .. }));
        assert_eq!(navigations(&h), 1, "pushState/replaceState load nothing");

        // history.back() / go(n).
        h.mgr
            .handle_event(id, epoch, EngineEvent::HistoryTraverse(-1), h.now);
        assert_eq!(h.mgr.active().unwrap().session().index(), 0);
        assert!(h.saw(
            id,
            &EngineCommand::Navigate {
                url: u("https://a.test/"),
                kind: LoadKind::Traverse,
                post: None,
                initiator: lumen_common::net::Initiator::Browser,
            }
        ));
        h.loaded();
        h.mgr
            .handle_event(id, epoch, EngineEvent::HistoryTraverse(5), h.now);
        assert_eq!(navigations(&h), 2, "out of range: no-op");
        assert!(
            h.mgr
                .history()
                .entries()
                .iter()
                .any(|e| e.url == "https://a.test/p1"),
            "pushed URLs are visits"
        );

        // location.replace(): navigate in place of the current entry.
        let open = EngineEvent::OpenUrl {
            url: u("https://x.test/"),
            disposition: Disposition::CurrentTabReplace,
            post: None,
            initiator: lumen_common::net::Initiator::Browser,
        };
        h.mgr.handle_event(id, epoch, open, h.now);
        h.loaded();
        let t = h.mgr.active().unwrap();
        assert_eq!(t.url().as_str(), "https://x.test/");
        assert_eq!(hosts(&h), ["/", "/p2"]);
        assert_eq!(t.session().entries()[0].url.host_str(), Some("x.test"));
        assert_eq!(t.title(), "Title x.test");
    }

    #[test]
    fn console_lines() {
        let msg = ConsoleMessage {
            level: ConsoleLevel::Warn,
            text: "careful".into(),
            source: Some((u("https://a.test/app.js"), 12)),
        };
        assert_eq!(
            console_line(TabId(3), &msg),
            "[tab 3] warn: careful (https://a.test/app.js:12)"
        );
        let msg = ConsoleMessage {
            source: None,
            level: ConsoleLevel::Error,
            ..msg
        };
        assert_eq!(console_line(TabId(3), &msg), "[tab 3] error: careful");
    }

    fn post_data(len: usize) -> Arc<PostData> {
        Arc::new(PostData {
            content_type: "application/x-www-form-urlencoded".into(),
            body: vec![b'q'; len],
        })
    }

    fn nav(url: &str, kind: LoadKind, post: Option<&Arc<PostData>>) -> EngineCommand {
        EngineCommand::Navigate {
            url: u(url),
            kind,
            post: post.cloned(),
            initiator: lumen_common::net::Initiator::Browser,
        }
    }

    fn open_url(url: &str, disposition: Disposition, post: &Arc<PostData>) -> EngineEvent {
        EngineEvent::OpenUrl {
            url: u(url),
            disposition,
            post: Some(post.clone()),
            initiator: lumen_common::net::Initiator::Browser,
        }
    }

    impl Harness {
        /// Deliver `ev` as if the active tab's current engine sent it.
        fn inject(&mut self, ev: EngineEvent) -> bool {
            let t = self.mgr.active().unwrap();
            let (id, epoch) = (t.id(), t.epoch);
            self.mgr.handle_event(id, epoch, ev, self.now)
        }

        fn navigations(&self, tab: TabId) -> usize {
            std::thread::sleep(Duration::from_millis(50));
            self.commands(tab)
                .iter()
                .filter(|c| matches!(c, EngineCommand::Navigate { .. }))
                .count()
        }

        fn active_id(&self) -> TabId {
            self.mgr.active().unwrap().id()
        }
    }

    /// `navigation.navigate()` passes state to its own origin only, and only
    /// with that navigation.
    #[test]
    fn navigation_state_stays_with_its_navigation() {
        let page = "https://a.test/";
        let open = |url: &str| EngineEvent::OpenUrl {
            url: u(url),
            disposition: Disposition::CurrentTab,
            post: None,
            initiator: Initiator::of(&u(page)),
        };
        let state = |url: &str| EngineEvent::NavigationState {
            url: u(url),
            state: "1".into(),
        };
        let got = |h: &Harness| {
            let t = h.mgr.active().unwrap();
            t.session()
                .current()
                .nav
                .state
                .as_deref()
                .map(str::to_owned)
        };
        for (events, committed, want) in [
            (
                vec![state("https://a.test/x"), open("https://a.test/x")],
                "https://a.test/x",
                Some("1"),
            ),
            // Another navigation of the page's, or another origin's document.
            (
                vec![state("https://a.test/x"), open("https://a.test/y")],
                "https://a.test/y",
                None,
            ),
            (
                vec![state("https://b.test/"), open("https://b.test/")],
                "https://b.test/",
                None,
            ),
            // Redirected there.
            (
                vec![state("https://a.test/x"), open("https://a.test/x")],
                "https://b.test/",
                None,
            ),
        ] {
            let mut h = harness();
            h.open(page, OpenMode::Foreground);
            h.loaded();
            for event in events {
                if let EngineEvent::OpenUrl { url, .. } = &event {
                    let url = url.clone();
                    h.inject(event);
                    h.inject(EngineEvent::LoadStarted { url });
                } else {
                    h.inject(event);
                }
            }
            h.inject(EngineEvent::NavigationCommitted { url: u(committed) });
            assert_eq!(got(&h).as_deref(), want, "{committed}");
        }
    }

    /// One download without the user, then none until the user interacts
    /// with the page.
    #[test]
    fn automatic_downloads_are_limited() {
        let mut h = harness();
        h.open("https://a.test/", OpenMode::Foreground);
        h.loaded();
        let t = h.mgr.active().unwrap();
        let (id, epoch) = (t.id(), t.epoch);
        assert!(h.mgr.may_download(id, epoch, false));
        assert!(!h.mgr.may_download(id, epoch, false));
        assert!(h.mgr.may_download(id, epoch, true));
        assert!(!h.mgr.may_download(id, epoch, false));
        h.mgr.send_input(InputEvent::Text('x'));
        assert!(h.mgr.may_download(id, epoch, false));
        assert!(
            !h.mgr.may_download(id, epoch + 1, true),
            "a replaced engine"
        );
    }

    /// Going back to or reloading a page repeats the request of whoever
    /// opened it (`SameSite`, local files), never one of the user's own.
    #[test]
    fn history_and_reload_keep_the_initiator() {
        let mut h = harness();
        h.open("https://a.test/", OpenMode::Foreground);
        h.loaded();
        let tab = h.active_id();
        let from = |url: &str| Initiator::of(&u(url));
        let go = |url: &str, kind, initiator| EngineCommand::Navigate {
            url: u(url),
            kind,
            post: None,
            initiator,
        };
        let link = |url: &str| EngineEvent::OpenUrl {
            url: u(url),
            disposition: Disposition::CurrentTab,
            post: None,
            initiator: Initiator::of(&u("https://a.test/")),
        };
        h.mgr.send_input(key_down(Key::Character('x')));
        h.inject(link("https://b.test/"));
        h.loaded();
        h.mgr.back();
        h.loaded();
        assert!(h.saw(
            tab,
            &go("https://a.test/", LoadKind::Traverse, Initiator::Browser)
        ));
        h.mgr.forward();
        h.loaded();
        assert!(h.saw(
            tab,
            &go(
                "https://b.test/",
                LoadKind::Traverse,
                from("https://a.test/")
            )
        ));
        h.mgr.reload(LoadKind::Reload);
        h.loaded();
        assert!(h.saw(
            tab,
            &go("https://b.test/", LoadKind::Reload, from("https://a.test/"))
        ));
        // The page's own reload is its own request.
        h.inject(EngineEvent::HistoryTraverse(0));
        h.loaded();
        assert!(h.saw(
            tab,
            &go(
                "https://b.test/",
                LoadKind::ScriptReload,
                from("https://b.test/")
            )
        ));

        // Refused before anything happens.
        for url in [
            "file:///C:/x.html",
            "file://host/share/x",
            "about:settings",
            "data:text/html,x",
        ] {
            let before = h.navigations(tab);
            assert!(!h.inject(link(url)), "{url}");
            assert_eq!(h.navigations(tab), before, "{url}");
            assert_eq!(h.mgr.active().unwrap().url(), &u("https://b.test/"));
        }
    }

    #[test]
    fn open_url_post_navigates_with_the_body_for_every_disposition() {
        let mut h = harness();
        h.open("https://a.test/", OpenMode::Foreground);
        h.loaded();
        let a = h.active_id();
        let post = post_data(10);

        h.inject(open_url(
            "https://f.test/submit",
            Disposition::CurrentTab,
            &post,
        ));
        assert!(h.saw(
            a,
            &nav("https://f.test/submit", LoadKind::Normal, Some(&post))
        ));
        h.loaded();
        let entry = h.mgr.active().unwrap().session().current().clone();
        assert!(
            Arc::ptr_eq(entry.post.as_ref().unwrap(), &post),
            "kept, not copied"
        );

        h.inject(open_url(
            "https://r.test/",
            Disposition::CurrentTabReplace,
            &post,
        ));
        assert!(h.saw(a, &nav("https://r.test/", LoadKind::Normal, Some(&post))));
        h.loaded();

        h.inject(open_url(
            "https://fg.test/",
            Disposition::NewForegroundTab,
            &post,
        ));
        assert_eq!(h.mgr.active_index(), 1);
        let fg = h.active_id();
        assert!(h.saw(fg, &nav("https://fg.test/", LoadKind::Normal, Some(&post))));
        h.loaded();

        h.inject(open_url(
            "https://bg.test/",
            Disposition::NewBackgroundTab,
            &post,
        ));
        let bg = h.mgr.tabs()[2].id();
        assert!(h.mgr.tabs()[2].is_live());
        assert!(h.saw(bg, &nav("https://bg.test/", LoadKind::Normal, Some(&post))));

        // No free engine slot: the background tab posts when first shown.
        h.inject(open_url(
            "https://late.test/",
            Disposition::NewBackgroundTab,
            &post,
        ));
        let late = h.mgr.tabs()[2].id();
        assert!(!h.mgr.tabs()[2].is_live());
        h.activate(2);
        assert!(h.saw(
            late,
            &nav("https://late.test/", LoadKind::Normal, Some(&post))
        ));
    }

    #[test]
    fn resubmission_asks_on_reload_and_traversal() {
        let mut h = harness();
        h.open("https://a.test/", OpenMode::Foreground);
        h.loaded();
        let a = h.active_id();
        let post = post_data(100);
        h.inject(open_url("https://f.test/", Disposition::CurrentTab, &post));
        h.pump_until(|m| m.active().unwrap().url().as_str() == "https://f.test/");
        h.loaded();
        assert_eq!(h.navigations(a), 2);

        // Reload asks; Cancel stays (no navigation, the engine hears nothing).
        h.mgr.reload(LoadKind::Reload);
        let d = h.mgr.dialog().expect("resend confirm");
        assert_eq!(d.title(), "Resend form data?");
        assert!(d.can_cancel());
        assert_eq!(h.navigations(a), 2);
        h.mgr.answer_dialog(Dialog::cancel());
        assert!(h.mgr.dialog().is_none());
        assert_eq!(h.navigations(a), 2);
        assert!(
            !h.commands(a)
                .iter()
                .any(|c| matches!(c, EngineCommand::DialogReply(_))),
            "the shell's own confirm is not a page dialog"
        );

        // OK re-posts the kept body.
        h.mgr.reload(LoadKind::Reload);
        let ok = h.mgr.dialog().unwrap().accept();
        h.mgr.answer_dialog(ok);
        assert!(h.saw(a, &nav("https://f.test/", LoadKind::Reload, Some(&post))));
        h.loaded();

        // Back onto a GET entry: no question; forward onto the POST asks.
        h.mgr.back();
        assert!(h.mgr.dialog().is_none());
        assert!(h.saw(a, &nav("https://a.test/", LoadKind::Normal, None)));
        h.loaded();
        h.mgr.forward();
        assert!(h.mgr.dialog().is_some());
        assert_eq!(
            h.mgr.active().unwrap().session().index(),
            0,
            "not moved yet"
        );
        h.mgr.answer_dialog(Dialog::cancel());
        assert_eq!(h.mgr.active().unwrap().url().as_str(), "https://a.test/");
        h.mgr.forward();
        let ok = h.mgr.dialog().unwrap().accept();
        h.mgr.answer_dialog(ok);
        assert_eq!(h.mgr.active().unwrap().session().index(), 1);
        assert!(h.saw(a, &nav("https://f.test/", LoadKind::Normal, Some(&post))));
        h.loaded();

        // replaceState on the result page drops the body (the usual
        // "no resubmission prompt" trick).
        h.inject(EngineEvent::HistoryUpdate {
            url: u("https://f.test/done"),
            replace: true,
            state: None,
        });
        h.mgr.reload(LoadKind::Reload);
        assert!(h.mgr.dialog().is_none());
    }

    #[test]
    fn large_bodies_are_not_kept_and_respawned_tabs_load_with_get() {
        let mut h = harness();
        h.open("https://a.test/", OpenMode::Foreground);
        h.loaded();
        let a = h.active_id();
        let big = post_data(crate::session::MAX_KEPT_POST + 1);
        h.inject(open_url("https://big.test/", Disposition::CurrentTab, &big));
        assert!(
            h.saw(a, &nav("https://big.test/", LoadKind::Normal, Some(&big))),
            "sent anyway"
        );
        h.loaded();
        assert_eq!(h.mgr.active().unwrap().session().current().post, None);
        h.mgr.reload(LoadKind::Reload);
        assert!(h.mgr.dialog().is_none(), "nothing to resend");
        assert!(h.saw(a, &nav("https://big.test/", LoadKind::Reload, None)));
        h.loaded();

        let small = post_data(10);
        h.inject(open_url("https://g.test/", Disposition::CurrentTab, &small));
        h.pump_until(|m| m.active().unwrap().url().as_str() == "https://g.test/");
        h.loaded();
        for i in 1..4 {
            h.open(&format!("https://t{i}.test/"), OpenMode::Foreground);
            h.loaded();
        }
        assert!(!h.mgr.tabs()[0].is_live(), "discarded");
        h.activate(0);
        assert!(
            h.saw(a, &nav("https://g.test/", LoadKind::Traverse, None)),
            "GET"
        );
        h.loaded();
        assert_eq!(h.mgr.active().unwrap().session().current().post, None);
        h.mgr.reload(LoadKind::Reload);
        assert!(h.mgr.dialog().is_none());
    }

    #[test]
    fn clipboard_copy_and_paste_round_trip() {
        let mut h = harness();
        h.open("https://a.test/", OpenMode::Foreground);
        h.loaded();
        let a = h.active_id();
        assert!(!h.inject(EngineEvent::SetClipboard("copied".into())));
        assert_eq!(*h.clipboard.copied.lock().unwrap(), ["copied"]);
        *h.clipboard.content.lock().unwrap() = Some("line 1\r\nline 2\n".into());
        h.inject(EngineEvent::RequestPaste);
        assert!(h.saw(a, &EngineCommand::Paste("line 1\r\nline 2\n".into())));
        *h.clipboard.content.lock().unwrap() = None;
        h.inject(EngineEvent::RequestPaste);
        assert!(
            h.saw(a, &EngineCommand::Paste(String::new())),
            "empty clipboard"
        );
    }

    fn select_popup() -> EngineEvent {
        let item = |label: &str| lumen_common::msg::SelectPopupItem {
            label: label.into(),
            group: false,
            indented: false,
            enabled: true,
        };
        EngineEvent::SelectPopup(Some(lumen_common::msg::SelectPopup {
            anchor: lumen_common::Rect::new(10.0, 10.0, 100.0, 20.0),
            items: vec![item("one"), item("two")],
            selected: Some(0),
            font_size: 13.0,
        }))
    }

    fn bubble_event() -> EngineEvent {
        EngineEvent::ValidationMessage(Some(lumen_common::msg::ValidationMessage {
            anchor: lumen_common::Rect::new(10.0, 10.0, 100.0, 20.0),
            text: "Please fill out this field.".into(),
        }))
    }

    #[test]
    fn select_popup_reply_and_dismissal() {
        let mut h = harness();
        h.open("https://a.test/", OpenMode::Foreground);
        h.loaded();
        let a = h.active_id();
        assert!(h.inject(select_popup()));
        assert_eq!(h.mgr.popup().unwrap().highlighted(), Some(0));
        h.mgr.answer_popup(Some(1));
        let picked = EngineCommand::SelectPopupReply {
            index: Some(1),
            click: true,
        };
        assert!(h.saw(a, &picked));
        assert!(h.mgr.popup().is_none());
        assert!(!h.mgr.close_popup(), "nothing open");
        // The page closes it.
        h.inject(select_popup());
        assert!(h.inject(EngineEvent::SelectPopup(None)));
        assert!(h.mgr.popup().is_none());
        let closed = EngineCommand::SelectPopupReply {
            index: None,
            click: false,
        };
        // (The engine's thread logs its commands.)
        let closed_times = |h: &Harness, count: usize| {
            let deadline = Instant::now() + Duration::from_secs(5);
            let got = || h.commands(a).iter().filter(|c| **c == closed).count();
            while got() < count && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(got(), count);
        };
        closed_times(&h, 1);
        // A user scroll and a tab switch dismiss it.
        h.inject(select_popup());
        assert!(h.mgr.scroll_by(0.0, 100.0));
        assert!(h.mgr.popup().is_none());
        closed_times(&h, 2);
        h.inject(select_popup());
        h.open("https://b.test/", OpenMode::Foreground);
        h.loaded();
        closed_times(&h, 3);
        h.activate(0);
        assert!(h.mgr.popup().is_none(), "not reopened");
    }

    #[test]
    fn validation_bubble_and_caret_state_lifecycle() {
        let mut h = harness();
        h.open("https://a.test/", OpenMode::Foreground);
        h.loaded();
        assert!(h.inject(bubble_event()));
        assert!(h.mgr.bubble().is_some());
        assert!(!h.mgr.expire_bubble(h.now + Duration::from_millis(4_900)));
        assert!(h.mgr.expire_bubble(h.now + crate::bubble::TIMEOUT));
        assert!(h.mgr.bubble().is_none());
        // Hidden by the next key/mouse input, scroll, `None`.
        h.inject(bubble_event());
        h.mgr.send_input(InputEvent::MouseMove {
            pos: Point::new(1.0, 1.0),
        });
        assert!(h.mgr.bubble().is_some(), "moving the pointer keeps it");
        h.mgr.send_input(key_down(Key::Character('x')));
        assert!(h.mgr.bubble().is_none());
        h.inject(bubble_event());
        h.mgr.scroll_by(0.0, 50.0);
        assert!(h.mgr.bubble().is_none());
        h.inject(bubble_event());
        assert!(h.inject(EngineEvent::ValidationMessage(None)));
        assert!(h.mgr.bubble().is_none());

        // Caret state belongs to the document.
        let state = TextInputState {
            caret: lumen_common::Rect::new(20.0, 10.0, 1.0, 16.0),
            color: lumen_common::style::Color::BLACK,
            clip: lumen_common::Rect::new(10.0, 8.0, 100.0, 20.0),
            show_caret: true,
            password: false,
        };
        h.inject(EngineEvent::TextInput(Some(state)));
        assert_eq!(h.mgr.text_input(), Some(&state));
        h.inject(bubble_event());
        h.mgr.navigate(u("https://b.test/"));
        assert!(h.mgr.bubble().is_none(), "navigation hides it");
        h.loaded();
        assert_eq!(h.mgr.text_input(), None, "a new document has no focus");
        h.inject(EngineEvent::TextInput(Some(state)));
        h.mgr.navigate(u("https://c.test/"));
        h.inject(EngineEvent::LoadStarted {
            url: u("https://c.test/"),
        });
        h.inject(EngineEvent::LoadFailed {
            url: u("https://c.test/"),
            error: Error::Timeout,
        });
        assert_eq!(h.mgr.text_input(), None, "nor has an error page");
    }

    #[test]
    fn pinned_tabs_stay_in_front_and_come_back() {
        let mut h = harness();
        for url in ["https://a.test/", "https://b.test/", "https://c.test/"] {
            h.mgr.open_tab(u(url), OpenMode::Foreground, None, h.now);
        }
        let id = h.mgr.tabs()[2].id();
        h.mgr.pin(2, true);
        assert_eq!((h.mgr.tabs()[0].id(), h.mgr.active_index()), (id, 0));
        assert!(!h.mgr.move_tab(0, 2, None) && !h.mgr.move_tab(1, 0, None));
        assert_eq!(
            h.mgr
                .open_tab(u("https://d.test/"), OpenMode::Background, Some(0), h.now),
            1
        );
        let session = SavedSession {
            active: 2,
            ..h.mgr.saved()
        };
        let mut other = harness();
        other.mgr.open_session(session, Vec::new(), h.now);
        assert_eq!(other.mgr.pins(), 1);
        assert_eq!(other.mgr.tabs()[0].url().as_str(), "https://c.test/");
        h.mgr.pin(0, false);
        assert_eq!((h.mgr.pins(), h.mgr.active_index()), (0, 0));
    }

    #[test]
    fn moving_tabs_keeps_the_active_tab() {
        let mut h = harness();
        h.open("https://a.test/", OpenMode::Foreground);
        h.open("https://b.test/", OpenMode::Background);
        h.open("https://c.test/", OpenMode::Background);
        h.activate(1);
        // Ctrl+Shift+PageDown on b: b moves right, stays active.
        assert!(h.mgr.move_tab(1, 2, None));
        assert_eq!(h.hosts(), ["a.test", "c.test", "b.test"]);
        assert_eq!(h.mgr.active_index(), 2);
        assert!(!h.mgr.move_tab(2, 5, None), "clamped to the last position");
        // Dragging a (inactive) to the end shifts the active index left.
        assert!(h.mgr.move_tab(0, 2, None));
        assert_eq!(h.hosts(), ["c.test", "b.test", "a.test"]);
        assert_eq!(h.mgr.active().unwrap().url().as_str(), "https://b.test/");
        assert!(!h.mgr.move_tab(3, 0, None), "no such tab");
    }

    /// `a b [c d] (e f) g`: groups in brackets, folded ones round, the tab in
    /// front marked.
    fn strip(m: &TabManager) -> String {
        let mut out = String::new();
        for (i, t) in m.tabs().iter().enumerate() {
            let groups = m.groups();
            let of = groups.iter().find(|(_, r)| r.contains(&i));
            if let Some((g, r)) = of
                && r.start == i
            {
                out.push(if g.folded { '(' } else { '[' });
            }
            if i == m.active_index() {
                out.push('*');
            }
            let host = t.url().host_str().unwrap_or("new");
            out.push_str(host.strip_suffix(".test").unwrap_or(host));
            if let Some((g, r)) = of
                && r.end == i + 1
            {
                out.push(if g.folded { ')' } else { ']' });
            }
            out.push(' ');
        }
        out.trim_end().to_owned()
    }

    fn with_tabs(names: &str) -> Harness {
        let mut h = harness();
        for (i, name) in names.chars().enumerate() {
            let mode = match i {
                0 => OpenMode::Foreground,
                _ => OpenMode::Background,
            };
            h.open(&format!("https://{name}.test/"), mode);
        }
        h
    }

    /// `b c` of `a b c d e f` in a group.
    fn grouped() -> (Harness, GroupId) {
        let mut h = with_tabs("abcdef");
        let id = h.mgr.new_group(1).unwrap();
        h.mgr.add_to_group(2, id);
        assert_eq!(strip(&h.mgr), "*a [b c] d e f");
        (h, id)
    }

    #[test]
    fn tabs_come_into_groups_and_out() {
        let (mut h, id) = grouped();
        // From both sides, to its end.
        h.mgr.add_to_group(4, id);
        h.mgr.add_to_group(0, id);
        assert_eq!(strip(&h.mgr), "[b c e *a] d f");
        // Out of its middle: behind it. Into a new one from there.
        h.mgr.ungroup_tab(1);
        assert_eq!(strip(&h.mgr), "[b e *a] c d f");
        let other = h.mgr.new_group(1).unwrap();
        assert_eq!(strip(&h.mgr), "[b *a] [e] c d f");
        assert_ne!(
            h.mgr.group(id).unwrap().color,
            h.mgr.group(other).unwrap().color
        );
        // A pinned tab is in none; a group without tabs is gone.
        h.mgr.pin(2, true);
        assert_eq!(strip(&h.mgr), "e [b *a] c d f");
        assert!(h.mgr.group(other).is_none());
        h.mgr.ungroup(id);
        assert_eq!(strip(&h.mgr), "e b *a c d f");
        assert!(h.mgr.groups().is_empty());
        // What is named goes by its name, others by their tabs.
        let id = h.mgr.new_group(1).unwrap();
        h.mgr.add_to_group(2, id);
        assert_eq!(h.mgr.group_label(id), "b.test and 1 more");
        h.mgr.set_group(id, "Trip", GroupColor::Pink);
        assert_eq!(h.mgr.group_label(id), "Trip");
    }

    #[test]
    fn new_tabs_join_the_group_they_are_opened_in() {
        let (mut h, id) = grouped();
        h.open("https://x.test/", OpenMode::Background);
        assert_eq!(strip(&h.mgr), "*a [b c] d e f x");
        h.activate(2);
        // A link of c, a copy of it, a new tab in the group.
        let site = site("https://c.test/");
        h.mgr
            .open_link(u("https://l.test/"), site, Sandbox::NONE, h.now);
        h.mgr.duplicate(2, h.now);
        h.mgr.open_in_group(id, h.now);
        assert_eq!(strip(&h.mgr), "a [b c c l *new] d e f x");
        // A link of a tab outside goes to the end, as ever.
        h.activate(0);
        let site = self::site("https://a.test/");
        h.mgr
            .open_link(u("https://m.test/"), site, Sandbox::NONE, h.now);
        assert_eq!(strip(&h.mgr), "*a [b c c l new] d e f x m");
        // A page's own new tab stands beside it.
        h.activate(5);
        let to_b = h.mgr.tabs()[1].id();
        h.mgr.close_tab(5, h.now);
        assert!(h.mgr.has_tab(to_b));
        h.activate(4);
        h.loaded();
        let event = page_opens(
            "https://p.test/",
            Disposition::NewForegroundTab,
            "https://l.test",
        );
        page_event(&mut h, 4, event);
        assert!(strip(&h.mgr).contains("p] d"), "{}", strip(&h.mgr));
    }

    #[test]
    fn a_folded_group_is_passed_over() {
        let (mut h, id) = grouped();
        h.activate(2);
        // The tab in front goes to the next one outside.
        h.mgr.fold(id, true, h.now);
        assert_eq!(strip(&h.mgr), "a (b c) *d e f");
        assert_eq!(h.mgr.shown_tab(1), Some(3));
        assert_eq!(h.mgr.last_shown_tab(), Some(5));
        // Closing the last one behind it leads past it.
        for _ in 0..3 {
            h.mgr.close_tab(3, h.now);
        }
        assert_eq!(strip(&h.mgr), "*a (b c)");
        // Going to one of its tabs shows them.
        h.activate(1);
        assert_eq!(strip(&h.mgr), "a [*b c]");
        h.mgr.fold(id, true, h.now);
        h.mgr.close_tab(0, h.now);
        assert_eq!(strip(&h.mgr), "[*b c]", "somebody has to be in front");
        // Nothing outside is left: a new tab.
        h.mgr.fold(id, true, h.now);
        assert_eq!(strip(&h.mgr), "(b c) *new");
    }

    #[test]
    fn the_keyboard_moves_tabs_through_groups() {
        let (mut h, id) = grouped();
        let mut steps = |from: usize, right, n: usize| {
            let tab = h.mgr.tabs()[from].id();
            let mut seen = Vec::new();
            for _ in 0..n {
                let at = h.mgr.tabs().iter().position(|t| t.id() == tab).unwrap();
                h.mgr.step_tab(at, right);
                seen.push(strip(&h.mgr));
            }
            seen
        };
        assert_eq!(
            steps(0, true, 5),
            [
                "[*a b c] d e f",
                "[b *a c] d e f",
                "[b c *a] d e f",
                "[b c] *a d e f",
                "[b c] d *a e f",
            ]
        );
        assert_eq!(
            steps(2, false, 4),
            [
                "[b c d] *a e f",
                "[b d c] *a e f",
                "[d b c] *a e f",
                "d [b c] *a e f",
            ]
        );
        h.mgr.fold(id, true, h.now);
        assert!(h.mgr.step_tab(3, false));
        assert_eq!(strip(&h.mgr), "d *a (b c) e f");
        assert!(h.mgr.step_tab(1, true));
        assert_eq!(strip(&h.mgr), "d (b c) *a e f");
        // Groups over groups.
        let other = h.mgr.new_group(4).unwrap();
        assert!(h.mgr.step_group(id, true));
        assert!(h.mgr.step_group(id, true));
        assert_eq!(strip(&h.mgr), "d *a [e] (b c) f");
        assert!(h.mgr.step_group(other, false));
        assert_eq!(strip(&h.mgr), "d [e] *a (b c) f");
        assert!(h.mgr.step_group(other, false));
        assert!(!h.mgr.step_group(other, false));
    }

    #[test]
    fn dragging_keeps_groups_together() {
        let (mut h, id) = grouped();
        // Into it, within it, out of it at its edge.
        assert!(h.mgr.move_tab(4, 2, Some(id)));
        assert_eq!(strip(&h.mgr), "*a [b e c] d f");
        assert!(h.mgr.move_tab(3, 3, None));
        assert_eq!(strip(&h.mgr), "*a [b e] c d f");
        // Nobody stands between two of its tabs without being one.
        assert!(h.mgr.move_tab(5, 2, None));
        assert_eq!(strip(&h.mgr), "*a [b f e] c d");
        // The group as one, never into another.
        let other = h.mgr.new_group(4).unwrap();
        h.mgr.add_to_group(5, other);
        assert_eq!(strip(&h.mgr), "*a [b f e] [c d]");
        assert!(h.mgr.move_group(id, 2));
        assert_eq!(strip(&h.mgr), "*a [c d] [b f e]");
        assert!(h.mgr.move_group(other, 99));
        assert!(h.mgr.move_group(other, 0));
        assert_eq!(strip(&h.mgr), "[c d] *a [b f e]");
        // Pinned tabs stay in front of everything.
        h.mgr.pin(2, true);
        assert!(!h.mgr.move_group(other, 0));
        assert_eq!(strip(&h.mgr), "*a [c d] [b f e]");
    }

    #[test]
    fn groups_come_back_from_disk_and_from_closing() {
        let (mut h, id) = grouped();
        h.mgr.set_group(id, "Trip", GroupColor::Green);
        h.mgr.fold(id, true, h.now);
        let saved = h.mgr.saved();
        assert_eq!(saved.groups.len(), 1);
        let mut other = harness();
        other.mgr.open_session(saved.clone(), Vec::new(), h.now);
        assert_eq!(strip(&other.mgr), "*a (b c) d e f");
        let found = other.mgr.groups()[0].0.clone();
        assert_eq!(
            (found.name.as_str(), found.color),
            ("Trip", GroupColor::Green)
        );
        assert_eq!(other.mgr.saved(), saved);
        // The tab in front was in it: it opens. Numbers that fit nothing and
        // tabs that stand apart do no harm.
        let mut odd = saved;
        odd.active = 1;
        odd.tabs[4].group = Some(0);
        odd.tabs[5].group = Some(7);
        let mut other = harness();
        other.mgr.open_session(odd, Vec::new(), h.now);
        assert_eq!(strip(&other.mgr), "a [*b c] d e f");

        // A closed tab goes back into its group, even if that is gone.
        h.mgr.fold(id, false, h.now);
        h.mgr.close_tab(1, h.now);
        h.mgr.reopen_closed(h.now);
        assert_eq!(strip(&h.mgr), "a [*b c] d e f");
        h.mgr.close_tab(1, h.now);
        h.mgr.close_tab(1, h.now);
        assert!(h.mgr.groups().is_empty());
        h.mgr.reopen_closed(h.now);
        h.mgr.reopen_closed(h.now);
        assert_eq!(strip(&h.mgr), "a [*b c] d e f");
        assert_eq!(h.mgr.groups()[0].0.name, "Trip");
        // So does a closed window.
        let closed = h.mgr.as_closed(h.now).unwrap();
        let mut other = harness();
        other.mgr.reopen_window(closed, h.now);
        assert_eq!(strip(&other.mgr), "a [*b c] d e f");
    }

    #[test]
    fn a_group_moves_to_another_window_with_its_engines() {
        let (mut h, id) = grouped();
        h.activate(2);
        h.loaded();
        let spawns = h.spawner.spawns.load(Ordering::SeqCst);
        let moving = h.mgr.take_group(id, h.now).unwrap();
        assert_eq!(strip(&h.mgr), "a *d e f");
        let taken = h.spawner.spawns.load(Ordering::SeqCst);
        assert!(taken <= spawns + 1, "only the one in front loads");
        let mut other = with_tabs("xy");
        let inner = other.mgr.new_group(0).unwrap();
        other.mgr.add_to_group(1, inner);
        // (Not into the middle of a group there.)
        other.mgr.adopt_group(moving, Some(1), h.now);
        assert_eq!(strip(&other.mgr), "[x y] [b *c]");
        // A window may give its last tabs away.
        let moving = other.mgr.take_group(id, h.now).unwrap();
        let rest = other.mgr.take_group(inner, h.now).unwrap();
        assert!(other.mgr.tabs().is_empty());
        let mut empty = harness();
        empty.mgr.adopt_group(rest, None, h.now);
        empty.mgr.adopt_group(moving, Some(0), h.now);
        assert_eq!(strip(&empty.mgr), "[b *c] [x y]");
    }

    #[test]
    fn folded_tabs_sleep_unless_they_are_needed() {
        let (mut h, id) = grouped();
        h.mgr.set_discard_policy(Live::AtMost(6), Duration::MAX);
        for i in [1, 2, 0] {
            h.activate(i);
            h.loaded();
        }
        let b = h.mgr.tabs()[1].id();
        h.activate(1);
        h.inject(EngineEvent::AudioPlaying(true));
        h.activate(0);
        h.mgr.fold(id, true, h.now);
        let at = h.mgr.tick(h.now).expect("looks again");
        assert!(at <= h.now + discard::FOLDED);
        h.now += discard::FOLDED + Duration::from_secs(1);
        h.mgr.tick(h.now);
        let live: Vec<bool> = h.mgr.tabs()[1..3].iter().map(Tab::is_live).collect();
        assert_eq!(live, [true, false], "b plays, c sleeps");
        assert!(h.mgr.has_tab(b));
    }

    #[test]
    fn detached_tabs_move_to_another_window_with_their_engine() {
        let mut h = harness();
        h.open("https://a.test/", OpenMode::Foreground);
        h.open("https://b.test/", OpenMode::Foreground);
        h.loaded();
        let b = h.mgr.active().unwrap().id();
        let spawns = h.spawner.spawns.load(Ordering::SeqCst);
        let (tx, _rx) = mpsc::channel();
        let deliver: Deliver = Arc::new(move |tab, epoch, ev| {
            let _ = tx.send((tab, epoch, ev));
        });
        let mut other = TabManager::new(
            h.spawner.clone(),
            deliver,
            h.mgr.shared_history(),
            h.clipboard.clone(),
            Size::new(640.0, 480.0),
            1.0,
        );
        h.now += Duration::from_secs(1);
        let tab = h.mgr.detach_tab(1, h.now).expect("b detaches");
        assert_eq!(h.hosts(), ["a.test"]);
        assert_eq!(h.mgr.active_index(), 0);
        assert!(
            h.mgr.detach_tab(0, h.now).is_none(),
            "a window's only tab stays"
        );
        other.adopt_tab(tab, None, h.now);
        assert!(other.has_tab(b) && !h.mgr.has_tab(b));
        assert_eq!(
            h.spawner.spawns.load(Ordering::SeqCst),
            spawns,
            "the engine moved along, nothing respawned"
        );
        assert!(h.saw(
            b,
            &EngineCommand::Resize {
                viewport: Size::new(640.0, 480.0),
                scale: 1.0
            }
        ));
        // Ids stay unique across windows sharing the counter.
        let idx = other.open_tab(u("https://c.test/"), OpenMode::Background, None, h.now);
        let c = other.tabs()[idx].id();
        h.open("https://d.test/", OpenMode::Background);
        assert!(h.mgr.tabs().iter().all(|t| t.id() != c && t.id() != b));
    }
}
