//! The tab engine: the event loop (`recv_timeout` on the earliest deadline),
//! cancellation, frame emission, script context lifetime and crash handling.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::panic::{self, AssertUnwindSafe};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lumen_common::display::{DisplayItem, DisplayList, Repaint};
use lumen_common::dom::{Document, NodeId};
use lumen_common::geom::{Point, Rect, Size};
use lumen_common::layout::{GeometryTables, ImageMap, LayoutInput, LayoutTree};
use lumen_common::msg::{
    DialogReply, Disposition, EngineCommand, EngineEvent, EventSink, Frame, InputEvent, LoadKind,
    PrintSettings, SessionEntry, TabId, TabMemory,
};
use lumen_common::net::{Initiator, is_internal_page};
use lumen_common::patience::{self, Patience};
use lumen_common::permissions::{PermissionName, switch_key};
use lumen_common::script::{
    DomEvent, EventTarget, Leave, ResourceTiming, ScriptContext, ScriptHost, ViewportInfo, Vital,
};
use lumen_common::security::{Sandbox, parse_origin};
use lumen_common::style::{ColorScheme, MediaContext, StyleMap};
use lumen_common::{EngineServices, Error, Origin, Url};

use crate::docs;
use crate::group::Place;
use crate::host::{Host, HostLink};
use crate::input::Pointer;
use crate::load::Load;
use crate::scripts::{FragmentMarks, MarkingParser};
use crate::state::{DocState, Task};
use crate::vitals::LONG_TASK;

/// Most subresource fetches running at once per document, each on a thread of
/// its own that mostly waits. HTTP/2 servers take a hundred or more at once
/// and Chromium sends them that many: with fewer, a page of 500 small scripts
/// waits for one round trip after the other. (Servers without HTTP/2 get no
/// more than six connections: the fetcher sees to that.)
pub(crate) const MAX_PARALLEL: usize = 128;

/// The frame shows text, an image or an embedded frame: the first such frame
/// is `first-contentful-paint` (backgrounds alone are only first paint).
fn has_paint_content(list: &DisplayList) -> bool {
    list.items.iter().any(|item| match item {
        DisplayItem::Glyphs { glyphs, .. } => !glyphs.is_empty(),
        DisplayItem::TextShadow { run, .. } | DisplayItem::TextStroke { run, .. } => {
            !run.glyphs.is_empty()
        }
        DisplayItem::Image { .. }
        | DisplayItem::Video { .. }
        | DisplayItem::TiledImage { .. }
        | DisplayItem::Frame { .. }
        | DisplayItem::Icon { .. } => true,
        _ => false,
    })
}

/// Shortest interval between two frames and between two animation frames
/// (≤ 60 Hz).
pub(crate) const FRAME_INTERVAL: Duration = Duration::from_millis(16);

/// Viewport used until the shell's first `Resize`.
const DEFAULT_VIEWPORT: Size = Size::new(1024.0, 768.0);

/// Most queued tasks (inserted scripts, `load`/`error` events) run per loop
/// turn, so commands and frames are not starved by a task storm.
const TASKS_PER_TURN: usize = 64;
/// Commands handled back to back before the next loop turn (input queued
/// during a long task is handled together, not one event per turn).
const COMMANDS_PER_TURN: usize = 32;
const COMMAND_BUDGET: Duration = Duration::from_millis(16);
/// Page tasks run per turn at most this long (a single long task still
/// runs to completion).
const TASK_BUDGET: Duration = Duration::from_millis(50);
/// Work that took this long gives way to waiting input (a frame of 60 Hz
/// with something to spare).
const INPUT_BUDGET: Duration = Duration::from_millis(12);

/// The steps of a loop turn, in order (names as in the trace).
const TURN_STEPS: [&str; 9] = [
    "frames", "load", "tasks", "script", "smil", "gc", "raf", "render", "finish",
];

/// User input makes page script allocate in bursts (typeahead requests and
/// their JSON, rebuilt menus); QuickJS only collects cycles once the heap
/// grows by half. This long after the first input of a burst the engine
/// collects (again every this long while input continues).
const INPUT_GC_DELAY: Duration = Duration::from_secs(1);

/// A window's document leaves a realm of about a megabyte to the pages that
/// share its heap; an idle one of them would keep it. Several windows that
/// close together are one collection.
const WINDOW_GC_DELAY: Duration = Duration::from_secs(1);

/// The input-burst collection waits at least this long after the latest
/// input, so it runs between keystrokes rather than delaying one.
const INPUT_GC_PAUSE: Duration = Duration::from_millis(150);

/// Input bursts stop scheduling collections once one took longer than this
/// (it would stall the page for that long after every interaction).
const INPUT_GC_MAX_COST: Duration = Duration::from_millis(60);

/// After `LoadFinished` the page's deferred modules keep allocating for a
/// while (Wikipedia: ULS, popups, banners); one collection this long after
/// the load frees their garbage before QuickJS's own threshold (1.5 × the
/// heap) would.
pub(crate) const POST_LOAD_GC_DELAY: Duration = Duration::from_secs(2);

/// A document that did not finish loading by then holds up no other one on its
/// thread; one that did counts as arriving for `AFTER_ARRIVAL` longer.
const LONGEST_ARRIVAL: Duration = Duration::from_secs(10);
pub(crate) const AFTER_ARRIVAL: Duration = Duration::from_secs(1);

/// How often to look whether the script heap grew. (A page that does nothing
/// has no turns, and is not looked at.)
const GC_LOOK_INTERVAL: Duration = Duration::from_secs(5);
/// A scheduled collection waits until no input arrived for this long, and
/// until the documents in view on its thread are there.
const GC_INPUT_QUIET: Duration = Duration::from_millis(500);
/// The window `load` event waits for child frames' loads, but at most this
/// long after the document's own images (a stalled ad frame must not keep
/// the tab loading forever).
pub(crate) const FRAME_LOAD_WAIT: Duration = Duration::from_secs(10);

/// The shell side of the event channel.
#[derive(Clone)]
pub(crate) struct Outbox {
    sink: Arc<dyn EventSink>,
    tab: TabId,
}

impl Outbox {
    #[cfg(test)]
    pub(crate) fn new(sink: Arc<dyn EventSink>, tab: TabId) -> Outbox {
        Outbox { sink, tab }
    }

    /// Of a tab whose page runs elsewhere.
    pub(crate) fn to(sink: Arc<dyn EventSink>, tab: TabId) -> Outbox {
        Outbox { sink, tab }
    }

    pub fn emit(&self, event: EngineEvent) {
        self.sink.send(self.tab, event);
    }

    pub(crate) fn tab_id(&self) -> TabId {
        self.tab
    }

    pub(crate) fn parts(self) -> (Arc<dyn EventSink>, TabId) {
        (self.sink, self.tab)
    }
}

/// The command channel plus commands received but not processed yet. Shared
/// (`Rc`) by the engine and the document state, whose blocking `dialog()`
/// reads the channel too.
pub(crate) struct Commands {
    rx: Receiver<EngineCommand>,
    backlog: RefCell<VecDeque<EngineCommand>>,
    disconnected: Cell<bool>,
    /// `None`: the owner's sender is the channel itself (frames run by their
    /// parent).
    line: Option<OwnerLine>,
}

/// What the forwarder of a [`command_channel`] works with. An engine that
/// takes over takes this over too.
#[derive(Clone)]
pub(crate) struct OwnerLine {
    /// Where the owner's commands go.
    to: Arc<Mutex<Waker>>,
    /// The owner dropped its sender (one `Wake` follows).
    gone: Arc<AtomicBool>,
}

/// The engine's end of its command channel: commands from the owner (shell
/// or parent frame), plus a sender for `Wake` that helper threads use.
pub(crate) struct CommandPort {
    pub rx: Receiver<EngineCommand>,
    pub wake: Waker,
    pub line: Option<OwnerLine>,
}

/// Wakes an engine from any thread, which may be asleep: that of the engine,
/// or of the parent that runs it.
#[derive(Clone)]
pub(crate) struct Waker {
    tx: Sender<EngineCommand>,
    parent: Option<Arc<Waker>>,
    host: Option<HostLink>,
    /// The engine runs in another process: its number there.
    abroad: Option<u32>,
}

impl Waker {
    /// Of an engine its parent runs.
    pub(crate) fn new(tx: Sender<EngineCommand>, parent: Option<Waker>) -> Waker {
        Waker {
            tx,
            parent: parent.map(Arc::new),
            host: None,
            abroad: None,
        }
    }

    /// Of an engine in another process.
    pub(crate) fn abroad(id: u32) -> Waker {
        Waker {
            abroad: Some(id),
            ..Waker::new(mpsc::channel().0, None)
        }
    }

    pub(crate) fn is_abroad(&self) -> bool {
        self.abroad.is_some()
    }

    /// Queue `command` for the engine from anywhere.
    pub(crate) fn send(&self, command: EngineCommand) {
        if let Some(to) = self.abroad {
            return crate::abroad::say(crate::abroad::Word::Command { to, command });
        }
        lumen_common::jitter::point();
        let _ = self.tx.send(command);
        lumen_common::jitter::point();
        if let Some(parent) = &self.parent {
            parent.wake();
        }
        if let Some(host) = &self.host {
            host.ring();
        }
    }

    pub(crate) fn wake(&self) {
        self.send(EngineCommand::Wake);
    }
}

impl CommandPort {
    /// Of an engine on the thread `host` whose owner's commands come by
    /// `line` from now on.
    pub(crate) fn on(host: HostLink, line: OwnerLine) -> CommandPort {
        let (tx, rx) = mpsc::channel();
        let wake = Waker {
            tx,
            parent: None,
            host: Some(host),
            abroad: None,
        };
        *line.to.lock().unwrap_or_else(|e| e.into_inner()) = wake.clone();
        CommandPort {
            rx,
            wake,
            line: Some(line),
        }
    }
}

/// A command channel the engine's own wakers cannot keep alive. The returned
/// `Sender` goes to the owner; a small forwarder thread relays its commands
/// into the engine's channel, so wakers (script, fetch, worker threads) hold
/// senders of that inner channel only. When the owner drops its sender the
/// forwarder flags `gone` and sends one `Wake`, and the engine ends as if
/// the channel had disconnected (the owner may drop a tab without
/// `Shutdown`). The engine runs on the thread `host`.
pub(crate) fn command_channel(name: &str, host: HostLink) -> (Sender<EngineCommand>, CommandPort) {
    let (owner_tx, owner_rx) = mpsc::channel::<EngineCommand>();
    let line = OwnerLine {
        // (Replaced at once.)
        to: Arc::new(Mutex::new(Waker::new(mpsc::channel().0, None))),
        gone: Arc::default(),
    };
    let port = CommandPort::on(host, line.clone());
    lumen_memory::spawn(
        format!("{name}-cmd"),
        Some(FORWARDER_STACK_SIZE),
        move || {
            let send = |cmd| {
                // (Sent under the lock: whoever changes `to` has everything
                // that went the old way.)
                let to = line.to.lock().unwrap_or_else(|e| e.into_inner());
                let sent = to.tx.send(cmd).is_ok();
                if let Some(host) = &to.host {
                    host.ring();
                }
                sent
            };
            for cmd in owner_rx {
                if !send(cmd) {
                    // The engine ended first.
                    return;
                }
            }
            line.gone.store(true, Ordering::Release);
            send(EngineCommand::Wake);
        },
    )
    .expect("failed to spawn command forwarder thread");
    (owner_tx, port)
}

/// Stack of a [`command_channel`] forwarder: it only moves commands.
const FORWARDER_STACK_SIZE: usize = 64 * 1024;

impl Commands {
    fn is_cancel(cmd: &EngineCommand) -> bool {
        match cmd {
            EngineCommand::Stop | EngineCommand::Shutdown | EngineCommand::Discard => true,
            // (A `javascript:` URL replaces nothing: it runs in the
            // document there is once the load is through.)
            EngineCommand::Navigate { url, .. } => url.scheme() != "javascript",
            EngineCommand::Revisit(_) => true,
            _ => false,
        }
    }

    /// A command that abandons the current load (or dialog) is waiting.
    pub fn cancel_pending(&self) -> bool {
        self.disconnected.get() || self.backlog.borrow().iter().any(Self::is_cancel)
    }

    pub fn shutting_down(&self) -> bool {
        let ends =
            |cmd: &EngineCommand| matches!(cmd, EngineCommand::Shutdown | EngineCommand::Discard);
        self.disconnected.get() || self.backlog.borrow().iter().any(ends)
    }

    /// The owner is gone without a word: what it had to say about the end
    /// comes first (it lets go right after `Shutdown`).
    fn dropped(&self) -> bool {
        let ends =
            |cmd: &EngineCommand| matches!(cmd, EngineCommand::Shutdown | EngineCommand::Discard);
        self.disconnected.get() && !self.backlog.borrow().iter().any(ends)
    }

    /// What is being done is over: the document is about to go elsewhere, or
    /// for good.
    pub fn superseded(&self) -> bool {
        let stops = |cmd: &EngineCommand| *cmd != EngineCommand::Stop && Self::is_cancel(cmd);
        self.disconnected.get() || self.backlog.borrow().iter().any(stops)
    }

    pub(crate) fn push(&self, cmd: EngineCommand) {
        self.backlog.borrow_mut().push_back(cmd);
    }

    /// Another engine, on the thread `host`, gets what is sent from now on,
    /// and what waits here.
    pub(crate) fn redirect(&self, host: HostLink) -> Option<(CommandPort, Vec<EngineCommand>)> {
        let port = CommandPort::on(host, self.line.clone()?);
        self.receive_all();
        Some((port, self.backlog.take().into()))
    }

    /// Whether the user gave up on the script that runs.
    fn given_up(&self) -> bool {
        let mut backlog = self.backlog.borrow_mut();
        let before = backlog.len();
        backlog.retain(|cmd| *cmd != EngineCommand::GiveUp);
        backlog.len() < before
    }

    fn pop(&self) -> Option<EngineCommand> {
        self.backlog.borrow_mut().pop_front()
    }

    /// A command is waiting to be handled.
    pub(crate) fn queued(&self) -> bool {
        if self.backlog.borrow().is_empty()
            && let Ok(cmd) = self.rx.try_recv()
            && let Some(cmd) = self.accept(cmd)
        {
            self.push(cmd);
        }
        !self.backlog.borrow().is_empty()
    }

    /// Take in everything the shell sent so far: a command that matters may
    /// be behind one that does not.
    fn receive_all(&self) {
        while let Ok(cmd) = self.rx.try_recv() {
            if let Some(cmd) = self.accept(cmd) {
                self.push(cmd);
            }
        }
    }

    /// The user waits for one of the commands received.
    fn input_waiting(&self) -> bool {
        self.backlog
            .borrow()
            .iter()
            .any(|cmd| matches!(cmd, EngineCommand::Input(_) | EngineCommand::Resize { .. }))
    }

    /// `cmd` as received; when it is a `Resize`, absorb the resizes queued
    /// behind it. A window drag delivers `WM_SIZE`s faster than a full
    /// restyle + layout + display list completes, so only the latest size is
    /// worth relaying out; the first non-resize command behind them stays
    /// queued, in order.
    fn latest_resize(&self, cmd: EngineCommand) -> EngineCommand {
        if !matches!(cmd, EngineCommand::Resize { .. }) {
            return cmd;
        }
        let mut latest = cmd;
        loop {
            let next = match self.pop() {
                Some(cmd) => Some(cmd),
                None => match self.rx.try_recv() {
                    Ok(cmd) => self.accept(cmd),
                    Err(TryRecvError::Empty) => None,
                    Err(TryRecvError::Disconnected) => {
                        self.disconnected.set(true);
                        None
                    }
                },
            };
            match next {
                None => break,
                Some(cmd @ EngineCommand::Resize { .. }) => latest = cmd,
                Some(other) => {
                    self.backlog.borrow_mut().push_front(other);
                    break;
                }
            }
        }
        latest
    }

    /// `cmd` as received, or `None` after marking the channel disconnected
    /// when it is the forwarder's "owner dropped its sender" wake-up.
    fn accept(&self, cmd: EngineCommand) -> Option<EngineCommand> {
        if cmd == EngineCommand::Wake
            && self
                .line
                .as_ref()
                .is_some_and(|line| line.gone.load(Ordering::Acquire))
        {
            self.disconnected.set(true);
            return None;
        }
        Some(cmd)
    }

    /// Block until the shell answers the pending dialog. Every other command
    /// is queued; `Stop`/`Navigate`/`Shutdown` (or a dropped sender) dismiss
    /// the dialog as cancelled and are processed after the script returns.
    pub fn wait_dialog_reply(&self) -> DialogReply {
        loop {
            match self.rx.recv().map(|cmd| self.accept(cmd)) {
                Ok(Some(EngineCommand::DialogReply(reply))) => return reply,
                Ok(Some(cmd)) => {
                    let cancel = Self::is_cancel(&cmd);
                    self.push(cmd);
                    if cancel {
                        return DialogReply::default();
                    }
                }
                Ok(None) | Err(_) => {
                    self.disconnected.set(true);
                    return DialogReply::default();
                }
            }
        }
    }

    /// Block until a command `take` accepts (its value); every other
    /// command is queued. `None` when `Stop`/`Navigate`/`Shutdown` (or a
    /// dropped sender) arrives first.
    fn wait_for<T>(&self, take: impl Fn(&EngineCommand) -> Option<T>) -> Option<T> {
        loop {
            match self.rx.recv().map(|cmd| self.accept(cmd)) {
                Ok(Some(cmd)) => {
                    if let Some(value) = take(&cmd) {
                        return Some(value);
                    }
                    let cancel = Self::is_cancel(&cmd);
                    self.push(cmd);
                    if cancel {
                        return None;
                    }
                }
                Ok(None) | Err(_) => {
                    self.disconnected.set(true);
                    return None;
                }
            }
        }
    }

    /// `window.print()` asked the shell (`PrintRequest`): its settings, or
    /// `None` when it refused (`PrintDone`) or the document goes away.
    pub fn wait_print_settings(&self) -> Option<PrintSettings> {
        self.wait_for(|cmd| match cmd {
            EngineCommand::Print(settings) => Some(Some(*settings)),
            EngineCommand::PrintDone => Some(None),
            _ => None,
        })
        .flatten()
    }

    /// Block until the shell's print dialog for the job closed (`None`), or
    /// wants the document with other settings.
    pub fn wait_print_done(&self) -> Option<PrintSettings> {
        self.wait_for(|cmd| match cmd {
            EngineCommand::Print(settings) => Some(Some(*settings)),
            EngineCommand::PrintDone => Some(None),
            _ => None,
        })
        .flatten()
    }
}

/// A live document: its state (shared with script) and its lazily created
/// script context.
pub(crate) struct PageDoc {
    /// Declared first so it is dropped first: it holds a clone of `state`.
    /// Shared (`Rc`) so a same-origin child frame realm on the same thread
    /// can be created in this runtime and linked to this window.
    pub script: Option<Rc<RefCell<Box<dyn ScriptContext>>>>,
    pub state: Rc<RefCell<DocState>>,
    /// Shared with the HTML parser wrapper handed to the script context.
    pub marks: Arc<Mutex<FragmentMarks>>,
}

pub(crate) enum Content {
    /// Nothing to show (fresh tab, or committed but not rendered yet).
    Blank,
    Page(Box<PageDoc>),
    /// The pipeline panicked; holds the panic message for the crash page.
    Crashed(String),
}

pub(crate) struct Engine {
    pub services: EngineServices,
    pub out: Outbox,
    pub cmds: Rc<Commands>,
    /// Sends `Wake` to this engine's own command channel (script/fetch/page
    /// frame helper threads call it after queueing an event).
    pub(crate) wake: Waker,
    /// A `Wake` arrived since the last turn.
    wake_pending: bool,
    /// The step of [`TURN_STEPS`] the next turn starts with: not the first
    /// when the last turn stopped for a command.
    next_step: usize,
    /// The script waker's `Wake` is in the channel and not yet handled:
    /// further completions send none (a page retrying a failing request
    /// hundreds of times a second must not bury input behind wakes).
    script_wake_queued: Arc<AtomicBool>,
    pub viewport: Size,
    pub scale: f32,
    pub visible: bool,
    /// A hidden tab sends a frame ([`EngineCommand::Glance`]).
    glancing: bool,
    /// The user does not want to hear the page.
    pub(crate) muted: bool,
    /// The page area has keyboard focus (`SetFocus`).
    pub focused: bool,
    /// Shell scroll offset (`ScrollPosition`).
    pub scroll: Point,
    /// The browser's ([`Self::scheme`] has the page's).
    pub color_scheme: ColorScheme,
    /// The page for which it was last asked whether it is to be dark, and
    /// the answer.
    pub(crate) dark: RefCell<Option<(Url, bool)>>,
    /// Generation of the last emitted frame.
    pub(crate) generation: u64,
    pub(crate) last_frame: Option<Instant>,
    /// Item count of the last page display list: the next one's capacity.
    last_list_len: usize,
    /// The last look at which pictures need their pixels.
    pub(crate) pictures: crate::pictures::Review,
    /// Of a frame: whether it can be seen.
    pub(crate) in_view: crate::frames::InView,
    /// When resize and intersection observers last looked.
    pub(crate) observed_at: Option<Instant>,
    /// Animation frame callbacks ran in this turn.
    framed: bool,
    /// What the frames' visibility was last worked out from.
    pub(crate) frames_seen: Option<(u64, Point, Size, bool)>,
    /// The last emitted display list (shared with the shell's frame), the
    /// base for `DisplayListBuilder::patch`; dropped while hidden.
    pub(crate) last_list: Option<Arc<DisplayList>>,
    /// Scrollable size of the last emitted frame.
    pub(crate) last_doc_size: Size,
    /// When to collect the script heap after user input (`INPUT_GC_DELAY`)
    /// or a finished load (`POST_LOAD_GC_DELAY`).
    pub(crate) gc_at: Option<Instant>,
    /// The latest input event: a scheduled collection waits for a pause.
    last_input: Option<Instant>,
    /// How long the last scheduled collection took: input bursts only
    /// schedule one while collections are cheap (a YouTube-sized heap takes
    /// seconds per full collection; QuickJS's own threshold still runs).
    gc_cost: Duration,
    /// Until when somebody waits for this document ([`Self::awaited`]).
    pub(crate) arrives_by: Instant,
    /// When to look next whether the script heap grew (`GC_LOOK_INTERVAL`).
    gc_look: Option<Instant>,
    pub last_raf: Option<Instant>,
    /// For the next document: [`DocState::activated_before`].
    pub activated_before: bool,
    /// What [`Engine::watch_canvases`] last looked at: the last frame, the
    /// scroll position, whether the tab was visible, the canvases.
    canvases_seen: Option<(Option<Instant>, Point, bool, usize)>,
    /// A `scroll` event is owed at the next animation frame.
    pub scroll_pending: bool,
    /// `performance.now()` origin of the current document.
    pub time_origin: Instant,
    /// Finished subresource fetches, handed to the script context as
    /// `PerformanceResourceTiming` entries.
    pub(crate) resource_timings: Arc<Mutex<Vec<ResourceTiming>>>,
    /// Who navigated here to the document shown.
    pub(crate) document_initiator: Option<Initiator>,
    /// Console errors about subresources (`FetchCx::notes`).
    pub(crate) resource_notes: Arc<Mutex<Vec<String>>>,
    /// How much of `lumen_common::trouble` is in this document's console.
    pub(crate) troubles_told: usize,
    /// When the navigation to the document loading or shown started.
    pub(crate) navigation_start: Instant,
    /// Requests the script realm finished (autofill's script sign-ins).
    pub(crate) net_done: Arc<std::sync::atomic::AtomicU64>,
    pub content: Content,
    /// The shell does not have a frame of the current content.
    pub frame_dirty: bool,
    /// A frame was painted for this document / it had content (Performance
    /// paint timing; each recorded once).
    pub(crate) painted: bool,
    /// Scrollers that go to their snap positions.
    pub(crate) snapping: Vec<crate::snap::Snapping>,
    /// `pagereveal` fired for this document.
    pub(crate) revealed: bool,
    /// What the URL of the document to come names behind `:~:`.
    pub(crate) text_directives: Vec<crate::text_fragment::TextDirective>,
    /// What the last document left for a view transition to this one.
    pub(crate) handover: Option<crate::transition::Handover>,
    pub(crate) painted_contentful: bool,
    /// URL of the load in flight (final URL once committed).
    pub loading: Option<Url>,
    /// What that load does next, until its scripts ran.
    pub(crate) load: Option<Load>,
    /// Commands waiting for the document that is loading.
    pub(crate) held: Vec<EngineCommand>,
    /// The load in flight has rendered and waits for its images (step 8).
    pub awaiting_images: bool,
    /// Until when the finished load still waits for child frames.
    pub(crate) frames_deadline: Option<Instant>,
    /// Where the load's first frame scrolled to (fragment target).
    pub load_scrolled: Option<Point>,
    /// The load in flight goes to its URL's fragment (it does not restore a
    /// session-history entry).
    pub(crate) load_fragment: bool,
    /// That fragment. (Script may give the page another address meanwhile.)
    pub(crate) loaded_fragment: Option<String>,
    /// The session-history entry of the next `Navigate`.
    pub(crate) next_entry: Option<SessionEntry>,
    /// A frame's next `Navigate` makes no entry of the tab's history.
    pub(crate) replaces: bool,
    /// What a frame showed before a navigation that makes one.
    pub(crate) push_from: Option<lumen_common::msg::FramePoint>,
    /// When the navigation under way was asked for.
    pub(crate) asked_at: Instant,
    pub pointer: Pointer,
    /// The last `keydown` was canceled: its `Text` is not inserted.
    pub text_suppressed: bool,
    /// The element Space went down at; its release activates it.
    pub(crate) space_press: Option<NodeId>,
    /// A press on native media controls: the element and the control.
    pub(crate) media_press: Option<(NodeId, Option<lumen_common::media::MediaPart>)>,
    /// Child frames of the current document.
    pub(crate) frames: Vec<crate::frames::FrameSlot>,
    /// The iframe element that last received a click (keyboard target).
    pub(crate) focus_frame: Option<NodeId>,
    /// The iframe element under the pointer (frame `MouseLeave` routing).
    pub(crate) hover_frame: Option<NodeId>,
    /// The iframe elements whose engines asked for files, by the number of
    /// the request (the shell's answer goes there).
    pub(crate) chooser_frames: Vec<(u64, NodeId)>,
    /// Top-level document URL for a frame engine (frame fetches partition
    /// cookies third-party relative to it), set when this engine is a frame.
    pub(crate) frame_top: Option<Url>,
    /// Referrer URL for a frame engine's document request.
    pub(crate) frame_referrer: Option<Url>,
    /// Origins of the documents this frame is in, the parent's first
    /// (empty: a top-level document).
    pub(crate) frame_ancestors: Vec<Origin>,
    /// Scripting forced by the parent's `sandbox` rules for a frame engine.
    pub(crate) frame_scripting: Option<bool>,
    /// Restrictions of a tab opened from a sandboxed frame (a frame
    /// engine's come with [`Self::frame_parent`]).
    pub(crate) sandbox: Sandbox,
    /// Markup for the frame's initial `about:srcdoc` navigation (consumed by
    /// the pipeline instead of a fetch).
    pub(crate) frame_srcdoc: Option<Arc<str>>,
    /// Its browsing context among those that can reach each other.
    pub(crate) place: Place,
    /// The thread it runs on.
    pub(crate) host: Rc<Host>,
    /// Another engine goes on with its browsing context.
    pub(crate) moved: bool,
    /// Of a window script opened: who its empty first document is.
    pub(crate) empty: Option<crate::windows::Creator>,
    /// The window opened then, and has not gone where it was opened for yet.
    pub(crate) opening: Option<Instant>,
    /// This frame engine's parent link for `postMessage`/frame scripting.
    pub(crate) frame_parent: Option<crate::frames::FrameParent>,
    /// Messages from the parent document's engine.
    pub(crate) frame_inbox: Option<Receiver<crate::frames::FrameMessage>>,
    /// The document around it is in another process ([`crate::abroad`]).
    pub(crate) from_abroad: bool,
    /// The window showed the empty document it opened with, in another
    /// process.
    pub(crate) initial_abroad: bool,
    /// The place its frame left for the first document here ([`crate::abroad`]).
    pub(crate) from_elsewhere: Option<lumen_common::msg::FramePoint>,
    /// Taken from `frame_inbox`, not yet processed.
    pub(crate) frame_early: VecDeque<crate::frames::FrameMessage>,
    /// When a same-thread child frame next needs [`Engine::poll_frames`]
    /// (as of the end of the last turn).
    pub(crate) local_due: Option<Instant>,
    pub(crate) a11y: crate::a11y::Listener,
    pub(crate) cookie_windows: crate::consent::CookieWindows,
    /// Creates the script realm for a same-origin child frame in this
    /// engine's QuickJS runtime (set on local child engines by the parent).
    pub(crate) context_factory: Option<crate::frames::ContextFactory>,
    /// Where the dialogs of such a child appear.
    pub(crate) dialogs: Option<crate::frames::Dialogs>,
    /// Its place in the parent document.
    pub(crate) within: Option<crate::frames::Within>,
    /// The document loading is the empty one a frame begins with.
    pub(crate) initial: bool,
    /// Leaving the document asks it, or one in it, first (as last reported).
    pub(crate) guarded: bool,
    /// The frame whose document asks the user whether to leave.
    pub(crate) asking_frame: Option<NodeId>,
    /// The frame's next document went to its parent, for another engine, and
    /// what came for that one since.
    pub(crate) handed_on: Option<Vec<EngineCommand>>,
    /// This tab is the developer tools, and what is for their page once it
    /// is there.
    pub(crate) is_tools: bool,
    pub(crate) for_tools: Vec<lumen_common::inspect::ToolsMessage>,
    /// The next turn without a command ([`Engine::wanted`]).
    turn_at: Option<Instant>,
    patience: Option<Rc<dyn Patience>>,
    /// The developer tools look at the tab.
    pub(crate) inspector: Option<Rc<RefCell<crate::inspect::Inspector>>>,
}

/// Lets the user decide how long a page's script may run.
struct AskUser {
    cmds: Rc<Commands>,
    out: Outbox,
    prefs: Arc<lumen_common::prefs::EnginePrefs>,
    asked: Cell<bool>,
}

impl Patience for AskUser {
    fn leaving(&self) -> bool {
        self.cmds.receive_all();
        self.cmds.superseded() || self.cmds.given_up()
    }

    fn go_on(&self) -> bool {
        if !self.prefs.get().ask_when_slow || self.leaving() {
            return false;
        }
        self.asked.set(true);
        self.out.emit(EngineEvent::Unresponsive(true));
        true
    }

    fn done(&self) {
        if self.asked.replace(false) {
            self.out.emit(EngineEvent::Unresponsive(false));
        }
    }
}

/// How an engine that stands on its own ended.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum End {
    /// Another one, on another thread, goes on with its browsing context.
    Moved,
    /// Whoever had it let go of it.
    Dropped,
    Closed,
    /// The shell loads the page again when the user comes back to it.
    Discarded,
}

impl Drop for Engine {
    /// Child realms (same-runtime contexts) and isolated frame engines must
    /// go before this engine's own script context: they hold `Persistent`
    /// references into it.
    fn drop(&mut self) {
        self.drop_frames();
        let id = self.place.id();
        self.place.leave();
        if self.place.closed(id) {
            self.content = Content::Blank;
            self.host.forget(id);
        }
    }
}

/// The earliest of several moments, and which line of code wants it (for
/// `LUMEN_TRACE_IDLE`).
#[derive(Default)]
struct Soonest {
    time: Option<Instant>,
    by: Option<&'static std::panic::Location<'static>>,
}

impl Soonest {
    #[track_caller]
    fn at(&mut self, t: Instant) {
        if self.time.is_none_or(|n| t < n) {
            self.time = Some(t);
            self.by = Some(std::panic::Location::caller());
        }
    }

    fn tell(&self, now: Instant) {
        if let (Some(t), Some(by)) = (self.time, self.by) {
            lumen_common::tally::add(lumen_common::tally::start(), 1, || {
                let soon = if t <= now { "at once" } else { "later" };
                format!("wake {soon} for {}:{}", by.file(), by.line())
            });
        }
    }
}

impl Engine {
    pub fn new(
        services: EngineServices,
        tab: TabId,
        sink: Arc<dyn EventSink>,
        port: CommandPort,
        host: Rc<Host>,
        place: impl FnOnce(&Outbox, &Waker, &Host) -> Place,
    ) -> Engine {
        let out = Outbox { sink, tab };
        let place = place(&out, &port.wake, &host);
        let mut services = services;
        services.fetcher =
            crate::inspect::Watched::over(services.fetcher, place.line(), place.id(), out.clone());
        Engine {
            services,
            place,
            host,
            moved: false,
            empty: None,
            opening: None,
            out,
            wake: port.wake,
            wake_pending: false,
            next_step: 0,
            script_wake_queued: Arc::new(AtomicBool::new(false)),
            cmds: Rc::new(Commands {
                rx: port.rx,
                backlog: RefCell::new(VecDeque::new()),
                disconnected: Cell::new(false),
                line: port.line,
            }),
            viewport: DEFAULT_VIEWPORT,
            scale: 1.0,
            visible: true,
            glancing: false,
            muted: false,
            focused: true,
            scroll: Point::ZERO,
            color_scheme: ColorScheme::Light,
            dark: RefCell::new(None),
            generation: 0,
            last_frame: None,
            last_list_len: 0,
            pictures: crate::pictures::Review::default(),
            in_view: crate::frames::InView::SHOWN,
            observed_at: None,
            framed: false,
            frames_seen: None,
            last_list: None,
            last_doc_size: Size::ZERO,
            gc_at: None,
            last_input: None,
            gc_cost: Duration::ZERO,
            arrives_by: Instant::now() + LONGEST_ARRIVAL,
            gc_look: None,
            last_raf: None,
            activated_before: false,
            canvases_seen: None,
            scroll_pending: false,
            time_origin: Instant::now(),
            resource_timings: Arc::new(Mutex::new(Vec::new())),
            resource_notes: Arc::default(),
            troubles_told: 0,
            document_initiator: None,
            navigation_start: Instant::now(),
            net_done: Arc::default(),
            content: Content::Blank,
            frame_dirty: false,
            painted: false,
            snapping: Vec::new(),
            revealed: false,
            text_directives: Vec::new(),
            handover: None,
            painted_contentful: false,
            loading: None,
            load: None,
            held: Vec::new(),
            awaiting_images: false,
            frames_deadline: None,
            load_scrolled: None,
            load_fragment: true,
            loaded_fragment: None,
            next_entry: None,
            replaces: false,
            push_from: None,
            asked_at: Instant::now(),
            pointer: Pointer::default(),
            text_suppressed: false,
            space_press: None,
            media_press: None,
            frames: Vec::new(),
            focus_frame: None,
            hover_frame: None,
            chooser_frames: Vec::new(),
            frame_top: None,
            frame_referrer: None,
            frame_ancestors: Vec::new(),
            frame_scripting: None,
            sandbox: Sandbox::NONE,
            frame_srcdoc: None,
            frame_parent: None,
            frame_inbox: None,
            from_abroad: false,
            initial_abroad: false,
            from_elsewhere: None,
            frame_early: VecDeque::new(),
            local_due: None,
            a11y: crate::a11y::Listener::default(),
            cookie_windows: crate::consent::CookieWindows::default(),
            context_factory: None,
            dialogs: None,
            within: None,
            initial: false,
            guarded: false,
            asking_frame: None,
            handed_on: None,
            is_tools: false,
            for_tools: Vec::new(),
            turn_at: None,
            patience: None,
            inspector: None,
        }
    }

    /// [`Self::round`], with whoever decides about its scripts in charge.
    pub(crate) fn visit(&mut self) -> Option<End> {
        if self.patience.is_none() && self.frame_parent.is_none() {
            self.patience = Some(Rc::new(AskUser {
                cmds: self.cmds.clone(),
                out: self.out.clone(),
                prefs: self.services.prefs.clone(),
                asked: Cell::new(false),
            }));
        }
        let before = patience::set(self.patience.clone());
        // (`round` catches what the page's own work does; without memory
        // anything can fail.)
        let end = panic::catch_unwind(AssertUnwindSafe(|| self.round()));
        patience::set(before);
        end.unwrap_or_else(|payload| {
            self.crash(panic_message(payload.as_ref()));
            None
        })
    }

    /// One round of the event loop, if there is something to do: the commands
    /// that have arrived (input first: a click queued behind a long script
    /// task must not wait another turn per event), then due fetch completions,
    /// tasks, timers, animation frame and the rendering update. Gives how it
    /// ends when the tab is shut down or abandoned.
    fn round(&mut self) -> Option<End> {
        if self.moved {
            return Some(End::Moved);
        }
        let mut pending = self.ready_command();
        if pending.is_none() && self.cmds.dropped() {
            return Some(End::Dropped);
        }
        let started = Instant::now();
        if pending.is_none() && self.turn_at.is_none_or(|t| t > started) {
            return None;
        }
        self.turn_at = None;
        let mut handled = 0;
        while let Some(mut cmd) = pending.take() {
            match cmd {
                EngineCommand::Shutdown => return Some(End::Closed),
                EngineCommand::Discard => return Some(End::Discarded),
                _ => {}
            }
            cmd = self.cmds.latest_resize(cmd);
            // Only the latest pointer position matters.
            if matches!(cmd, EngineCommand::Input(InputEvent::MouseMove { .. })) {
                while let Some(next) = self.ready_command() {
                    if !matches!(next, EngineCommand::Input(InputEvent::MouseMove { .. })) {
                        self.cmds.backlog.borrow_mut().push_front(next);
                        break;
                    }
                    cmd = next;
                }
            }
            let mut trace = TurnTrace::start();
            let name = trace.on().then(|| command_name(&cmd));
            lumen_common::tally::add(lumen_common::tally::start(), 1, || {
                format!("command {}", command_name(&cmd))
            });
            let input = matches!(cmd, EngineCommand::Input(_));
            let began = Instant::now();
            self.new_task();
            let writes = matches!(
                cmd,
                EngineCommand::Input(
                    InputEvent::KeyDown(_)
                        | InputEvent::Text(_)
                        | InputEvent::CompositionEnd { .. }
                        | InputEvent::MouseDown { .. }
                ) | EngineCommand::Paste(_)
            );
            lumen_common::jitter::point();
            self.guarded(|e| e.handle(cmd));
            if writes && let Some(state) = self.state() {
                state.borrow_mut().check_spelling(false);
            }
            if input {
                self.long_task(began);
            }
            if let Some(name) = name {
                trace.mark(name);
                trace.report("command");
            }
            if let Some(end) = self.ended() {
                return Some(end);
            }
            handled += 1;
            if handled >= COMMANDS_PER_TURN || started.elapsed() >= COMMAND_BUDGET {
                // The rest after this turn.
                break;
            }
            pending = self.ready_command();
        }
        if let Some(end) = self.ended() {
            return Some(end);
        }
        self.guarded(Engine::turn);
        self.ended()
    }

    fn ended(&self) -> Option<End> {
        if self.moved {
            Some(End::Moved)
        } else {
            self.cmds.dropped().then_some(End::Dropped)
        }
    }

    /// When the engine next has something to do; it does it when
    /// [`Self::visit`]ed then.
    pub(crate) fn wanted(&mut self) -> Option<Instant> {
        if self.cmds.queued() || self.ended().is_some() {
            return Some(Instant::now());
        }
        // (Some deadlines are so long after whenever one asks: the first
        // answer counts, however often others on this thread have work.)
        let next = self.deadline();
        self.turn_at = next.map(|t| self.turn_at.map_or(t, |set| set.min(t)));
        self.turn_at
    }

    /// Whether the first document here still loads, or did a moment ago (a
    /// player asks for its picture then).
    pub(crate) fn awaited(&self, now: Instant) -> bool {
        now < self.arrives_by
    }

    /// The earliest moment the loop has work without a command: script
    /// timers, animation frames (visible only), a pending rendering update
    /// (≤ 1 frame per 16 ms), fetch completions (polled every 10 ms) and
    /// queued tasks.
    pub(crate) fn deadline(&self) -> Option<Instant> {
        let now = Instant::now();
        let mut next = Soonest::default();
        let frame_at = self.last_frame.map_or(now, |t| t + FRAME_INTERVAL);
        let raf_at = self.last_raf.map_or(now, |t| t + FRAME_INTERVAL);
        // While a load holds frames back, the load itself brings the next
        // turn: `load_ready`, or the fetch it waits for wakes the engine.
        let animates = self.renders() && !self.render_blocked();
        if self.load_ready() || self.next_step != 0 {
            next.at(now);
        }
        if self.redirecting() {
            return next.time;
        }
        match &self.content {
            Content::Blank => {}
            Content::Crashed(_) => {
                if self.visible && self.frame_dirty {
                    next.at(frame_at);
                }
            }
            Content::Page(page) => {
                let st = page.state.borrow();
                if !st.tasks.is_empty() {
                    next.at(now);
                }
                if !self.parser_blocked() && st.doc.csp.as_ref().is_some_and(|csp| csp.pending()) {
                    next.at(now);
                }
                if animates && let Some(t) = self.snap_deadline() {
                    next.at(t.max(frame_at));
                }
                if animates {
                    if self.frame_dirty || st.needs_update() {
                        next.at(frame_at);
                    }
                    if let Some(t) = st.motion_plan.deadline() {
                        next.at(t);
                    }
                    if let Some(t) = st.unseen_until {
                        next.at(t.max(frame_at));
                    }
                }
                // (Out of view nothing is painted, whatever changes.)
                let paints = self.renders() && (self.frame_dirty || st.needs_update());
                if let Some(t) = st.refresh.as_ref().and_then(|r| r.at) {
                    next.at(t);
                }
                if let Some(t) = st.forms.autofill.script_login_expiry() {
                    next.at(t);
                }
                if let Some(t) = self.frames_deadline {
                    next.at(t);
                }
                if animates
                    && (self.scroll_pending
                        || self.hover_is_old(&st)
                        || !st.scroll_events.is_empty()
                        || !st.scroll_ended.is_empty()
                        || !st.snap_events.is_empty()
                        || (st.selection_drag.is_some() && self.pointer_outside_page()))
                {
                    next.at(raf_at);
                }
                drop(st);
                if let Some(script) = &page.script {
                    let ctx = script.borrow();
                    if ctx.has_sights() {
                        next.at(now);
                    }
                    if let Some(t) = self.gc_at.or_else(|| ctx.collection_due()) {
                        next.at(t);
                    }
                    if let Some(t) = ctx.next_wakeup() {
                        next.at(t);
                    }
                    let frame = ctx
                        .animation_frame_due()
                        .filter(|_| animates)
                        .map(|due| raf_at.max(due));
                    if let Some(t) = frame {
                        next.at(t);
                    }
                    drop(ctx);
                    if self.visible
                        && self.painted
                        && let Some(due) = self.observers_due(paints)
                    {
                        let look = self.observed_at.map_or(due, |t| t + FRAME_INTERVAL);
                        let look = due.max(look).max(frame_at);
                        // (With the callbacks, if any are to come.)
                        next.at(frame.map_or(look, |t| look.max(t)));
                    }
                }
            }
        }
        if let Some(t) = self.pictures_due() {
            next.at(t);
        }
        // A drag goes on while the pointer rests.
        if let Some(drag) = &self.pointer.drag {
            next.at(drag.next);
        }
        // Local child engines have no thread of their own.
        if let Some(t) = self.local_due {
            next.at(t);
        }
        if let Some(t) = self.a11y.due {
            next.at(t);
        }
        if let Some(t) = self.cookie_windows_due() {
            next.at(t);
        }
        next.tell(now);
        next.time
    }

    pub fn emit(&self, event: EngineEvent) {
        self.out.emit(event);
    }

    /// Whether the page at `url` is to be dark: the user's switch for the
    /// site in the tab, else the setting.
    pub(crate) fn dark(&self, url: &Url) -> bool {
        let site = self.frame_top.as_ref().unwrap_or(url);
        if is_internal_page(site) {
            return false;
        }
        let mut dark = self.dark.borrow_mut();
        if let Some((of, answer)) = &*dark
            && of.origin() == site.origin()
        {
            return *answer;
        }
        let usual = self.services.prefs.get().dark_pages;
        // (Files have no switch of their own.)
        let script = self.services.script.as_ref();
        let answer = match script.filter(|_| switch_key(site).is_some()) {
            Some(script) => script.switched(site, PermissionName::DarkPages, usual),
            None => usual,
        };
        *dark = Some((site.clone(), answer));
        answer
    }

    /// The color scheme the page at `url` is asked for: sites with a dark
    /// version show that when pages are to be dark.
    pub(crate) fn scheme(&self, url: &Url) -> ColorScheme {
        match self.dark(url) {
            true => ColorScheme::Dark,
            false => self.color_scheme,
        }
    }

    /// [`Self::scheme`] of the page shown.
    fn scheme_now(&self) -> ColorScheme {
        match &self.content {
            Content::Page(page) => self.scheme(&page.state.borrow().doc.url),
            Content::Blank | Content::Crashed(_) => self.color_scheme,
        }
    }

    /// The engine's media facts; `scripting` is `false` here — a built
    /// document keeps its own (`DocState::set_media`), set by the pipeline.
    pub fn media(&self) -> MediaContext {
        MediaContext {
            viewport: self.viewport,
            device_pixel_ratio: self.scale,
            color_scheme: self.scheme_now(),
            scripting: false,
            print: false,
        }
    }

    pub fn viewport_info(&self) -> ViewportInfo {
        ViewportInfo {
            size: self.viewport,
            scroll: self.scroll,
            device_pixel_ratio: self.scale,
            visible: self.visible,
            focused: self.focused,
            preferred_color_scheme: self.scheme_now(),
            print: false,
        }
    }

    /// Copy viewport facts and media into the document state (script reads
    /// them through `ScriptHost::viewport`; styles follow the media lazily).
    pub fn push_viewport(&self) {
        if let Content::Page(page) = &self.content {
            let (viewport, media) = (self.viewport_info(), self.media());
            let mut st = page.state.borrow_mut();
            st.viewport = viewport;
            st.set_media(media);
            // `position: sticky` boxes are positioned against the document
            // scrollport.
            let scroll = Arc::make_mut(&mut st.layout.scroll);
            scroll.document = self.scroll;
            scroll.viewport = self.viewport;
            st.geometry_changed();
        }
    }

    /// The current document's state, if any.
    pub fn state(&self) -> Option<Rc<RefCell<DocState>>> {
        match &self.content {
            Content::Page(page) => Some(page.state.clone()),
            Content::Blank | Content::Crashed(_) => None,
        }
    }

    /// The current script context handle (shared with same-origin child
    /// realms created in this runtime).
    pub(crate) fn script_rc(&self) -> Option<Rc<RefCell<Box<dyn ScriptContext>>>> {
        match &self.content {
            Content::Page(page) => page.script.clone(),
            Content::Blank | Content::Crashed(_) => None,
        }
    }

    /// The next command already queued (backlog first), without waiting.
    fn ready_command(&self) -> Option<EngineCommand> {
        self.cmds.pop().or_else(|| match self.cmds.rx.try_recv() {
            Ok(cmd) => self.cmds.accept(cmd),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                self.cmds.disconnected.set(true);
                None
            }
        })
    }

    /// One non-blocking iteration of the loop (used for same-origin frames,
    /// whose engine runs on the parent's thread). `false` when shut down.
    pub(crate) fn step(&mut self) -> bool {
        let queued = self.ready_command();
        self.act(queued)
    }

    /// [`Self::step`] through every command queued so far (a bounded number:
    /// more may keep coming).
    pub(crate) fn catch_up(&mut self) {
        for _ in 0..256 {
            let Some(cmd) = self.ready_command() else {
                return;
            };
            if !self.act(Some(cmd)) {
                return;
            }
        }
    }

    /// Handle the command, if there is one, and take a turn.
    /// What a command behind it ends takes no turn any more: that one is next.
    fn act(&mut self, mut queued: Option<EngineCommand>) -> bool {
        while let Some(cmd) = queued.take() {
            if matches!(cmd, EngineCommand::Shutdown | EngineCommand::Discard) {
                return false;
            }
            let cmd = self.cmds.latest_resize(cmd);
            self.guarded(|e| e.handle(cmd));
            self.cmds.receive_all();
            if self.cmds.cancel_pending() {
                queued = self.cmds.pop();
            }
        }
        if self.cmds.disconnected.get() {
            return false;
        }
        self.guarded(Engine::turn);
        !self.cmds.disconnected.get()
    }

    /// Install a freshly styled document (dropping the previous one and its
    /// script context).
    pub fn install(&mut self, mut state: DocState, marks: Arc<Mutex<FragmentMarks>>) {
        state.activated_before = std::mem::take(&mut self.activated_before);
        self.place.set_used(state.activated_before);
        self.last_list = None;
        self.gc_at = None;
        self.gc_cost = Duration::ZERO;
        self.content = Content::Page(Box::new(PageDoc {
            script: None,
            state: Rc::new(RefCell::new(state)),
            marks,
        }));
        self.push_viewport();
        self.cookie_windows_begin();
        self.inspect_document(true);
    }

    /// Run `f` under `catch_unwind`; a panic becomes the crash page.
    fn guarded(&mut self, f: impl FnOnce(&mut Engine)) {
        let result = panic::catch_unwind(AssertUnwindSafe(|| f(self)));
        if let Err(payload) = result {
            self.crash(panic_message(payload.as_ref()));
        }
    }

    /// `cmd` is for the engine that takes the frame over, not for this one.
    fn is_for_next(&self, cmd: &EngineCommand) -> bool {
        match cmd {
            EngineCommand::Navigate { .. }
            | EngineCommand::Revisit(_)
            | EngineCommand::ReplaceEntry => true,
            // (As long as there is a document, it is meant.)
            EngineCommand::ContextMessage { .. } => matches!(self.content, Content::Blank),
            _ => false,
        }
    }

    /// Another engine has the frame: it gets what this one was sent for it.
    pub(crate) fn pass_on(&mut self) {
        let Some(mut waiting) = self.handed_on.take() else {
            return;
        };
        if !self.place.left() {
            return;
        }
        waiting.splice(0..0, self.held.drain(..));
        while let Some(cmd) = self.ready_command() {
            waiting.push(cmd);
        }
        let to = self.place.id();
        for cmd in waiting {
            if self.is_for_next(&cmd) || matches!(cmd, EngineCommand::ContextMessage { .. }) {
                self.place.send(to, cmd);
            }
        }
    }

    pub(crate) fn handle(&mut self, cmd: EngineCommand) {
        if self.handed_on.is_some() && self.is_for_next(&cmd) {
            self.handed_on.get_or_insert_default().push(cmd);
            return;
        }
        if self.holds(&cmd) {
            self.held.push(cmd);
            return;
        }
        match cmd {
            EngineCommand::SetSessionEntry(entry) => self.next_entry = Some(entry),
            EngineCommand::ReplaceEntry => self.replaces = true,
            EngineCommand::SetWindowPlace(place) => self.place.set_window(place),
            EngineCommand::FramePushed { frame, from, to } => self.frame_pushed(frame, *from, *to),
            EngineCommand::Navigate {
                url,
                kind,
                post,
                initiator,
            } => self.navigate(url, kind, post, initiator),
            EngineCommand::WindowLeft => {
                self.gc_at.get_or_insert(Instant::now() + WINDOW_GC_DELAY);
            }
            EngineCommand::Revisit(point) => {
                if point.url.scheme() == "about" {
                    self.frame_srcdoc = point.srcdoc;
                }
                self.next_entry = Some(point.entry);
                self.navigate(point.url, LoadKind::Traverse, None, point.initiator);
            }
            EngineCommand::Stop => {
                // Stop also cancels a pending `<meta http-equiv=refresh>`.
                if let Some(state) = self.state() {
                    state.borrow_mut().refresh = None;
                }
                self.abort_load()
            }
            // (The script is through.)
            EngineCommand::GiveUp => {}
            EngineCommand::Ping => self.out.emit(EngineEvent::Pong),
            EngineCommand::Respell(_)
                if self.focus_frame.is_some_and(|f| self.has_child_engine(f)) =>
            {
                if let Some(frame) = self.focus_frame {
                    self.send_to_frame(frame, cmd);
                }
            }
            EngineCommand::Respell(word) => self.respell(word),
            // Handled by `serve`.
            EngineCommand::Shutdown | EngineCommand::Discard => {}
            EngineCommand::SetSessionStorage(storage) => self.place.set_session_storage(storage),
            EngineCommand::AskClose => {
                let go = self.ask_to_leave(false, true) != Leave::Stay;
                self.emit(EngineEvent::CloseAnswer(go));
            }
            EngineCommand::Resize { viewport, scale } => self.set_viewport(viewport, scale),
            EngineCommand::SetVisible(visible) => self.set_visible(visible),
            EngineCommand::Glance => self.glance(),
            EngineCommand::Mute(muted) => {
                self.muted = muted;
                if let Some(script) = self.script_rc() {
                    script.borrow_mut().set_muted(muted);
                }
                self.mute_frames();
            }
            EngineCommand::SetWindowName(name) => self.set_script_window_name(name),
            EngineCommand::Input(event) => {
                self.last_input = Some(Instant::now());
                if let Content::Page(page) = &self.content
                    && let Some(script) = &page.script
                {
                    script.borrow_mut().user_input();
                }
                if matches!(
                    event,
                    InputEvent::MouseDown { .. }
                        | InputEvent::KeyDown(_)
                        | InputEvent::Wheel { .. }
                ) && let Some(state) = self.state()
                {
                    state.borrow_mut().vitals.input(Instant::now());
                }
                if !matches!(event, InputEvent::MouseMove { .. })
                    && self.gc_cost < INPUT_GC_MAX_COST
                {
                    // First input of a burst: collect a second later; never
                    // right after an input (the collection takes 15–40 ms
                    // on a Wikipedia-sized heap), but in the next pause.
                    let now = Instant::now();
                    let at = self.gc_at.unwrap_or(now + INPUT_GC_DELAY);
                    self.gc_at = Some(at.max(now + INPUT_GC_PAUSE));
                }
                if self.next_step != 0 {
                    // The last turn stopped for this event, perhaps between
                    // a script that moved the focus and what follows it.
                    self.reconcile_focus_events();
                }
                self.input(event)
            }
            EngineCommand::ScrollPosition(pos) => self.set_scroll(pos),
            EngineCommand::SetFocus(focused) => self.set_page_focus(focused),
            EngineCommand::PointerLock(locked) => self.pointer_lock(locked),
            EngineCommand::Fullscreen(on) => self.fullscreen_told(on),
            EngineCommand::PictureInPicture(news) => self.picture_in_picture(news),
            EngineCommand::FocusEdge { forward } => self.focus_edge(forward),
            EngineCommand::SetColorScheme(scheme) => {
                let told =
                    |state: Rc<RefCell<DocState>>| state.borrow().viewport.preferred_color_scheme;
                let before = self.state().map(told);
                self.color_scheme = scheme;
                *self.dark.borrow_mut() = None;
                for rt in self.frames.iter().filter_map(|s| s.runtime.as_ref()) {
                    let _ = rt.commands.send(EngineCommand::SetColorScheme(scheme));
                }
                self.push_viewport();
                // (Whether its colors are turned may be all that changed.)
                self.frame_dirty = true;
                if self.state().map(told) != before {
                    // Lists of media queries look again.
                    self.dispatch(EventTarget::Window, DomEvent::simple("media", false, false));
                }
            }
            // (Replies for this thread are consumed inside `dialog()`.)
            EngineCommand::DialogReply(_) => self.frame_dialog_reply(cmd),
            EngineCommand::Wake => {
                // Cleared before this turn polls completions: one arriving
                // later sends a fresh `Wake`.
                self.script_wake_queued.store(false, Ordering::Release);
                self.wake_pending = true;
                if let Some(Load::Scripts(run)) = &mut self.load {
                    run.woken = true;
                }
            }
            EngineCommand::Paste(text) => self.paste(text),
            EngineCommand::FilesChosen(id, files) => self.files_chosen(id, files),
            EngineCommand::FileDrag { phase, pos, files } => {
                self.foreign_drag(phase, pos, None, files);
            }
            EngineCommand::FrameDrag {
                phase,
                pos,
                data,
                files,
            } => self.foreign_drag(phase, pos, data, files),
            EngineCommand::Find {
                query,
                forward,
                next,
            } => self.find(query, forward, next),
            EngineCommand::StopFind => self.stop_find(),
            EngineCommand::FetchIcon => {
                if let Some(state) = self.state() {
                    state.borrow_mut().fetch_icon();
                }
            }
            EngineCommand::Print(settings) => self.print(Some(settings)),
            // No print job is waiting (it is consumed inside the job).
            EngineCommand::PrintDone => {}
            // The answers go to the frame that asked.
            EngineCommand::SelectPopupReply { .. } | EngineCommand::PickerReply { .. }
                if self.focus_frame.is_some_and(|f| self.has_child_engine(f)) =>
            {
                if let Some(frame) = self.focus_frame {
                    self.send_to_frame(frame, cmd);
                }
            }
            EngineCommand::SelectPopupReply { index, click } => self.popup_reply(index, click),
            EngineCommand::PickerReply { value, close } => self.picker_reply(value, close),
            EngineCommand::Autofill(cmd) => {
                if !self.autofill_frame(&cmd) {
                    self.autofill_command(cmd);
                }
            }
            EngineCommand::ReportMemory => self.report_memory(),
            EngineCommand::Accessibility(on) => self.listen_a11y(on),
            EngineCommand::AccessibilityAction { target, action } => {
                self.a11y_action(target, action);
            }
            EngineCommand::Eval { source } => {
                // `@frame N <js>`: evaluate in the N-th child frame (test
                // automation; the frame's `EvalResult` is forwarded).
                if let Some((n, js)) = source
                    .strip_prefix("@frame ")
                    .and_then(|rest| rest.split_once(' '))
                    .and_then(|(n, js)| Some((n.parse::<usize>().ok()?, js)))
                {
                    match self.frames.get(n).and_then(|f| f.runtime.as_ref()) {
                        Some(rt) => {
                            let _ = rt.commands.send(EngineCommand::Eval {
                                source: js.to_owned(),
                            });
                        }
                        None => self.emit(EngineEvent::EvalResult(Err(format!("no frame {n}")))),
                    }
                    return;
                }
                // `with_script` creates the realm on demand, so evaluating on
                // a page whose scripts have not run yet works (test
                // automation only).
                let result = self
                    .with_script(|script| script.eval_to_string(&source))
                    .unwrap_or_else(|| {
                        let Some(state) = self.state() else {
                            return Err("No document".to_owned());
                        };
                        let st = state.borrow();
                        Err(match st.error_page {
                            // (There are no scripts in it; it says why.)
                            true => format!("no page: {}", st.doc.text_content(NodeId::ROOT)),
                            false => "no scripts in this document".to_owned(),
                        })
                    });
                self.emit(EngineEvent::EvalResult(result));
            }
            EngineCommand::Inspect(cmd) => self.inspect(cmd),
            EngineCommand::Tools(message) => self.tools(message),
            EngineCommand::CookieWindow(command) => self.cookie_windows_told(command),
            EngineCommand::SetSandbox(sandbox) => self.sandbox = sandbox,
            EngineCommand::ContextMessage {
                message,
                origin,
                from,
                target,
            } => {
                let target = (target != "*").then(|| parse_origin(&target));
                if self.accepts_message(target.as_ref()) {
                    self.with_script(|ctx| ctx.deliver_message(message, &origin, from));
                }
            }
            EngineCommand::CloseWindow => {
                if self.ask_to_leave(false, true) == Leave::Stay {
                    self.place.stay_open();
                } else {
                    self.emit(EngineEvent::CloseWindow);
                }
            }
        }
    }

    fn set_viewport(&mut self, viewport: Size, scale: f32) {
        let scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        if viewport == self.viewport && scale == self.scale {
            return;
        }
        let resized = viewport != self.viewport;
        self.viewport = viewport;
        self.scale = scale;
        // Pages restyle for the new media in `render`; the crash page repaints.
        self.frame_dirty = true;
        self.push_viewport();
        if resized {
            self.dispatch(
                EventTarget::Window,
                DomEvent::simple("resize", false, false),
            );
        }
        self.pdf_resized();
    }

    /// The `<iframe name>` of this frame's element changed: `window.name`
    /// follows it (a browsing-context rename does not reload the frame).
    fn set_script_window_name(&mut self, name: String) {
        self.place.set_name(&name);
        self.with_script(|ctx| ctx.set_window_name(&name));
    }

    fn set_visible(&mut self, visible: bool) {
        if visible == self.visible {
            return;
        }
        self.visible = visible;
        // The shell drops the hidden tab's display list; rebuild on show.
        self.frame_dirty = true;
        if !visible {
            self.last_list = None;
        }
        self.push_viewport();
        if let Content::Page(page) = &mut self.content
            && let Some(script) = page.script.as_ref()
        {
            let mut ctx = script.borrow_mut();
            ctx.set_visible(visible);
            if !visible {
                ctx.collect_garbage();
            }
        }
        if visible {
            // A tab being shown presents its frame without throttling.
            self.render(true);
        }
        self.pdf_visibility(visible);
        for slot in &self.frames {
            if let Some(rt) = &slot.runtime {
                let _ = rt.commands.send(EngineCommand::SetVisible(visible));
            }
        }
    }

    /// Memory is short: garbage, and pixels that are not on the screen, go.
    pub(crate) fn relieve(&mut self) {
        let now = Instant::now();
        self.pictures.relieve(now);
        self.gc_at = Some(self.gc_at.map_or(now, |at| at.min(now)));
    }

    /// There is no memory for the page (any more).
    pub(crate) fn run_out(&mut self) {
        if matches!(self.content, Content::Page(_)) {
            lumen_memory::clear_up();
            self.crash(lumen_memory::MESSAGE.to_owned());
        }
    }

    /// Send one frame although nobody sees the tab.
    fn glance(&mut self) {
        if self.visible {
            return;
        }
        self.glancing = true;
        self.frame_dirty = true;
        self.render(true);
        self.glancing = false;
        self.frame_dirty = true;
        self.last_list = None;
    }

    fn set_scroll(&mut self, pos: Point) {
        if self.move_document_scroll(pos) {
            self.snap_later(None);
        }
    }

    /// Move the document scroll offset to `pos` (queues the window `scroll`
    /// event); `false` when it was already there.
    pub(crate) fn move_document_scroll(&mut self, pos: Point) -> bool {
        if pos == self.scroll {
            return false;
        }
        self.scroll = pos;
        self.push_viewport();
        self.scroll_pending = matches!(self.content, Content::Page(_));
        // Sticky boxes move against the document scrollport, fixed boxes
        // anchored to scrolling content with it: their displacement is
        // part of the display list, which the shell otherwise only
        // translates.
        if let Content::Page(page) = &self.content {
            let mut st = page.state.borrow_mut();
            st.paint_dirty |= st.unseen_until.is_some();
            if st.layout.has_sticky()
                || !st.layout.anchored.is_empty()
                || st.scroll_driven
                || st.transition.is_some()
                || st.styles.has_scroll_queries()
                || !st.scroll_boxes.is_empty()
            {
                st.repaint_all();
                drop(st);
                self.frame_dirty = true;
            }
        }
        self.pdf_scrolled();
        true
    }

    fn set_page_focus(&mut self, focused: bool) {
        if focused == self.focused {
            return;
        }
        self.focused = focused;
        self.push_viewport();
        // Only the window with the keyboard focus sees it come and go.
        if let Some(frame) = self.focus_frame {
            self.send_to_frame(frame, EngineCommand::SetFocus(focused));
            return;
        }
        let event = if focused { "focus" } else { "blur" };
        self.dispatch(EventTarget::Window, DomEvent::simple(event, false, false));
    }

    // --- script --------------------------------------------------------------

    /// Create the document's script context if JavaScript is enabled and the
    /// document is not an engine page. Returns whether a context exists.
    pub fn ensure_context(&mut self) -> bool {
        let Some(service) = self.services.script.clone() else {
            return false;
        };
        let visible = self.visible;
        let creating = matches!(&self.content, Content::Page(page) if page.script.is_none());
        let start_env = creating.then(|| crate::frames::StartEnv::of(self));
        let engines = Rc::clone(&self.host);
        let Content::Page(page) = &mut self.content else {
            return false;
        };
        if page.script.is_some() {
            return true;
        }
        // (A same-origin parent's script reaches the realm of a sandboxed
        // frame that runs none of its own.)
        let scripting = page.state.borrow().scripting;
        if !scripting && self.context_factory.is_none() {
            return false;
        }
        let host: Rc<RefCell<dyn ScriptHost>> = page.state.clone();
        let services = EngineServices {
            html: Arc::new(MarkingParser {
                inner: self.services.html.clone(),
                marks: page.marks.clone(),
            }),
            fetcher: Arc::new(crate::autofill::CountingFetcher {
                inner: self.services.fetcher.clone(),
                done: Arc::clone(&self.net_done),
                timings: Arc::clone(&self.resource_timings),
            }),
            ..self.services.clone()
        };
        {
            let wake = self.wake.clone();
            let queued = Arc::clone(&self.script_wake_queued);
            let waker: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
                if !queued.swap(true, Ordering::AcqRel) {
                    wake.wake();
                }
            });
            page.state.borrow_mut().waker = Some(waker);
        }
        let origin = page.state.borrow().doc.origin();
        let mut ctx = match &self.context_factory {
            Some(factory) => match factory(host, &services) {
                Some(ctx) => ctx,
                None => return false,
            },
            // Documents of one origin that can reach each other share the
            // runtime.
            None => engines
                .realm(&origin)
                .and_then(|realms| realms.beside(host.clone(), &services))
                .unwrap_or_else(|| service.create_context(host, &services)),
        };
        if !scripting {
            ctx.forbid_scripts();
        }
        if self.frame_parent.is_some() {
            ctx.in_foreign_frame();
        }
        let name = self.place.name();
        if !name.is_empty() {
            ctx.set_window_name(&name);
        }
        if !visible {
            ctx.set_visible(false);
        }
        if page.state.borrow().completely_loaded {
            ctx.document_complete();
        }
        if let (Some(realms), Some(env)) = (ctx.child_realms(), start_env) {
            page.state.borrow_mut().child_realms = Some(Rc::clone(&realms));
            engines.add_realm(origin, Rc::clone(&realms));
            crate::frames::install_frame_starter(env, &page.state, realms);
        }
        let (hiding, url) = {
            let mut state = page.state.borrow_mut();
            (state.hiding.take_script(), state.doc.url.clone())
        };
        if let Some(source) = hiding {
            ctx.run_classic(&source, &url, None);
        }
        // Debugging aid: `LUMEN_INJECT=<file.js>` runs before any page
        // script of a top-level document (like a document-start user script);
        // `LUMEN_INJECT_FRAMES=1` also injects into child frames.
        let inject =
            self.frame_parent.is_none() || std::env::var_os("LUMEN_INJECT_FRAMES").is_some();
        if inject
            && let Some(path) = std::env::var_os("LUMEN_INJECT")
            && let Ok(source) = std::fs::read_to_string(path)
        {
            let url = page.state.borrow().doc.url.clone();
            ctx.run_classic(&source, &url, None);
        }
        if self.muted {
            ctx.set_muted(true);
        }
        if self.inspector.is_some() {
            ctx.inspect_start();
        }
        if self.is_tools {
            ctx.be_tools();
        }
        page.script = Some(Rc::new(RefCell::new(ctx)));
        self.deliver_resource_timings();
        true
    }

    /// Run `f` on the script context (created lazily); `None` without JS.
    pub fn with_script<R>(&mut self, f: impl FnOnce(&mut dyn ScriptContext) -> R) -> Option<R> {
        if !self.ensure_context() {
            return None;
        }
        let Content::Page(page) = &mut self.content else {
            return None;
        };
        page.script
            .as_ref()
            .map(|script| f(script.borrow_mut().as_mut()))
    }

    /// Hand finished subresource fetches to the script context as
    /// `PerformanceResourceTiming` entries. Rows stay buffered until the
    /// document has a context (stylesheets/scripts load before it exists).
    fn deliver_resource_timings(&mut self) {
        let notes = match self.resource_notes.lock() {
            Ok(mut notes) => std::mem::take(&mut *notes),
            Err(_) => Vec::new(),
        };
        for note in notes {
            self.console_error(note);
        }
        for trouble in lumen_common::trouble::news(&mut self.troubles_told) {
            self.console_error(trouble);
        }
        let Content::Page(page) = &self.content else {
            return;
        };
        if page.script.is_none() {
            return;
        }
        let rows = match self.resource_timings.lock() {
            Ok(mut timings) => std::mem::take(&mut *timings),
            Err(_) => return,
        };
        if rows.is_empty() {
            return;
        }
        if let Content::Page(page) = &self.content
            && let Some(script) = &page.script
        {
            let mut ctx = script.borrow_mut();
            for row in &rows {
                ctx.resource_timing(row);
            }
        }
    }

    /// Dispatch a trusted event. Without a context one is created only when
    /// an inline `on<type>` handler could see the event (PLAN.md §8.2
    /// "Roles"). Returns whether `preventDefault()` was called.
    pub fn dispatch(&mut self, mut target: EventTarget, event: DomEvent) -> bool {
        // (Script never sees the nodes of pseudo-elements.)
        if let EventTarget::Node(n) = target
            && let Some(state) = self.state()
            && state.borrow().doc.is_generated(n)
        {
            target = EventTarget::Node(state.borrow().doc.originating_element(n));
        }
        if event.is_gesture()
            && let Some(state) = self.state()
        {
            let mut st = state.borrow_mut();
            st.activated_at = Some(Instant::now());
            st.user_activated = true;
            let origin = st.doc.origin();
            drop(st);
            self.place.set_used(true);
            self.activate_frames(&origin);
            for id in self.place.beyond_foreign(&origin) {
                let there = self.host.engine(id);
                if let Some(Ok(frame)) = there.as_ref().map(|e| e.try_borrow())
                    && let Some(state) = frame.state()
                {
                    state.borrow_mut().activated_at = Some(Instant::now());
                }
            }
        }
        if self.services.script.is_none() {
            return false;
        }
        let Content::Page(page) = &self.content else {
            return false;
        };
        if page.script.is_none() && !page.state.borrow().has_inline_handler(target, &event) {
            return false;
        }
        self.with_script(|ctx| ctx.dispatch_event(target, &event))
            .unwrap_or(false)
    }

    /// Run with "transient user activation" (popups allowed).
    pub fn with_activation<R>(&mut self, f: impl FnOnce(&mut Engine) -> R) -> R {
        let state = self.state();
        if let Some(state) = &state {
            let mut st = state.borrow_mut();
            st.user_activation = true;
            st.user_activated = true;
        }
        let result = f(self);
        if let Some(state) = &state {
            state.borrow_mut().user_activation = false;
        }
        result
    }

    // --- the loop turn ------------------------------------------------------------

    /// Everything due without a command: fetch completions, tasks, timers,
    /// the animation frame and the rendering update.
    ///
    /// A turn that already took a while stops for input (each step may be a
    /// long script); the next one goes on where it stopped, so that no step
    /// starves, and then runs the steps before that: they may have work from
    /// the commands in between.
    fn turn(&mut self) {
        let started = Instant::now();
        self.turn_steps();
        self.long_task(started);
    }

    /// Report the work since `started` when it was a long task.
    fn long_task(&mut self, start: Instant) {
        let duration = start.elapsed();
        if duration >= LONG_TASK
            && let Content::Page(page) = &self.content
            && let Some(script) = &page.script
        {
            script
                .borrow_mut()
                .vitals(vec![Vital::LongTask { start, duration }]);
        }
    }

    fn turn_steps(&mut self) {
        if self.redirecting() {
            // (Only the next document continues: no step waits for its turn.)
            self.next_step = 0;
            self.poll_frame_inbox();
            self.advance_load();
            return;
        }
        let mut trace = TurnTrace::start();
        let started = Instant::now();
        let first = std::mem::take(&mut self.next_step);
        for n in 1..=TURN_STEPS.len() {
            let step = (first + n - 1) % TURN_STEPS.len();
            self.turn_step(TURN_STEPS[step]);
            trace.mark(TURN_STEPS[step]);
            if n < TURN_STEPS.len() && self.yields(started) {
                self.next_step = (step + 1) % TURN_STEPS.len();
                break;
            }
        }
        trace.report("turn");
    }

    /// Script runs SVG animations: it hears of changes of the document.
    fn smil_step(&mut self) {
        let Some(state) = self.state() else { return };
        {
            let mut st = state.borrow_mut();
            let version = st.doc.tree_version();
            if !st.doc.has_smil() || std::mem::replace(&mut st.smil_seen, version) == version {
                return;
            }
        }
        self.ensure_context();
        if let Content::Page(page) = &self.content
            && let Some(script) = &page.script
        {
            script.borrow_mut().smil_changed();
        }
    }

    /// The user did something with the current document.
    pub(crate) fn touched(&self) -> bool {
        self.last_input.is_some_and(|t| t > self.time_origin)
    }

    /// The work that began at `started` has to stop: it took a while and
    /// input is waiting, or a command that ends the document is.
    pub(crate) fn yields(&self, started: Instant) -> bool {
        self.cmds.receive_all();
        self.cmds.cancel_pending()
            || (started.elapsed() >= INPUT_BUDGET && self.cmds.input_waiting())
    }

    fn turn_step(&mut self, step: &str) {
        lumen_common::jitter::point();
        let now = Instant::now();
        match step {
            "frames" => {
                self.framed = false;
                self.poll_frame_inbox();
                self.find_place();
                self.poll_frames();
            }
            "load" => {
                self.show_empty();
                self.advance_load();
                self.release_held();
            }
            "tasks" => {
                if let Some(state) = self.state() {
                    state.borrow_mut().poll_loader();
                    if !self.parser_blocked() {
                        self.report_violations();
                    }
                    self.pdf_poll();
                    self.deliver_resource_timings();
                    self.new_task();
                    self.run_tasks();
                }
            }
            "script" => {
                let woke = std::mem::take(&mut self.wake_pending);
                self.new_task();
                if let Content::Page(page) = &mut self.content
                    && let Some(script) = page.script.as_ref()
                {
                    let mut ctx = script.borrow_mut();
                    if woke || ctx.next_wakeup().is_some_and(|t| t <= now) {
                        ctx.run_pending(now);
                    }
                    // (After the timers of the frame it was seen in.)
                    if ctx.has_sights() {
                        ctx.deliver_sights();
                    }
                }
            }
            "gc" => self.scheduled_collection(now),
            "smil" => self.smil_step(),
            "raf" => {
                if self.state().is_some() {
                    self.drag_repeat(now);
                    self.new_task();
                    self.animation_frame(now);
                    self.reconcile_focus_events();
                    self.declarative_refresh(now);
                }
            }
            "render" => {
                if !self.frame_held() {
                    self.render(false);
                }
                self.wake_lazy_images();
                self.review_pictures(now);
                self.watch_canvases();
            }
            _ => {
                self.autofill_script_login_check();
                self.sync_frames();
                self.place_frames();
                if let Some(state) = self.state() {
                    state.borrow_mut().follow_early();
                }
                self.maybe_finish_load();
                self.report_guard();
                if self.place.inspected() {
                    self.inspect_step();
                }
                if !self.for_tools.is_empty() {
                    self.tell_tools();
                }
                self.cookie_windows_step(now);
                self.a11y_step(now);
                self.local_due = self.frames_due();
            }
        }
    }

    fn scheduled_collection(&mut self, now: Instant) {
        if self.gc_at.is_none()
            && let Content::Page(page) = &self.content
            && let Some(script) = &page.script
            && script.borrow().collection_due().is_some_and(|at| at <= now)
        {
            self.gc_at = Some(now);
        }
        if self.gc_at.is_none()
            && self.gc_look.is_none_or(|at| at <= now)
            && let Content::Page(page) = &self.content
            && let Some(script) = &page.script
        {
            self.gc_look = Some(now + GC_LOOK_INTERVAL);
            if script.borrow().heap_grew() {
                self.gc_at = Some(now);
            }
        }
        // A collection (hundreds of ms on app-sized heaps) never runs
        // while the user is moving, scrolling or typing.
        if let (Some(at), Some(input)) = (self.gc_at, self.last_input)
            && at <= now
            && now < input + GC_INPUT_QUIET
        {
            self.gc_at = Some(input + GC_INPUT_QUIET);
        }
        if self.gc_at.is_some_and(|t| t <= now) && self.host.arriving() {
            self.gc_at = Some(now + GC_INPUT_QUIET);
        }
        if self.gc_at.is_some_and(|t| t <= now) {
            self.gc_at = None;
            if let Content::Page(page) = &mut self.content
                && let Some(script) = page.script.as_ref()
            {
                let start = Instant::now();
                script.borrow_mut().collect_garbage();
                self.gc_cost = start.elapsed();
            }
        }
    }

    /// Tell script which WebGL canvases the user can see: loops that draw
    /// the others are slowed down.
    fn watch_canvases(&mut self) {
        let Content::Page(page) = &self.content else {
            return;
        };
        let Some(script) = &page.script else { return };
        if !script.borrow().paces_canvases() {
            self.canvases_seen = None;
            return;
        }
        let mut st = page.state.borrow_mut();
        let now = (
            self.last_frame,
            self.scroll,
            self.visible,
            st.canvases.len(),
        );
        let changed = self.canvases_seen.replace(now) != Some(now);
        let views = if changed && self.visible {
            let view = Rect::new(
                self.scroll.x,
                self.scroll.y,
                self.viewport.width,
                self.viewport.height,
            );
            st.canvas_views(view)
        } else {
            Vec::new()
        };
        drop(st);
        script.borrow_mut().canvas_views(self.visible, &views);
    }

    /// Script runs next: animations it asks about move on to now.
    pub(crate) fn new_task(&self) {
        if let Some(state) = self.state() {
            state.borrow_mut().motion_plan.new_task();
        }
    }

    /// A due declarative refresh navigates, replacing the session-history
    /// entry (the shell answers with `Navigate`; the new document cancels
    /// any further refresh of this one).
    fn declarative_refresh(&mut self, now: Instant) {
        let Some(state) = self.state() else { return };
        let Some(url) = state.borrow_mut().due_refresh(now) else {
            return;
        };
        let initiator = state.borrow().client().initiator;
        self.emit(EngineEvent::OpenUrl {
            url,
            disposition: Disposition::CurrentTabReplace,
            post: None,
            initiator,
        });
    }

    /// Whether an inserted script can run: a module has what it imports, one
    /// that keeps the order does not pass such a module.
    fn module_ready(&mut self, script: &crate::state::ReadyScript) -> bool {
        let Some(state) = self.state() else {
            return true;
        };
        let passes = {
            let st = state.borrow();
            let in_order = |n| {
                st.doc.script_in_order(n) && !st.doc.element(n).is_some_and(|e| e.has_attr("async"))
            };
            in_order(script.node) && st.waiting_modules.iter().any(|w| in_order(w.node))
        };
        if passes {
            return false;
        }
        script.kind != crate::scripts::ScriptKind::Module
            || self
                .with_script(|ctx| ctx.module_ready(&script.source, &script.url, Some(script.node)))
                .unwrap_or(true)
    }

    /// Run queued tasks: inserted scripts and `load`/`error` events.
    pub fn run_tasks(&mut self) {
        let started = Instant::now();
        if let Some(state) = self.state() {
            // What waited for the parser goes first now.
            let mut st = state.borrow_mut();
            for task in std::mem::take(&mut st.unreached_tasks).into_iter().rev() {
                st.tasks.push_front(task);
            }
            let waiting = std::mem::take(&mut st.waiting_modules);
            drop(st);
            for script in waiting {
                let ready = self.module_ready(&script);
                let st = &mut *state.borrow_mut();
                match ready {
                    true => st.tasks.push_back(Task::Script(script)),
                    false => st.waiting_modules.push(script),
                }
            }
        }
        for _ in 0..TASKS_PER_TURN {
            // The rest next turn, after input and a rendering update.
            if started.elapsed() >= TASK_BUDGET || self.yields(started) {
                return;
            }
            let Some(state) = self.state() else { return };
            let task = state.borrow_mut().tasks.pop_front();
            if let Some(Task::Event(EventTarget::Node(node), _) | Task::MediaInserted(node)) = task
                && self.unreached(node)
            {
                state.borrow_mut().unreached_tasks.extend(task);
                continue;
            }
            match task {
                None => return,
                Some(Task::Event(target, event)) => {
                    self.dispatch(target, event);
                }
                Some(Task::Script(script)) if !self.module_ready(&script) => {
                    state.borrow_mut().waiting_modules.push(script);
                }
                Some(Task::Script(script)) => {
                    let node = Some(script.node);
                    let base = state.borrow().doc.base_url();
                    if script.kind == crate::scripts::ScriptKind::ImportMap {
                        let found =
                            self.with_script(|ctx| ctx.import_map_integrity(&script.source, &base));
                        let map = &mut state.borrow_mut().module_integrity;
                        for (url, integrity) in found.unwrap_or_default() {
                            map.entry(url).or_insert(integrity);
                        }
                    }
                    let fetched = self.with_script(|ctx| {
                        if script.muted {
                            ctx.mute_script(&script.url);
                        }
                        crate::scripts::run_script(
                            ctx,
                            script.kind,
                            &script.source,
                            &script.url,
                            node,
                            &base,
                        )
                    });
                    let fetched = fetched.unwrap_or(true);
                    if script.external || !fetched {
                        self.dispatch(
                            EventTarget::Node(script.node),
                            DomEvent::simple(if fetched { "load" } else { "error" }, false, false),
                        );
                    }
                }
                Some(Task::HashChange(urls)) => {
                    state.borrow_mut().hash_change = Some(*urls);
                    self.dispatch(
                        EventTarget::Window,
                        DomEvent::simple("hashchange", false, false),
                    );
                    state.borrow_mut().hash_change = None;
                }
                Some(Task::JavascriptUrl { url, activation }) => {
                    if activation {
                        self.with_activation(|engine| engine.run_own_script_url(&url));
                    } else {
                        self.run_own_script_url(&url);
                    }
                }
                Some(Task::FontsChanged) => {
                    // (A page without scripts gets no context for it.)
                    if self.script_rc().is_some() {
                        self.with_script(|ctx| ctx.fonts_changed());
                    }
                }
                Some(Task::MediaInserted(node)) => {
                    self.with_script(|ctx| ctx.media_inserted(node));
                }
                Some(Task::Print) => self.print(None),
            }
        }
    }

    /// Coalesced `scroll` events (document and elements),
    /// `scrollend` and `requestAnimationFrame` callbacks, at most every 16 ms
    /// and only while visible.
    fn animation_frame(&mut self, now: Instant) {
        if !self.renders()
            || self.render_blocked()
            || self.last_raf.is_some_and(|t| now < t + FRAME_INTERVAL)
        {
            return;
        }
        let (state, script) = match &self.content {
            Content::Page(page) => (page.state.clone(), page.script.clone()),
            Content::Blank | Content::Crashed(_) => return,
        };
        let paused = std::mem::take(&mut state.borrow_mut().user_scrolled);
        for n in paused {
            self.snap_later(Some(n));
        }
        self.snap_step(now);
        let wants = script
            .as_ref()
            .is_some_and(|c| c.borrow().wants_animation_frame());
        let (pending, ended) = {
            let mut st = state.borrow_mut();
            (
                std::mem::take(&mut st.scroll_events),
                std::mem::take(&mut st.scroll_ended),
            )
        };
        let autoscroll = self.selection_autoscroll_wanted();
        let uncovered = self.hover_is_old(&state.borrow());
        if !wants
            && !self.scroll_pending
            && !uncovered
            && pending.is_empty()
            && ended.is_empty()
            && autoscroll.is_none()
            && state.borrow().snap_events.is_empty()
        {
            return;
        }
        self.last_raf = Some(now);
        if let Some(dy) = autoscroll {
            self.selection_autoscroll(dy);
        }
        // Content moved under a still pointer: hover follows (boundary
        // events, no `mousemove`), as Chrome's fake mouse move does.
        if self.scroll_pending || uncovered || !pending.is_empty() {
            self.hover_again();
        }
        let root = state.borrow().doc.document_element();
        for node in pending
            .iter()
            .copied()
            .chain(root.filter(|_| self.scroll_pending))
        {
            state.borrow_mut().note_snap(node, false);
        }
        self.snap_news(true);
        for node in ended.iter().filter(|n| !pending.contains(n)) {
            state.borrow_mut().note_snap(*node, true);
        }
        self.snap_news(false);
        // `scrollend` follows the last frame an element scrolled in.
        for node in ended.iter().filter(|n| !pending.contains(n)) {
            self.dispatch(
                EventTarget::Node(*node),
                DomEvent::simple("scrollend", false, false),
            );
        }
        if std::mem::take(&mut self.scroll_pending) {
            self.dispatch(
                EventTarget::Node(NodeId::ROOT),
                DomEvent::simple("scroll", true, false),
            );
        }
        if !pending.is_empty() {
            for node in pending.iter().copied() {
                if state.borrow().doc.is_connected(node) {
                    self.dispatch(
                        EventTarget::Node(node),
                        DomEvent::simple("scroll", false, false),
                    );
                }
            }
            // Elements that scrolled this frame owe `scrollend` next frame;
            // handlers that scrolled again keep their event queued.
            let mut st = state.borrow_mut();
            st.scroll_ended = pending
                .iter()
                .copied()
                .filter(|&n| st.doc.is_connected(n))
                .collect();
        }
        if wants {
            let timestamp = now.duration_since(self.time_origin).as_secs_f64() * 1000.0;
            self.framed = true;
            if let Some(script) = script {
                script.borrow_mut().run_animation_frame(timestamp);
            }
        }
    }

    /// Fire the snap events due: all, or those of a change to come only.
    fn snap_news(&mut self, changing: bool) {
        let Some(state) = self.state() else { return };
        let due: Vec<crate::snap::SnapNews> = {
            let mut st = state.borrow_mut();
            let all = std::mem::take(&mut st.snap_events);
            let (now, later) = all.into_iter().partition(|n| n.changing || !changing);
            st.snap_events = later;
            now
        };
        for news in due {
            let (target, bubbles) = {
                let st = state.borrow();
                if !st.doc.is_connected(news.scroller) {
                    continue;
                }
                let root = st.doc.document_element() == Some(news.scroller);
                (if root { NodeId::ROOT } else { news.scroller }, root)
            };
            let kind = if news.changing {
                "scrollsnapchanging"
            } else {
                "scrollsnapchange"
            };
            self.dispatch(
                EventTarget::Node(target),
                DomEvent {
                    detail: lumen_common::script::EventDetail::Snap {
                        block: news.to.0,
                        inline: news.to.1,
                    },
                    ..DomEvent::simple(kind, bubbles, false)
                },
            );
        }
    }

    /// The rendering update: apply DOM changes and media to styles (and their
    /// side effects), then — when visible and something changed — lay out
    /// and emit one frame. Unless `force`d, frames are at least 16 ms apart
    /// (the loop comes back at the deadline). Hidden tabs only restyle;
    /// layout waits until shown or queried.
    pub fn render(&mut self, force: bool) {
        // A viewport change while the previous frame is younger than the
        // frame interval waits for the deadline (the queued sizes were
        // coalesced): restyling for every intermediate size of a drag would
        // starve the loop for frames nobody sees.
        if !force
            && self.visible
            && self.frame_dirty
            && self
                .last_frame
                .is_some_and(|t| t.elapsed() < FRAME_INTERVAL)
        {
            return;
        }
        if !force && self.in_view.throttled && self.painted {
            // Out of view it is not laid out, but is told that it is.
            if self.visible
                && self
                    .observers_due(false)
                    .is_some_and(|t| t <= Instant::now())
            {
                self.watch_out_of_view();
            }
            return;
        }
        let state = match &self.content {
            Content::Blank => return,
            Content::Crashed(message) => {
                if (self.visible || self.glancing) && self.frame_dirty {
                    let list =
                        docs::crash_list(self.services.text.as_ref(), self.viewport, message);
                    self.send_frame(list, self.viewport);
                }
                return;
            }
            Content::Page(page) => page.state.clone(),
        };
        let mut laps = Laps::of("frame");
        {
            let media = self.media();
            let mut st = state.borrow_mut();
            st.set_media(media);
            st.update_style();
        }
        Laps::lap(&mut laps, "style");
        if self.visible && !self.revealed {
            self.reveal();
        }
        // Pattern constraints need the script context (created if a control has one).
        if self.refresh_patterns() {
            state.borrow_mut().update_style();
        }
        state.borrow_mut().motion_waits = false;
        // (What ran before there is a script waits for it.)
        if let Content::Page(page) = &self.content
            && let Some(script) = &page.script
        {
            let events = std::mem::take(&mut state.borrow_mut().motion);
            if !events.is_empty() {
                script.borrow_mut().motion(&events);
            }
        }
        self.focus_fixup();
        let mut st = state.borrow_mut();
        st.sync_text_input();
        if !self.visible && !self.glancing {
            return;
        }
        st.plan_motion();
        st.paint_dirty |= st.unseen_until.is_some_and(|t| t <= Instant::now());
        let paints = self.frame_dirty || st.needs_update();
        drop(st);
        let observes = self.visible
            && self
                .observers_due(paints)
                .is_some_and(|t| t <= Instant::now())
            && (self.framed
                || self
                    .observed_at
                    .is_none_or(|t| t.elapsed() >= FRAME_INTERVAL)
                    && self
                        .script_rc()
                        .is_none_or(|s| !s.borrow().wants_animation_frame()));
        let mut st = state.borrow_mut();
        if !paints && !observes {
            return;
        }
        // (Animation frame callbacks are part of the frame they ran for.)
        if !force
            && !self.framed
            && self
                .last_frame
                .is_some_and(|t| t.elapsed() < FRAME_INTERVAL)
        {
            return;
        }
        if st.transition.as_ref().is_some_and(|t| !t.is_active()) {
            return;
        }
        st.flush_layout();
        st.snap_after_layout();
        if !st.scroll_boxes.is_empty() && st.update_scroll_boxes() {
            st.update_style();
            st.flush_layout();
        }
        if st.update_scroll_states() {
            st.update_style();
            st.flush_layout();
        }
        if st.update_timelines() {
            st.flush_layout();
        }
        if self.visible {
            drop(st);
            if self
                .observers_due(true)
                .is_some_and(|t| t <= Instant::now())
            {
                self.run_observers();
            }
            st = state.borrow_mut();
            if !(self.frame_dirty || st.needs_update()) {
                return;
            }
        }
        if st.canvases_behind {
            // (The layout may have brought one into view.)
            st.sync_canvases(false);
        }
        st.plan_motion();
        Laps::lap(&mut laps, "layout");
        let key = (st.layout_epoch, st.highlight_epoch);
        // (Custom highlights also change with the styles alone.)
        if st.highlights_key != Some(key) || !st.custom_highlights.is_empty() {
            let spans = st.highlight_spans();
            if st.layout.highlights != spans {
                st.rebuild_list();
                st.layout.highlights = spans;
            }
            st.highlights_key = Some(key);
        }
        st.layout.css_images = Arc::clone(&st.css_images);
        st.layout.transparent_canvas = self.frame_parent.is_some();
        // (The PDF viewer has a dark theme and shows paper.)
        st.layout.dark = st.pdf.is_none() && self.dark(&st.doc.url);
        st.refresh_cues();
        if st.transition.is_some() {
            if st.paint_dirty || self.frame_dirty {
                st.refresh_transition();
            }
            st.rebuild_list();
        }
        let shown = st.transition_list();
        let counted = lumen_common::tally::start();
        // The PDF viewer's lists have its highlights added, those of a drag
        // its picture: built afresh.
        let overlay = self.has_overlay();
        let plain = st.pdf.is_none() && self.pointer.drag_image.is_none() && !overlay;
        let roots = st.patch_roots.replace(Vec::new()).filter(|_| plain);
        let repainted = std::mem::take(&mut st.repainted);
        Laps::lap(&mut laps, "before painting");
        let patched = match shown {
            Some(list) => Some(list),
            None => self.patched_list(&st.layout, &st.geometry, roots, &repainted),
        };
        let reused = patched.is_some();
        let mut list = match patched {
            Some(list) => list,
            // Room for the previous list's items plus a little growth, so
            // small updates (typing) never regrow the list while the shell
            // still holds the previous frame's.
            None => match self.last_list_len {
                0 => self.services.display.build(&st.layout),
                n => self
                    .services
                    .display
                    .build_with_capacity(&st.layout, n + n / 64 + 8),
            },
        };
        lumen_common::tally::add(counted, 1, || format!("display list (patched: {reused})"));
        if let Some(pdf) = st.pdf.as_deref() {
            pdf.paint_over(&mut list, st.doc.focused());
        }
        self.paint_drag_image(&mut list);
        if overlay {
            self.paint_overlay(&mut st, &mut list);
        }
        // (A glance is no paint: nobody sees the tab.)
        let first_paint = !self.painted && self.visible;
        let first_contentful = !self.painted_contentful && self.visible && has_paint_content(&list);
        if first_paint || first_contentful {
            self.painted = true;
            self.painted_contentful |= first_contentful;
            if let Content::Page(page) = &self.content
                && let Some(script) = &page.script
            {
                script
                    .borrow_mut()
                    .paint_timing(first_paint, first_contentful);
            }
        }
        Laps::lap(&mut laps, "list");
        self.last_list_len = list.items.len();
        let size = st.layout.document_size;
        st.paint_dirty = false;
        st.unseen_until = None;
        let (scroll, viewport) = (self.scroll, self.viewport);
        let vitals = {
            let st = &mut *st;
            st.vitals
                .frame(&st.doc, &st.layout, st.layout_epoch, scroll, viewport)
        };
        drop(st);
        self.send_frame(list, size);
        if let Content::Page(page) = &self.content
            && let Some(script) = &page.script
        {
            let mut script = script.borrow_mut();
            script.frame_sent();
            if !vitals.is_empty() {
                script.vitals(vitals);
            }
        }
        Laps::lap(&mut laps, "vitals and sending");
        // The caret follows the frame that shows the new text.
        state.borrow_mut().sync_text_input();
        // Geometry changed: resize/intersection observers re-check.
        if state.borrow().layout_ran && state.borrow().doc.has_marquee() {
            self.ensure_context();
        }
        if std::mem::take(&mut state.borrow_mut().layout_ran)
            && let Content::Page(page) = &self.content
            && let Some(script) = &page.script
        {
            script.borrow_mut().layout_changed();
        }
    }

    /// The previous list brought up to date by `DisplayListBuilder::patch`
    /// when only incremental relayouts (`roots`) and in-place style changes
    /// (`repainted`) happened since it was built; `None` = build afresh.
    fn patched_list(
        &self,
        tree: &LayoutTree,
        geometry: &GeometryTables,
        roots: Option<Vec<NodeId>>,
        repainted: &[Repaint],
    ) -> Option<DisplayList> {
        let roots = roots?;
        if self.frame_dirty || (roots.is_empty() && repainted.is_empty()) {
            let frame = self.frame_dirty;
            lumen_common::tally::add(lumen_common::tally::start(), 1, || {
                format!("new list (frame: {frame})")
            });
            return None;
        }
        let previous = self.last_list.as_ref()?;
        self.services
            .display
            .patch(tree, geometry, previous, &roots, repainted)
    }

    fn send_frame(&mut self, list: DisplayList, document_size: Size) {
        self.generation += 1;
        self.frame_dirty = false;
        self.last_frame = Some(Instant::now());
        self.last_doc_size = document_size;
        let display_list = Arc::new(list);
        self.last_list = Some(Arc::clone(&display_list));
        let frame = Frame {
            display_list,
            document_size,
            generation: self.generation,
        };
        self.emit(EngineEvent::FrameReady(frame));
    }

    /// This engine's footprint (document, script heap, display list and
    /// child frames, recursively).
    pub(crate) fn memory_estimate(&self) -> TabMemory {
        let mut memory = match &self.content {
            Content::Page(page) => {
                let mut m = crate::memory::document_memory(&page.state.borrow());
                m.script = page
                    .script
                    .as_ref()
                    .map_or(0, |c| c.borrow().heap_bytes() as u64);
                m
            }
            Content::Blank | Content::Crashed(_) => TabMemory::default(),
        };
        memory.display = self
            .last_list
            .as_deref()
            .map_or(0, crate::memory::display_bytes);
        for slot in &self.frames {
            let child = match slot.runtime.as_ref() {
                Some(rt) => match &rt.local {
                    Some(local) => local.borrow().memory_estimate(),
                    None => slot.memory,
                },
                None => TabMemory::default(),
            };
            crate::frames::add_memory(&mut memory, &child);
        }
        memory
    }

    /// Answer `ReportMemory` with the current document's footprint.
    fn report_memory(&mut self) {
        for slot in &self.frames {
            if let Some(rt) = &slot.runtime
                && rt.local.is_none()
            {
                let _ = rt.commands.send(EngineCommand::ReportMemory);
            }
        }
        let memory = self.memory_estimate();
        self.emit(EngineEvent::Memory(memory));
    }

    /// The pipeline panicked: report it and show the crash page.
    fn crash(&mut self, message: String) {
        // Drops the script context and the document (whole JS heap).
        self.drop_frames();
        let last = self.state().map(|s| s.borrow().doc.origin());
        self.content = Content::Crashed(message.clone());
        if message == lumen_memory::MESSAGE && self.frame_parent.is_none() {
            self.emit(EngineEvent::OutOfMemory);
        }
        if let Some(origin) = last {
            self.host.left(&origin, self.place.id());
        }
        self.load = None;
        self.pointer = Pointer::default();
        self.awaiting_images = false;
        self.frames_deadline = None;
        self.scroll_pending = false;
        self.frame_dirty = true;
        if let Some(url) = self.loading.take()
            && !self.shutting_down()
        {
            self.emit(EngineEvent::LoadFailed {
                url,
                error: Error::Other(format!("This tab crashed: {message}")),
            });
        }
        let result = panic::catch_unwind(AssertUnwindSafe(|| self.render(true)));
        if result.is_err() {
            // Even the crash page could not be built (e.g. the text system
            // panics): send a frame without text.
            let mut list = DisplayList::new(self.viewport, docs::CRASH_BACKGROUND);
            docs::crash_banner(&mut list, self.viewport);
            self.send_frame(list, self.viewport);
        }
    }

    pub fn shutting_down(&self) -> bool {
        self.cmds.shutting_down()
    }
}

/// Full layout of a page.
pub(crate) fn layout_page(
    services: &EngineServices,
    doc: &Document,
    styles: &StyleMap,
    images: &ImageMap,
    css_images: &lumen_common::layout::CssImageMap,
    videos: &lumen_common::media::VideoMap,
    viewport: Size,
) -> LayoutTree {
    services.layout.layout(&LayoutInput {
        document: doc,
        styles,
        viewport,
        text: services.text.as_ref(),
        images,
        css_images: Some(css_images),
        videos,
    })
}

fn panic_message(payload: &(dyn Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".to_owned()
    }
}

/// `LUMEN_TRACE_ENGINE=1`: one stderr line per engine command or loop turn
/// that blocks the engine longer than [`SLOW_TURN`], with where the time
/// went (headless lag profiling: input waits behind these).
pub(crate) static TRACE_ENGINE: std::sync::LazyLock<bool> =
    std::sync::LazyLock::new(|| std::env::var_os("LUMEN_TRACE_ENGINE").is_some());

/// A turn this long delays input visibly (more than three frames);
/// `LUMEN_TRACE_ENGINE=<ms>` sets another threshold.
static SLOW_TURN: std::sync::LazyLock<Duration> = std::sync::LazyLock::new(|| {
    let ms = std::env::var("LUMEN_TRACE_ENGINE")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(50);
    Duration::from_millis(ms)
});

/// With [`TRACE_ENGINE`]: what the parts of a slow step took, on one line.
pub(crate) struct Laps {
    what: &'static str,
    start: Instant,
    last: Instant,
    parts: String,
}

impl Laps {
    pub(crate) fn of(what: &'static str) -> Option<Laps> {
        let now = Instant::now();
        (*TRACE_ENGINE).then(|| Laps {
            what,
            start: now,
            last: now,
            parts: String::new(),
        })
    }

    pub(crate) fn lap(laps: &mut Option<Laps>, name: &str) {
        let Some(laps) = laps else { return };
        let ms = laps.last.elapsed().as_millis();
        if ms >= 2 {
            use std::fmt::Write;
            let _ = write!(laps.parts, " {name} {ms}");
        }
        laps.last = Instant::now();
    }
}

impl Drop for Laps {
    fn drop(&mut self) {
        if self.start.elapsed() >= *SLOW_TURN {
            let ms = self.start.elapsed().as_millis();
            eprintln!("lumen-engine: {} {ms} ms:{}", self.what, self.parts);
        }
    }
}

struct TurnTrace {
    start: Option<Instant>,
    last: Instant,
    parts: Vec<(&'static str, Duration)>,
}

impl TurnTrace {
    fn start() -> TurnTrace {
        let now = Instant::now();
        TurnTrace {
            start: (*TRACE_ENGINE).then_some(now),
            last: now,
            parts: Vec::new(),
        }
    }

    fn on(&self) -> bool {
        self.start.is_some()
    }

    fn mark(&mut self, what: &'static str) {
        if self.start.is_some() {
            let now = Instant::now();
            self.parts.push((what, now - self.last));
            self.last = now;
        }
    }

    fn report(&self, kind: &str) {
        let Some(start) = self.start else { return };
        let total = self.last - start;
        if total < *SLOW_TURN {
            return;
        }
        let parts: Vec<String> = self
            .parts
            .iter()
            .filter(|(_, d)| *d >= Duration::from_millis(2))
            .map(|(w, d)| format!("{w} {:.0}", d.as_secs_f64() * 1000.0))
            .collect();
        eprintln!(
            "lumen-engine: slow {kind} {:.0} ms ({}) [{}]",
            total.as_secs_f64() * 1000.0,
            parts.join(", "),
            std::thread::current().name().unwrap_or("?")
        );
    }
}

/// A short name for an engine command (trace output).
fn command_name(cmd: &EngineCommand) -> &'static str {
    match cmd {
        EngineCommand::GiveUp => "give-up",
        EngineCommand::Ping => "ping",
        EngineCommand::Respell(_) => "respell",
        EngineCommand::Navigate { .. } => "navigate",
        EngineCommand::Input(InputEvent::MouseMove { .. }) => "mousemove",
        EngineCommand::Input(InputEvent::MouseDown { .. }) => "mousedown",
        EngineCommand::Input(InputEvent::MouseUp { .. }) => "mouseup",
        EngineCommand::Input(InputEvent::Wheel { .. }) => "wheel",
        EngineCommand::Input(InputEvent::KeyDown(_)) => "keydown",
        EngineCommand::Input(_) => "input",
        EngineCommand::Resize { .. } => "resize",
        EngineCommand::ScrollPosition(_) => "scroll",
        EngineCommand::Eval { .. } => "eval",
        EngineCommand::Wake => "wake",
        _ => "command",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commands() -> (Sender<EngineCommand>, Commands) {
        let (tx, rx) = mpsc::channel();
        (
            tx,
            Commands {
                rx,
                backlog: RefCell::new(VecDeque::new()),
                disconnected: Cell::new(false),
                line: None,
            },
        )
    }

    fn resize(w: f32, h: f32) -> EngineCommand {
        EngineCommand::Resize {
            viewport: Size::new(w, h),
            scale: 1.0,
        }
    }

    #[test]
    fn a_cancel_is_seen_behind_other_commands() {
        let (tx, cmds) = commands();
        tx.send(EngineCommand::Wake).unwrap();
        assert!(cmds.queued());
        tx.send(EngineCommand::Stop).unwrap();
        cmds.receive_all();
        assert!(cmds.cancel_pending());
        assert_eq!(cmds.pop(), Some(EngineCommand::Wake), "in order");
        assert_eq!(cmds.pop(), Some(EngineCommand::Stop));
    }

    #[test]
    fn queued_resizes_coalesce_to_the_latest_size() {
        let (tx, cmds) = commands();
        tx.send(resize(800.0, 600.0)).unwrap();
        tx.send(resize(1000.0, 700.0)).unwrap();
        let input = EngineCommand::Input(InputEvent::MouseMove {
            pos: Point::new(1.0, 2.0),
        });
        tx.send(input.clone()).unwrap();
        tx.send(resize(1200.0, 800.0)).unwrap();

        // A resize being handled absorbs the queued ones behind it but stops
        // at the first other command, which stays queued in order.
        match cmds.latest_resize(resize(700.0, 500.0)) {
            EngineCommand::Resize { viewport, .. } => {
                assert_eq!(viewport, Size::new(1000.0, 700.0));
            }
            other => panic!("expected the latest resize, got {other:?}"),
        }
        assert_eq!(cmds.pop(), Some(input));
        // The resize sent after the input stays in the channel, behind it.
        assert_eq!(cmds.pop(), None);
        assert!(matches!(
            cmds.rx.try_recv(),
            Ok(EngineCommand::Resize { .. })
        ));
    }

    #[test]
    fn other_commands_are_not_drained() {
        let (tx, cmds) = commands();
        tx.send(resize(800.0, 600.0)).unwrap();
        let input = EngineCommand::Input(InputEvent::MouseMove {
            pos: Point::new(3.0, 4.0),
        });
        let cmd = cmds.latest_resize(input.clone());
        assert_eq!(cmd, input);
        // It was not taken from the channel.
        assert_eq!(cmds.pop(), None);
        assert!(matches!(
            cmds.rx.try_recv(),
            Ok(EngineCommand::Resize { .. })
        ));
    }
}
