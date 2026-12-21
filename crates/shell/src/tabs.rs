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

use std::cell::{Cell, Ref, RefCell, RefMut};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use lumen_common::msg::{
    ConsoleLevel, ConsoleMessage, DialogReply, Disposition, EngineCommand, EngineEvent, EventSink,
    Frame, InputEvent, KeyEvent, LoadKind, PostData, TabId, TabMemory, TabSpawner, TextInputState,
};
use lumen_common::style::{ColorScheme, Cursor};
use lumen_common::{Error, Point, Size, Url};

use crate::bubble::Bubble;
use crate::clipboard::Clipboard;
use crate::dialog::Dialog;
use crate::discard::{self, HIDDEN_TIMEOUT, MAX_LIVE, TabActivity};
use crate::find::FindBar;
use crate::history::GlobalHistory;
use crate::keys::{self, Scroll};
use crate::omnibox::NEW_TAB_URL;
use crate::popup::Popup;
use crate::session::SessionHistory;

/// Delivers an engine event tagged with the tab and the engine *epoch* (one
/// per spawn), so events from a discarded engine can be told apart from its
/// successor's. Called on engine threads; must not block.
pub type Deliver = Arc<dyn Fn(TabId, u64, EngineEvent) + Send + Sync>;

/// Global history shared by the windows of one profile (every normal
/// window; an incognito profile has its own in-memory one).
pub type SharedHistory = Rc<RefCell<GlobalHistory>>;

/// The next tab id, shared by every window's [`TabManager`] so ids are
/// unique process-wide (engine events are routed to windows by tab id).
pub type TabIds = Rc<Cell<u64>>;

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

/// A navigation waiting for the user to confirm "Resend form data?".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Resend {
    /// Reload the current entry (`history.go(0)` too).
    Reload(LoadKind),
    /// Move `delta` entries (back/forward) onto an entry with a kept body.
    Traverse(i32),
}

/// One tab. While live it owns an engine command channel; the rest is the
/// snapshot that survives discarding.
#[derive(Debug)]
pub struct Tab {
    id: TabId,
    engine: Option<Sender<EngineCommand>>,
    epoch: u64,
    session: SessionHistory,
    title: String,
    loading: bool,
    /// The engine reported audible playback (`EngineEvent::AudioPlaying`).
    audible: bool,
    /// Only the visible tab keeps its display list.
    frame: Option<Frame>,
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
    /// The current session entry was appended by the navigation in flight
    /// (dropped again when that navigation becomes a download).
    pending_entry: bool,
    /// `dialog` is the shell's "Resend form data?" confirm for this.
    resend: Option<Resend>,
    /// Body for the first load of a tab opened by a POST submission that
    /// could not load yet (background tab without a free engine slot).
    deferred_post: Option<Arc<PostData>>,
    /// The current document is one of the shell's own `about:` pages
    /// (committed with an `about:` URL), so its `OpenUrl`s may reach
    /// privileged handlers (settings, imports; PLAN.md §10.5). Decided at
    /// commit: `pushState` cannot change it, and a document's events are
    /// ordered before the next document's commit.
    internal: bool,
    /// Last `EngineEvent::Memory` of the current engine (phase 4).
    memory: Option<TabMemory>,
    /// Opened by `window.open`: the opener tab and this window's handle
    /// there, and the opener's origin (`window.opener` in every engine
    /// this tab spawns).
    opener: Option<(TabId, u32)>,
    opener_origin: Option<String>,
    /// Windows this tab opened, by handle.
    popups: Vec<(u32, TabId)>,
    /// The current document is the built-in PDF viewer
    /// (`EngineEvent::PdfViewer`): Ctrl+wheel zooms the PDF.
    pdf_viewer: bool,
}

impl Tab {
    fn new(id: TabId, url: Url, now: Instant) -> Tab {
        Tab {
            id,
            engine: None,
            epoch: 0,
            session: SessionHistory::new(url),
            title: String::new(),
            loading: false,
            audible: false,
            frame: None,
            scroll: Point::ZERO,
            pending_scroll: None,
            awaiting_first_frame: false,
            hovered_link: None,
            cursor: Cursor::Auto,
            last_used: now,
            hidden_since: Some(now),
            sent_viewport: None,
            nav_target: None,
            accepting: true,
            pending_visit: None,
            dialog: None,
            sent_focus: None,
            sent_scroll: None,
            text_input: None,
            popup: None,
            bubble: None,
            find: FindBar::default(),
            committed: false,
            pending_entry: false,
            resend: None,
            deferred_post: None,
            internal: false,
            memory: None,
            opener: None,
            opener_origin: None,
            popups: Vec::new(),
            pdf_viewer: false,
        }
    }

    pub fn id(&self) -> TabId {
        self.id
    }

    /// The current document is the built-in PDF viewer.
    pub fn pdf_viewer(&self) -> bool {
        self.pdf_viewer
    }

    pub fn url(&self) -> &Url {
        &self.session.current().url
    }

    #[cfg(test)]
    pub fn title(&self) -> &str {
        &self.title
    }

    /// Whether the engine reported audible playback (tab-strip speaker).
    pub fn audible(&self) -> bool {
        self.audible
    }

    /// Title for the tab strip / window: page title, else URL, else "New Tab".
    pub fn display_title(&self) -> &str {
        if self.url().scheme() == "view-source" {
            // Like Chrome: a source view is titled by its URL.
            self.url().as_str()
        } else if !self.title.is_empty() {
            &self.title
        } else if self.url().as_str() == NEW_TAB_URL {
            "New Tab"
        } else {
            self.url().as_str()
        }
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

    fn send(&mut self, cmd: EngineCommand) {
        if let Some(tx) = &self.engine
            && tx.send(cmd).is_err()
        {
            // Engine thread is gone; respawn on next use.
            self.engine = None;
            self.loading = false;
        }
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

/// Owns all tabs. Indices refer to tab-strip order.
pub struct TabManager {
    spawner: Arc<dyn TabSpawner>,
    deliver: Deliver,
    tabs: Vec<Tab>,
    active: usize,
    next_tab_id: TabIds,
    next_epoch: u64,
    viewport: Size,
    scale: f32,
    history: SharedHistory,
    max_live: usize,
    hidden_timeout: Duration,
    /// The window's page area has keyboard focus (window focused, omnibox not).
    page_focus: bool,
    /// OS light/dark preference, sent to every engine.
    color_scheme: ColorScheme,
    /// Copy for `SetClipboard`, read (on a helper thread) for `RequestPaste`.
    clipboard: Arc<dyn Clipboard>,
    /// Recently closed tabs, oldest first (Ctrl+Shift+T pops the last).
    closed: Vec<ClosedTab>,
    /// Hands the history to `about:history` right before such a page loads
    /// (it renders on the tab thread from that copy).
    history_sink: Option<HistorySink>,
}

/// See [`TabManager::set_history_sink`].
type HistorySink = Box<dyn Fn(&GlobalHistory)>;

/// Closed tabs remembered for Ctrl+Shift+T.
const MAX_CLOSED: usize = 10;

/// A closed tab: its back/forward history and where it was in the strip.
struct ClosedTab {
    session: SessionHistory,
    index: usize,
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
            spawner,
            deliver,
            tabs: Vec::new(),
            active: 0,
            next_tab_id: Rc::new(Cell::new(1)),
            next_epoch: 1,
            viewport,
            scale,
            history,
            max_live: MAX_LIVE,
            hidden_timeout: HIDDEN_TIMEOUT,
            page_focus: false,
            color_scheme: ColorScheme::Light,
            clipboard,
            closed: Vec::new(),
            history_sink: None,
        }
    }

    /// Take tab ids from `ids` (shared with other windows' managers).
    pub fn with_tab_ids(mut self, ids: TabIds) -> TabManager {
        self.next_tab_id = ids;
        self
    }

    /// The id counter, for another window's manager.
    #[cfg(test)]
    pub fn tab_ids(&self) -> TabIds {
        Rc::clone(&self.next_tab_id)
    }

    fn alloc_id(&mut self) -> TabId {
        let id = self.next_tab_id.get();
        self.next_tab_id.set(id + 1);
        TabId(id)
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
        self.open_tab_with(url, mode, position, now, None)
    }

    /// [`TabManager::open_tab`] for a navigation that may be a POST.
    fn open_tab_with(
        &mut self,
        url: Url,
        mode: OpenMode,
        position: Option<usize>,
        now: Instant,
        post: Option<Arc<PostData>>,
    ) -> usize {
        let id = self.alloc_id();
        let mut tab = Tab::new(id, url, now);
        tab.deferred_post = post;
        self.insert_tab(tab, mode, position, now)
    }

    /// Ctrl+Shift+T: reopen the most recently closed tab (with its
    /// back/forward history) where it was, in the foreground; whether one
    /// was left.
    pub fn reopen_closed(&mut self, now: Instant) -> bool {
        let Some(closed) = self.closed.pop() else {
            return false;
        };
        let id = self.alloc_id();
        let mut tab = Tab::new(id, closed.session.current().url.clone(), now);
        tab.session = closed.session;
        self.insert_tab(tab, OpenMode::Foreground, Some(closed.index), now);
        true
    }

    /// Insert `tab` at `position` (default: end) and return its index.
    fn insert_tab(
        &mut self,
        tab: Tab,
        mode: OpenMode,
        position: Option<usize>,
        now: Instant,
    ) -> usize {
        let idx = position.unwrap_or(self.tabs.len()).min(self.tabs.len());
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
                if self.live_count() < self.max_live {
                    let post = self.tabs[idx].deferred_post.take();
                    self.load_current(idx, LoadKind::Normal, None, post);
                }
            }
        }
        idx
    }

    /// Ctrl+Shift+PageUp/PageDown and tab dragging: move tab `from` to
    /// strip position `to` (clamped); the same tab stays active. Whether
    /// anything moved.
    pub fn move_tab(&mut self, from: usize, to: usize) -> bool {
        let to = to.min(self.tabs.len().saturating_sub(1));
        if from >= self.tabs.len() || from == to {
            return false;
        }
        let active = self.tabs[self.active].id;
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        self.active = self.tabs.iter().position(|t| t.id == active).unwrap_or(0);
        true
    }

    /// Take tab `idx` out of this window, engine and all, to move it into
    /// another one ([`TabManager::adopt_tab`]); the neighbour becomes active
    /// as when closing it. `None` for the window's only tab (the window
    /// itself would move) or a bad index. Its `window.open` links are cut
    /// (they only route within one window).
    pub fn detach_tab(&mut self, idx: usize, now: Instant) -> Option<Tab> {
        if idx >= self.tabs.len() || self.tabs.len() < 2 {
            return None;
        }
        self.unlink_windows(idx);
        if idx == self.active {
            self.hide(idx, now);
        }
        let tab = self.tabs.remove(idx);
        if idx < self.active {
            self.active -= 1;
        } else if idx == self.active {
            self.active = idx.min(self.tabs.len() - 1);
            self.show(self.active, now);
        }
        Some(tab)
    }

    /// Add a tab taken from another window at the end of the strip, in the
    /// foreground (its engine keeps running; it gets this window's
    /// viewport and focus state).
    pub fn adopt_tab(&mut self, mut tab: Tab, now: Instant) -> usize {
        tab.hidden_since.get_or_insert(now);
        tab.sent_focus = None;
        let idx = self.tabs.len();
        self.insert_tab(tab, OpenMode::Foreground, Some(idx), now)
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
        self.show(idx, now);
        self.enforce(now);
    }

    fn hide(&mut self, idx: usize, now: Instant) {
        let Some(t) = self.tabs.get_mut(idx) else {
            return;
        };
        t.session.current_mut().scroll = t.scroll;
        if t.popup.take().is_some() {
            t.send(EngineCommand::SelectPopupReply(None));
        }
        t.bubble = None;
        t.send(EngineCommand::SetVisible(false));
        if t.sent_focus == Some(true) {
            t.sent_focus = Some(false);
            t.send(EngineCommand::SetFocus(false));
        }
        t.frame = None;
        t.hovered_link = None;
        t.hidden_since = Some(now);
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
            if was_hidden {
                t.send(EngineCommand::SetVisible(true));
            }
            self.sync_focus(idx);
        }
        if !self.tabs[idx].is_live() {
            // A tab opened by a POST that never loaded posts now; a
            // respawned discarded tab reloads its entry with GET.
            let restore = self.tabs[idx].session.current().scroll;
            let post = self.tabs[idx].deferred_post.take();
            self.load_current(idx, LoadKind::Normal, Some(restore), post);
        }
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
        if t.dialog.take().is_none() {
            return;
        }
        match t.resend.take() {
            None => t.send(EngineCommand::DialogReply(reply)),
            Some(_) if !reply.accepted => {}
            Some(Resend::Reload(kind)) => {
                let restore = t.scroll;
                let post = t.session.current().post.clone();
                self.load_current(idx, kind, Some(restore), post);
            }
            Some(Resend::Traverse(delta)) => {
                t.session.current_mut().scroll = t.scroll;
                if let Some(e) = t.session.go(delta) {
                    let (restore, post) = (e.scroll, e.post.clone());
                    self.load_current(idx, LoadKind::Normal, Some(restore), post);
                }
            }
        }
    }

    /// Show "Resend form data?" on tab `idx` for `resend` (a pending page
    /// dialog is cancelled: the navigation would cancel it anyway).
    fn ask_resend(&mut self, idx: usize, resend: Resend) {
        let t = &mut self.tabs[idx];
        if t.dialog.is_some() && t.resend.is_none() {
            t.send(EngineCommand::DialogReply(Dialog::cancel()));
        }
        t.dialog = Some(Dialog::resend_form());
        t.resend = Some(resend);
        if t.popup.take().is_some() {
            t.send(EngineCommand::SelectPopupReply(None));
        }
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

    /// Call `sink` with the history before every `about:history` load.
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

    /// Close the active tab's list, answering the page with `reply` (`None`:
    /// dismissed). Returns whether a list was open.
    pub fn answer_popup(&mut self, reply: Option<usize>) -> bool {
        let Some(t) = self.tabs.get_mut(self.active) else {
            return false;
        };
        if t.popup.take().is_none() {
            return false;
        }
        t.send(EngineCommand::SelectPopupReply(reply));
        true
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

    /// Close tab `idx`; the right neighbour (else left) becomes active.
    /// Closing the last tab opens a new-tab page.
    pub fn close_tab(&mut self, idx: usize, now: Instant) {
        self.remove_tab(idx, now, true);
    }

    /// Close tab `idx`; `remember` keeps it for Ctrl+Shift+T.
    fn remove_tab(&mut self, idx: usize, now: Instant, remember: bool) {
        if idx >= self.tabs.len() {
            return;
        }
        self.unlink_windows(idx);
        self.shutdown_tab(idx);
        let mut tab = self.tabs.remove(idx);
        // Remembered for Ctrl+Shift+T unless it never left the new-tab page.
        let blank = tab.url().as_str() == NEW_TAB_URL
            && !tab.session.can_go_back()
            && !tab.session.can_go_forward();
        if remember && !blank {
            tab.session.current_mut().scroll = tab.scroll;
            if self.closed.len() == MAX_CLOSED {
                self.closed.remove(0);
            }
            self.closed.push(ClosedTab {
                session: tab.session,
                index: idx,
            });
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
            self.active = idx.min(self.tabs.len() - 1);
            self.show(self.active, now);
        }
        self.enforce(now);
    }

    /// Tab `idx` is closing: its opener learns `popup.closed`, its popups
    /// lose `window.opener`.
    fn unlink_windows(&mut self, idx: usize) {
        let id = self.tabs[idx].id;
        if let Some((opener, handle)) = self.tabs[idx].opener.take()
            && let Some(o) = self.tabs.iter_mut().find(|t| t.id == opener)
        {
            o.popups.retain(|&(h, _)| h != handle);
            o.send(EngineCommand::PopupClosed(handle));
        }
        let popups = std::mem::take(&mut self.tabs[idx].popups);
        for (_, popup) in popups {
            if let Some(p) = self.tabs.iter_mut().find(|t| t.id == popup) {
                p.opener = None;
                p.opener_origin = None;
                p.send(EngineCommand::SetOpener(None));
            }
        }
        let _ = id;
    }

    /// `window.open` from tab `at`: a foreground tab after it whose engine
    /// gets `window.opener` before it loads.
    fn open_popup_tab(&mut self, url: Url, at: usize, handle: u32, now: Instant) {
        let opener = self.tabs[at].id;
        let origin = self.tabs[at].url().origin().ascii_serialization();
        let id = self.alloc_id();
        let idx = (at + 1).min(self.tabs.len());
        if idx <= self.active {
            self.active += 1;
        }
        let mut tab = Tab::new(id, url, now);
        tab.opener = Some((opener, handle));
        tab.opener_origin = Some(origin);
        self.tabs.insert(idx, tab);
        if let Some(o) = self.tabs.iter_mut().find(|t| t.id == opener) {
            o.popups.push((handle, id));
        }
        self.activate(idx, now);
    }

    /// Route a `postMessage` between a tab and its opener/popup when the
    /// target origin matches the receiver's.
    fn route_window_message(&mut self, idx: usize, to: Option<u32>, json: String, target: String) {
        let t = &self.tabs[idx];
        let sender = t.url().origin().ascii_serialization();
        let dest = match to {
            None => t.opener.map(|(o, h)| (o, Some(h))),
            Some(h) => t
                .popups
                .iter()
                .find(|&&(ph, _)| ph == h)
                .map(|&(_, id)| (id, None)),
        };
        let Some((dest, from)) = dest else { return };
        let Some(d) = self.tabs.iter_mut().find(|t| t.id == dest) else {
            return;
        };
        let target = if target.is_empty() || target == "/" {
            sender.clone()
        } else {
            target
        };
        if target == "*" || target == d.url().origin().ascii_serialization() {
            d.send(EngineCommand::WindowMessage {
                json,
                origin: sender,
                from,
            });
        }
    }

    /// The index of popup `handle` of tab `idx`.
    fn popup_index(&self, idx: usize, handle: u32) -> Option<usize> {
        let id = self.tabs[idx]
            .popups
            .iter()
            .find(|&&(h, _)| h == handle)
            .map(|&(_, id)| id)?;
        self.tabs.iter().position(|t| t.id == id)
    }

    /// Navigate the active tab to `url` (new session-history entry).
    pub fn navigate(&mut self, url: Url) {
        if !self.tabs.is_empty() {
            self.navigate_tab(self.active, url, None);
        }
    }

    fn navigate_tab(&mut self, idx: usize, url: Url, post: Option<Arc<PostData>>) {
        let t = &mut self.tabs[idx];
        t.session.current_mut().scroll = t.scroll;
        let appended = if post.is_some() {
            t.session.push_post(url);
            true
        } else {
            t.session.push(url)
        };
        self.load_current(idx, LoadKind::Normal, None, post);
        self.tabs[idx].pending_entry = appended;
    }

    /// `location.replace()`: load `url` in place of the current entry.
    fn navigate_tab_replace(&mut self, idx: usize, url: Url, post: Option<Arc<PostData>>) {
        self.tabs[idx].session.replace_current(url);
        self.load_current(idx, LoadKind::Normal, None, post);
    }

    /// Reload every tab satisfying `pred` (they show data that just
    /// changed), keeping scroll offsets. Loads with GET.
    pub fn reload_where(&mut self, pred: impl Fn(&Tab) -> bool) -> bool {
        let mut reloaded = false;
        for idx in 0..self.tabs.len() {
            if !pred(&self.tabs[idx]) {
                continue;
            }
            let restore = self.tabs[idx].scroll;
            self.load_current(idx, LoadKind::Reload, Some(restore), None);
            reloaded = true;
        }
        reloaded
    }

    pub fn back(&mut self) {
        self.traverse(self.active, -1);
    }

    pub fn forward(&mut self) {
        self.traverse(self.active, 1);
    }

    /// Move tab `idx` by `delta` session-history entries (`history.go`);
    /// `0` reloads, out of range does nothing. Onto (or reloading) an entry
    /// with a kept POST body asks "Resend form data?" first.
    fn traverse(&mut self, idx: usize, delta: i32) {
        let Some(t) = self.tabs.get_mut(idx) else {
            return;
        };
        if delta == 0 {
            self.reload_tab(idx, LoadKind::Normal);
            return;
        }
        match t.session.peek(delta) {
            None => {}
            Some(e) if e.post.is_some() => self.ask_resend(idx, Resend::Traverse(delta)),
            Some(_) => {
                t.session.current_mut().scroll = t.scroll;
                if let Some(e) = t.session.go(delta) {
                    let restore = e.scroll;
                    self.load_current(idx, LoadKind::Normal, Some(restore), None);
                }
            }
        }
    }

    /// Reload the active tab bypassing the cache, keeping the scroll offset
    /// (a page produced by a POST asks "Resend form data?" first).
    pub fn reload(&mut self) {
        if self.active < self.tabs.len() {
            self.reload_tab(self.active, LoadKind::Reload);
        }
    }

    fn reload_tab(&mut self, idx: usize, kind: LoadKind) {
        let t = &mut self.tabs[idx];
        t.session.current_mut().scroll = t.scroll;
        if t.session.current().post.is_some() && t.is_live() {
            self.ask_resend(idx, Resend::Reload(kind));
        } else {
            let restore = t.scroll;
            self.load_current(idx, kind, Some(restore), None);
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
            t.resend = None;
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
        entry.set_post(post.as_ref());
        let url = entry.url.clone();
        if url.scheme() == "about"
            && url.path() == "history"
            && let Some(sink) = &self.history_sink
        {
            sink(&self.history.borrow());
        }
        if !entry.title.is_empty() {
            t.title = entry.title.clone();
        }
        t.nav_target = Some(url.clone());
        t.accepting = false;
        t.loading = true;
        t.pending_scroll = restore;
        t.awaiting_first_frame = true;
        t.hovered_link = None;
        t.dialog = None;
        t.resend = None;
        t.popup = None; // the page drops its open list on navigation
        t.bubble = None;
        t.send(EngineCommand::Navigate { url, kind, post });
    }

    fn ensure_live(&mut self, idx: usize) {
        let visible = idx == self.active;
        let (viewport, scale) = (self.viewport, self.scale);
        let t = &mut self.tabs[idx];
        if t.is_live() {
            return;
        }
        t.epoch = self.next_epoch;
        self.next_epoch += 1;
        t.memory = None;
        let sink = Arc::new(EpochSink {
            epoch: t.epoch,
            deliver: self.deliver.clone(),
        });
        t.engine = Some(self.spawner.spawn(t.id, sink));
        t.frame = None;
        t.dialog = None;
        t.resend = None;
        t.sent_focus = None;
        t.sent_scroll = None;
        t.text_input = None;
        t.popup = None;
        t.bubble = None;
        t.sent_viewport = Some((viewport, scale));
        t.send(EngineCommand::Resize { viewport, scale });
        if let Some(origin) = t.opener_origin.clone() {
            t.send(EngineCommand::SetOpener(Some(origin)));
        }
        t.send(EngineCommand::SetColorScheme(self.color_scheme));
        if !visible {
            t.send(EngineCommand::SetVisible(false));
        }
        self.sync_focus(idx);
    }

    /// Discard tab `idx`'s engine, keeping its snapshot. A pending dialog is
    /// answered "cancelled" first.
    fn shutdown_tab(&mut self, idx: usize) {
        self.flush_visit(idx);
        let t = &mut self.tabs[idx];
        t.session.current_mut().scroll = t.scroll;
        if t.dialog.take().is_some() && t.resend.take().is_none() {
            t.send(EngineCommand::DialogReply(Dialog::cancel()));
        }
        if let Some(tx) = t.engine.take() {
            let _ = tx.send(EngineCommand::Shutdown);
        }
        t.frame = None;
        t.loading = false;
        t.audible = false;
        t.awaiting_first_frame = false;
        t.pending_scroll = None;
        t.sent_viewport = None;
        t.hovered_link = None;
        t.nav_target = None;
        t.text_input = None;
        t.popup = None;
        t.bubble = None;
    }

    /// Shut down every engine (window closing).
    pub fn shutdown_all(&mut self) {
        for idx in 0..self.tabs.len() {
            self.shutdown_tab(idx);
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
        let Some(t) = self.tabs.get_mut(self.active) else {
            return false;
        };
        let p = t.clamp(p, viewport);
        t.pending_scroll = None;
        let moved = p != t.scroll;
        t.scroll = p;
        if moved {
            if t.popup.take().is_some() {
                t.send(EngineCommand::SelectPopupReply(None));
            }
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
            }
            t.send(EngineCommand::Input(event));
        }
    }

    /// Whether `tab`'s current engine (`epoch`) shows one of the shell's own
    /// `about:` documents (see `Tab::internal`): only those may use the
    /// privileged `about:settings?…`/`about:import?…` bridge.
    pub fn is_internal(&self, tab: TabId, epoch: u64) -> bool {
        self.tabs
            .iter()
            .any(|t| t.id == tab && t.epoch == epoch && t.is_live() && t.internal)
    }

    /// Live-engine cap (≥ 1) and hidden-tab timeout (phase 4 settings);
    /// applied at the next [`TabManager::tick`].
    pub fn set_discard_policy(&mut self, max_live: usize, hidden_timeout: Duration) {
        self.max_live = max_live.max(1);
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
        discard::next_deadline(&self.activities(), self.hidden_timeout)
    }

    fn activities(&self) -> Vec<TabActivity> {
        self.tabs
            .iter()
            .enumerate()
            .map(|(i, t)| TabActivity {
                id: t.id,
                live: t.is_live(),
                visible: i == self.active,
                last_used: t.last_used,
                hidden_since: if i == self.active {
                    None
                } else {
                    t.hidden_since
                },
                audible: t.audible,
            })
            .collect()
    }

    fn enforce(&mut self, now: Instant) {
        for id in
            discard::tabs_to_discard(&self.activities(), now, self.max_live, self.hidden_timeout)
        {
            if let Some(idx) = self.tabs.iter().position(|t| t.id == id) {
                self.shutdown_tab(idx);
            }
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
        if t.epoch != epoch || !t.is_live() {
            return false; // from a discarded engine
        }
        if let EngineEvent::LoadStarted { url } = &event {
            t.accepting = same_document(Some(url), t.nav_target.as_ref());
            if t.accepting {
                t.loading = true;
            }
            return visible;
        }
        let mut fragment = false;
        if let EngineEvent::NavigationCommitted { url } = &event
            && !t.accepting
            && same_document(Some(url), t.nav_target.as_ref())
        {
            // Same-document fragment navigation: commit (+ ScrollTo) only,
            // no LoadStarted/LoadFinished and no new frame. Back/forward
            // restore the entry's scroll (a following ScrollTo overrides).
            fragment = true;
            t.accepting = true;
            t.loading = false;
            t.awaiting_first_frame = false;
            if let Some(p) = t.pending_scroll.take() {
                t.scroll = t.clamp(p, viewport);
            }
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
                    | EngineEvent::HistoryTraverse(_)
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
        match event {
            EngineEvent::LoadStarted { .. } => unreachable!("handled above"),
            EngineEvent::NavigationCommitted { url } => {
                self.flush_visit(idx);
                let t = &mut self.tabs[idx];
                t.committed = true;
                t.pending_entry = false;
                let entry = t.session.current_mut();
                if fragment {
                    entry.url = url.clone();
                    entry.title = t.title.clone();
                } else {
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
                    t.internal = url.scheme() == "about";
                    t.memory = None; // measured the previous document
                    t.audible = false; // the previous document's sound stopped
                    t.sent_scroll = None; // a new document starts unscrolled
                    t.text_input = None; // … without a focused control
                    t.popup = None;
                    t.bubble = None;
                    t.pdf_viewer = false; // until the engine says otherwise
                }
                t.pending_visit = Some(url);
                true
            }
            EngineEvent::PdfViewer => {
                t.pdf_viewer = true;
                false
            }
            EngineEvent::TitleChanged(title) => {
                t.title = title.clone();
                t.session.current_mut().title = title;
                self.flush_visit(idx);
                true
            }
            EngineEvent::FrameReady(frame) => {
                if !visible {
                    return false;
                }
                if t.frame
                    .as_ref()
                    .is_some_and(|f| f.generation > frame.generation)
                {
                    return false;
                }
                t.frame = Some(frame);
                let target = if std::mem::take(&mut t.awaiting_first_frame) {
                    t.pending_scroll.unwrap_or(Point::ZERO)
                } else {
                    t.pending_scroll.unwrap_or(t.scroll)
                };
                t.scroll = t.clamp(target, viewport);
                true
            }
            EngineEvent::LoadFinished => {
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
                // Stopped by the user: no error page, keep the last frame.
                let id = t.id;
                t.loading = false;
                t.pending_scroll = None;
                self.flush_visit(idx);
                log_load("failed", id);
                true
            }
            EngineEvent::LoadFailed { .. } => {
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
            } => {
                match disposition {
                    Disposition::CurrentTab => self.navigate_tab(idx, url, post),
                    Disposition::CurrentTabReplace => self.navigate_tab_replace(idx, url, post),
                    Disposition::NewBackgroundTab => {
                        self.open_tab_with(url, OpenMode::Background, Some(idx + 1), now, post);
                    }
                    Disposition::NewForegroundTab => {
                        self.open_tab_with(url, OpenMode::Foreground, Some(idx + 1), now, post);
                    }
                }
                true
            }
            EngineEvent::OpenPopup { url, handle } => {
                self.open_popup_tab(url, idx, handle, now);
                true
            }
            EngineEvent::WindowMessage { to, json, target } => {
                self.route_window_message(idx, to, json, target);
                false
            }
            EngineEvent::CloseWindow(None) => {
                // Only windows opened by script may close themselves.
                if t.opener.is_some() {
                    self.close_tab(idx, now);
                    return true;
                }
                false
            }
            EngineEvent::CloseWindow(Some(handle)) => match self.popup_index(idx, handle) {
                Some(p) => {
                    self.close_tab(p, now);
                    true
                }
                None => false,
            },
            EngineEvent::NavigatePopup { handle, url } => {
                if let Some(p) = self.popup_index(idx, handle) {
                    self.navigate_tab(p, url, None);
                }
                false
            }
            EngineEvent::ScrollTo(p) => {
                t.awaiting_first_frame = false;
                if t.loading {
                    t.pending_scroll = Some(p);
                }
                t.scroll = t.clamp(p, viewport);
                visible
            }
            EngineEvent::EvalResult(_) => false,
            EngineEvent::Exited => {
                // Unrequested exit: the next activation respawns it.
                t.engine = None;
                t.loading = false;
                t.frame = None;
                t.dialog = None;
                t.resend = None;
                t.text_input = None;
                t.popup = None;
                t.bubble = None;
                visible
            }
            EngineEvent::HistoryUpdate { url, replace } => {
                // pushState/replaceState: same document, new URL, no load.
                // Neither carries a body: replaceState on a POST result is
                // how pages avoid the resubmission prompt on reload.
                t.session.current_mut().scroll = t.scroll;
                if replace {
                    let entry = t.session.current_mut();
                    entry.url = url;
                    entry.post = None;
                } else {
                    t.session.push_state(url.clone(), &t.title);
                    self.flush_visit(idx);
                    self.tabs[idx].pending_visit = Some(url);
                }
                visible
            }
            EngineEvent::HistoryTraverse(delta) => {
                self.traverse(idx, delta);
                true
            }
            EngineEvent::KeyUnhandled(key) => {
                visible && t.dialog.is_none() && self.key_default(&key)
            }
            EngineEvent::Console(message) => {
                eprintln!("{}", console_line(tab, &message));
                false
            }
            EngineEvent::Dialog(request) => {
                // "example.com says"; file:/data:/about: pages: "This page says".
                let origin = match t.url().host_str() {
                    Some(host) if !host.is_empty() => host.to_owned(),
                    _ => "This page".to_owned(),
                };
                // A page dialog takes over from a pending "Resend form data?"
                // (the user can reload again).
                t.resend = None;
                t.dialog = Some(Dialog::new(request, origin));
                if t.popup.take().is_some() {
                    t.send(EngineCommand::SelectPopupReply(None));
                }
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
                    t.send(EngineCommand::SelectPopupReply(None));
                }
                visible
            }
            EngineEvent::SelectPopup(None) => t.popup.take().is_some() && visible,
            // The window's autofill glue (`app_autofill`) consumes these.
            EngineEvent::Autofill(_) => false,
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
            EngineEvent::PermissionPrompt(_) | EngineEvent::Notification(_) => false,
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
            // Phase 4 (PLAN.md §10.4): kept for `about:settings` "About".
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
                        EngineCommand::Shutdown => {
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
        let mgr = TabManager::new(
            spawner.clone(),
            deliver,
            Rc::new(RefCell::new(GlobalHistory::in_memory())),
            clipboard.clone(),
            Size::new(800.0, 600.0),
            1.0,
        );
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

    /// `window.open` from a tab: the popup tab's engine learns its opener
    /// before loading, messages route both ways only to matching origins,
    /// and `window.close()` in the popup closes it and tells the opener.
    #[test]
    fn script_opened_windows_route_messages_and_close() {
        let mut h = harness();
        h.open("https://app.test/", OpenMode::Foreground);
        h.loaded();
        let opener = h.mgr.tabs()[0].id();
        let epoch = h.mgr.tabs()[0].epoch;
        h.mgr.handle_event(
            opener,
            epoch,
            EngineEvent::OpenPopup {
                url: u("https://auth.test/login"),
                handle: 7,
            },
            h.now,
        );
        h.loaded();
        assert_eq!(h.hosts(), ["app.test", "auth.test"]);
        assert_eq!(h.mgr.active_index(), 1, "the popup opens in front");
        let popup = h.mgr.tabs()[1].id();
        let popup_epoch = h.mgr.tabs()[1].epoch;
        assert!(h.saw(
            popup,
            &EngineCommand::SetOpener(Some("https://app.test".to_owned()))
        ));
        let post = |h: &mut Harness, target: &str, json: &str| {
            h.mgr.handle_event(
                popup,
                popup_epoch,
                EngineEvent::WindowMessage {
                    to: None,
                    json: json.to_owned(),
                    target: target.to_owned(),
                },
                h.now,
            );
        };
        post(&mut h, "https://evil.test", "\"leak\"");
        post(&mut h, "https://app.test", "\"token\"");
        assert!(h.saw(
            opener,
            &EngineCommand::WindowMessage {
                json: "\"token\"".to_owned(),
                origin: "https://auth.test".to_owned(),
                from: Some(7),
            }
        ));
        assert!(
            !h.commands(opener).iter().any(
                |c| matches!(c, EngineCommand::WindowMessage { json, .. } if json.contains("leak"))
            ),
            "a mismatched target origin is dropped"
        );
        h.mgr
            .handle_event(popup, popup_epoch, EngineEvent::CloseWindow(None), h.now);
        assert_eq!(h.hosts(), ["app.test"]);
        assert!(h.saw(opener, &EngineCommand::PopupClosed(7)));
        // A tab nobody opened ignores `window.close()`.
        let epoch = h.mgr.tabs()[0].epoch;
        h.mgr
            .handle_event(opener, epoch, EngineEvent::CloseWindow(None), h.now);
        assert_eq!(h.hosts(), ["app.test"]);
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
        assert_eq!(h.mgr.tabs()[1].display_title(), "https://c.test/");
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
        assert_eq!(
            cmds[1..3],
            [
                EngineCommand::SetColorScheme(ColorScheme::Light),
                EngineCommand::SetFocus(false)
            ],
            "scheme and focus right after spawning"
        );
        assert!(matches!(cmds[3], EngineCommand::Navigate { .. }));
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

        h.mgr.reload();
        h.loaded();
        assert!(h.commands(tab).contains(&EngineCommand::Navigate {
            url: u("https://d.test/"),
            kind: LoadKind::Reload,
            post: None,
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
        assert!(h.saw(t0.id(), &EngineCommand::Shutdown));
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
        let live: Vec<bool> = h.mgr.tabs().iter().map(Tab::is_live).collect();
        assert_eq!(live, [true, false, false, true, true]);
        assert_eq!(h.mgr.live_count(), MAX_LIVE);

        // Background tabs beyond the cap don't spawn engines.
        h.open("https://bg.test/", OpenMode::Background);
        assert!(!h.mgr.tabs()[5].is_live());
        assert_eq!(h.spawner.spawns.load(Ordering::SeqCst), 6);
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
            Some(hidden_at + HIDDEN_TIMEOUT)
        );
        assert!(h.mgr.tabs()[0].is_live());
        assert_eq!(h.mgr.tick(h.now + Duration::from_secs(601)), None);
        assert!(!h.mgr.tabs()[0].is_live());
        assert!(
            h.mgr.tabs()[1].is_live(),
            "the visible tab is never discarded"
        );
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
        // Back to the fragment-less entry restores its scroll offset.
        h.mgr.back();
        let commit = EngineEvent::NavigationCommitted {
            url: u("https://a.test/"),
        };
        h.mgr.handle_event(id, epoch, commit, h.now);
        let t = h.mgr.active().unwrap();
        assert_eq!((t.scroll(), t.is_loading()), (Point::ZERO, false));
        h.mgr.forward();
        let commit = EngineEvent::NavigationCommitted {
            url: u("https://a.test/#sec"),
        };
        h.mgr.handle_event(id, epoch, commit, h.now);
        assert_eq!(h.mgr.active().unwrap().scroll(), Point::new(0.0, 900.0));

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
        assert_eq!(
            cmds[1..3],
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
        h.mgr.reload();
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
        };
        h.mgr.handle_event(id, epoch, replace, h.now);
        assert_eq!(hosts(&h), ["/", "/p2"]);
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
                kind: LoadKind::Normal,
                post: None,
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
            referrer: Some(u("https://a.test/")),
        })
    }

    fn nav(url: &str, kind: LoadKind, post: Option<&Arc<PostData>>) -> EngineCommand {
        EngineCommand::Navigate {
            url: u(url),
            kind,
            post: post.cloned(),
        }
    }

    fn open_url(url: &str, disposition: Disposition, post: &Arc<PostData>) -> EngineEvent {
        EngineEvent::OpenUrl {
            url: u(url),
            disposition,
            post: Some(post.clone()),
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
        h.mgr.reload();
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
        h.mgr.reload();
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
        });
        h.mgr.reload();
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
        h.mgr.reload();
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
            h.saw(a, &nav("https://g.test/", LoadKind::Normal, None)),
            "GET"
        );
        h.loaded();
        assert_eq!(h.mgr.active().unwrap().session().current().post, None);
        h.mgr.reload();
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
        assert!(h.mgr.answer_popup(Some(1)));
        assert!(h.saw(a, &EngineCommand::SelectPopupReply(Some(1))));
        assert!(h.mgr.popup().is_none());
        assert!(!h.mgr.answer_popup(None), "nothing open");
        // The page closes it.
        h.inject(select_popup());
        assert!(h.inject(EngineEvent::SelectPopup(None)));
        assert!(h.mgr.popup().is_none());
        // A user scroll and a tab switch dismiss it (answered `None`).
        h.inject(select_popup());
        assert!(h.mgr.scroll_by(0.0, 100.0));
        assert!(h.mgr.popup().is_none());
        assert!(h.saw(a, &EngineCommand::SelectPopupReply(None)));
        h.inject(select_popup());
        h.open("https://b.test/", OpenMode::Foreground);
        h.loaded();
        let replies = h
            .commands(a)
            .iter()
            .filter(|c| **c == EngineCommand::SelectPopupReply(None))
            .count();
        assert_eq!(replies, 2);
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
    }

    #[test]
    fn moving_tabs_keeps_the_active_tab() {
        let mut h = harness();
        h.open("https://a.test/", OpenMode::Foreground);
        h.open("https://b.test/", OpenMode::Background);
        h.open("https://c.test/", OpenMode::Background);
        h.activate(1);
        // Ctrl+Shift+PageDown on b: b moves right, stays active.
        assert!(h.mgr.move_tab(1, 2));
        assert_eq!(h.hosts(), ["a.test", "c.test", "b.test"]);
        assert_eq!(h.mgr.active_index(), 2);
        assert!(!h.mgr.move_tab(2, 5), "clamped to the last position");
        // Dragging a (inactive) to the end shifts the active index left.
        assert!(h.mgr.move_tab(0, 2));
        assert_eq!(h.hosts(), ["c.test", "b.test", "a.test"]);
        assert_eq!(h.mgr.active().unwrap().url().as_str(), "https://b.test/");
        assert!(!h.mgr.move_tab(3, 0), "no such tab");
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
        )
        .with_tab_ids(h.mgr.tab_ids());
        h.now += Duration::from_secs(1);
        let tab = h.mgr.detach_tab(1, h.now).expect("b detaches");
        assert_eq!(h.hosts(), ["a.test"]);
        assert_eq!(h.mgr.active_index(), 0);
        assert!(
            h.mgr.detach_tab(0, h.now).is_none(),
            "a window's only tab stays"
        );
        other.adopt_tab(tab, h.now);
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
