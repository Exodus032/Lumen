//! Frames and windows whose engines run in other processes.
//!
//! In a browser that gives every site a process of its own, the browser
//! process is between them: it passes on what one says to another, and what
//! it does not believe it drops. This process has an entry for every window
//! and frame of a group ([`crate::group`]), also for those that run elsewhere;
//! what is sent to such a one leaves as a [`Word`].

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use lumen_common::display::GapSheet;
use lumen_common::msg::{EngineCommand, EngineEvent, EventSink, FramePoint, TabId};
use lumen_common::net::Initiator;
use lumen_common::script::PortNews;
use lumen_common::security::FrameContainer;
use lumen_common::sight::FrameSight;
use lumen_common::style::ColorScheme;
use lumen_common::{EngineServices, Origin, Point, Size, Url};

use crate::engine::{Outbox, Waker, command_channel};
use crate::frames::{FrameMessage, FrameParent, InView};
use crate::group::Place;
use crate::host::HostLink;
use crate::observe::FramePlace;

/// The browser answers the request for a frame's document with this scheme if
/// the document is of a site with another process; the rest of the address is
/// a number, for [`Word::Start`]. (No server can say it.)
pub const ELSEWHERE: &str = "lumen-elsewhere";

/// A window or frame of a group, as the other processes know it.
#[derive(Clone, Debug, PartialEq)]
pub struct Window {
    pub id: u32,
    /// The number of the tab's engine in its process.
    pub tab: u64,
    pub parent: Option<u32>,
    pub opener: Option<u32>,
    pub opened: bool,
    pub closed: bool,
    pub name: String,
    /// Of the address only this much is anybody's business.
    pub origin: Origin,
    /// Its opener policy: a number of [`crate::group`]'s.
    pub policy: u8,
    /// The user did something there.
    pub used: bool,
    pub corner: Point,
    pub history: u32,
}

/// How a frame came to the document that it shows in another process.
#[derive(Clone, Debug)]
pub struct Journey {
    /// Who sent it there.
    pub initiator: Initiator,
    pub fragment: Option<String>,
    /// The place in its history that it left with an entry of its own.
    pub from: Option<Box<FramePoint>>,
}

/// What a frame's engine begins with.
#[derive(Clone, Debug)]
pub struct FrameStart {
    pub frame: u32,
    pub name: String,
    /// The tab's address.
    pub top: Url,
    pub referrer: Url,
    pub ancestors: Vec<Origin>,
    pub scripting: bool,
    pub viewport: Size,
    pub scale: f32,
    pub visible: bool,
    pub color_scheme: ColorScheme,
    pub container: FrameContainer,
    pub creator: Initiator,
    pub journey: Journey,
    /// The group it belongs to.
    pub windows: Vec<Window>,
}

/// What one process has for another. `frame` and `to` are the numbers of
/// windows and frames in the group.
#[derive(Clone, Debug)]
pub enum Word {
    /// The document [`ELSEWHERE`] shall be shown in this frame.
    Start(u64, Box<FrameStart>),
    /// To the engine of `to`.
    Command {
        to: u32,
        command: EngineCommand,
    },
    /// To the browser's window that `to` is the page of.
    Window {
        to: u32,
        event: EngineEvent,
    },
    /// To a frame, from the page around it.
    InView {
        to: u32,
        shown: bool,
        throttled: bool,
    },
    Renewed {
        to: u32,
        container: Box<FrameContainer>,
    },
    /// Where the frame is in the tab ([`crate::observe`]).
    Placed {
        to: u32,
        sight: Option<FrameSight>,
    },
    /// How much of that it wants to know.
    Wants {
        frame: u32,
        wanted: u8,
    },
    /// Of a frame, to the page around it.
    Event {
        frame: u32,
        event: EngineEvent,
    },
    Committed {
        frame: u32,
        url: Url,
        origin: Origin,
    },
    /// The frame's next document, at `url`, is one for the process around it.
    Home {
        frame: u32,
        url: Url,
        journey: Journey,
    },
    /// The window has a page in another process now.
    Away(u32),
    /// Fire `beforeunload` in the frame; the answer has the same number, and
    /// says whether a document there objects.
    Ask {
        to: u32,
        id: u64,
    },
    Answer {
        frame: u32,
        id: u64,
        objects: bool,
    },
    /// For the other end of a message port.
    Port {
        link: String,
        news: PortNews,
    },
    /// A window or frame is new or has changed.
    Put(Window),
    Gone(u32),
}

/// The way to the browser.
pub trait Abroad: Send + Sync {
    fn say(&self, word: Word);
    /// Tells whoever paints where the frames of other processes are.
    fn sheet(&self) -> Arc<GapSheet>;
}

static WAY: OnceLock<Arc<dyn Abroad>> = OnceLock::new();

/// This process serves one site. `first`: where its numbers of windows and
/// frames begin; no other process has these.
pub fn install(way: Arc<dyn Abroad>, first: u32) {
    crate::group::number_from(first);
    let _ = WAY.set(way);
}

/// Other processes may have windows and frames of the groups here.
pub(crate) fn installed() -> bool {
    WAY.get().is_some()
}

pub(crate) fn say(word: Word) {
    if let Some(way) = WAY.get() {
        way.say(word);
    }
}

/// The parent's end of a frame that runs elsewhere.
struct Parent {
    events: Sender<EngineEvent>,
    up: Sender<FrameMessage>,
    wake: Waker,
    place: Arc<FramePlace>,
    /// Who waits for a [`Word::Answer`] (nobody does once this is gone).
    asked: Vec<(u64, Sender<bool>)>,
}

#[derive(Default)]
struct Frames {
    /// Frames of documents here that run elsewhere.
    out: HashMap<u32, Parent>,
    /// Frames that run here of documents elsewhere.
    here: HashMap<u32, (Sender<FrameMessage>, Arc<FramePlace>)>,
}

fn frames() -> MutexGuard<'static, Frames> {
    static FRAMES: OnceLock<Mutex<Frames>> = OnceLock::new();
    FRAMES
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// What a word from the browser says happens.
pub fn hear(word: Word) {
    match word {
        Word::Command { to, command } => crate::group::deliver(to, command),
        Word::InView {
            to,
            shown,
            throttled,
        } => tell_frame(to, FrameMessage::InView(InView { shown, throttled })),
        Word::Renewed { to, container } => tell_frame(
            to,
            FrameMessage::Renewed {
                srcdoc: None,
                container,
            },
        ),
        Word::Event { frame, event } => {
            if let Some(parent) = frames().out.get(&frame) {
                let _ = parent.events.send(event);
                parent.wake.wake();
            }
        }
        Word::Placed { to, sight } => {
            if let Some((_, place)) = frames().here.get(&to) {
                place.is_told(sight);
            }
            crate::group::deliver(to, EngineCommand::Wake);
        }
        Word::Wants { frame, wanted } => {
            if let Some(parent) = frames().out.get(&frame) {
                parent.place.is_asked(wanted);
                parent.wake.wake();
            }
        }
        Word::Committed { frame, url, origin } => {
            tell_parent(frame, FrameMessage::Committed { url, origin });
        }
        Word::Home {
            frame,
            url,
            journey,
        } => tell_parent(frame, FrameMessage::Home(url, Box::new(journey))),
        Word::Put(window) => crate::group::put(window),
        Word::Gone(id) => crate::group::gone(id),
        Word::Away(id) => crate::group::away(id),
        Word::Ask { to, id } => {
            let (answer, objects) = channel();
            let askers = Vec::new();
            tell_frame(to, FrameMessage::Ask { answer, askers });
            let _ = std::thread::Builder::new()
                .stack_size(64 << 10)
                .spawn(move || {
                    let objects = objects.recv().unwrap_or(false);
                    let frame = to;
                    say(Word::Answer { frame, id, objects });
                });
        }
        Word::Answer { frame, id, objects } => {
            if let Some(parent) = frames().out.get_mut(&frame)
                && let Some(at) = parent.asked.iter().position(|(i, _)| *i == id)
            {
                let _ = parent.asked.swap_remove(at).1.send(objects);
            }
        }
        // Only ever said to the browser, or for the script engine.
        Word::Start(..) | Word::Window { .. } | Word::Port { .. } => {}
    }
}

fn tell_frame(to: u32, message: FrameMessage) {
    if let Some((inbox, _)) = frames().here.get(&to) {
        let _ = inbox.send(message);
    }
    crate::group::deliver(to, EngineCommand::Wake);
}

fn tell_parent(frame: u32, message: FrameMessage) {
    if let Some(parent) = frames().out.get(&frame) {
        let _ = parent.up.send(message);
        parent.wake.wake();
    }
}

/// The ends of a frame that goes elsewhere, for its parent.
pub(crate) struct Relay {
    pub commands: Sender<EngineCommand>,
    pub messages: Sender<FrameMessage>,
    pub events: Receiver<EngineEvent>,
    pub from_child: Receiver<FrameMessage>,
    pub sheet: Arc<GapSheet>,
    pub place: Arc<FramePlace>,
}

/// The frame `start` goes to the process that has its document `ticket`;
/// `wake`: the parent's.
pub(crate) fn send_away(ticket: u64, start: FrameStart, wake: Waker) -> Option<Relay> {
    let sheet = WAY.get()?.sheet();
    let frame = start.frame;
    let (events, event_rx) = channel();
    let (up, from_child) = channel();
    let (commands, to_go) = channel::<EngineCommand>();
    let (messages, inbox) = channel::<FrameMessage>();
    let place = Arc::new(FramePlace::abroad(frame));
    let parent = Parent {
        events,
        up,
        wake,
        place: Arc::clone(&place),
        asked: Vec::new(),
    };
    let gone = Arc::clone(&place);
    frames().out.insert(frame, parent);
    say(Word::Start(ticket, Box::new(start)));
    let relay = |run: Box<dyn FnOnce() + Send>| {
        std::thread::Builder::new()
            .name("lumen-abroad".to_owned())
            .stack_size(128 << 10)
            .spawn(run)
    };
    let sent = relay(Box::new(move || {
        for command in to_go {
            say(Word::Command { to: frame, command });
        }
        // (The parent has let go of it; it may have come back and left again.)
        let mut all = frames();
        if (all.out.get(&frame)).is_some_and(|p| Arc::ptr_eq(&p.place, &gone)) {
            all.out.remove(&frame);
        }
        drop(all);
        say(Word::Command {
            to: frame,
            command: EngineCommand::Shutdown,
        });
    }));
    let told = relay(Box::new(move || {
        for message in inbox {
            match message {
                FrameMessage::InView(InView { shown, throttled }) => say(Word::InView {
                    to: frame,
                    shown,
                    throttled,
                }),
                FrameMessage::Renewed { container, .. } => say(Word::Renewed {
                    to: frame,
                    container,
                }),
                FrameMessage::Ask { answer, .. } => {
                    static NEXT: AtomicU64 = AtomicU64::new(1);
                    let id = NEXT.fetch_add(1, Ordering::Relaxed);
                    if let Some(parent) = frames().out.get_mut(&frame) {
                        parent.asked.push((id, answer));
                        say(Word::Ask { to: frame, id });
                    }
                }
                _ => {}
            }
        }
    }));
    sent.and(told).ok()?;
    Some(Relay {
        commands,
        messages,
        events: event_rx,
        from_child,
        sheet,
        place,
    })
}

/// Reaches the window of a tab whose page runs elsewhere.
pub(crate) struct Far(pub u32);

impl EventSink for Far {
    fn send(&self, _: TabId, event: EngineEvent) {
        say(Word::Window { to: self.0, event });
    }
}

pub(crate) fn far(id: u32) -> Outbox {
    Outbox::to(Arc::new(Far(id)), TabId(0))
}

/// Start an engine for a frame of a document elsewhere. Its events go to
/// `sink` as those of `tab`.
pub fn open(
    services: EngineServices,
    start: FrameStart,
    tab: TabId,
    sink: Arc<dyn EventSink>,
) -> Sender<EngineCommand> {
    let frame = start.frame;
    let thread = HostLink::fresh();
    let link = thread.link().clone();
    let (commands, port) = command_channel("lumen-frame", link.clone());
    let place = Place::from_abroad(&start.windows, frame, port.wake.clone(), link);
    let (messages, inbox) = channel();
    let (parent, up) = channel::<FrameMessage>();
    let placed = Arc::new(FramePlace::abroad(frame));
    let gone = Arc::clone(&placed);
    frames().here.insert(frame, (messages, Arc::clone(&placed)));
    let told = std::thread::Builder::new()
        .name("lumen-abroad".to_owned())
        .stack_size(128 << 10)
        .spawn(move || {
            for message in up {
                if let FrameMessage::Committed { url, origin } = message {
                    say(Word::Committed { frame, url, origin });
                }
            }
            // (A later engine for the frame has an entry of its own.)
            let mut all = frames();
            if (all.here.get(&frame)).is_some_and(|(_, place)| Arc::ptr_eq(place, &gone)) {
                all.here.remove(&frame);
            }
        });
    if let Err(e) = told {
        eprintln!("lumen: no thread for a frame: {e}");
    }
    let hold = lumen_common::farewell::Hold::new();
    thread.take("lumen-frame", move |host| {
        let own = std::rc::Rc::clone(host);
        let mut engine =
            crate::engine::Engine::new(services, tab, sink, port, own, |_, _, _| place);
        engine.frame_top = Some(start.top);
        engine.frame_referrer = Some(start.referrer);
        engine.frame_ancestors = start.ancestors;
        engine.frame_scripting = Some(start.scripting);
        engine.frame_parent = Some(FrameParent {
            tx: parent,
            wake: Waker::new(channel().0, None),
            container: start.container,
            creator: start.creator,
            scripted: false,
            place: placed,
        });
        engine.frame_inbox = Some(inbox);
        engine.from_abroad = true;
        engine.from_elsewhere = start.journey.from.map(|from| *from);
        engine.viewport = start.viewport;
        engine.scale = start.scale;
        engine.visible = start.visible;
        engine.color_scheme = start.color_scheme;
        engine.focused = false;
        (engine, hold)
    });
    commands
}

/// Start an engine for a window that had a page of another process: the
/// window `id` of the group `windows`. `initial`: it shows the empty document
/// it opened with.
pub fn open_window(
    services: EngineServices,
    (id, windows, initial): (u32, Vec<Window>, bool),
    tab: TabId,
    sink: Arc<dyn EventSink>,
) -> Sender<EngineCommand> {
    let name = format!("tab-{}", tab.0);
    let thread = HostLink::fresh();
    let (commands, port) = command_channel(&name, thread.link().clone());
    let hold = lumen_common::farewell::Hold::new();
    thread.take(&name, move |host| {
        let own = std::rc::Rc::clone(host);
        let place = |out: &Outbox, wake: &Waker, host: &crate::host::Host| {
            Place::window_from_abroad(&windows, id, out.clone(), wake.clone(), host.link().clone())
        };
        let mut engine = crate::engine::Engine::new(services, tab, sink, port, own, place);
        engine.initial_abroad = initial;
        (engine, hold)
    });
    commands
}
