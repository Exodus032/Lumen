//! Shell ⇄ engine messages.
//!
//! Every live tab has one engine thread (owned by `lumen-page`). The shell
//! (UI thread) sends [`EngineCommand`]s over a `std::sync::mpsc::Sender`; the
//! engine reports [`EngineEvent`]s through an [`EventSink`] (the shell's
//! implementation wakes the winit event loop).
//!
//! Division of responsibility:
//! - **Shell** owns navigation *policy and state*: per-tab session history
//!   (back/forward list), scroll offsets, omnibox, which tabs are live. Back,
//!   forward and link clicks all become plain `Navigate` commands.
//! - **Engine** owns loading and rendering of exactly one document at a time
//!   (including its scripts), and reports results. It never navigates on its
//!   own: link clicks and script navigations come back as
//!   [`EngineEvent::OpenUrl`], `history.back()` as
//!   [`EngineEvent::HistoryTraverse`].
//! - Coordinates in [`InputEvent`]s are **document** CSS px (the shell adds
//!   its scroll offset); the engine learns the scroll offset only for script
//!   (`scrollY`, viewport-relative rects) via [`EngineCommand::ScrollPosition`].

use std::sync::mpsc::Sender;
use std::sync::Arc;

use crate::display::DisplayList;
use crate::geom::{Point, Size};
use crate::style::{ColorScheme, Cursor};
use crate::{Error, Url};

/// Identifies a tab for the lifetime of the process (never reused).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TabId(pub u64);

/// How to load in [`EngineCommand::Navigate`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LoadKind {
    /// Normal navigation (typed URL, link, back/forward): cache allowed.
    #[default]
    Normal,
    /// User reload: bypass the cache for the document and subresources.
    Reload,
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
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum InputEvent {
    MouseMove { pos: Point },
    MouseDown { pos: Point, button: MouseButton, modifiers: Modifiers },
    /// A completed click is MouseDown followed by MouseUp on the same link.
    MouseUp { pos: Point, button: MouseButton, modifiers: Modifiers },
    /// Pointer left the page area.
    MouseLeave,
    /// The engine answers every `KeyDown` it does not consume (no
    /// `preventDefault()`, no focused editable element) with
    /// [`EngineEvent::KeyUnhandled`]; the shell then runs its default action
    /// (scrolling keys).
    KeyDown(KeyEvent),
    KeyUp(KeyEvent),
    /// Committed character input (after `KeyDown`; IME commits are split into
    /// chars): `keypress`/`beforeinput`/`input` for the focused element.
    Text(char),
}

/// A JavaScript dialog kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DialogKind {
    Alert,
    Confirm,
    Prompt,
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

/// Shell → engine.
#[derive(Clone, Debug, PartialEq)]
pub enum EngineCommand {
    /// Load `url`, replacing the current document. Same-document fragment
    /// changes (only `#hash` differs) must not refetch: commit + `ScrollTo`.
    Navigate { url: Url, kind: LoadKind },
    /// Abort the current load; keep showing whatever was last rendered.
    Stop,
    /// Viewport size in CSS px and device scale; triggers relayout + new frame.
    /// The shell sends this once right after spawning, before `Navigate`.
    Resize { viewport: Size, scale: f32 },
    Input(InputEvent),
    /// Tab became visible / hidden. Hidden engines must not emit frames and
    /// should drop rebuildable caches (display list, decoded images may be
    /// refetched from the HTTP cache); script timers are throttled to 1 Hz
    /// and animation frames stop.
    SetVisible(bool),
    /// The shell's current scroll offset (document px at the viewport's
    /// top-left), sent when it changes, at most once per shell frame.
    ScrollPosition(Point),
    /// The page area gained (`true`) or lost keyboard focus (omnibox focused,
    /// window deactivated).
    SetFocus(bool),
    /// The OS light/dark preference; sent right after spawning (with
    /// `Resize`) and whenever it changes. Until then: `Light`.
    SetColorScheme(ColorScheme),
    /// Answer to the pending [`EngineEvent::Dialog`].
    DialogReply(DialogReply),
    /// Drop everything and end the thread (tab closed or discarded); the
    /// engine replies with [`EngineEvent::Exited`].
    Shutdown,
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

/// Engine → shell. For one navigation the order is:
/// `LoadStarted` → `NavigationCommitted` → `TitleChanged`? → `FrameReady`+ →
/// (`LoadFinished` | `LoadFailed`). A `LoadFailed` caused by a fetch or
/// content error is followed by a `FrameReady` with an error page.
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
/// `OpenUrl` events for as long as the document lives.
#[derive(Clone, Debug, PartialEq)]
pub enum EngineEvent {
    LoadStarted { url: Url },
    /// The response arrived; `url` is the final URL after redirects. The shell
    /// updates the omnibox and the current session-history entry.
    NavigationCommitted { url: Url },
    TitleChanged(String),
    FrameReady(Frame),
    LoadFinished,
    LoadFailed { url: Url, error: Error },
    /// Hovered link target (for the status bubble); `None` when leaving a link.
    LinkHovered(Option<Url>),
    CursorChanged(Cursor),
    /// User activated a link or script navigated (`location.href = …`,
    /// `window.open`); the shell decides and sends `Navigate`.
    OpenUrl { url: Url, disposition: Disposition },
    /// Scroll so that this document point is at the top of the viewport
    /// (fragment navigation, `window.scrollTo`, `scrollIntoView`).
    ScrollTo(Point),
    /// `history.pushState` (`replace: false`) / `replaceState` (`true`): the
    /// document URL changed without a load. The shell updates the omnibox and
    /// pushes or replaces a session-history entry (no `LoadStarted`). Going
    /// back/forward to such an entry is a plain `Navigate`; the engine treats
    /// a `Navigate` to a URL its current document pushed (or started with) as
    /// a same-document traversal: `NavigationCommitted` + `popstate`, no
    /// refetch (PLAN.md §8).
    HistoryUpdate { url: Url, replace: bool },
    /// `history.back()`/`forward()`/`go(delta)`: move in session history.
    HistoryTraverse(i32),
    /// A `KeyDown` the page did not consume; the shell applies its default.
    KeyUnhandled(KeyEvent),
    /// Console output and uncaught script errors.
    Console(ConsoleMessage),
    /// A modal JavaScript dialog; answer with [`EngineCommand::DialogReply`].
    Dialog(DialogRequest),
    /// Reply to `Shutdown`; the engine thread is about to exit.
    Exited,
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
}
