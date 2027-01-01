//! Shell ⇄ engine messages.
//!
//! Every live tab has one engine thread (owned by `lumen-page`). The shell
//! (UI thread) sends [`EngineCommand`]s over a `std::sync::mpsc::Sender`; the
//! engine reports [`EngineEvent`]s through an [`EventSink`] (the shell's
//! implementation wakes the winit event loop).
//!
//! Division of responsibility:
//! - **Shell** owns navigation *policy and state*: per-tab session history
//!   (back/forward list), scroll offsets, omnibox, which tabs are live. Link
//!   clicks, back/forward and reloads become `Navigate` commands of the
//!   matching [`LoadKind`], each preceded by the [`SessionEntry`] they
//!   commit to.
//! - **Engine** owns loading and rendering of exactly one document at a time
//!   (including its scripts), and reports results. It never navigates on its
//!   own: link clicks and script navigations come back as
//!   [`EngineEvent::OpenUrl`], `history.back()` as
//!   [`EngineEvent::HistoryTraverse`]. Only fragment navigations stay inside
//!   the engine (reported like `pushState`, as
//!   [`EngineEvent::HistoryUpdate`]).
//! - Coordinates in [`InputEvent`]s are **document** CSS px (the shell adds
//!   its scroll offset); the engine learns the scroll offset only for script
//!   (`scrollY`, viewport-relative rects) via [`EngineCommand::ScrollPosition`].

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};

use crate::display::DisplayList;
use crate::forms::SelectedFile;
use crate::geom::{EdgeSizes, Point, Rect, Size};
use crate::net::{BodyPart, Initiator, ResponseHead};
use crate::security::Sandbox;
use crate::style::{Color, ColorScheme, Cursor};
use crate::web_storage::SessionStorage;
use crate::{Error, Origin, Url};

/// Identifies a tab for the lifetime of the process (never reused).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TabId(pub u64);

impl TabId {
    /// The next one: tabs come from the shell and from pages that open
    /// windows.
    pub fn fresh() -> TabId {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        TabId(NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
    }
}

/// A window a page opened. Its engine runs already: script has its document
/// before the shell has a tab for it. What the engine tells meanwhile waits
/// for [`OpenedWindow::attach`]; if the shell drops this, the window closes.
#[derive(Clone)]
pub struct OpenedWindow {
    pub tab: TabId,
    engine: std::sync::mpsc::Sender<EngineCommand>,
    events: Arc<LateSink>,
}

#[derive(Default)]
struct LateSink(std::sync::Mutex<LateEvents>);

#[derive(Default)]
struct LateEvents {
    waiting: Vec<EngineEvent>,
    sink: Option<Arc<dyn EventSink>>,
}

impl EventSink for LateSink {
    fn send(&self, tab: TabId, event: EngineEvent) {
        let mut events = self.0.lock().unwrap_or_else(|e| e.into_inner());
        match &events.sink {
            Some(sink) => sink.send(tab, event),
            None => events.waiting.push(event),
        }
    }
}

impl OpenedWindow {
    /// The window of the tab `tab`, whose engine listens to `engine` and
    /// sends its events to the sink returned.
    pub fn new(
        tab: TabId,
        engine: std::sync::mpsc::Sender<EngineCommand>,
    ) -> (OpenedWindow, Arc<dyn EventSink>) {
        let events = Arc::new(LateSink::default());
        let window = OpenedWindow {
            tab,
            engine,
            events: Arc::clone(&events),
        };
        (window, events)
    }

    /// Hand `sink` the engine's events, first those that waited, and get its
    /// command channel.
    pub fn attach(&self, sink: Arc<dyn EventSink>) -> std::sync::mpsc::Sender<EngineCommand> {
        let mut events = self.events.0.lock().unwrap_or_else(|e| e.into_inner());
        for event in std::mem::take(&mut events.waiting) {
            sink.send(self.tab, event);
        }
        events.sink = Some(sink);
        self.engine.clone()
    }
}

impl std::fmt::Debug for OpenedWindow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("OpenedWindow").field(&self.tab).finish()
    }
}

impl PartialEq for OpenedWindow {
    fn eq(&self, other: &OpenedWindow) -> bool {
        self.tab == other.tab
    }
}

/// A small window as `window.open()` asks for it: the page's size and the
/// window's corner, CSS px. What is not said is the browser's to choose.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PopupShape {
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub width: Option<i32>,
    pub height: Option<i32>,
    /// Above all other windows, in the lower right corner (Document
    /// Picture-in-Picture).
    pub on_top: bool,
}

impl PopupShape {
    /// Pages get no smaller one.
    pub const MIN: i32 = 100;

    /// The page's size in a window opened from one with a page of `size`.
    pub fn page(&self, size: Size) -> Size {
        let or = |asked: Option<i32>, own: f32| asked.map_or(own, |v| v.max(Self::MIN) as f32);
        Size::new(or(self.width, size.width), or(self.height, size.height))
    }
}

/// Where a browser window is, device px. All zero: not known.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WindowPlace {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    /// The height of the browser's own part, above the page.
    pub top: i32,
    /// A small window ([`PopupShape`]), which its page may move.
    pub popup: bool,
}

/// What a discarded tab's window is to the others it is connected with. The
/// tab's next engine takes it ([`TabSpawner::wake`]); dropped, the window has
/// closed.
#[derive(Clone)]
pub struct SleepingWindow(pub Arc<dyn std::any::Any + Send + Sync>);

impl std::fmt::Debug for SleepingWindow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SleepingWindow")
    }
}

impl PartialEq for SleepingWindow {
    fn eq(&self, other: &SleepingWindow) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// How to load in [`EngineCommand::Navigate`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LoadKind {
    /// A new navigation (typed URL, link, script): cache allowed. To a URL
    /// that differs from the document's only by its fragment, it scrolls
    /// instead of loading.
    #[default]
    Normal,
    /// User reload: ask the server whether the document changed,
    /// subresources as cached.
    Reload,
    /// The same with everything from the server again (Ctrl+F5).
    HardReload,
    /// `location.reload()`, `history.go(0)`.
    ScriptReload,
    /// Back/forward (or a discarded tab coming back) to an existing
    /// session-history entry: `popstate` without a load when the current
    /// document is the one the entry belongs to
    /// ([`SessionEntry::document`]), else a load.
    Traverse,
}

impl LoadKind {
    /// Loads an existing entry again (its scroll offset is restored).
    pub fn is_reload(self) -> bool {
        matches!(
            self,
            LoadKind::Reload | LoadKind::HardReload | LoadKind::ScriptReload
        )
    }
}

/// Most entries a tab's session history keeps, as in Chrome.
pub const MAX_SESSION_ENTRIES: u32 = 50;

/// The session-history entry a document shows (`history.state`,
/// `history.length`, `history.scrollRestoration`). The shell owns the list
/// and sends the entry of a navigation ahead of its `Navigate`
/// ([`EngineCommand::SetSessionEntry`]); the engine keeps it current for
/// script and reports changes with [`EngineEvent::HistoryUpdate`] and
/// [`EngineEvent::ScrollRestoration`].
#[derive(Clone, Debug, PartialEq)]
pub struct SessionEntry {
    /// The document the entry belongs to: entries made by one document
    /// (`pushState`, fragments) share it, also after that document was
    /// loaded again. 0: none.
    pub document: u64,
    /// `history.state` as JSON.
    pub state: Option<Arc<str>>,
    /// Offset the user left the entry at (same-document traversals restore
    /// it in the engine, loads in the shell).
    pub scroll: Point,
    /// `history.scrollRestoration == "manual"`.
    pub manual_scroll: bool,
    /// Position in the list and the list's length.
    pub index: u32,
    pub length: u32,
    /// The Navigation API's view of the list.
    pub nav: NavList,
    /// The shell had given up the tab's document to save memory and loads it
    /// again (`document.wasDiscarded`).
    pub discarded: bool,
}

/// What the Navigation API knows of one session-history entry.
#[derive(Clone, Debug, PartialEq)]
pub struct NavEntry {
    /// `key` stays when the entry is replaced, `id` does not (random).
    pub key: u64,
    pub id: u64,
    /// `navigation.updateCurrentEntry({ state })` as JSON.
    pub state: Option<Arc<str>>,
    pub url: Url,
    /// [`SessionEntry::document`] of the entry, and that document's origin
    /// once it was shown: script sees only entries of its own origin.
    pub document: u64,
    pub origin: Option<Origin>,
}

impl NavEntry {
    pub fn new(url: Url, document: u64) -> NavEntry {
        NavEntry {
            key: NavEntry::fresh(),
            id: NavEntry::fresh(),
            state: None,
            url,
            document,
            origin: None,
        }
    }

    /// A number no other entry has.
    pub fn fresh() -> u64 {
        use std::hash::BuildHasher;
        static NEXT: AtomicU64 = AtomicU64::new(0);
        std::hash::RandomState::new().hash_one(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

/// The list's entries and which of them is the current one. Empty until a
/// document has loaded.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NavList {
    pub entries: Arc<Vec<NavEntry>>,
    pub at: usize,
}

impl NavList {
    pub fn current(&self) -> Option<&NavEntry> {
        self.entries.get(self.at)
    }

    pub fn current_mut(&mut self) -> Option<&mut NavEntry> {
        Arc::make_mut(&mut self.entries).get_mut(self.at)
    }

    /// An entry for `url` after the current one, instead of those there.
    /// (made by the same document).
    pub fn push(&mut self, url: Url) {
        let entries = Arc::make_mut(&mut self.entries);
        entries.truncate(self.at + 1);
        let mut entry = NavEntry::new(url, 0);
        if let Some(current) = entries.last() {
            entry.document = current.document;
            entry.origin.clone_from(&current.origin);
        }
        entries.push(entry);
        if entries.len() > MAX_SESSION_ENTRIES as usize {
            entries.remove(0);
        }
        self.at = entries.len() - 1;
    }

    /// A document of `origin` shows the current entry at `url`.
    pub fn show(&mut self, url: Url, document: u64, origin: Origin) {
        if self.current().is_none() {
            self.entries = Arc::new(vec![NavEntry::new(url.clone(), document)]);
            self.at = 0;
        }
        if let Some(entry) = self.current_mut() {
            entry.url = url;
            entry.document = document;
            entry.origin = Some(origin);
        }
    }

    /// The entries script of `origin` may see: those around the current one
    /// that are of that origin, as a range.
    pub fn visible(&self, origin: &Origin) -> std::ops::Range<usize> {
        let same = |i: usize| self.entries[i].origin.as_ref() == Some(origin);
        if self.at >= self.entries.len() || !same(self.at) {
            return 0..0;
        }
        let start = (0..self.at).rev().take_while(|&i| same(i)).last();
        let end = (self.at + 1..self.entries.len())
            .take_while(|&i| same(i))
            .last();
        start.unwrap_or(self.at)..end.unwrap_or(self.at) + 1
    }

    /// The current entry was replaced by one for `url`.
    pub fn replace(&mut self, url: Url) {
        if let Some(entry) = self.current_mut() {
            entry.id = NavEntry::fresh();
            entry.state = None;
            entry.url = url;
        }
    }
}

/// What a frame shows at some entry of the tab's history: a URL, and the
/// document and state there.
#[derive(Clone, Debug, PartialEq)]
pub struct FramePoint {
    pub url: Url,
    pub entry: SessionEntry,
    /// Whose document an `about:` URL gives again.
    pub initiator: Initiator,
    /// The markup of `about:srcdoc` then.
    pub srcdoc: Option<Arc<str>>,
}

impl Default for SessionEntry {
    fn default() -> SessionEntry {
        SessionEntry {
            document: 0,
            state: None,
            scroll: Point::ZERO,
            manual_scroll: false,
            index: 0,
            length: 1,
            nav: NavList::default(),
            discarded: false,
        }
    }
}

impl SessionEntry {
    /// The entry the same document appends after this one (`pushState`, a
    /// fragment navigation); entries ahead of this one are dropped. The
    /// caller, who knows its URL, adds it to `nav`.
    pub fn pushed(&self, state: Option<Arc<str>>) -> SessionEntry {
        let index = (self.index + 1).min(MAX_SESSION_ENTRIES - 1);
        SessionEntry {
            document: self.document,
            state,
            scroll: Point::ZERO,
            manual_scroll: self.manual_scroll,
            index,
            length: index + 1,
            nav: self.nav.clone(),
            discarded: self.discarded,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    Back,
    Forward,
}

/// Keyboard modifiers held during an input event.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Modifiers {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    /// Windows/Command key.
    pub meta: bool,
}

/// Non-character keys (DOM `KeyboardEvent.key` names).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NamedKey {
    Enter,
    Tab,
    Backspace,
    Delete,
    Escape,
    ArrowLeft,
    ArrowRight,
    ArrowUp,
    ArrowDown,
    Home,
    End,
    PageUp,
    PageDown,
    Insert,
    Shift,
    Control,
    Alt,
    Meta,
    CapsLock,
    ContextMenu,
    /// A key the IME consumes while it is enabled (`Process`, keyCode 229).
    Process,
    /// `F1`..=`F24`.
    F(u8),
}

/// The logical key (layout- and modifier-aware), as DOM `KeyboardEvent.key`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    /// A printable key, e.g. `'a'`, `'A'` with shift, `' '` for space.
    Character(char),
    Named(NamedKey),
}

/// One key press or release.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct KeyEvent {
    pub key: Key,
    pub modifiers: Modifiers,
    /// Auto-repeat of a held key.
    pub repeat: bool,
}

/// Page input. Pointer coordinates are **document** CSS px. Keyboard input
/// is sent only while the page area has keyboard focus
/// ([`EngineCommand::SetFocus`]) and after the shell's own shortcuts
/// (Ctrl+T/W/L/R/Tab, Alt+←/→, F5 …) have been filtered out.
#[derive(Clone, Debug, PartialEq)]
pub enum InputEvent {
    MouseMove {
        pos: Point,
    },
    MouseDown {
        pos: Point,
        button: MouseButton,
        modifiers: Modifiers,
    },
    /// The mouse moved this far (CSS px) while a page holds the pointer
    /// ([`EngineEvent::PointerLock`]); the presses then name no position.
    LockedMove {
        dx: f32,
        dy: f32,
    },
    /// A completed click is MouseDown followed by MouseUp on the same link.
    MouseUp {
        pos: Point,
        button: MouseButton,
        modifiers: Modifiers,
    },
    /// Pointer left the page area.
    MouseLeave,
    /// Wheel over the page: scroll by `dx`/`dy` document px at `pos` (used
    /// to route the scroll into the frame under the pointer).
    Wheel {
        pos: Point,
        dx: f32,
        dy: f32,
    },
    /// The engine answers every `KeyDown` it does not consume (no
    /// `preventDefault()`, no focused editable element) with
    /// [`EngineEvent::KeyUnhandled`]; the shell then runs its default action
    /// (scrolling keys).
    KeyDown(KeyEvent),
    KeyUp(KeyEvent),
    /// Committed character input (after `KeyDown`; IME commits are split into
    /// chars): `keypress`, then for a focused text control `beforeinput`/
    /// `input` and the insertion (PLAN.md §9). Control characters are ignored.
    Text(char),
    /// IME composition (preedit) update for the focused text control or
    /// editing host: `text` replaces the composition (the first one starts
    /// it: `compositionstart`), `cursor` is the IME caret as a byte offset
    /// into `text` (`None`: at its end). An empty `text` cancels a
    /// composition in progress (`compositionend` with `""`).
    Composition {
        text: String,
        cursor: Option<usize>,
    },
    /// IME commit: `committed` replaces the composition, which ends
    /// (`compositionend`); without a composition it is inserted as one
    /// `insertText` edit.
    CompositionEnd {
        committed: String,
    },
}

/// A JavaScript dialog kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DialogKind {
    Alert,
    Confirm,
    Prompt,
    /// "Leave site?": a `beforeunload` handler objected to closing the page
    /// or going elsewhere (`reload`: to loading it again). It has no message
    /// of the page.
    Leave {
        reload: bool,
    },
}

/// `alert()`/`confirm()`/`prompt()` from script. The tab thread blocks until
/// the shell answers with [`EngineCommand::DialogReply`] (other commands
/// arriving meanwhile are queued; `Shutdown`/`Navigate`/`Stop` dismiss the
/// dialog as cancelled).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DialogRequest {
    pub kind: DialogKind,
    pub message: String,
    /// Initial text of a `Prompt` input field.
    pub default_text: String,
}

/// The user's answer to a [`DialogRequest`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DialogReply {
    /// OK (`true`) or Cancel/Escape/closed (`false`); always `true` is fine for `Alert`.
    pub accepted: bool,
    /// Entered text for an accepted `Prompt`.
    pub text: Option<String>,
}

/// Severity of a console message.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ConsoleLevel {
    Debug,
    Log,
    Info,
    Warn,
    Error,
}

/// One console message (`console.*`, uncaught script errors, page warnings).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConsoleMessage {
    pub level: ConsoleLevel,
    pub text: String,
    /// Script URL (inline scripts: the document URL) and 1-based line, when known.
    pub source: Option<(Url, u32)>,
}

/// A request body of a navigation (form submission with `method=post`).
/// The navigation's method is POST exactly when one is present. Travels as
/// `Arc<PostData>` so messages stay small and the shell keeps it in session
/// history (for a confirmed resubmission) without copying.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PostData {
    /// The `Content-Type` request header: `application/x-www-form-urlencoded`,
    /// `multipart/form-data; boundary=…` or `text/plain;charset=UTF-8`.
    pub content_type: String,
    /// The encoded entry list.
    pub body: Vec<u8>,
}

/// Where the focused text control's caret is (phase 3): the shell draws and
/// blinks the caret itself over the page raster (no engine round-trip per
/// blink) and positions the IME candidate window at it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextInputState {
    /// Caret rectangle, document CSS px (≈ 1 px wide, line-box tall).
    pub caret: Rect,
    /// `caret-color` (resolved; `auto` = the control's text color).
    pub color: Color,
    /// The control's visible text area (padding box), document px: the shell
    /// clips the caret to it.
    pub clip: Rect,
    /// `false` while the selection is not collapsed: no caret is drawn (the
    /// rect still positions the IME window).
    pub show_caret: bool,
    /// A password field: the shell disables the IME (as Windows does).
    pub password: bool,
}

/// One row of a [`SelectPopup`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectPopupItem {
    /// The option's label (or the `<optgroup>`'s `label`), whitespace collapsed.
    pub label: String,
    /// An `<optgroup>` heading: drawn bold, never selectable.
    pub group: bool,
    /// Inside an `<optgroup>`: drawn indented.
    pub indented: bool,
    /// Selectable (not a disabled option, not in a disabled group).
    pub enabled: bool,
}

/// The dropdown list of a `<select>` (single selection, display size 1),
/// opened by a click, Alt+↓/F4 or Space. Drawn and driven by the shell (it
/// may extend beyond the page area); answered with
/// [`EngineCommand::SelectPopupReply`].
#[derive(Clone, Debug, PartialEq)]
pub struct SelectPopup {
    /// The `<select>`'s border box, document px; the list opens below it
    /// (above when there is no room), at least as wide.
    pub anchor: Rect,
    pub items: Vec<SelectPopupItem>,
    /// Index into `items` of the selected option (initially highlighted).
    pub selected: Option<usize>,
    /// The `<select>`'s computed font size, CSS px (row height follows it).
    pub font_size: f32,
}

/// A date/time/color picker request (Chrome's calendar, time list and
/// color chooser popups), opened by a click on the picker indicator (the
/// color button), Alt+↓/↑, F4, Enter/Space on the indicator or
/// `showPicker()`. Drawn and driven by the shell.
#[derive(Clone, Debug, PartialEq)]
pub struct PickerRequest {
    /// `Date`, `Month`, `Week`, `Time`, `DateTimeLocal` or `Color`.
    pub input: crate::forms::InputType,
    /// The control's border box, document px; the picker opens below it
    /// (above when there is no room).
    pub anchor: Rect,
    /// The current (sanitized) value; `""` when empty.
    pub value: String,
    /// Sanitized `min`/`max` values (`""` when absent or invalid).
    pub min: String,
    pub max: String,
    /// The allowed value step in numbers (ms, months for `Month`); `None`
    /// for `step=any` (and colors), with its base.
    pub step: Option<f64>,
    pub step_base: f64,
    /// The control's used color scheme (the picker follows it, as Chrome's).
    pub color_scheme: crate::style::ColorScheme,
    /// The editor's focused field: the time list that takes the keys first.
    pub focus: u8,
}

/// A constraint-validation message to show next to a control (interactive
/// validation blocked a submission, or `reportValidity()`).
#[derive(Clone, Debug, PartialEq)]
pub struct ValidationMessage {
    /// The invalid control's border box, document px; the bubble points at it.
    pub anchor: Rect,
    pub text: String,
}

/// The video for a window of its own.
#[derive(Clone, Debug, PartialEq)]
pub struct PictureInPicture {
    pub surface: crate::media::VideoSurfaceRef,
    /// Of the video, in CSS px.
    pub size: (u32, u32),
}

/// What happens to such a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PictureInPictureNews {
    /// It is there, or has another size now (CSS px).
    Shown { width: u32, height: u32 },
    /// There is none.
    Refused,
    /// The user closed it. `pause`: and is done with the video.
    Closed { pause: bool },
    /// The user pressed its play button.
    TogglePlay,
}

/// Shell → engine.
#[derive(Clone, Debug, PartialEq)]
pub enum EngineCommand {
    /// Of a frame: it lies in what may be a cookie window.
    CookieWindow(CookieWindowCommand),
    /// The user does not wait for the script any longer
    /// ([`EngineEvent::Unresponsive`]).
    GiveUp,
    /// Whether it still answers ([`EngineEvent::Pong`]).
    Ping,
    /// Write this in place of the misspelled word clicked last; `None`: the
    /// word is right, look again.
    Respell(Option<String>),
    /// Fetch the icon of the last [`SiteIconEvent::Wanted`].
    FetchIcon,
    /// The page holds the pointer from now on (`true`), or no more or not:
    /// the user pressed Escape, went elsewhere, or it cannot be had.
    PointerLock(bool),
    /// The page has the whole screen now, or no longer (or not).
    Fullscreen(bool),
    /// What became of the window the page asked for with
    /// [`EngineEvent::PictureInPicture`].
    PictureInPicture(PictureInPictureNews),
    /// The session-history entry the next `Navigate` commits to (sent right
    /// before it; without one, the document is alone in its history).
    SetSessionEntry(SessionEntry),
    /// Between engines of one tab: the frame's next `Navigate` makes no entry
    /// in the tab's history (`location.replace()`).
    ReplaceEntry,
    /// From a frame's engine to the tab's own: the browsing context `frame`
    /// went on, to be found again by going back.
    FramePushed {
        frame: u32,
        from: Box<FramePoint>,
        to: Box<FramePoint>,
    },
    /// The frame shows this again.
    Revisit(Box<FramePoint>),
    /// The window's place changed.
    SetWindowPlace(WindowPlace),
    /// Between engines: the document of a window that script here may have
    /// known is gone.
    WindowLeft,
    /// Load `url`, replacing the current document. Same-document
    /// navigations (see [`LoadKind`]) must not refetch: commit + `ScrollTo`.
    /// `post`: send a POST with this body (form submission, or a
    /// resubmission the user confirmed) — never a same-document navigation
    /// and never served from the cache.
    ///
    /// `initiator`: who asked for it (decides local files, `SameSite`
    /// cookies and `Origin`).
    Navigate {
        url: Url,
        kind: LoadKind,
        post: Option<Arc<PostData>>,
        initiator: Initiator,
    },
    /// The tab's `sessionStorage`, sent before the first `Navigate`.
    SetSessionStorage(SessionStorage),
    /// The user wants to close the tab: fire `beforeunload` (asking the user
    /// if the page objects) and answer with [`EngineEvent::CloseAnswer`].
    AskClose,
    /// Abort the current load; keep showing whatever was last rendered.
    Stop,
    /// Viewport size in CSS px and device scale; triggers relayout + new frame.
    /// The shell sends this once right after spawning, before `Navigate`.
    Resize {
        viewport: Size,
        scale: f32,
    },
    Input(InputEvent),
    /// Tab became visible / hidden. Hidden engines must not emit frames and
    /// should drop rebuildable caches (display list, decoded images may be
    /// refetched from the HTTP cache); script timers are throttled to 1 Hz
    /// and animation frames stop.
    SetVisible(bool),
    /// A hidden tab: send one frame, for a small picture of it. The page
    /// does not hear of it.
    Glance,
    /// Nothing the page plays is heard (or it is again).
    Mute(bool),
    /// The shell's current scroll offset (document px at the viewport's
    /// top-left), sent when it changes, at most once per shell frame.
    ScrollPosition(Point),
    /// The page area gained (`true`) or lost keyboard focus (omnibox focused,
    /// window deactivated).
    SetFocus(bool),
    /// The `<iframe name>` of this frame's element changed: update
    /// `window.name` (a browsing-context rename does not reload the frame).
    SetWindowName(String),
    /// The OS light/dark preference; sent right after spawning (with
    /// `Resize`) and whenever it changes. Until then: `Light`.
    SetColorScheme(ColorScheme),
    /// Answer to the pending [`EngineEvent::Dialog`].
    DialogReply(DialogReply),
    /// Clipboard text for the paste the engine asked for with
    /// [`EngineEvent::RequestPaste`] (empty when the clipboard has no text).
    Paste(String),
    /// Answer to [`EngineEvent::FileChooser`]: the number of the request and
    /// the chosen files (empty: the user canceled; the input gets a `cancel`
    /// event). They reach the input that asked or none.
    FilesChosen(u64, Vec<SelectedFile>),
    /// Files dragged from the OS over the page area (`pos` in document px):
    /// HTML drag events with `DataTransfer.types` = `["Files"]`. `files`
    /// starts the drag (with `Over`, or `Drop` without a preceding `Over`)
    /// and may be empty otherwise.
    FileDrag {
        phase: FileDragPhase,
        pos: Point,
        files: Vec<SelectedFile>,
    },
    /// A drag that started in a document around this frame is over it (or,
    /// with `files`, one from the OS): like [`EngineCommand::FileDrag`],
    /// carrying `data`. Until `Drop`, `data` and `files` are what
    /// `before_drop()` leaves of them: the frame may belong to anyone.
    /// Answered with [`EngineEvent::DragOperation`].
    FrameDrag {
        phase: FileDragPhase,
        pos: Point,
        data: Option<Arc<DragData>>,
        files: Vec<SelectedFile>,
    },
    /// Find in page (Ctrl+F): highlight every case-insensitive match of
    /// `query` in the rendered text and make one active (scrolled into
    /// view). A changed query starts from the top of the viewport; the same
    /// query with `next` moves the active match forward (`forward`) or
    /// back. An empty query clears. Answered with [`EngineEvent::FindReply`].
    Find {
        query: String,
        forward: bool,
        next: bool,
    },
    /// The find bar closed: highlights go away and the active match becomes
    /// the page selection.
    StopFind,
    /// Answer to [`EngineEvent::Picker`]: `value` (when `Some`) becomes the
    /// control's value (date/time: `input` + `change`; color: `input`, and
    /// `change` once the picker closes after a change); `close` ends the
    /// picker (`value: None, close: true` = dismissed).
    PickerReply {
        value: Option<String>,
        close: bool,
    },
    /// Tab moved the keyboard focus into this frame: to its first stop, or
    /// its last (`forward: false`).
    FocusEdge {
        forward: bool,
    },
    /// Answer to [`EngineEvent::SelectPopup`]: the chosen index into its
    /// `items`, or `None` when dismissed (click outside, tab switch).
    /// `click`: the user picked it (Enter, Tab, a click), rather than
    /// closing the list after moving to it with the keyboard.
    SelectPopupReply {
        index: Option<usize>,
        click: bool,
    },
    /// Fill form fields from the profile's autofill data (a chosen
    /// suggestion, saved credentials on load).
    Autofill(crate::autofill::AutofillCommand),
    /// The script engine queued an event (worker message, fetch completion):
    /// the tab thread should run its pending work. Sent by the engine's own
    /// waker, never by the shell.
    Wake,
    /// Report this engine's memory use (phase 4, `about:settings` "About");
    /// answered with one [`EngineEvent::Memory`].
    ReportMemory,
    /// Tell of the document and its changes
    /// ([`EngineEvent::Accessibility`]), or no longer.
    Accessibility(bool),
    /// Do something with a node of that tree.
    AccessibilityAction {
        target: u64,
        action: crate::a11y::Action,
    },
    /// Run `source` in the active document's main realm (test automation;
    /// the shell only sends it with `LUMEN_AUTOMATION=1`). Answered with one
    /// [`EngineEvent::EvalResult`].
    Eval {
        source: String,
    },
    /// `postMessage` from the browsing context `from`
    /// ([`crate::script::ScriptHost::context`]) of another thread; `origin`
    /// is the sender's. Delivered only to a document of the origin `target`
    /// (`"*"`: any).
    ContextMessage {
        message: crate::script::PostedMessage,
        origin: String,
        from: u32,
        target: String,
    },
    /// The tab was opened from a sandboxed frame: every document it shows
    /// has the frame's restrictions.
    SetSandbox(Sandbox),
    /// Script of another thread closes this window (`popup.close()`): ask
    /// the page, then answer with [`EngineEvent::CloseWindow`].
    CloseWindow,
    /// Print the document with these settings (Ctrl+P, the menu), or the
    /// answer to [`EngineEvent::PrintRequest`]. The engine fires
    /// `beforeprint`, lays the document out for paper and answers with one
    /// [`EngineEvent::PrintJob`] (no pages when there is nothing to print,
    /// or a job is already running); script stays blocked until
    /// [`EngineCommand::PrintDone`].
    Print(PrintSettings),
    /// The print dialog for the last [`EngineEvent::PrintJob`] closed (the
    /// pages are printing, saved or canceled), or the shell refuses an
    /// [`EngineEvent::PrintRequest`]: the document returns to the screen,
    /// `afterprint` fires and `window.print()` returns.
    PrintDone,
    /// Of the developer tools that look at this tab.
    Inspect(crate::inspect::InspectCommand),
    /// This tab is those tools: something for their page.
    Tools(crate::inspect::ToolsMessage),
    /// The tab closes: tell the page (`pagehide` & co.), drop everything and
    /// end the thread; the engine replies with [`EngineEvent::Exited`].
    Shutdown,
    /// Like `Shutdown`, to save memory: the page is told nothing, it comes
    /// back later.
    Discard,
}

/// How to lay a document out for printing ([`EngineCommand::Print`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PrintSettings {
    /// Paper size, CSS px (96 per inch); `@page { size }` wins.
    pub paper: Size,
    /// Page margins, CSS px; `@page { margin }` wins.
    pub margins: EdgeSizes,
    /// "Background graphics": backgrounds and colors print as on screen
    /// (off: Chrome's default, see `ComputedStyle::print_color_adjust_exact`).
    pub backgrounds: bool,
    /// How large the document is on the paper (1: as laid out).
    pub scale: f32,
}

impl PrintSettings {
    /// ISO A4 as headless Chrome rounds it (596 × 842 pt).
    pub const A4: Size = Size::new(596.0 * 96.0 / 72.0, 842.0 * 96.0 / 72.0);
    /// US Letter (8.5 × 11 in).
    pub const LETTER: Size = Size::new(816.0, 1056.0);
    /// Chrome's "Default" margins: 1 cm, which Chrome rounds to 28 pt.
    pub const DEFAULT_MARGIN: f32 = 28.0 * 96.0 / 72.0;

    /// Chrome's defaults on `paper`: default margins, no backgrounds.
    pub fn new(paper: Size) -> PrintSettings {
        PrintSettings {
            paper,
            margins: EdgeSizes::all(Self::DEFAULT_MARGIN),
            backgrounds: false,
            scale: 1.0,
        }
    }
}

/// A document laid out for paper ([`EngineEvent::PrintJob`]): one display
/// list of the whole printed document and the slice of it on each page.
#[derive(Clone, Debug, PartialEq)]
pub struct PrintJob {
    /// The printed document (print layout px; viewport-fixed content in
    /// `PushFixed` repeats on every page, as in Chrome).
    pub list: Arc<DisplayList>,
    /// Paper size, CSS px.
    pub paper: Size,
    /// The page area on the paper (margins applied), CSS px.
    pub area: Rect,
    /// Layout px to paper CSS px: below 1 when content wider than the page
    /// area was laid out wider and shrunk to fit (at most 2×, as Chrome).
    pub scale: f32,
    /// Each page's document slice `top..bottom` (layout px), in order;
    /// empty: nothing to print.
    pub pages: Vec<(f32, f32)>,
    /// Per page the slice drawn above its own: the header rows of a table
    /// that goes on there (missing: none).
    pub heads: Vec<Option<(f32, f32)>>,
    /// Per page what the browser writes into the margins, on the paper (CSS
    /// px; missing: nothing). The engine leaves it empty.
    pub marks: Vec<DisplayList>,
    /// The text of these: above left and right, below left and right.
    pub notes: Vec<[String; 4]>,
    /// The document title (else its URL): the print job's name.
    pub title: String,
    /// Where the document's links are (its px), and where they lead.
    pub links: Vec<(Rect, String)>,
}

/// What an HTML drag carries (`DataTransfer` as `dragstart` left it).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DragData {
    /// `(format, value)` in the order they were set.
    pub items: Vec<(String, String)>,
    /// `effectAllowed`.
    pub effect_allowed: String,
}

impl DragData {
    /// What a document may know of the drag before it is dropped there: the
    /// formats, without their values.
    pub fn before_drop(&self) -> DragData {
        DragData {
            items: self
                .items
                .iter()
                .map(|(format, _)| (format.clone(), String::new()))
                .collect(),
            effect_allowed: self.effect_allowed.clone(),
        }
    }

    fn get(&self, format: &str) -> Option<&str> {
        let (_, value) = self.items.iter().find(|(f, _)| f == format)?;
        Some(value)
    }

    /// The text a field gets when this is dropped on it.
    pub fn text(&self) -> Option<&str> {
        self.get("text/plain").or_else(|| self.get("text/uri-list"))
    }

    pub fn is_url(&self) -> bool {
        self.get("text/uri-list").is_some()
    }

    /// The markup of a dragged image (which has no plain text).
    pub fn image(&self) -> Option<&str> {
        self.get("text/html")
            .filter(|_| self.get("text/plain").is_none())
    }
}

/// Step of an OS file drag ([`EngineCommand::FileDrag`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileDragPhase {
    /// Entered or moved over the page: `dragenter`/`dragleave` as the
    /// element under the pointer changes, then `dragover`.
    Over,
    /// Released: `drop` where the last `dragover` was canceled (it gets
    /// the files); otherwise, or when `drop` is not canceled, a file input
    /// under the pointer takes the files and anywhere else the tab
    /// navigates to the first file (Chrome).
    Drop,
    /// Left the page or canceled: `dragleave`.
    Leave,
}

/// A file input asks for files ([`EngineEvent::FileChooser`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileChooserRequest {
    /// Given back in [`EngineCommand::FilesChosen`]; new per request, in all
    /// tabs and frames.
    pub id: u64,
    /// `multiple`: allow several files.
    pub multiple: bool,
    /// `webkitdirectory`: pick a folder; every file below it is chosen.
    pub directory: bool,
    /// The `accept` tokens, trimmed and lowercased (`.png`, `image/*`,
    /// `text/plain`); empty: any file.
    pub accept: Vec<String>,
}

/// A renderable snapshot of the page.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    /// Whole-document display list in document coordinates.
    pub display_list: Arc<DisplayList>,
    /// Scrollable size (≥ viewport).
    pub document_size: Size,
    /// Increases with every frame of a tab; lets the shell drop stale frames.
    pub generation: u64,
}

/// Where a link or script navigation should open.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Disposition {
    #[default]
    CurrentTab,
    /// Like `CurrentTab`, but the new entry **replaces** the current session
    /// history entry (`location.replace()`).
    CurrentTabReplace,
    /// Ctrl+click or middle click.
    NewBackgroundTab,
    /// Ctrl+Shift+click, `window.open()`, `target=_blank` from script.
    NewForegroundTab,
}

/// A site's icon: premultiplied RGBA8, at most 32 px on each side.
#[derive(Clone, PartialEq)]
pub struct SiteIcon {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl SiteIcon {
    /// `None`: the pixels are not `width` × `height`.
    pub fn new(width: u32, height: u32, pixels: Vec<u8>) -> Option<SiteIcon> {
        (width > 0 && height > 0 && pixels.len() as u64 == u64::from(width) * u64::from(height) * 4)
            .then_some(SiteIcon {
                width,
                height,
                pixels,
            })
    }
}

impl std::fmt::Debug for SiteIcon {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SiteIcon({}x{})", self.width, self.height)
    }
}

/// How the shell learns a document's icon.
#[derive(Clone, Debug, PartialEq)]
pub enum SiteIconEvent {
    /// It is the one at this address: [`EngineCommand::FetchIcon`] has it
    /// fetched, if the shell does not know it.
    Wanted(Url),
    /// The document's icon; `None`: it has none that works.
    Found(Option<SiteIcon>),
}

/// What a frame has to do with the cookie window it may be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CookieWindowCommand {
    /// Refuse, if it is one.
    Look,
    /// The user is at it.
    Stop,
}

/// How a cookie window was answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CookieWindowEvent {
    Rejected,
}

/// Engine → shell. For one navigation the order is:
/// `LoadStarted` → `NavigationCommitted` → `TitleChanged`? → `FrameReady`+ →
/// (`LoadFinished` | `LoadFailed`). A `LoadFailed` caused by a fetch or
/// content error is followed by `TitleChanged` (the error page's title: the
/// URL's host) and a `FrameReady` with an error page. A committed document
/// without a title sends no `TitleChanged`: a non-fragment
/// `NavigationCommitted` means "no title" until one arrives.
///
/// Exceptions:
/// - A load abandoned by `Stop` or by a superseding `Navigate` ends with
///   `LoadFailed { error: Error::Cancelled }` and **no** error-page frame; the
///   shell keeps showing the last frame.
/// - A load interrupted by `Shutdown` (or a dropped command sender) emits
///   nothing further except the `Exited` reply to `Shutdown`.
/// - Same-document `#fragment` navigation emits only `NavigationCommitted`
///   (plus `ScrollTo` when the target exists); no `LoadStarted`/`LoadFinished`.
///
/// After `LoadFinished`, script may keep producing `FrameReady`,
/// `TitleChanged`, `Console`, `Dialog`, `HistoryUpdate`, `CursorChanged` and
/// `OpenUrl` events for as long as the document lives; user input on form
/// controls additionally produces `TextInput`, `SelectPopup`,
/// `ValidationMessage`, `SetClipboard`, `RequestPaste` and `FileChooser`
/// (PLAN.md §9).
#[derive(Clone, Debug, PartialEq)]
pub enum EngineEvent {
    /// Lumen refused what a cookie window of the document asked for.
    CookieWindow(CookieWindowEvent),
    LoadStarted {
        url: Url,
    },
    /// The response arrived; `url` is the final URL after redirects. The shell
    /// updates the omnibox and the current session-history entry.
    NavigationCommitted {
        url: Url,
    },
    /// The document's title changed (`<title>` parsed, `document.title`
    /// set). `""`: the title went away (removed by script); show the URL.
    TitleChanged(String),
    /// The user goes on to `host` although it could not prove who it is (from
    /// the browser's own warning).
    AllowCertificate {
        host: String,
        fingerprint: [u8; 32],
    },
    /// The user does not.
    BackToSafety,
    /// A script has been running for long and still does (`true`, repeatedly),
    /// or is through at last. ([`EngineCommand::GiveUp`] ends it.)
    Unresponsive(bool),
    /// To [`EngineCommand::Ping`].
    Pong,
    /// The page is gone and had no part in it (its process has ended): it can
    /// be loaded again.
    PageLost,
    /// The icon of a loaded top-level document, again whenever it changes.
    SiteIcon(SiteIconEvent),
    FrameReady(Frame),
    LoadFinished,
    LoadFailed {
        url: Url,
        error: Error,
    },
    /// The page (or, asked by it, the user) refused the `Navigate` before it
    /// started (`beforeunload`): everything stays as it was before that.
    Stayed,
    /// Answer to [`EngineCommand::AskClose`]: whether the tab may close.
    CloseAnswer(bool),
    /// Whether the document or one in it listens to `beforeunload`. Sent only
    /// on change; a new document starts without.
    Guarded(bool),
    /// The user typed or chose something in the document or one in it, which
    /// a reload would lose. Sent once per document.
    Entered,
    /// The tab opened by the event after this one starts with this
    /// `sessionStorage`, a copy of the opener's.
    CopiedSession(SessionStorage),
    /// The tab the page opens next is a window called `name`, a small one of
    /// this `shape` (sent right before `OpenUrl` or `OpenSandboxed`).
    NextWindow {
        name: String,
        shape: Option<PopupShape>,
    },
    /// Script moves or sizes its small window.
    PlaceWindow(WindowPlace),
    /// The discarded engine's window is known to others.
    Asleep(SleepingWindow),
    /// The page ended because there was no memory for it.
    OutOfMemory,
    /// Hovered link target (for the status bubble); `None` when leaving a link.
    LinkHovered(Option<Url>),
    CursorChanged(Cursor),
    /// User activated a link, submitted a form, or script navigated
    /// (`location.href = …`, `window.open`, `form.submit()`); the shell
    /// decides and sends `Navigate` (passing `post` through).
    OpenUrl {
        url: Url,
        disposition: Disposition,
        /// Form submission with `method=post`.
        post: Option<Arc<PostData>>,
        /// The document it came from.
        initiator: Initiator,
    },
    /// The page may ask the user to open `url` in another program
    /// ([`crate::external`]); nothing is navigated.
    External {
        url: Url,
        initiator: Initiator,
    },
    /// Like `OpenUrl` into a new tab, from a sandboxed frame without
    /// `allow-popups-to-escape-sandbox`: the tab keeps `sandbox`
    /// ([`EngineCommand::SetSandbox`]).
    OpenSandboxed {
        url: Url,
        disposition: Disposition,
        post: Option<Arc<PostData>>,
        initiator: Initiator,
        sandbox: Sandbox,
    },
    /// Follows `NavigationCommitted` when the new document's origin is not
    /// its URL's: a sandboxed tab, or `about:blank` with its creator's.
    DocumentOrigin(Origin),
    /// The page came by a secure connection, and shows something, a picture or
    /// a film, that did not.
    InsecureContent,
    /// `window.open(url, …)` with an opener (user gesture), or a link or form
    /// (`post`) whose target names no window yet: the shell shows `window` in
    /// a new foreground tab with the restrictions `sandbox` and navigates it
    /// to `url` (`None`: its empty document stays).
    OpenPopup {
        window: OpenedWindow,
        /// In a small window, not a tab.
        shape: Option<PopupShape>,
        url: Option<Url>,
        post: Option<Arc<PostData>>,
        initiator: Initiator,
        sandbox: Sandbox,
    },
    /// Script closed this window and its page agreed.
    CloseWindow,
    /// Script brings this window to the front (`popup.focus()`).
    FocusWindow,
    /// This window and those it was connected with know nothing of each other
    /// any more (`Cross-Origin-Opener-Policy`).
    WindowsCut,
    /// Scroll so that this document point is at the top of the viewport
    /// (fragment navigation, `window.scrollTo`, `scrollIntoView`).
    ScrollTo(Point),
    /// `history.pushState` (`replace: false`) / `replaceState` (`true`): the
    /// document URL changed without a load; fragment navigations report the
    /// same. The shell updates the omnibox and pushes or replaces a
    /// session-history entry with `state` (no `LoadStarted`). Going back/
    /// forward to such an entry is a [`LoadKind::Traverse`] with the same
    /// [`SessionEntry::document`]: `NavigationCommitted` + `popstate`, no
    /// refetch (PLAN.md §8).
    HistoryUpdate {
        url: Url,
        replace: bool,
        state: Option<Arc<str>>,
    },
    /// `history.scrollRestoration` of the current entry was set (`true`:
    /// `"manual"`, the shell and engine do not restore its scroll offset).
    ScrollRestoration(bool),
    /// What a page using the Navigation API told about the entry at list
    /// position `index` that it made or changed.
    NavigationEntry {
        index: u32,
        key: u64,
        id: u64,
        state: Option<Arc<str>>,
    },
    /// The entry of the navigation to `url` that starts next (`OpenUrl`)
    /// gets this Navigation API state (`navigation.navigate(url, { state })`)
    /// if its document has this one's origin.
    NavigationState {
        url: Url,
        state: Arc<str>,
    },
    /// `history.back()`/`forward()`/`go(delta)`: move in session history
    /// (0: `location.reload()`).
    HistoryTraverse(i32),
    /// A `KeyDown` the page did not consume; the shell applies its default.
    KeyUnhandled(KeyEvent),
    /// Script in a frame gave the focus to it or something in it. For the
    /// document around it, never the shell.
    FrameFocused,
    /// A wheel over a frame that has no room for it: the document around it
    /// scrolls instead. Never for the shell.
    WheelPassed {
        dx: f32,
        dy: f32,
    },
    /// A frame's answer to [`EngineCommand::FrameDrag`]: what a drop there
    /// would do. For the document around it, never the shell.
    DragOperation(crate::script::DragOperation),
    /// Console output and uncaught script errors.
    Console(ConsoleMessage),
    /// A modal JavaScript dialog; answer with [`EngineCommand::DialogReply`].
    Dialog(DialogRequest),
    /// The focused element is a text control (`Some`: caret moved, control
    /// scrolled, focus arrived) or focus left text controls (`None`; also
    /// implied by a new document). Sent only on change.
    TextInput(Option<TextInputState>),
    /// Open (`Some`) or close (`None`: the `<select>` lost focus, was removed
    /// or the document went away) the dropdown list.
    SelectPopup(Option<SelectPopup>),
    /// Open (`Some`) or close (`None`: the control lost focus, was removed
    /// or the document went away) a date/time/color picker; answered with
    /// [`EngineCommand::PickerReply`].
    Picker(Option<PickerRequest>),
    /// Autofill: suggestions for the focused field, submitted forms, login
    /// forms found (see [`crate::autofill`]).
    Autofill(crate::autofill::AutofillEvent),
    /// Show (`Some`) or hide (`None`) a validation bubble; the shell also
    /// hides it on its own after ~5 s and on navigation.
    ValidationMessage(Option<ValidationMessage>),
    /// Copy/cut in a text control (or `navigator.clipboard.writeText` during
    /// user activation): put this text on the system clipboard.
    SetClipboard(String),
    /// Ctrl+V (or Shift+Insert) in a focused text control was not prevented:
    /// read the clipboard and answer with [`EngineCommand::Paste`].
    RequestPaste,
    /// A file input was activated with user activation: open the file
    /// chooser and answer with [`EngineCommand::FilesChosen`] (empty when
    /// canceled).
    FileChooser(FileChooserRequest),
    /// A page asks for permissions nobody decided yet: show the prompt
    /// and answer through the profile's
    /// [`PermissionStore`](crate::permissions::PermissionStore) (the page
    /// hears the outcome from the store, not through a command).
    PermissionPrompt(crate::permissions::PermissionPrompt),
    /// `getDisplayMedia()`: let the user choose what the page may see.
    DisplayCapture(crate::display_capture::Request),
    /// Show or close a page notification (the origin may show them); a
    /// click or close goes back through
    /// `PermissionStore::notification_event`.
    Notification(crate::permissions::NotificationAction),
    /// This tab started (`true`) or stopped (`false`) producing audible sound
    /// (a media element is playing with audio). Sent only on change; the shell
    /// never discards an audible tab.
    AudioPlaying(bool),
    /// `requestPointerLock()` (`Some`: with `unadjustedMovement`?) or its end
    /// (`None`). The shell answers with [`EngineCommand::PointerLock`].
    PointerLock(Option<bool>),
    /// `requestFullscreen()` or its end. The shell answers with
    /// [`EngineCommand::Fullscreen`].
    Fullscreen(bool),
    /// A video wants a small window of its own that stays on top
    /// (`requestPictureInPicture()`), or no more (`None`). The shell answers
    /// with [`EngineCommand::PictureInPicture`].
    PictureInPicture(Option<PictureInPicture>),
    /// Save `url` as a file instead of displaying it: a navigation answered
    /// with `Content-Disposition: attachment` or a type no document shows
    /// (its body comes along), or an `<a download>` activation (the shell
    /// fetches it). The tab keeps its current document.
    Download(DownloadRequest),
    /// Reply to [`EngineCommand::Find`]: the number of matches and the
    /// active one (1-based; 0 when there is none).
    FindReply {
        matches: u32,
        active: u32,
    },
    /// A right click whose `contextmenu` event nobody canceled: the shell
    /// opens its context menu for what was under the pointer.
    ContextMenu(Box<ContextMenuRequest>),
    /// The document as assistive technology sees it, frames included.
    Accessibility(Arc<crate::a11y::Tree>),
    /// `window.print()`: answer with [`EngineCommand::Print`] to print or
    /// [`EngineCommand::PrintDone`] to refuse (script waits for either).
    PrintRequest,
    /// To the developer tools that look at this tab.
    Inspect(crate::inspect::InspectEvent),
    /// What the page of the developer tools wants.
    Tools(crate::inspect::ToolsRequest),
    /// The pages of a print job ([`EngineCommand::Print`]); the engine
    /// waits for [`EngineCommand::PrintDone`].
    PrintJob(Box<PrintJob>),
    /// Reply to [`EngineCommand::ReportMemory`].
    Memory(TabMemory),
    /// The committed document is the built-in PDF viewer (top level only;
    /// until the next non-fragment `NavigationCommitted`): Ctrl+wheel over
    /// the page zooms the PDF (the shell sends Ctrl+= / Ctrl+- keys) rather
    /// than the page.
    PdfViewer,
    /// Reply to [`EngineCommand::Eval`]: the JSON-stringified completion value
    /// (test automation only).
    EvalResult(Result<String, String>),
    /// Reply to `Shutdown`; the engine thread is about to exit.
    Exited,
}

/// A body that still arrives: for the first who takes it.
#[derive(Clone, Debug)]
pub struct BodyStream {
    parts: Arc<Mutex<Option<Receiver<BodyPart>>>>,
    /// Its length, if the server told.
    pub total: Option<u64>,
    /// Its version (`ETag`, `Last-Modified`), if a part of it can be asked
    /// for by its address.
    pub validator: Option<String>,
    /// Its address brings it again (it was no form's answer).
    pub again: bool,
}

impl BodyStream {
    pub fn new(parts: Receiver<BodyPart>, head: &ResponseHead, again: bool) -> BodyStream {
        BodyStream {
            parts: Arc::new(Mutex::new(Some(parts))),
            total: head.length(),
            validator: head.validator().filter(|_| again),
            again,
        }
    }

    pub fn take(&self) -> Option<Receiver<BodyPart>> {
        self.parts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }
}

impl PartialEq for BodyStream {
    fn eq(&self, other: &BodyStream) -> bool {
        Arc::ptr_eq(&self.parts, &other.parts)
    }
}

/// A file to save (see [`EngineEvent::Download`]).
#[derive(Clone, Debug, PartialEq)]
pub struct DownloadRequest {
    pub url: Url,
    /// Suggested file name (sanitized for the file system): the
    /// `download` attribute, `Content-Disposition` or the URL's last path
    /// segment.
    pub filename: String,
    /// MIME essence of the response, when known.
    pub mime: Option<String>,
    /// The already fetched body (navigation downloads); `None`: fetch `url`
    /// (same-origin, `blob:` or `data:` links with `download`).
    pub body: Option<Arc<Vec<u8>>>,
    /// The body on its way (a navigation's that became a download).
    pub stream: Option<BodyStream>,
    /// The document that asked: `url` is fetched as its navigation, not as
    /// the user's (`None`: the browser's own download).
    pub client: Option<Box<crate::net::Client>>,
    /// The user asked for it. A page may start one other download until the
    /// user interacts with it again.
    pub gesture: bool,
}

impl DownloadRequest {
    /// The URL's last path segment (percent-decoded), else its host, else
    /// `download`.
    pub fn name_from_url(url: &Url) -> String {
        url.path_segments()
            .and_then(|mut s| s.next_back())
            .filter(|s| !s.is_empty())
            .map(|s| {
                String::from_utf8_lossy(&crate::net::percent_decode(s.as_bytes())).into_owned()
            })
            .or_else(|| url.host_str().map(str::to_owned))
            .unwrap_or_else(|| "download".to_owned())
    }

    /// A file name Windows accepts: path separators and reserved
    /// characters become `_`, leading/trailing dots and spaces go, empty
    /// becomes `download`.
    pub fn sanitize_name(name: &str) -> String {
        let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
        let cleaned: String = base
            .chars()
            .map(|c| match c {
                '<' | '>' | ':' | '"' | '|' | '?' | '*' => '_',
                c if c.is_control() => '_',
                // (Turning the reading direction makes one ending look like
                // another.)
                '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => '_',
                c => c,
            })
            .collect();
        let trimmed = cleaned.trim_matches(|c: char| c == '.' || c.is_whitespace());
        if trimmed.is_empty() {
            return "download".to_owned();
        }
        let (stem, ext) = match trimmed.rfind('.') {
            Some(i) if i > 0 && trimmed.len() - i <= 32 => trimmed.split_at(i),
            _ => (trimmed, ""),
        };
        // Names of devices are no files on Windows.
        let device = stem.split('.').next().unwrap_or(stem).trim_end();
        let device = device.to_ascii_lowercase();
        let numbered = |kind: &str| {
            let n = device.strip_prefix(kind);
            n.is_some_and(|n| matches!(n.as_bytes(), [b'1'..=b'9']))
        };
        let reserved = matches!(device.as_str(), "con" | "prn" | "aux" | "nul")
            || numbered("com")
            || numbered("lpt");
        let stem: String = stem.chars().take(180).collect();
        format!("{}{stem}{ext}", if reserved { "_" } else { "" })
    }
}

/// What a right click was over (see [`EngineEvent::ContextMenu`]); the
/// shell opens the menu at its pointer.
#[derive(Clone, Debug, PartialEq)]
pub struct ContextMenuRequest {
    /// The enclosing link's target.
    pub link: Option<Url>,
    /// The image's source (an `<img>` was clicked).
    pub image: Option<Url>,
    /// The selected text: the page selection, or the focused text
    /// control's when the click was in it.
    pub selection: Option<String>,
    /// The click was in an editable text control (cut/paste apply).
    pub editable: bool,
    /// The misspelled word that was clicked, and what may have been meant
    /// ([`EngineCommand::Respell`]).
    pub misspelled: Option<(String, Vec<String>)>,
    /// The document that was clicked in, which may be a frame's: it is what
    /// opens `link` and `image`.
    pub initiator: Initiator,
    /// The restrictions a tab opened from that document gets.
    pub sandbox: Sandbox,
}

/// What one tab's engine holds, in bytes (estimates from the owning data
/// structures, not allocator truth). Shared caches (fonts, glyphs, HTTP
/// cache) are process-wide and not included.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TabMemory {
    /// DOM arena incl. text and attributes.
    pub dom: u64,
    /// Computed styles (shared `Arc`s counted once).
    pub style: u64,
    /// Layout tree (fragments, glyph runs).
    pub layout: u64,
    /// The current display list.
    pub display: u64,
    /// Decoded images.
    pub images: u64,
    /// JavaScript heap (`ScriptContext::heap_bytes`), 0 without a context.
    pub script: u64,
    /// DOM nodes, for orientation.
    pub nodes: u32,
}

impl TabMemory {
    pub fn total(&self) -> u64 {
        self.dom + self.style + self.layout + self.display + self.images + self.script
    }
}

/// Receives engine events. Implemented by the shell (wakes the UI loop);
/// `fakes::ChannelSink` for tests. Must not block.
pub trait EventSink: Send + Sync {
    fn send(&self, tab: TabId, event: EngineEvent);
}

/// Starts engine threads. Implemented by `lumen-page` (`PageSpawner`).
pub trait TabSpawner: Send + Sync {
    /// Start a new engine for `tab` (initially visible, `about:blank`, no
    /// viewport until `Resize`) and return its command channel. Dropping the
    /// sender also ends the engine (like `Shutdown`, without `Exited`).
    fn spawn(&self, tab: TabId, sink: Arc<dyn EventSink>) -> Sender<EngineCommand>;

    /// The user clears what these origins stored (`None`: all). (Engines of
    /// this process are the caller's to see to.)
    fn clear_storage(&self, _origins: Option<&std::collections::HashSet<String>>) {}

    /// The browser ends: other processes store what is left to store.
    fn finish(&self) {}

    /// The user's settings ([`crate::prefs::EnginePrefs`]) have changed.
    fn prefs_changed(&self) {}

    /// The processes of sites: their numbers, and the sites with the
    /// addresses of the pages and frames there (for the automation).
    fn residents(&self) -> Vec<(u32, String)> {
        Vec::new()
    }

    /// The window that a service worker of another process wished for as
    /// `request`: its tab, if there is one.
    fn worker_window(&self, _request: u32, _tab: Option<TabId>, _url: &Url) {}

    /// [`Self::spawn`] for the tab whose last engine left `window`.
    fn wake(
        &self,
        window: &SleepingWindow,
        tab: TabId,
        sink: Arc<dyn EventSink>,
    ) -> Sender<EngineCommand> {
        let _ = window;
        self.spawn(tab, sink)
    }
}
