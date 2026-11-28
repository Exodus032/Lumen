//! Tab model and lifecycle: tab order, the active tab, per-tab navigation
//! state, engine spawning/discarding and engine-event handling. No windowing
//! here, so the whole thing is testable with a fake [`TabSpawner`].
//!
//! A discarded tab keeps only its snapshot — session history (URLs, titles,
//! scroll offsets), title and scroll — and is respawned + reloaded when it is
//! activated again.

use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use lumen_common::msg::{
    Disposition, EngineCommand, EngineEvent, EventSink, Frame, InputEvent, LoadKind, TabId,
    TabSpawner,
};
use lumen_common::style::Cursor;
use lumen_common::{Error, Point, Size, Url};

use crate::discard::{self, HIDDEN_TIMEOUT, MAX_LIVE, TabActivity};
use crate::history::GlobalHistory;
use crate::omnibox::NEW_TAB_URL;
use crate::session::SessionHistory;

/// Delivers an engine event tagged with the tab and the engine *epoch* (one
/// per spawn), so events from a discarded engine can be told apart from its
/// successor's. Called on engine threads; must not block.
pub type Deliver = Arc<dyn Fn(TabId, u64, EngineEvent) + Send + Sync>;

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
        }
    }

    #[cfg(test)]
    pub fn id(&self) -> TabId {
        self.id
    }

    pub fn url(&self) -> &Url {
        &self.session.current().url
    }

    #[cfg(test)]
    pub fn title(&self) -> &str {
        &self.title
    }

    /// Title for the tab strip / window: page title, else URL, else "New Tab".
    pub fn display_title(&self) -> &str {
        if !self.title.is_empty() {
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
    next_tab_id: u64,
    next_epoch: u64,
    viewport: Size,
    scale: f32,
    history: GlobalHistory,
    max_live: usize,
    hidden_timeout: Duration,
}

impl TabManager {
    /// `viewport` is the page area in CSS px. No tabs exist until
    /// [`TabManager::open_tab`].
    pub fn new(
        spawner: Arc<dyn TabSpawner>,
        deliver: Deliver,
        history: GlobalHistory,
        viewport: Size,
        scale: f32,
    ) -> TabManager {
        TabManager {
            spawner,
            deliver,
            tabs: Vec::new(),
            active: 0,
            next_tab_id: 1,
            next_epoch: 1,
            viewport,
            scale,
            history,
            max_live: MAX_LIVE,
            hidden_timeout: HIDDEN_TIMEOUT,
        }
    }

    pub fn tabs(&self) -> &[Tab] {
        &self.tabs
    }

    pub fn active_index(&self) -> usize {
        self.active
    }

    pub fn active(&self) -> Option<&Tab> {
        self.tabs.get(self.active)
    }

    pub fn history(&self) -> &GlobalHistory {
        &self.history
    }

    /// Merge visits imported from another browser into global history.
    pub fn history_import(&mut self, visits: &[lumen_import::Visit]) {
        self.history.import(visits);
    }

    pub fn viewport(&self) -> Size {
        self.viewport
    }

    pub fn live_count(&self) -> usize {
        self.tabs.iter().filter(|t| t.is_live()).count()
    }

    /// Insert a tab at `position` (default: end) and return its index.
    pub fn open_tab(
        &mut self,
        url: Url,
        mode: OpenMode,
        position: Option<usize>,
        now: Instant,
    ) -> usize {
        let id = TabId(self.next_tab_id);
        self.next_tab_id += 1;
        let idx = position.unwrap_or(self.tabs.len()).min(self.tabs.len());
        if !self.tabs.is_empty() && idx <= self.active {
            self.active += 1;
        }
        self.tabs.insert(idx, Tab::new(id, url, now));
        if self.tabs.len() == 1 {
            self.active = 0;
        }
        match mode {
            OpenMode::Foreground => self.activate(idx, now),
            OpenMode::Background => {
                if self.live_count() < self.max_live {
                    self.load_current(idx, LoadKind::Normal, None);
                }
            }
        }
        idx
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
        t.send(EngineCommand::SetVisible(false));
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
        }
        if !self.tabs[idx].is_live() {
            let restore = self.tabs[idx].session.current().scroll;
            self.load_current(idx, LoadKind::Normal, Some(restore));
        }
    }

    /// Close tab `idx`; the right neighbour (else left) becomes active.
    /// Closing the last tab opens a new-tab page.
    pub fn close_tab(&mut self, idx: usize, now: Instant) {
        if idx >= self.tabs.len() {
            return;
        }
        self.shutdown_tab(idx);
        self.tabs.remove(idx);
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

    /// Navigate the active tab to `url` (new session-history entry).
    pub fn navigate(&mut self, url: Url) {
        if !self.tabs.is_empty() {
            self.navigate_tab(self.active, url);
        }
    }

    fn navigate_tab(&mut self, idx: usize, url: Url) {
        let t = &mut self.tabs[idx];
        t.session.current_mut().scroll = t.scroll;
        t.session.push(url);
        self.load_current(idx, LoadKind::Normal, None);
    }

    /// Reload every tab whose current URL satisfies `pred` (they show data an
    /// import just changed), keeping scroll offsets.
    pub fn reload_where(&mut self, pred: impl Fn(&Url) -> bool) -> bool {
        let mut reloaded = false;
        for idx in 0..self.tabs.len() {
            if !pred(self.tabs[idx].url()) {
                continue;
            }
            let restore = self.tabs[idx].scroll;
            self.load_current(idx, LoadKind::Reload, Some(restore));
            reloaded = true;
        }
        reloaded
    }

    pub fn back(&mut self) {
        self.go(true);
    }

    pub fn forward(&mut self) {
        self.go(false);
    }

    fn go(&mut self, back: bool) {
        let idx = self.active;
        let Some(t) = self.tabs.get_mut(idx) else {
            return;
        };
        t.session.current_mut().scroll = t.scroll;
        let entry = if back {
            t.session.back()
        } else {
            t.session.forward()
        };
        if let Some(e) = entry {
            let restore = e.scroll;
            self.load_current(idx, LoadKind::Normal, Some(restore));
        }
    }

    /// Reload the active tab bypassing the cache, keeping the scroll offset.
    pub fn reload(&mut self) {
        let idx = self.active;
        if let Some(t) = self.tabs.get(idx) {
            let restore = t.scroll;
            self.load_current(idx, LoadKind::Reload, Some(restore));
        }
    }

    pub fn stop(&mut self) {
        if let Some(t) = self.tabs.get_mut(self.active) {
            t.send(EngineCommand::Stop);
            t.loading = false;
            t.pending_scroll = None;
        }
    }

    /// (Re)load the current session entry of tab `idx`, spawning its engine if needed.
    fn load_current(&mut self, idx: usize, kind: LoadKind, restore: Option<Point>) {
        self.ensure_live(idx);
        let t = &mut self.tabs[idx];
        let entry = t.session.current();
        let url = entry.url.clone();
        if !entry.title.is_empty() {
            t.title = entry.title.clone();
        }
        t.nav_target = Some(url.clone());
        t.accepting = false;
        t.loading = true;
        t.pending_scroll = restore;
        t.awaiting_first_frame = true;
        t.hovered_link = None;
        t.send(EngineCommand::Navigate { url, kind });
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
        let sink = Arc::new(EpochSink {
            epoch: t.epoch,
            deliver: self.deliver.clone(),
        });
        t.engine = Some(self.spawner.spawn(t.id, sink));
        t.frame = None;
        t.sent_viewport = Some((viewport, scale));
        t.send(EngineCommand::Resize { viewport, scale });
        if !visible {
            t.send(EngineCommand::SetVisible(false));
        }
    }

    /// Discard tab `idx`'s engine, keeping its snapshot.
    fn shutdown_tab(&mut self, idx: usize) {
        self.flush_visit(idx);
        let t = &mut self.tabs[idx];
        t.session.current_mut().scroll = t.scroll;
        if let Some(tx) = t.engine.take() {
            let _ = tx.send(EngineCommand::Shutdown);
        }
        t.frame = None;
        t.loading = false;
        t.awaiting_first_frame = false;
        t.pending_scroll = None;
        t.sent_viewport = None;
        t.hovered_link = None;
        t.nav_target = None;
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
            self.history.add_visit(&url, &t.title);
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

    /// Scroll the active tab to `p` (clamped); returns whether it moved.
    pub fn scroll_to(&mut self, p: Point) -> bool {
        let viewport = self.viewport;
        let Some(t) = self.tabs.get_mut(self.active) else {
            return false;
        };
        let p = t.clamp(p, viewport);
        t.pending_scroll = None;
        let moved = p != t.scroll;
        t.scroll = p;
        moved
    }

    /// Forward pointer input (document coordinates) to the active engine.
    pub fn send_input(&mut self, event: InputEvent) {
        if let Some(t) = self.tabs.get_mut(self.active) {
            t.send(EngineCommand::Input(event));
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
            )
        {
            return false;
        }
        match event {
            EngineEvent::LoadStarted { .. } => unreachable!("handled above"),
            EngineEvent::NavigationCommitted { url } => {
                self.flush_visit(idx);
                let t = &mut self.tabs[idx];
                let entry = t.session.current_mut();
                if fragment {
                    entry.url = url.clone();
                    entry.title = t.title.clone();
                } else {
                    if entry.url != url {
                        entry.url = url.clone();
                        entry.title.clear();
                    }
                    t.title = entry.title.clone();
                }
                t.pending_visit = Some(url);
                true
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
                t.loading = false;
                t.pending_scroll = None;
                self.flush_visit(idx);
                true
            }
            EngineEvent::LoadFailed {
                error: Error::Cancelled,
                ..
            } => {
                // Stopped by the user: no error page, keep the last frame.
                t.loading = false;
                t.pending_scroll = None;
                self.flush_visit(idx);
                true
            }
            EngineEvent::LoadFailed { .. } => {
                t.loading = false;
                t.pending_scroll = None;
                t.pending_visit = None; // don't pollute autocomplete with typos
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
            EngineEvent::OpenUrl { url, disposition } => {
                match disposition {
                    Disposition::CurrentTab | Disposition::CurrentTabReplace => {
                        self.navigate_tab(idx, url)
                    }
                    Disposition::NewBackgroundTab => {
                        self.open_tab(url, OpenMode::Background, Some(idx + 1), now);
                    }
                    Disposition::NewForegroundTab => {
                        self.open_tab(url, OpenMode::Foreground, Some(idx + 1), now);
                    }
                }
                true
            }
            EngineEvent::ScrollTo(p) => {
                t.awaiting_first_frame = false;
                if t.loading {
                    t.pending_scroll = Some(p);
                }
                t.scroll = t.clamp(p, viewport);
                visible
            }
            EngineEvent::Exited => {
                // Unrequested exit: the next activation respawns it.
                t.engine = None;
                t.loading = false;
                t.frame = None;
                visible
            }
            // Script-era events: handled once P2-Shell lands (nothing emits them yet).
            EngineEvent::HistoryUpdate { .. }
            | EngineEvent::HistoryTraverse(_)
            | EngineEvent::KeyUnhandled(_)
            | EngineEvent::Console(_)
            | EngineEvent::Dialog(_) => false,
        }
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
    use lumen_common::msg::{Modifiers, MouseButton};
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
                            sink.send(tab, EngineEvent::OpenUrl { url, disposition });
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
        now: Instant,
    }

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    fn harness() -> Harness {
        let spawner = Arc::new(FakeSpawner::default());
        let (tx, rx) = mpsc::channel();
        let deliver: Deliver = Arc::new(move |tab, epoch, ev| {
            let _ = tx.send((tab, epoch, ev));
        });
        let mgr = TabManager::new(
            spawner.clone(),
            deliver,
            GlobalHistory::in_memory(),
            Size::new(800.0, 600.0),
            1.0,
        );
        Harness {
            mgr,
            rx,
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
        assert!(matches!(cmds[1], EngineCommand::Navigate { .. }));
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
            kind: LoadKind::Reload
        }));

        let hist: Vec<_> = h
            .mgr
            .history()
            .entries()
            .iter()
            .map(|e| (e.url.as_str(), e.title.as_str()))
            .collect();
        assert!(
            hist.contains(&("https://a.test/", "Title a.test")),
            "{hist:?}"
        );
        assert!(hist.contains(&("https://c.test/", "Title c.test")));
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
}
