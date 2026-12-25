//! `App` glue for screen sharing (`share.rs` holds the picker): pages'
//! requests, previews, what is being shared by whom ([`Shares`], one list
//! for all windows), the bar that says so, and Lumen's own tabs as pictures
//! ([`TabPicture`]). A child module of `app`; `app.rs` only calls the hooks
//! below.
//!
//! Automation: `lumen-share: ask <origin>` when a picker opens,
//! `lumen-share: on|off <surface> <title>` around a share, and the commands
//! `share choose <title>|audio|ok|cancel|stop|switch`.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use lumen_common::capture_use;
use lumen_common::display::{DisplayList, FrameBufferMut, RasterParams, Rasterizer};
use lumen_common::display_capture::{Focus, Grant, Refusal, Request, Surface};
use lumen_common::image::{DecodedImage, ImageRef};
use lumen_common::msg::{self, EngineCommand, EngineEvent, InputEvent, TabId};
use lumen_common::text::TextSystem;
use lumen_common::tracks::{FramePool, PixelFormat, TrackSource, now_us};
use lumen_common::{Point, Rect, Size};
use lumen_media::capture::display::{self, Grabbed, Picture, Signal, Target, bounded};
use winit::event::{ElementState, MouseButton, MouseScrollDelta};
use winit::event_loop::EventLoopProxy;
use winit::window::CursorIcon;

use super::app_windows::WindowRequest;
use super::{
    App, FrameShown, Hit, ImageShown, PageShown, UserEvent, VideoShown, automation_enabled,
    frame_damage, frame_serials, image_damage, image_serials, list_damage, page_region,
    union_damage, video_damage, video_serials,
};
use crate::caret::PxRect;
use crate::share::{self, Outcome, Picker, Source};
use crate::tabs::Tab;

type Proxy = Arc<Mutex<EventLoopProxy<UserEvent>>>;

/// How often the windows are listed again while a picker is open.
const RELIST: Duration = Duration::from_secs(2);

fn send(proxy: &Proxy, event: ShareEvent) {
    if let Ok(p) = proxy.lock() {
        let _ = p.send_event(UserEvent::Share(event));
    }
}

/// From the threads that list, look and open.
#[derive(Debug)]
pub enum ShareEvent {
    /// What picker `.0` can offer besides tabs.
    Targets(u64, Vec<Target>),
    Preview(u64, Source, ImageRef),
    Opened(Box<Opened>),
    /// Nobody takes share `.0` any more.
    Ended(u64),
    /// Show the tab being shared.
    Focus(TabId),
}

/// The user chose, and it runs (or could not).
#[derive(Debug)]
pub struct Opened {
    tab: TabId,
    request: Request,
    surface: Surface,
    title: String,
    video: Result<Arc<TrackSource>, String>,
    audio: Option<Arc<TrackSource>>,
    seen: Option<Seen>,
}

/// A tab as a page sees it.
#[derive(Debug)]
struct Seen {
    tab: TabId,
    view: Arc<Mutex<Option<TabView>>>,
    signal: SignalRef,
    _mark: capture_use::Guard,
}

struct SignalRef(Arc<Signal>);

impl std::fmt::Debug for SignalRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Signal")
    }
}

/// Something a page sees.
struct Share {
    id: u64,
    /// The tab whose page it is.
    tab: TabId,
    origin: String,
    surface: Surface,
    title: String,
    /// The user may go on with another tab.
    switching: bool,
    video: Arc<TrackSource>,
    audio: Option<Arc<TrackSource>>,
    seen: Option<Seen>,
    _mark: capture_use::Guard,
}

impl Share {
    fn stop(&self) {
        self.video.end();
        if let Some(audio) = &self.audio {
            audio.end();
        }
    }
}

/// Everything shared now, by all windows.
#[derive(Default)]
pub(super) struct Shares {
    list: Vec<Share>,
    next: u64,
    /// Counts changes: the windows' bars follow.
    version: u64,
}

impl Shares {
    /// The shared tab of a share is gone: so is the share.
    pub(super) fn end_lost(&self, exists: impl Fn(TabId) -> bool) {
        for share in &self.list {
            let lost = |s: &Seen| !exists(s.tab);
            if !exists(share.tab) || share.seen.as_ref().is_some_and(lost) {
                share.stop();
            }
        }
    }

    pub(super) fn count(&self) -> usize {
        self.list.len()
    }
}

/// Reports the end of a share once both its sources are idle.
struct Over(Proxy, u64);

impl Drop for Over {
    fn drop(&mut self) {
        send(&self.0, ShareEvent::Ended(self.1));
    }
}

/// The pickers of a window's tabs, and what this window did for shares.
#[derive(Default)]
pub(super) struct ShareUi {
    /// The first of a tab is shown while the tab is.
    pickers: Vec<Picker>,
    /// Hidden tabs asked for one frame.
    glances: HashSet<TabId>,
    /// [`Shares::version`] the bar shows.
    version: u64,
}

/// A line of the bar.
pub(super) struct ShareLine {
    pub text: String,
    /// "Share this tab instead" makes sense here.
    pub switch: bool,
}

impl App {
    fn shown_picker(&self) -> Option<usize> {
        let tab = self.tabs.active()?.id();
        self.sharing.pickers.iter().position(|p| p.tab == tab)
    }

    pub(super) fn picker_of_share(&self) -> bool {
        self.shown_picker().is_some()
    }

    /// Engine events this module handles; `true` = consumed.
    pub(super) fn share_event(&mut self, tab: TabId, event: &EngineEvent) -> bool {
        match event {
            EngineEvent::DisplayCapture(request) => {
                self.open_share_picker(tab, request.clone());
                true
            }
            EngineEvent::LoadStarted { .. } => {
                self.sharing.pickers.retain(|p| p.tab != tab);
                self.request_page_redraw();
                false
            }
            EngineEvent::FrameReady(frame) if self.sharing.glances.remove(&tab) => {
                let list = Arc::clone(&frame.display_list);
                self.preview_tab(tab, &list);
                false
            }
            _ => false,
        }
    }

    fn open_share_picker(&mut self, tab: TabId, request: Request) {
        if automation_enabled() {
            eprintln!("lumen-share: ask {}", request.origin);
        }
        let mut shares = self.shares.borrow_mut();
        shares.next += 1;
        let picker = Picker::new(
            shares.next,
            tab,
            request,
            display::system_audio_offered(),
        );
        drop(shares);
        if picker.lists_targets() {
            let (id, alive) = (picker.id, Arc::downgrade(&picker.alive));
            let proxy = Arc::clone(&self.proxy);
            let _ = std::thread::Builder::new()
                .name("lumen-share-list".into())
                .spawn(move || list_targets(id, &alive, &proxy));
        }
        self.sharing.pickers.push(picker);
        self.requests.push(WindowRequest::ShareTabs);
        self.request_page_redraw();
    }

    /// The tabs of every window of this profile, for the pickers here.
    pub(super) fn offer_tabs(&mut self, tabs: &[(TabId, String)]) -> Vec<TabId> {
        let mut wanted = Vec::new();
        for p in &mut self.sharing.pickers {
            let offered = tabs.iter().filter(|(t, _)| p.offers_tab(*t));
            let now: Vec<_> = offered
                .map(|(t, title)| (Source::Tab(*t), title.clone()))
                .collect();
            for (source, _) in &now {
                let Source::Tab(tab) = source else { continue };
                let new = |e: &share::Entry| e.source == *source && e.preview.is_some();
                if !p.entries().iter().any(new) {
                    wanted.push(*tab);
                }
            }
            p.offer(true, now);
        }
        self.request_page_redraw();
        wanted
    }

    /// Make previews of those of `tabs` that are here.
    pub(super) fn preview_tabs(&mut self, tabs: &[TabId]) {
        for &tab in tabs {
            let Some(t) = self.tabs.tabs().iter().find(|t| t.id() == tab) else {
                continue;
            };
            if let Some(frame) = t.frame() {
                let list = Arc::clone(&frame.display_list);
                self.preview_tab(tab, &list);
            } else if let Some((engine, _)) = self.tabs.engine_of(tab)
                && self.sharing.glances.insert(tab)
            {
                let _ = engine.send(EngineCommand::Glance);
            }
        }
    }

    /// Draw a small picture of `tab` for whoever has a picker open.
    fn preview_tab(&self, tab: TabId, list: &DisplayList) {
        let Some(t) = self.tabs.tabs().iter().find(|t| t.id() == tab) else {
            return;
        };
        let view = self.page_viewport();
        if view.width < 1.0 || view.height < 1.0 {
            return;
        }
        let scale = (share::PREVIEW.0 as f32 / view.width)
            .min(share::PREVIEW.1 as f32 / view.height)
            .min(self.page_scale());
        let w = ((view.width * scale) as u32).max(1);
        let h = ((view.height * scale) as u32).max(1);
        let mut pixels = vec![0u32; (w * h) as usize];
        let mut target = FrameBufferMut {
            width: w,
            height: h,
            pixels: &mut pixels,
        };
        let params = RasterParams {
            dest: Rect::new(0.0, 0.0, w as f32, h as f32),
            scroll: t.scroll(),
            scale,
            fixed_offset: Point::ZERO,
        };
        self.rasterizer
            .rasterize(list, &*self.text, &mut target, &params);
        let rgba = pixels
            .iter()
            .flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8, 255])
            .collect();
        let image = ImageRef::from(DecodedImage::raster(w, h, rgba));
        send(
            &self.proxy,
            ShareEvent::Preview(0, Source::Tab(tab), image),
        );
    }

    /// What the worker threads found; `picker` 0: any that shows it.
    pub(super) fn picker_news(&mut self, picker: u64, news: &ShareEvent) {
        for p in &mut self.sharing.pickers {
            if picker != 0 && p.id != picker {
                continue;
            }
            match news {
                ShareEvent::Targets(_, targets) => {
                    let row = |t: &Target| (Source::Target(t.clone()), t.title.clone());
                    p.offer(false, targets.iter().map(row).collect());
                }
                ShareEvent::Preview(_, source, image) => p.set_preview(source, image.clone()),
                _ => {}
            }
        }
        if self.shown_picker().is_some() {
            self.request_page_redraw();
        }
    }

    // --- the picker -----------------------------------------------------------

    /// The shown picker's display list and rect.
    pub(super) fn share_overlay(&mut self) -> Option<(DisplayList, Rect)> {
        let shown = self.shown_picker();
        let page = self.page_rect();
        for (i, p) in self.sharing.pickers.iter_mut().enumerate() {
            if Some(i) == shown {
                p.seen(Instant::now());
            } else {
                p.unseen();
            }
        }
        let p = &self.sharing.pickers[shown?];
        let layout = p.layout(page);
        let list = share::build(p, &layout, &*self.text, &self.theme, &self.fonts);
        Some((list, layout.card))
    }

    fn share_outcome(&mut self, outcome: Outcome) {
        let Some(at) = self.shown_picker() else {
            return;
        };
        match outcome {
            Outcome::Nothing => return,
            Outcome::Changed => {}
            Outcome::Cancel => {
                let picker = self.sharing.pickers.remove(at);
                picker.request.answer.give(Err(Refusal::Denied));
            }
            Outcome::Share => {
                let picker = self.sharing.pickers.remove(at);
                self.start_share(&picker);
            }
        }
        self.request_page_redraw();
    }

    /// A pointer move; `true` when the picker takes it: while it is shown the
    /// page gets nothing.
    pub(super) fn share_pointer(&mut self, p: Point) -> bool {
        let Some(at) = self.shown_picker() else {
            return false;
        };
        let layout = self.sharing.pickers[at].layout(self.page_rect());
        let hit = layout.hit(p);
        if hit != self.sharing.pickers[at].hover {
            self.sharing.pickers[at].hover = hit;
            self.request_page_redraw();
        }
        if p.y < self.page_top() {
            return false;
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
        true
    }

    /// A mouse button while the picker is shown; `true` = consumed.
    pub(super) fn share_button(&mut self, state: ElementState, button: MouseButton) -> bool {
        // (The release of a press on the page belongs to the page.)
        let (Some(at), Some(p), false) = (self.shown_picker(), self.pointer, self.page_pressed)
        else {
            return false;
        };
        if p.y < self.page_top() {
            return false;
        }
        let page = self.page_rect();
        let picker = &mut self.sharing.pickers[at];
        let hit = picker.layout(page).hit(p);
        if button != MouseButton::Left {
            return true;
        }
        if state == ElementState::Pressed {
            picker.pressed = hit;
            return true;
        }
        let pressed = picker.pressed.take();
        if let Some(hit) = hit.filter(|h| Some(*h) == pressed) {
            let outcome = picker.click(hit, Instant::now());
            self.share_outcome(outcome);
        }
        true
    }

    /// A key for the shown picker; `true` = consumed.
    pub(super) fn share_key(&mut self, key: msg::Key, shift: bool) -> bool {
        let Some(at) = self.shown_picker() else {
            return false;
        };
        let page = self.page_rect();
        let picker = &mut self.sharing.pickers[at];
        let columns = picker.layout(page).columns;
        let outcome = picker.key(key, shift, columns, Instant::now());
        self.share_outcome(outcome);
        true
    }

    /// Wheel while the picker is shown; `true` = consumed.
    pub(super) fn share_wheel(&mut self, delta: MouseScrollDelta) -> bool {
        let Some(at) = self.shown_picker() else {
            return false;
        };
        let rows = match delta {
            MouseScrollDelta::LineDelta(_, y) => -y,
            MouseScrollDelta::PixelDelta(d) => (-d.y / 100.0) as f32,
        };
        let layout = self.sharing.pickers[at].layout(self.page_rect());
        let rows = if rows > 0.0 { rows.ceil() } else { rows.floor() };
        if self.sharing.pickers[at].scroll(rows as isize, &layout) {
            self.request_page_redraw();
        }
        true
    }

    // --- shares ---------------------------------------------------------------

    /// Open what was chosen in `picker`.
    fn start_share(&mut self, picker: &Picker) {
        let Some((source, title, sound)) = picker.choice() else {
            return;
        };
        let (tab, request) = (picker.tab, picker.request.clone());
        let mut opened = Opened {
            tab,
            request,
            surface: source.surface(),
            title: title.to_owned(),
            video: Err(String::new()),
            audio: None,
            seen: None,
        };
        match source {
            Source::Tab(seen) => {
                let (seen, video) = share_tab(*seen, &self.rasterizer, &self.text);
                (opened.seen, opened.video) = (seen, video);
                send(&self.proxy, ShareEvent::Opened(Box::new(opened)));
            }
            // (Opening takes a moment.)
            Source::Target(target) => {
                let (target, proxy) = (target.clone(), Arc::clone(&self.proxy));
                let _ = std::thread::Builder::new()
                    .name("lumen-share-open".into())
                    .spawn(move || {
                        opened.video = display::open(&target);
                        if sound && opened.video.is_ok() {
                            opened.audio = display::system_audio()
                                .inspect_err(|e| eprintln!("lumen: {e}"))
                                .ok();
                        }
                        send(&proxy, ShareEvent::Opened(Box::new(opened)));
                    });
            }
        }
    }

    /// The bar's lines.
    pub(super) fn share_lines(&self) -> Vec<ShareLine> {
        let shares = self.shares.borrow();
        let active = self.tabs.active().map(Tab::id);
        let line = |s: &Share| {
            let seen = s.seen.as_ref().map(|s| s.tab);
            ShareLine {
                text: share::describe(&s.origin, s.surface, &s.title, seen == Some(s.tab)),
                switch: s.switching && seen.is_some() && active != seen && active != Some(s.tab),
            }
        };
        shares.list.iter().map(line).collect()
    }

    pub(super) fn share_count(&self) -> usize {
        self.shares.borrow().count()
    }

    /// "Stop sharing" in line `i` of the bar.
    pub(super) fn stop_share(&mut self, i: usize) {
        let shares = self.shares.borrow();
        if let Some(share) = shares.list.get(i) {
            share.stop();
        }
    }

    /// "Share this tab instead" in line `i` of the bar.
    pub(super) fn switch_share(&mut self, i: usize) {
        if !self.share_lines().get(i).is_some_and(|l| l.switch) {
            return;
        }
        let Some(tab) = self.tabs.active() else {
            return;
        };
        let (id, title) = (tab.id(), tab.display_title().to_owned());
        let mut shares = self.shares.borrow_mut();
        let share = &mut shares.list[i];
        if let Some(seen) = &mut share.seen {
            seen.tab = id;
            seen._mark = capture_use::begin_display(id);
            *seen.view.lock().unwrap_or_else(|e| e.into_inner()) = None;
            share.title = title;
            shares.version += 1;
        }
    }

    /// Once per event batch: keep the tabs being seen awake, hand on what
    /// they show now, and let the bar follow the list.
    pub(super) fn sync_shares(&mut self, now: Instant) {
        let shares = Rc::clone(&self.shares);
        let shares = shares.borrow();
        if shares.version != self.sharing.version {
            self.sharing.version = shares.version;
            // (The bar takes its height from the page.)
            self.viewport_dirty = true;
            self.request_redraw();
            let seen = shares.list.iter().filter_map(|s| s.seen.as_ref());
            let seen: Vec<TabId> = seen.map(|s| s.tab).collect();
            self.tabs.set_watched(&seen, now);
        }
        let scale = self.page_scale();
        for seen in shares.list.iter().filter_map(|s| s.seen.as_ref()) {
            let Some(tab) = self.tabs.tabs().iter().find(|t| t.id() == seen.tab) else {
                continue;
            };
            let Some(frame) = tab.frame() else { continue };
            let new = TabView {
                list: Arc::clone(&frame.display_list),
                scroll: tab.scroll(),
                viewport: self.page_viewport(),
                scale,
            };
            let mut view = seen.view.lock().unwrap_or_else(|e| e.into_inner());
            if view.as_ref().is_none_or(|old| !old.same(&new)) {
                *view = Some(new);
                drop(view);
                seen.signal.0.changed();
            }
        }
    }

    /// Automation `share …`.
    pub(super) fn automation_share(&mut self, what: &str) {
        match what {
            "stop" => self.stop_share(0),
            "switch" => self.switch_share(0),
            _ => {
                let Some(at) = self.shown_picker() else {
                    eprintln!("lumen-automation: no share picker");
                    return;
                };
                let now = Instant::now();
                let picker = &mut self.sharing.pickers[at];
                let outcome = match what {
                    "ok" => picker.click(share::Hit::Share, now),
                    "cancel" => picker.click(share::Hit::Cancel, now),
                    "audio" => picker.click(share::Hit::Audio, now),
                    title => {
                        let title = title.strip_prefix("choose ").unwrap_or(title);
                        let found = picker.entries().iter().position(|e| e.title == title);
                        found.map_or(Outcome::Nothing, |i| {
                            let pane = picker.entries()[i].source.surface();
                            picker.click(share::Hit::Pane(pane), now);
                            picker.click(share::Hit::Entry(i), now)
                        })
                    }
                };
                eprintln!("lumen-share: {outcome:?}");
                self.share_outcome(outcome);
            }
        }
    }
}

/// `share` runs or failed: answer the page and put it on the list.
pub(super) fn begin_share(shares: &Rc<RefCell<Shares>>, proxy: &Proxy, opened: Opened) {
    let answer = opened.request.answer.clone();
    let video = match opened.video {
        Ok(video) => video,
        Err(e) => {
            eprintln!("lumen: {e}");
            answer.give(Err(Refusal::Failed));
            return;
        }
    };
    if automation_enabled() {
        let surface = opened.surface.as_str();
        eprintln!("lumen-share: on {surface} {}", opened.title);
    }
    let mut list = shares.borrow_mut();
    list.next += 1;
    let id = list.next;
    let over = Arc::new(Over(Arc::clone(proxy), id));
    for source in opened.audio.iter().chain([&video]) {
        let over = Arc::clone(&over);
        source.when_idle(move || drop(over));
    }
    let focus = opened.seen.as_ref().filter(|s| s.tab != opened.tab);
    let focus = focus.map(|seen| {
        let (tab, proxy) = (seen.tab, Arc::clone(proxy));
        Focus(Arc::new(move || send(&proxy, ShareEvent::Focus(tab))))
    });
    let grant = Grant {
        video: Arc::clone(&video),
        audio: opened.audio.clone(),
        surface: opened.surface,
        focus,
    };
    list.list.push(Share {
        id,
        tab: opened.tab,
        origin: opened.request.origin.clone(),
        surface: opened.surface,
        title: opened.title,
        switching: opened.request.options.switching,
        video,
        audio: opened.audio,
        seen: opened.seen,
        _mark: capture_use::begin_display(opened.tab),
    });
    list.version += 1;
    drop(list);
    answer.give(Ok(grant));
}

pub(super) fn share_ended(shares: &Rc<RefCell<Shares>>, id: u64) {
    let mut shares = shares.borrow_mut();
    let Some(at) = shares.list.iter().position(|s| s.id == id) else {
        return;
    };
    shares.version += 1;
    let share = shares.list.remove(at);
    if automation_enabled() {
        eprintln!("lumen-share: off {} {}", share.surface.as_str(), share.title);
    }
}

/// List the screens and windows and make their previews while the picker is
/// open.
fn list_targets(id: u64, alive: &Weak<()>, proxy: &Proxy) {
    let open = || alive.strong_count() > 0;
    let mut previewed: Vec<(Surface, isize)> = Vec::new();
    let mut last = Vec::new();
    while open() {
        let targets = display::targets();
        if targets != last {
            send(proxy, ShareEvent::Targets(id, targets.clone()));
        }
        for t in &targets {
            if !open() {
                return;
            }
            if previewed.contains(&(t.surface, t.id)) {
                continue;
            }
            previewed.push((t.surface, t.id));
            let (w, h) = share::PREVIEW;
            if let Some((w, h, rgba)) = display::preview(t, w, h) {
                let image = ImageRef::from(DecodedImage::raster(w, h, rgba));
                let source = Source::Target(t.clone());
                send(proxy, ShareEvent::Preview(id, source, image));
            }
        }
        last = targets;
        let next = Instant::now() + RELIST;
        while open() && Instant::now() < next {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

// --- tabs as pictures ----------------------------------------------------------

/// What a tab shows.
#[derive(Clone, Debug)]
struct TabView {
    list: Arc<DisplayList>,
    scroll: Point,
    /// In document px.
    viewport: Size,
    /// Device px per document px.
    scale: f32,
}

impl TabView {
    fn same(&self, other: &TabView) -> bool {
        Arc::ptr_eq(&self.list, &other.list)
            && (self.scroll, self.viewport, self.scale)
                == (other.scroll, other.viewport, other.scale)
    }

    fn size(&self) -> (u32, u32) {
        let side = |v: f32| ((v * self.scale).round() as u32).max(2);
        (side(self.viewport.width), side(self.viewport.height))
    }
}

/// Share tab `tab`: the window fills the view ([`App::sync_shares`]), a
/// thread of the share draws it.
fn share_tab(
    tab: TabId,
    rasterizer: &Arc<dyn Rasterizer>,
    text: &Arc<dyn TextSystem>,
) -> (Option<Seen>, Result<Arc<TrackSource>, String>) {
    let view: Arc<Mutex<Option<TabView>>> = Arc::default();
    let (tell, told) = channel();
    let picture = TabPicture {
        view: Arc::clone(&view),
        rasterizer: Arc::clone(rasterizer),
        text: Arc::clone(text),
        drawn: None,
        pixels: Vec::new(),
        planes: Vec::new(),
        pool: FramePool::default(),
        videos: Vec::new(),
        images: Vec::new(),
        frames: Vec::new(),
    };
    let video = display::feed(move |signal| {
        let _ = tell.send(Arc::clone(signal));
        Ok(Box::new(picture))
    });
    let seen = told.recv().ok().map(|signal| Seen {
        tab,
        view,
        signal: SignalRef(signal),
        _mark: capture_use::begin_display(tab),
    });
    (seen, video)
}

/// Draws a tab as the window would, at the size that is wanted, and only
/// where it changed.
struct TabPicture {
    view: Arc<Mutex<Option<TabView>>>,
    rasterizer: Arc<dyn Rasterizer>,
    text: Arc<dyn TextSystem>,
    /// What `pixels` show.
    drawn: Option<(TabView, PageShown)>,
    pixels: Vec<u32>,
    /// The same as I420.
    planes: Vec<u8>,
    pool: FramePool,
    videos: Vec<VideoShown>,
    images: Vec<ImageShown>,
    frames: Vec<FrameShown>,
}

impl Picture for TabPicture {
    fn size(&self) -> Option<(u32, u32)> {
        let view = self.view.lock().unwrap_or_else(|e| e.into_inner());
        view.as_ref().map(TabView::size)
    }

    /// Videos, animated images and frames change without a new list.
    fn moves(&self) -> bool {
        !(self.videos.is_empty() && self.images.is_empty() && self.frames.is_empty())
    }

    fn grab(&mut self, bound: Option<(u32, u32)>, again: bool) -> Grabbed {
        let view = self.view.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let Some(view) = view else {
            return Grabbed::Same;
        };
        let full = view.size();
        let (w, h) = bounded(full.0, full.1, bound);
        let (w, h) = ((w & !1).max(2), (h & !1).max(2));
        let dest = PxRect { x: 0, y: 0, w, h };
        let shown = PageShown {
            scroll: view.scroll,
            scale: view.scale * w as f32 / full.0 as f32,
            dest,
            overlays: false,
        };
        let list = &*view.list;
        let now = Instant::now();
        let region = match &self.drawn {
            Some((old, was)) if *was == shown => {
                let same = Arc::ptr_eq(&old.list, &view.list);
                let mut damage = video_damage(&self.videos, list);
                damage = union_damage(damage, image_damage(&self.images, list, now));
                damage = union_damage(damage, frame_damage(&self.frames, list));
                if !same {
                    damage = union_damage(damage, list_damage(&old.list, list));
                }
                page_region(damage, &shown)
            }
            _ => {
                self.pixels.clear();
                self.pixels.resize((w * h) as usize, 0);
                self.planes.resize(PixelFormat::I420.size(w, h), 0);
                Some(dest)
            }
        };
        self.videos = video_serials(list);
        self.images = image_serials(list, now);
        self.frames = frame_serials(list);
        if let Some(r) = region {
            let at = Point::new(r.x as f32 / shown.scale, r.y as f32 / shown.scale);
            let params = RasterParams {
                dest: Rect::new(r.x as f32, r.y as f32, r.w as f32, r.h as f32),
                scroll: Point::new(view.scroll.x + at.x, view.scroll.y + at.y),
                scale: shown.scale,
                fixed_offset: at,
            };
            let mut target = FrameBufferMut {
                width: w,
                height: h,
                pixels: &mut self.pixels,
            };
            self.rasterizer
                .rasterize(list, &*self.text, &mut target, &params);
            let rows = r.y as usize..(r.y + r.h) as usize;
            lumen_media::yuv::xrgb_to_i420(&self.pixels, w as usize, rows, &mut self.planes);
        }
        self.drawn = Some((view, shown));
        if region.is_none() && !again {
            return Grabbed::Same;
        }
        let planes = &self.planes;
        Grabbed::Frame(self.pool.frame(w, h, PixelFormat::I420, |f| {
            f.timestamp_us = now_us();
            f.data.copy_from_slice(planes);
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_common::display::{CornerRadii, DisplayItem};
    use lumen_common::style::Color;

    fn list(x: f32) -> Arc<DisplayList> {
        let mut list = DisplayList::new(Size::new(200.0, 400.0), Color::WHITE);
        list.push(DisplayItem::Rect {
            rect: Rect::new(x, 20.0, 20.0, 20.0),
            color: Color::BLACK,
            radii: CornerRadii::ZERO,
        });
        Arc::new(list)
    }

    /// Fills what it is told to and remembers it.
    struct Seen(Arc<Mutex<Vec<Rect>>>);

    impl Rasterizer for Seen {
        fn rasterize(
            &self,
            _: &DisplayList,
            _: &dyn TextSystem,
            target: &mut FrameBufferMut<'_>,
            params: &RasterParams,
        ) {
            self.0.lock().unwrap().push(params.dest);
            let d = params.dest;
            for y in d.y as u32..d.max_y() as u32 {
                for x in d.x as u32..d.max_x() as u32 {
                    target.pixels[(y * target.width + x) as usize] = 0x00ff_ffff;
                }
            }
        }
    }

    #[test]
    fn a_tab_is_drawn_where_it_changed_at_the_size_wanted() {
        let drawn = Arc::new(Mutex::new(Vec::new()));
        let view: Arc<Mutex<Option<TabView>>> = Arc::default();
        let mut p = TabPicture {
            view: Arc::clone(&view),
            rasterizer: Arc::new(Seen(Arc::clone(&drawn))),
            text: Arc::new(lumen_common::fakes::FixedWidthText::default()),
            drawn: None,
            pixels: Vec::new(),
            planes: Vec::new(),
            pool: FramePool::default(),
            videos: Vec::new(),
            images: Vec::new(),
            frames: Vec::new(),
        };
        assert!(matches!(p.grab(None, true), Grabbed::Same), "no frame yet");
        let show = |x: f32, scroll: f32| {
            *view.lock().unwrap() = Some(TabView {
                list: list(x),
                scroll: Point::new(0.0, scroll),
                viewport: Size::new(200.0, 100.0),
                scale: 2.0,
            });
        };
        let size = |g: Grabbed| match g {
            Grabbed::Frame(f) => Some((f.width, f.height, f.data[0])),
            _ => None,
        };
        show(10.0, 0.0);
        assert_eq!(size(p.grab(None, false)), Some((400, 200, 235)));
        assert!(size(p.grab(None, false)).is_none(), "nothing changed");
        assert!(size(p.grab(None, true)).is_some() && !p.moves());
        assert_eq!(drawn.lock().unwrap().len(), 1);
        show(12.0, 0.0);
        assert!(size(p.grab(None, false)).is_some());
        let part = drawn.lock().unwrap()[1];
        assert!(part.width < 60.0 && part.height < 60.0, "{part:?}");
        show(12.0, 8.0);
        assert!(size(p.grab(None, false)).is_some());
        assert_eq!(drawn.lock().unwrap()[2].width, 400.0, "scrolled");
        assert_eq!(
            size(p.grab(Some((100, 100)), true)).map(|s| (s.0, s.1)),
            Some((100, 50))
        );
    }
}
