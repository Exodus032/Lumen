//! Frames whose site has a process of its own, and the windows of all
//! processes that can reach each other.
//!
//! Between two processes stands the browser: it knows which one runs which
//! window or frame, writes the sender's origin on every message itself, and
//! passes on only what whoever sends it may do to the other. What the user
//! types into such a frame goes to its process directly, and what the frame
//! wants of the window (a menu, a dialog, saved passwords) comes from there
//! directly: the page around it sees neither.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use lumen_common::autofill::AutofillEvent;
use lumen_common::display::{FrameBufferMut, RasterParams};
use lumen_common::geom::{Point, Rect};
use lumen_common::msg::*;
use lumen_common::net::{Destination, Fetcher, Initiator, Request};
use lumen_common::permissions::PermissionName;
use lumen_common::script::{PortNews, PostedMessage};
use lumen_common::security::Sandbox;
use lumen_common::style::Color;
use lumen_common::{Error, Origin, Url};
use lumen_page::abroad::{FrameStart, Journey, Window, Word};

use crate::guard::{self, Site};
use crate::message::Opened;
use crate::paint::{Inlay, InlayParams, Look, View};
use crate::process::{Loss, Process, Tenant};
use crate::sites::{Document, Route, Sites, stands, without_fragment};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Windows of one process are numbered from `n << NUMBERS` on.
pub const NUMBERS: u32 = 20;

/// The scheme of [`Windows::veiled`].
const POINT: &str = "lumen-point";

/// So many documents wait for a process at most, and so many windows and
/// frames can be connected.
const MOST: usize = 4096;

struct Held {
    window: Window,
    host: Weak<Process>,
    /// Those connected have the same number.
    family: u64,
}

impl Held {
    fn is_of(&self, process: &Arc<Process>) -> bool {
        std::ptr::eq(self.host.as_ptr(), Arc::as_ptr(process))
    }
}

/// The document of a frame, for the process it goes to.
struct Waiting {
    from: Weak<Process>,
    url: Url,
    document: Document,
}

/// What the browser knows of all windows and frames that more than one
/// process has to do with.
#[derive(Default)]
pub struct Windows {
    held: HashMap<u32, Held>,
    families: u64,
    nests: HashMap<u32, Arc<Nest>>,
    waiting: HashMap<u64, Waiting>,
    documents: u64,
    /// Documents that go back to the process around the frame.
    home: Vec<Waiting>,
    /// Places in the history of frames, which the pages around them know by
    /// number only, and which frame each is of.
    points: Vec<(u32, FramePoint)>,
    /// Message ports whose ends are in two processes.
    links: HashMap<String, [Weak<Process>; 2]>,
}

impl Windows {
    /// `message` goes from one process to another: so do the ports it brings.
    fn link(&mut self, from: &Arc<Process>, to: &Arc<Process>, message: &mut PostedMessage) {
        message.links.retain(|link| {
            let new =
                link.len() <= 64 && self.links.len() < 16 * MOST && !self.links.contains_key(link);
            if new {
                let ends = [from, to].map(Arc::downgrade);
                self.links.insert(link.clone(), ends);
            }
            new
        });
    }

    /// The process at the other end of `link`, if `process` is at one.
    fn linked(&self, process: &Arc<Process>, link: &str) -> Option<Arc<Process>> {
        let ends = self.links.get(link)?;
        let own = |end: &Weak<Process>| end.as_ptr() == Arc::as_ptr(process);
        let at = ends.iter().position(own)?;
        ends[1 - at].upgrade()
    }

    /// Every process with a window of `family`, but `except`.
    fn others(&self, family: u64, except: &Arc<Process>) -> Vec<Arc<Process>> {
        let mut seen = HashSet::new();
        let hosts = self.held.values().filter(|h| h.family == family);
        let hosts = hosts.filter(|h| !h.is_of(except) && seen.insert(h.host.as_ptr()));
        hosts.filter_map(|h| h.host.upgrade()).collect()
    }

    fn everyone(&self, family: u64) -> Vec<Arc<Process>> {
        let mut seen = HashSet::new();
        let hosts = self.held.values().filter(|h| h.family == family);
        let hosts = hosts.filter(|h| seen.insert(h.host.as_ptr()));
        hosts.filter_map(|h| h.host.upgrade()).collect()
    }

    fn runs(&self, process: &Arc<Process>, id: u32) -> bool {
        self.held.get(&id).is_some_and(|h| h.is_of(process))
    }

    /// `process` runs something around `id`, or what opened it.
    fn is_above(&self, process: &Arc<Process>, id: u32) -> bool {
        let up = |id: u32| {
            let window = &self.held.get(&id)?.window;
            window.parent.or(window.opener)
        };
        let mut at = id;
        for _ in 0..64 {
            let Some(next) = up(at) else { return false };
            if self.runs(process, next) {
                return true;
            }
            at = next;
        }
        false
    }

    /// The window that `id` is in.
    fn top(&self, id: u32) -> u32 {
        let mut top = id;
        for _ in 0..64 {
            match self.held.get(&top).and_then(|h| h.window.parent) {
                Some(parent) => top = parent,
                None => break,
            }
        }
        top
    }

    /// What the page around `frame` gets to know of a place in its history.
    fn veiled(&mut self, frame: u32, point: FramePoint) -> Option<Box<FramePoint>> {
        if point.url.scheme() == POINT {
            return Some(Box::new(point));
        }
        if self.points.len() >= MOST {
            return None;
        }
        let number = self.points.len();
        self.points.push((frame, point));
        Some(Box::new(FramePoint {
            url: Url::parse(&format!("{POINT}:{number}")).ok()?,
            entry: SessionEntry::default(),
            initiator: Initiator::Origin(Origin::new_opaque().into()),
            srcdoc: None,
        }))
    }

    fn unveiled(&self, url: &Url) -> Option<&(u32, FramePoint)> {
        let number = url.as_str().strip_prefix(POINT)?.strip_prefix(':')?;
        self.points.get(number.parse::<usize>().ok()?)
    }

    fn family_of(&self, id: u32) -> Vec<Window> {
        let Some(family) = self.held.get(&id).map(|h| h.family) else {
            return Vec::new();
        };
        let all = self.held.values().filter(|h| h.family == family);
        let mut all: Vec<_> = all.map(|h| h.window.clone()).collect();
        all.sort_by_key(|w| w.id);
        all
    }

    /// `process` says that `window` is so. What the others have to know.
    fn put(&mut self, process: &Arc<Process>, mut window: Window) -> Option<Word> {
        if window.origin.is_tuple() && !process.site.has_origin(&window.origin) {
            // (Of a frame that is on its way elsewhere.)
            window.origin = Origin::new_opaque();
        }
        let id = window.id;
        if let Some(held) = self.held.get(&id) {
            if held.is_of(process) {
                window.parent = held.window.parent;
                window.opener = held.window.opener.filter(|_| window.opener.is_some());
                window.opened = held.window.opened;
            } else {
                let above = self.is_above(process, id);
                let mut known = self.held.get(&id)?.window.clone();
                if !above || (known.closed == window.closed && known.corner == window.corner) {
                    return None;
                }
                known.closed = window.closed;
                known.corner = window.corner;
                window = known;
            }
            self.held.get_mut(&id)?.window = window.clone();
            return Some(Word::Put(window));
        }
        if id >> NUMBERS != process.number || self.held.len() >= MOST {
            return None;
        }
        let around = [window.parent, window.opener].into_iter().flatten();
        let mut family = None;
        for id in around {
            let held = self.held.get(&id).filter(|h| h.is_of(process))?;
            family = Some(held.family);
        }
        let family = family.unwrap_or_else(|| {
            self.families += 1;
            self.families
        });
        let host = Arc::downgrade(process);
        let held = Held {
            window: window.clone(),
            host,
            family,
        };
        self.held.insert(id, held);
        Some(Word::Put(window))
    }
}

/// The document of a frame that `from` asked for is of another site: a number
/// for it.
pub(crate) fn keep(
    sites: &Sites,
    from: &Arc<Process>,
    url: Url,
    document: Document,
) -> Option<u64> {
    let mut windows = lock(&sites.windows);
    if windows.waiting.len() >= MOST {
        return None;
    }
    windows.documents += 1;
    let number = windows.documents;
    let from = Arc::downgrade(from);
    windows.waiting.insert(
        number,
        Waiting {
            from,
            url,
            document,
        },
    );
    Some(number)
}

/// The document at `url` that came back for a frame of `process`.
pub(crate) fn brought_home(sites: &Sites, process: &Arc<Process>, url: &Url) -> Option<Document> {
    let mut windows = lock(&sites.windows);
    let at = windows
        .home
        .iter()
        .position(|w| w.from.as_ptr() == Arc::as_ptr(process) && w.url == *url)?;
    Some(windows.home.swap_remove(at).document)
}

/// The place in history that `url` stands for, if it is of a frame `process`
/// runs.
pub(crate) fn unveiled(sites: &Sites, process: &Arc<Process>, url: &Url) -> Option<FramePoint> {
    let windows = lock(&sites.windows);
    let (frame, point) = windows.unveiled(url)?;
    windows.runs(process, *frame).then(|| point.clone())
}

/// The window `id`, or the one that is the engine of `from`, goes on in `to`.
/// Its number and its group, if others are in that.
pub(crate) fn move_window(
    sites: &Sites,
    id: Option<u32>,
    from: Option<(&Arc<Process>, u64)>,
    to: Option<&Arc<Process>>,
) -> Option<(u32, Vec<Window>)> {
    let mut windows = lock(&sites.windows);
    let id = match (id, from) {
        (Some(id), _) => id,
        (None, Some((process, engine))) => {
            let mut held = windows.held.iter();
            let own =
                |h: &Held| h.is_of(process) && h.window.tab == engine && h.window.parent.is_none();
            *held.find(|(_, h)| own(h))?.0
        }
        (None, None) => return None,
    };
    let family = windows.held.get(&id)?.family;
    let related = |other: &u32| windows.held[other].family == family && windows.top(*other) != id;
    if !windows.held.keys().any(related) {
        return None;
    }
    if let Some((process, _)) = from
        && windows.runs(process, id)
    {
        say(process, &Word::Away(id));
    }
    let held = windows.held.get_mut(&id)?;
    held.host = to.map_or_else(Weak::new, Arc::downgrade);
    held.window.origin = Origin::new_opaque();
    held.window.tab = 0;
    let word = Word::Put(held.window.clone());
    for other in windows.everyone(family) {
        say(&other, &word);
    }
    Some((id, windows.family_of(id)))
}

/// The engine of the window `id` has this number.
pub fn settle(sites: &Sites, id: u32, engine: u64) {
    if let Some(held) = lock(&sites.windows).held.get_mut(&id) {
        held.window.tab = engine;
    }
}

/// The window `id` has closed, and maybe no process had it.
pub fn window_gone(sites: &Sites, id: u32) {
    let mut windows = lock(&sites.windows);
    if let Some(held) = windows.held.get(&id)
        && held.host.upgrade().is_none()
        && let Some(held) = windows.held.remove(&id)
    {
        for other in windows.everyone(held.family) {
            say(&other, &Word::Gone(id));
        }
    }
}

fn say(process: &Arc<Process>, word: &Word) {
    process.tell(&crate::message::ToSite::Word(word.clone()));
}

/// A process says something to another. `false`: nobody in its place says it.
pub fn said(sites: &Arc<Sites>, from: &Arc<Process>, word: Word) -> bool {
    match word {
        Word::Put(window) => {
            let mut windows = lock(&sites.windows);
            let id = window.id;
            if let Some(word) = windows.put(from, window)
                && let Some(family) = windows.held.get(&id).map(|h| h.family)
            {
                for other in windows.others(family, from) {
                    say(&other, &word);
                }
            }
        }
        Word::Gone(id) => {
            let mut windows = lock(&sites.windows);
            if windows.runs(from, id)
                && let Some(family) = windows.held.remove(&id).map(|h| h.family)
            {
                for other in windows.others(family, from) {
                    say(&other, &Word::Gone(id));
                }
            }
        }
        Word::Start(number, start) => return begin(sites, from, number, *start),
        Word::Command { to, command } => {
            let links = match &command {
                EngineCommand::ContextMessage { message, .. } => message.links.clone(),
                _ => Vec::new(),
            };
            pass(sites, from, to, command);
            // (A message for nobody: nor is anybody at its ports.)
            for link in links {
                if lock(&sites.windows).linked(from, &link).is_none() {
                    let news = PortNews::Closed;
                    say(from, &Word::Port { link, news });
                }
            }
        }
        Word::Port { link, mut news } => {
            let mut windows = lock(&sites.windows);
            let Some(other) = windows.linked(from, &link) else {
                return true;
            };
            match &mut news {
                PortNews::Message(message) => windows.link(from, &other, message),
                PortNews::Closed => drop(windows.links.remove(&link)),
            }
            say(&other, &Word::Port { link, news });
        }
        Word::Window { to, event } => {
            let event_may = guard::may_say(&from.site, &event)
                && match &event {
                    EngineEvent::OpenUrl { disposition, .. } => matches!(
                        disposition,
                        Disposition::CurrentTab | Disposition::CurrentTabReplace
                    ),
                    EngineEvent::CloseWindow | EngineEvent::FocusWindow => true,
                    EngineEvent::Inspect(news) => answers_for(sites, from, news.from),
                    _ => false,
                };
            let tenant = {
                let windows = lock(&sites.windows);
                let Some(held) = windows.held.get(&to) else {
                    return true;
                };
                // (Any of them may send a tab it is in elsewhere, or knows.)
                let known = held.window.parent.is_none()
                    && (windows.held.values()).any(|h| h.family == held.family && h.is_of(from));
                let host = held.host.upgrade().filter(|_| known && event_may);
                host.map(|host| (held.window.tab, host))
            };
            if let Some((engine, host)) = tenant
                && let Some(tenant) = host.tenant(engine)
            {
                tenant.event(&host, engine, event);
            }
        }
        Word::InView { to, .. } | Word::Renewed { to, .. } => {
            let nest = lock(&sites.windows).nests.get(&to).cloned();
            if let Some(nest) = nest.filter(|n| n.is_in(from)) {
                nest.told(word);
            }
        }
        Word::Placed { to, sight } => {
            let nest = lock(&sites.windows).nests.get(&to).cloned();
            if let Some(nest) = nest.filter(|n| n.is_in(from)) {
                let sight = sight.map(|sight| lumen_common::sight::FrameSight {
                    // (The document around it is of another site.)
                    same_origin: false,
                    ..sight
                });
                nest.told(Word::Placed { to, sight });
            }
        }
        Word::Wants { frame, .. } => {
            let nest = lock(&sites.windows).nests.get(&frame).cloned();
            if let Some(nest) = nest.filter(|n| n.runs_on(from))
                && let Some(around) = nest.around.upgrade()
            {
                say(&around, &word);
            }
        }
        Word::Ask { to, .. } => {
            let nest = lock(&sites.windows).nests.get(&to).cloned();
            if let Some(nest) = nest.filter(|n| n.is_in(from)) {
                nest.say(&word);
            }
        }
        Word::Answer { frame, .. } => {
            let nest = lock(&sites.windows).nests.get(&frame).cloned();
            if let Some(nest) = nest.filter(|n| n.runs_on(from))
                && let Some(around) = nest.around.upgrade()
            {
                say(&around, &word);
            }
        }
        Word::Committed { frame, url, origin } => {
            let nest = lock(&sites.windows).nests.get(&frame).cloned();
            if let Some(nest) = nest.filter(|n| n.runs_on(from)) {
                let own = !origin.is_tuple() || from.site.has_origin(&origin);
                if own {
                    nest.committed(url, origin);
                }
            }
        }
        // Only the browser says these.
        Word::Event { .. } | Word::Home { .. } | Word::Away(_) => return false,
    }
    true
}

/// A command of one window's script, or of the page around a frame.
fn pass(sites: &Sites, from: &Arc<Process>, to: u32, command: EngineCommand) {
    let (nest, host, command) = {
        let mut windows = lock(&sites.windows);
        // (The window hears that a frame in it went on, not where.)
        let command = match command {
            EngineCommand::FramePushed {
                frame,
                from: a,
                to: b,
            } => {
                if !windows.runs(from, frame) || windows.top(frame) != to {
                    return;
                }
                let (Some(a), Some(b)) = (windows.veiled(frame, *a), windows.veiled(frame, *b))
                else {
                    return;
                };
                EngineCommand::FramePushed {
                    frame,
                    from: a,
                    to: b,
                }
            }
            command => command,
        };
        let Some(held) = windows.held.get(&to) else {
            return;
        };
        let connected = |id: u32| {
            let other = windows.held.get(&id);
            other.is_some_and(|h| h.family == held.family && h.is_of(from))
        };
        let nest = windows.nests.get(&to).cloned();
        if let Some(nest) = nest.filter(|n| n.is_in(from)) {
            (Some(nest), None, command)
        } else {
            let command = match command {
                EngineCommand::ContextMessage {
                    message,
                    from: sender,
                    target,
                    ..
                } if connected(sender) => EngineCommand::ContextMessage {
                    message,
                    // (Who it is from, the browser says.)
                    origin: windows.held[&sender].window.origin.ascii_serialization(),
                    from: sender,
                    target,
                },
                EngineCommand::WindowLeft
                | EngineCommand::Wake
                | EngineCommand::FramePushed { .. } => command,
                EngineCommand::Revisit(_) if windows.is_above(from, to) => command,
                EngineCommand::CloseWindow if windows.is_above(from, to) => command,
                EngineCommand::Navigate {
                    url,
                    post,
                    initiator,
                    ..
                } if guard::initiates(&from.site, &initiator) && windows.is_above(from, to) => {
                    EngineCommand::Navigate {
                        url,
                        kind: LoadKind::Normal,
                        post,
                        initiator,
                    }
                }
                _ => return,
            };
            // (Known here before the engine there has taken its place.)
            let engine = held.window.parent.is_none().then_some(held.window.tab);
            let host = held.host.upgrade().map(|host| (host, engine));
            (None, host, command)
        }
    };
    let far = lock(&sites.windows).nests.get(&to).cloned();
    if let (None, Some(far), EngineCommand::Navigate { .. }) = (&nest, far, &command) {
        far.ordered(from, command);
    } else if let Some(nest) = nest {
        nest.ordered(from, command);
    } else if let Some((host, engine)) = host
        && !Arc::ptr_eq(&host, from)
    {
        let mut command = command;
        if let EngineCommand::ContextMessage { message, .. } = &mut command {
            lock(&sites.windows).link(from, &host, message);
        }
        match engine {
            Some(engine) => drop(host.command(engine, command)),
            None => say(&host, &Word::Command { to, command }),
        }
    }
}

/// The frame `start` shows the document `number`, in the process of its site.
fn begin(sites: &Arc<Sites>, from: &Arc<Process>, number: u64, mut start: FrameStart) -> bool {
    let frame = start.frame;
    let (waiting, route) = {
        let mut windows = lock(&sites.windows);
        for window in std::mem::take(&mut start.windows) {
            windows.put(from, window);
        }
        let Some(waiting) = windows.waiting.remove(&number) else {
            return true;
        };
        let own = windows.runs(from, frame) && waiting.from.as_ptr() == Arc::as_ptr(from);
        let top = windows.top(frame);
        let route = (windows.held.get(&top)).and_then(|h| Some((h.host.upgrade()?, h.window.tab)));
        (own.then_some(waiting), route)
    };
    let container = &start.container.parent;
    let honest = guard::initiates(&from.site, &start.creator)
        && (!container.origin.is_tuple() || from.site.has_origin(&container.origin))
        && start.viewport.width.is_finite()
        && start.viewport.height.is_finite()
        && start.scale > 0.0;
    let (Some(waiting), Some((host, engine)), true) = (waiting, route, honest) else {
        return true;
    };
    let Some(route) = host.tenant(engine).and_then(|t| t.route()) else {
        return true;
    };
    // (No more of the tab's address than its site needs.)
    start.top = route.site_address();
    let mut waiting = waiting;
    let honest = guard::initiates(&from.site, &start.journey.initiator);
    let site = Site::of(&waiting.url);
    let (true, Some(site)) = (honest, site) else {
        return true;
    };
    if waiting.url.fragment().is_none() {
        (waiting.url).set_fragment(start.journey.fragment.as_deref());
    }
    start.journey.initiator = guard::introduced(&start.journey.initiator, &waiting.url, &site);
    start.journey.from =
        (start.journey.from.take()).and_then(|point| lock(&sites.windows).veiled(frame, *point));
    let nest = Arc::new_cyclic(|own| Nest {
        sites: Arc::downgrade(sites),
        route: Arc::downgrade(&route),
        around: Arc::downgrade(from),
        frame,
        own: Weak::clone(own),
        state: Mutex::new(State {
            start,
            seat: None,
            before: None,
            standing: Vec::new(),
            sights: Vec::new(),
            document: None,
            going: None,
            replaces: false,
            url: None,
            origin: None,
            scroll: Point::ZERO,
            view: None,
            choosers: Vec::new(),
            leaving: false,
        }),
    });
    lock(&sites.windows).nests.insert(frame, Arc::clone(&nest));
    nest.show(waiting.url, waiting.document);
    true
}

/// Where the frame has been sent.
struct Going {
    url: Url,
    initiator: Initiator,
    /// With an entry of its own in the history.
    push: bool,
}

struct State {
    start: FrameStart,
    seat: Option<(Arc<Process>, u64)>,
    /// Still seen until the next one has a picture.
    before: Option<(Arc<Process>, u64)>,
    standing: Vec<EngineCommand>,
    /// What the page around it last said of where it is and whether it is
    /// seen: for every engine it gets.
    sights: Vec<Word>,
    /// For the engine when it asks.
    document: Option<(Url, Document)>,
    going: Option<Going>,
    /// The next document takes the entry of the one there.
    replaces: bool,
    url: Option<Url>,
    /// … and origin of the document it shows.
    origin: Option<Origin>,
    scroll: Point,
    view: Option<Arc<View>>,
    /// Open file choosers of this frame.
    choosers: Vec<u64>,
    /// It asks the user whether to leave.
    leaving: bool,
}

/// A frame whose page runs in another process than the page around it.
pub struct Nest {
    sites: Weak<Sites>,
    route: Weak<Route>,
    /// Runs the document that the frame is in.
    around: Weak<Process>,
    frame: u32,
    own: Weak<Nest>,
    state: Mutex<State>,
}

impl Nest {
    fn is_in(&self, process: &Arc<Process>) -> bool {
        self.around.as_ptr() == Arc::as_ptr(process)
    }

    fn runs_on(&self, process: &Arc<Process>) -> bool {
        let state = lock(&self.state);
        (state.seat.as_ref()).is_some_and(|(p, _)| Arc::ptr_eq(p, process))
    }

    /// An engine in the process of the document's site shows it.
    fn show(&self, url: Url, document: Document) {
        let (Some(sites), Some(own)) = (self.sites.upgrade(), self.own.upgrade()) else {
            return;
        };
        let Some(site) = Site::of(&url) else { return };
        let process = match sites.process(&site) {
            Ok(process) => process,
            Err(e) => {
                eprintln!("lumen: no process for {site:?}: {e}");
                return self.to_parent(EngineEvent::LoadFinished);
            }
        };
        let windows = {
            let mut windows = lock(&sites.windows);
            if let Some(held) = windows.held.get_mut(&self.frame) {
                held.host = Arc::downgrade(&process);
                held.window.origin = Origin::new_opaque();
            }
            windows.family_of(self.frame)
        };
        let mut state = lock(&self.state);
        let start = FrameStart {
            windows,
            ..state.start.clone()
        };
        let initiator = start.journey.initiator.clone();
        let Some(engine) = process.open_frame(own, start) else {
            drop(state);
            return self.to_parent(EngineEvent::LoadFinished);
        };
        self.leave(&mut state);
        state.seat = Some((Arc::clone(&process), engine));
        state.document = Some((without_fragment(&url), document));
        state.going = None;
        state.scroll = Point::ZERO;
        for command in state.standing.clone() {
            process.command(engine, command);
        }
        for word in &state.sights {
            say(&process, word);
        }
        for command in self.route.upgrade().iter().flat_map(|r| r.looked_at()) {
            process.command(engine, command);
        }
        if let Some(storage) = self.route.upgrade().and_then(|r| r.storage()) {
            process.command(engine, EngineCommand::SetSessionStorage(storage));
        }
        process.command(
            engine,
            EngineCommand::Navigate {
                url,
                kind: LoadKind::Normal,
                post: None,
                initiator,
            },
        );
    }

    /// The engine it has goes; its picture stays for the moment.
    fn leave(&self, state: &mut State) {
        if let Some((process, engine)) = state.seat.take() {
            say(&process, &Word::Away(self.frame));
            process.command(engine, EngineCommand::Shutdown);
            if let Some(before) = state.before.replace((process, engine)) {
                forget(before);
            }
        }
    }

    /// The frame's next document came from `url`: of a site this process is
    /// not for.
    pub(crate) fn goes_on(&self, mut url: Url, document: Document) {
        let Some(sites) = self.sites.upgrade() else {
            return;
        };
        let around = self.around.upgrade();
        let home = around.filter(|p| guard::keeps_frame(&p.site, &url));
        let Some(site) = home
            .as_ref()
            .map(|p| p.site.clone())
            .or_else(|| Site::of(&url))
        else {
            return;
        };
        let (going, left) = {
            let mut state = lock(&self.state);
            let going = state.going.take();
            let left = state.url.clone().zip(state.origin.clone());
            (going, left)
        };
        let blank = || Initiator::Origin(Origin::new_opaque().into());
        let (initiator, push, fragment) = match going {
            Some(going) => {
                let fragment = going.url.fragment().map(str::to_owned);
                (going.initiator, going.push, fragment)
            }
            None => (blank(), false, None),
        };
        if url.fragment().is_none() {
            url.set_fragment(fragment.as_deref());
        }
        // (The page around the frame may go back to where it was, but does
        // not learn where that is.)
        let from = left.filter(|_| push).and_then(|(url, origin)| {
            let point = FramePoint {
                url,
                entry: SessionEntry::default(),
                initiator: Initiator::Origin(origin.into()),
                srcdoc: None,
            };
            lock(&sites.windows).veiled(self.frame, point)
        });
        let journey = Journey {
            initiator: guard::introduced(&initiator, &url, &site),
            fragment,
            from,
        };
        let Some(home) = home else {
            lock(&self.state).start.journey = journey;
            return self.show(url, document);
        };
        {
            let mut windows = lock(&sites.windows);
            windows.nests.remove(&self.frame);
            if let Some(held) = windows.held.get_mut(&self.frame) {
                held.host = Arc::downgrade(&home);
            }
            if windows.home.len() >= MOST {
                windows.home.clear();
            }
            windows.home.push(Waiting {
                from: Arc::downgrade(&home),
                url: without_fragment(&url),
                document,
            });
        }
        self.end();
        let frame = self.frame;
        let home_word = Word::Home {
            frame,
            url,
            journey,
        };
        say(&home, &home_word);
    }

    /// Who has sent it where it goes.
    pub(crate) fn sent_by(&self) -> Option<Initiator> {
        let state = lock(&self.state);
        state.going.as_ref().map(|going| going.initiator.clone())
    }

    /// It is sent to `url`.
    fn sent(&self, state: &mut State, url: &Url, initiator: &Initiator, push: bool) {
        let push = !std::mem::take(&mut state.replaces) && push;
        state.going = Some(Going {
            url: url.clone(),
            initiator: initiator.clone(),
            push,
        });
    }

    /// The address of the page it is in.
    fn top(&self) -> Url {
        lock(&self.state).start.top.clone()
    }

    /// Its document is loaded once more, in another process.
    fn again(&self) {
        let (Some(sites), Some(own)) = (self.sites.upgrade(), self.own.upgrade()) else {
            return;
        };
        let request = {
            let mut state = lock(&self.state);
            let Some(url) = state.url.clone() else { return };
            let initiator = state.start.journey.initiator.clone();
            self.sent(&mut state, &url, &initiator, false);
            Request {
                initiator,
                top_level: Some(state.start.top.clone()),
                cross_site_ancestor: true,
                ..Request::get(without_fragment(&url), Destination::Frame)
            }
        };
        let _ = std::thread::Builder::new()
            .name("lumen-document".to_owned())
            .stack_size(1 << 20)
            .spawn(move || {
                let response = sites.door().fetch(&request);
                let last = response.as_ref().map_or(&request.url, |r| &r.url).clone();
                let timing = None;
                own.goes_on(last, Document { response, timing });
            });
    }

    fn end(&self) {
        let mut state = lock(&self.state);
        self.leave(&mut state);
        if let Some(before) = state.before.take() {
            forget(before);
        }
        state.view = None;
        drop(state);
        if let Some(route) = self.route.upgrade() {
            route.unfocus(self.frame);
        }
    }

    /// The page around it has this for the frame's engine.
    fn ordered(&self, from: &Arc<Process>, command: EngineCommand) {
        let route = self.route.upgrade();
        match &command {
            EngineCommand::Shutdown => {
                if let Some(sites) = self.sites.upgrade() {
                    lock(&sites.windows).nests.remove(&self.frame);
                }
                return self.end();
            }
            EngineCommand::Navigate { initiator, .. } => {
                if !guard::initiates(&from.site, initiator) {
                    return;
                }
            }
            // The user's hand, not the page's word: only as often as the page
            // around it got it.
            EngineCommand::Input(event) => {
                if is_typed(event) || !route.is_some_and(|r| r.pointer_passes()) {
                    return;
                }
            }
            EngineCommand::FrameDrag { .. } => {
                if !route.is_some_and(|r| r.pointer_passes()) {
                    return;
                }
            }
            EngineCommand::SetFocus(on) => {
                if let Some(route) = route {
                    match on {
                        true => route.focus(self.frame),
                        false => route.unfocus(self.frame),
                    }
                }
            }
            EngineCommand::Eval { .. } => {
                if !route.is_some_and(|r| r.is_asked()) {
                    return;
                }
            }
            EngineCommand::DialogReply(_) => {
                if !std::mem::take(&mut lock(&self.state).leaving) {
                    return;
                }
            }
            EngineCommand::Revisit(point) => {
                let point = (point.url.scheme() == POINT)
                    .then(|| {
                        let sites = self.sites.upgrade()?;
                        let windows = lock(&sites.windows);
                        let (frame, point) = windows.unveiled(&point.url)?;
                        (*frame == self.frame).then(|| point.clone())
                    })
                    .flatten()
                    .unwrap_or_else(|| (**point).clone());
                let mut state = lock(&self.state);
                self.sent(&mut state, &point.url, &point.initiator, false);
                return self.command_in(&state, EngineCommand::Revisit(Box::new(point)));
            }
            EngineCommand::Resize { .. }
            | EngineCommand::SetVisible(_)
            | EngineCommand::Mute(_)
            | EngineCommand::SetColorScheme(_)
            | EngineCommand::Accessibility(_)
            | EngineCommand::CookieWindow(_)
            | EngineCommand::ScrollPosition(_)
            | EngineCommand::ReplaceEntry
            | EngineCommand::Stop
            | EngineCommand::Wake
            | EngineCommand::WindowLeft
            | EngineCommand::PointerLock(_)
            | EngineCommand::Fullscreen(_)
            | EngineCommand::FocusEdge { .. }
            | EngineCommand::StopFind => {}
            EngineCommand::ContextMessage {
                from: sender,
                message,
                target,
                ..
            } => {
                let Some(sites) = self.sites.upgrade() else {
                    return;
                };
                let origin = {
                    let windows = lock(&sites.windows);
                    let sender = windows.held.get(sender).filter(|h| h.is_of(from));
                    sender.map(|h| h.window.origin.ascii_serialization())
                };
                let Some(origin) = origin else { return };
                let seat = lock(&self.state).seat.clone();
                let Some((process, _)) = seat else { return };
                let mut message = message.clone();
                lock(&sites.windows).link(from, &process, &mut message);
                let word = Word::Command {
                    to: self.frame,
                    command: EngineCommand::ContextMessage {
                        message,
                        origin,
                        from: *sender,
                        target: target.clone(),
                    },
                };
                return say(&process, &word);
            }
            // (What it opens, chooses or types is between it and the user.)
            _ => return,
        }
        let mut state = lock(&self.state);
        if stands(&command) {
            let kind = std::mem::discriminant(&command);
            state.standing.retain(|c| std::mem::discriminant(c) != kind);
            state.standing.push(command.clone());
        }
        match &command {
            EngineCommand::ReplaceEntry => state.replaces = true,
            EngineCommand::Navigate {
                url,
                kind,
                initiator,
                ..
            } => self.sent(&mut state, url, initiator, *kind == LoadKind::Normal),
            _ => {}
        }
        if let EngineCommand::Resize { viewport, scale } = &command {
            state.start.viewport = *viewport;
            state.start.scale = *scale;
        }
        let press = matches!(command, EngineCommand::Input(InputEvent::MouseDown { .. }));
        let command = match (command, &state.seat) {
            (
                EngineCommand::Navigate {
                    url,
                    kind,
                    post,
                    initiator,
                },
                Some((process, _)),
            ) => EngineCommand::Navigate {
                initiator: guard::introduced(&initiator, &url, &process.site),
                url,
                kind,
                post,
            },
            (command, _) => command,
        };
        // (The page around it does not know how far the frame is scrolled.)
        let command = match command {
            EngineCommand::Input(event) => EngineCommand::Input(within(event, state.scroll)),
            EngineCommand::FrameDrag {
                phase,
                pos,
                data,
                files,
            } => EngineCommand::FrameDrag {
                phase,
                pos: Point::new(pos.x + state.scroll.x, pos.y + state.scroll.y),
                data,
                files: from.given_back(files),
            },
            command => command,
        };
        self.command_in(&state, command);
        drop(state);
        if press && let Some(route) = self.route.upgrade() {
            route.pressed();
        }
    }

    fn command_in(&self, state: &State, command: EngineCommand) {
        if let Some((process, engine)) = &state.seat {
            process.command(*engine, command);
        }
    }

    /// From the window.
    pub fn command(&self, command: EngineCommand) {
        self.command_in(&lock(&self.state), command);
    }

    /// Whether the file chooser `id` is this frame's.
    pub fn chose(&self, id: u64) -> bool {
        let mut state = lock(&self.state);
        let before = state.choosers.len();
        state.choosers.retain(|c| *c != id);
        state.choosers.len() < before
    }

    /// Whether the document has the feature `name` by the policies around it.
    fn has(&self, name: &str) -> bool {
        let state = lock(&self.state);
        let (Some(origin), Some(url)) = (&state.origin, &state.url) else {
            return false;
        };
        let policy = state.start.container.policy(origin, url, None);
        policy.allows_feature(name) == Some(true)
    }

    fn say(&self, word: &Word) {
        let seat = lock(&self.state).seat.clone();
        if let Some((process, _)) = seat {
            say(&process, word);
        }
    }

    fn told(&self, word: Word) {
        if let Word::Renewed { container, .. } = &word {
            let from = self.around.upgrade();
            let origin = &container.parent.origin;
            let own = from.is_some_and(|p| !origin.is_tuple() || p.site.has_origin(origin));
            if !own {
                return;
            }
            lock(&self.state).start.container = (**container).clone();
            return self.say(&word);
        }
        // (With the lock: an engine that starts now hears it once, and last.)
        let mut state = lock(&self.state);
        if let Some((process, _)) = &state.seat {
            say(process, &word);
        }
        let kind = std::mem::discriminant(&word);
        state.sights.retain(|w| std::mem::discriminant(w) != kind);
        state.sights.push(word);
    }

    /// To the page around it: nothing it could not see anyway.
    fn to_parent(&self, event: EngineEvent) {
        if let Some(around) = self.around.upgrade() {
            let frame = self.frame;
            say(&around, &Word::Event { frame, event });
        }
    }

    fn committed(&self, url: Url, origin: Origin) {
        // (The address is the frame's own business.)
        let address = match origin.is_tuple() {
            true => Url::parse(&origin.ascii_serialization()).ok(),
            false => None,
        };
        {
            let mut state = lock(&self.state);
            state.url = Some(url);
            state.origin = Some(origin.clone());
        }
        if let Some(around) = self.around.upgrade() {
            let word = Word::Committed {
                frame: self.frame,
                url: address.unwrap_or_else(|| Url::parse("about:blank").expect("valid URL")),
                origin,
            };
            say(&around, &word);
        }
    }

    fn navigate(
        &self,
        url: Url,
        kind: LoadKind,
        post: Option<Arc<PostData>>,
        initiator: Initiator,
    ) {
        let mut state = lock(&self.state);
        self.sent(&mut state, &url, &initiator, kind == LoadKind::Normal);
        let command = EngineCommand::Navigate {
            url,
            kind,
            post,
            initiator,
        };
        self.command_in(&state, command);
    }

    /// Where the frame begins in the window's page: that of its tab, as far as
    /// it was seen.
    fn begins(&self) -> Point {
        let Some(sites) = self.sites.upgrade() else {
            return Point::ZERO;
        };
        let windows = lock(&sites.windows);
        let mut at = Point::ZERO;
        let mut id = self.frame;
        while let Some(held) = windows.held.get(&id) {
            at.x += held.window.corner.x;
            at.y += held.window.corner.y;
            let Some(parent) = held.window.parent else {
                break;
            };
            id = parent;
        }
        at
    }

    /// In the coordinates of the tab's page, where the window wants it.
    fn moved(&self, rect: &mut Rect) {
        let begins = self.begins();
        let own = lock(&self.state).scroll;
        let page = self.route.upgrade().map_or(Point::ZERO, |r| r.scrolled());
        rect.x += begins.x + page.x - own.x;
        rect.y += begins.y + page.y - own.y;
    }

    pub fn is_transparent(&self) -> bool {
        let state = lock(&self.state);
        state.view.as_ref().is_some_and(|v| v.is_transparent())
    }

    pub fn draw(
        &self,
        target: &mut FrameBufferMut<'_>,
        params: &InlayParams,
        parts: &[Rect],
        under: Color,
    ) -> bool {
        let (view, scroll, size) = {
            let state = lock(&self.state);
            (state.view.clone(), state.scroll, state.start.viewport)
        };
        // (Nothing there yet: white, as an empty frame.)
        let Some(view) = view else { return true };
        let InlayParams { left, top, scale } = *params;
        let page = RasterParams {
            dest: Rect::new(left, top, size.width * scale, size.height * scale),
            scroll,
            scale,
            fixed_offset: Point::ZERO,
        };
        view.draw(target, &page, parts, under)
    }

    /// `parts` of what the frame shows is different.
    fn repaint(&self, parts: Option<&[Rect]>) {
        let Some(route) = self.route.upgrade() else {
            return;
        };
        let Some(sites) = self.sites.upgrade() else {
            return;
        };
        if route.repaint(self.frame, parts) {
            return;
        }
        // In a frame of another process itself.
        let nests: Vec<_> = lock(&sites.windows).nests.values().cloned().collect();
        for nest in nests {
            let view = lock(&nest.state).view.clone();
            if nest.route.ptr_eq(&self.route)
                && !std::ptr::eq(Arc::as_ptr(&nest), self)
                && view.is_some_and(|v| v.frame_changed(self.frame, parts).is_some())
            {
                return nest.repaint(None);
            }
        }
    }
}

/// It goes to whatever has the keyboard.
pub fn is_typed(event: &InputEvent) -> bool {
    match event {
        InputEvent::KeyDown(_)
        | InputEvent::KeyUp(_)
        | InputEvent::Text(_)
        | InputEvent::Composition { .. }
        | InputEvent::CompositionEnd { .. } => true,
        InputEvent::MouseMove { .. }
        | InputEvent::MouseDown { .. }
        | InputEvent::MouseUp { .. }
        | InputEvent::MouseLeave
        | InputEvent::LockedMove { .. }
        | InputEvent::Wheel { .. } => false,
    }
}

/// `event` at a place of the viewport, in a document scrolled by `scroll`.
fn within(mut event: InputEvent, scroll: Point) -> InputEvent {
    if let InputEvent::MouseMove { pos }
    | InputEvent::MouseDown { pos, .. }
    | InputEvent::MouseUp { pos, .. }
    | InputEvent::Wheel { pos, .. } = &mut event
    {
        pos.x += scroll.x;
        pos.y += scroll.y;
    }
    event
}

/// Its picture is not needed any more. (The engine says itself when it has
/// ended.)
fn forget((process, engine): (Arc<Process>, u64)) {
    process.tell(&crate::message::ToSite::Forget { tab: engine });
}

impl Tenant for Nest {
    fn event(&self, from: &Arc<Process>, engine: u64, event: EngineEvent) {
        {
            let state = lock(&self.state);
            let current = state.seat.as_ref();
            if !current.is_some_and(|(p, e)| *e == engine && Arc::ptr_eq(p, from)) {
                drop(state);
                match event {
                    EngineEvent::Console(_) => {
                        if let Some(route) = self.route.upgrade() {
                            route.emit(event);
                        }
                    }
                    EngineEvent::Exited => from.leave_frame(engine, self.top()),
                    _ => {}
                }
                return;
            }
        }
        let Some(route) = self.route.upgrade() else {
            return;
        };
        match event {
            EngineEvent::ScrollTo(to) => {
                let mut state = lock(&self.state);
                state.scroll = to;
                self.command_in(&state, EngineCommand::ScrollPosition(to));
                drop(state);
                self.repaint(None);
            }
            EngineEvent::OpenUrl {
                url,
                disposition:
                    disposition @ (Disposition::CurrentTab | Disposition::CurrentTabReplace),
                post,
                initiator,
            } => {
                if url.scheme() == "javascript" {
                    return;
                }
                if disposition == Disposition::CurrentTabReplace {
                    lock(&self.state).replaces = true;
                    self.command(EngineCommand::ReplaceEntry);
                }
                self.navigate(url, LoadKind::Normal, post, initiator);
            }
            // (Restricted like the frame.)
            EngineEvent::OpenUrl {
                url,
                disposition,
                post,
                initiator,
            } => {
                let sandbox = lock(&self.state).start.container.sandbox;
                if sandbox.contains(Sandbox::POPUPS) {
                    return;
                }
                route.emit(match sandbox.contains(Sandbox::POPUPS_INHERIT) {
                    true => EngineEvent::OpenSandboxed {
                        url,
                        disposition,
                        post,
                        initiator,
                        sandbox,
                    },
                    false => EngineEvent::OpenUrl {
                        url,
                        disposition,
                        post,
                        initiator,
                    },
                });
            }
            EngineEvent::Unresponsive(slow) => route.slow(self.frame, slow),
            EngineEvent::HistoryTraverse(0) => {
                let url = lock(&self.state).url.clone();
                if let Some(url) = url {
                    let initiator = match url.scheme() {
                        "file" => Initiator::LocalFile,
                        _ => Initiator::Origin(url.origin().into()),
                    };
                    self.navigate(url, LoadKind::ScriptReload, None, initiator);
                }
            }
            EngineEvent::HistoryUpdate { url, .. } => lock(&self.state).url = Some(url),
            // (The page around it gives it the room.)
            EngineEvent::Fullscreen(on) => {
                if !on || self.has("fullscreen") {
                    self.to_parent(event);
                }
            }
            EngineEvent::PermissionPrompt(prompt) => {
                let own = |name| self.speaks_as(name).as_ref() == Some(&prompt.origin);
                let may = prompt.names.iter().all(|name| own(*name));
                if may && from.asks(&prompt, Some(&prompt.origin)) {
                    route.emit(EngineEvent::PermissionPrompt(prompt));
                }
            }
            EngineEvent::LoadFinished
            | EngineEvent::Stayed
            | EngineEvent::Entered
            | EngineEvent::Guarded(_)
            | EngineEvent::AudioPlaying(_)
            | EngineEvent::DragOperation(_)
            | EngineEvent::FrameFocused
            | EngineEvent::CookieWindow(_)
            | EngineEvent::WheelPassed { .. } => self.to_parent(event),
            EngineEvent::LoadFailed { error, .. } => {
                let error = match error {
                    Error::Blocked(_) => Error::Blocked(String::new()),
                    _ => Error::Cancelled,
                };
                let url = Url::parse("about:blank").expect("valid URL");
                self.to_parent(EngineEvent::LoadFailed { url, error });
            }
            // Keys that move the page around it; what is typed is not its.
            EngineEvent::KeyUnhandled(key) => {
                if matches!(key.key, Key::Named(_)) {
                    self.to_parent(EngineEvent::KeyUnhandled(key));
                }
            }
            EngineEvent::TextInput(mut text) => {
                if let Some(text) = &mut text {
                    self.moved(&mut text.caret);
                    self.moved(&mut text.clip);
                }
                route.emit(EngineEvent::TextInput(text));
            }
            EngineEvent::SelectPopup(mut popup) => {
                if let Some(popup) = &mut popup {
                    route.focus(self.frame);
                    self.moved(&mut popup.anchor);
                }
                route.emit(EngineEvent::SelectPopup(popup));
            }
            EngineEvent::Picker(mut picker) => {
                if let Some(picker) = &mut picker {
                    route.focus(self.frame);
                    self.moved(&mut picker.anchor);
                }
                route.emit(EngineEvent::Picker(picker));
            }
            EngineEvent::ValidationMessage(mut message) => {
                if let Some(message) = &mut message {
                    self.moved(&mut message.anchor);
                }
                route.emit(EngineEvent::ValidationMessage(message));
            }
            EngineEvent::Autofill(event) => {
                let opaque = lock(&self.state).start.container.sandbox;
                let opaque = opaque.contains(Sandbox::ORIGIN);
                let event = match event {
                    AutofillEvent::Query(mut query) => {
                        self.moved(&mut query.anchor);
                        if opaque {
                            query.login = None;
                        }
                        AutofillEvent::Query(query)
                    }
                    AutofillEvent::Submitted(mut form) => {
                        if opaque {
                            form.credential = None;
                        }
                        AutofillEvent::Submitted(form)
                    }
                    // (Never without a click in a frame of another site.)
                    AutofillEvent::LoginForm { .. } => return,
                    AutofillEvent::ScriptLogin { .. } if opaque => return,
                    event => event,
                };
                route.emit(EngineEvent::Autofill(event));
            }
            EngineEvent::FileChooser(request) => {
                lock(&self.state).choosers.push(request.id);
                route.emit(EngineEvent::FileChooser(request));
            }
            EngineEvent::RequestPaste if route.has_focus(self.frame) => {
                route.emit(EngineEvent::RequestPaste);
            }
            EngineEvent::Dialog(DialogRequest {
                kind: DialogKind::Leave { .. },
                ..
            }) => {
                lock(&self.state).leaving = true;
                self.to_parent(event);
            }
            // As in every frame of another origin.
            EngineEvent::Dialog(_) => {
                self.command(EngineCommand::DialogReply(DialogReply::default()));
            }
            EngineEvent::External { .. }
            | EngineEvent::OpenSandboxed { .. }
            | EngineEvent::LinkHovered(_)
            | EngineEvent::CursorChanged(_)
            | EngineEvent::Console(_)
            | EngineEvent::PointerLock(_)
            | EngineEvent::SetClipboard(_)
            | EngineEvent::ContextMenu(_)
            | EngineEvent::Download(_)
            | EngineEvent::Notification(_)
            | EngineEvent::DisplayCapture(_)
            | EngineEvent::InsecureContent
            | EngineEvent::HistoryTraverse(_) => route.emit(event),
            EngineEvent::EvalResult(_) => {
                route.answered();
                route.emit(event);
            }
            EngineEvent::PictureInPicture(_) => route.pictures(Some(self.frame), event),
            EngineEvent::Exited => {
                let seat = lock(&self.state).seat.take();
                if let Some(seat) = seat {
                    forget(seat);
                }
                from.leave_frame(engine, self.top());
            }
            // Of a tab, not of a frame in it.
            _ => {}
        }
    }

    fn look(&self, from: &Arc<Process>, engine: u64, look: Look) {
        let Some(route) = self.route.upgrade() else {
            return;
        };
        let mut state = lock(&self.state);
        if !(state.seat.as_ref()).is_some_and(|(p, e)| *e == engine && Arc::ptr_eq(p, from)) {
            return;
        }
        let scroll = state.scroll;
        let first = state.view.as_ref().is_none_or(|v| !v.is_of(engine));
        if first {
            let own = Weak::clone(&self.own);
            let late = move || {
                if let Some(nest) = own.upgrade() {
                    crate::sites::later(move || nest.repaint(None));
                }
            };
            let frames = Arc::new(Inlays {
                sites: Weak::clone(&self.sites),
                route: Arc::downgrade(&route),
            });
            let easel = Arc::clone(&from.easel);
            state.view = Some(View::new(TabId(engine), easel, Box::new(late), frames));
        }
        // What of it can be seen, in px of the frame's viewport.
        let parts = look.damage.settle(&look.backdrops, scroll);
        let seen = state.start.viewport;
        if let Some(view) = &state.view {
            view.changed(look);
        }
        if let Some(before) = state.before.take() {
            forget(before);
        }
        drop(state);
        let Some(parts) = parts.filter(|_| !first) else {
            return self.repaint(None);
        };
        let all = Rect::new(0.0, 0.0, seen.width, seen.height);
        let mut parts: Vec<Rect> = parts.into_iter().map(|(part, _)| part).collect();
        parts.retain(|part| part.intersects(&all));
        if !parts.is_empty() {
            self.repaint(Some(&parts));
        }
    }

    fn wants(&self, from: &Arc<Process>, engine: u64, url: &Url, id: u64) -> bool {
        let mut state = lock(&self.state);
        if !(state.seat.as_ref()).is_some_and(|(p, e)| *e == engine && Arc::ptr_eq(p, from))
            || state.document.as_ref().is_none_or(|(at, _)| at != url)
        {
            return false;
        }
        let Some((_, document)) = state.document.take() else {
            return false;
        };
        drop(state);
        if let Some(network) = from.network() {
            network.answer(id, document.response, document.timing);
        }
        true
    }

    fn opened(&self, from: &Arc<Process>, opened: Opened) {
        if let Some(route) = self.route.upgrade() {
            route.opened(from, opened);
        }
    }

    fn lost(&self, from: &Arc<Process>, engine: u64, loss: Loss) {
        let mut state = lock(&self.state);
        if !(state.seat.as_ref()).is_some_and(|(p, e)| *e == engine && Arc::ptr_eq(p, from)) {
            return;
        }
        state.seat = None;
        state.view = None;
        drop(state);
        self.repaint(None);
        if loss == Loss::Beside {
            return self.again();
        }
        if let Some(route) = self.route.upgrade() {
            let text = "The process of a frame in this page has ended.".to_owned();
            route.emit(EngineEvent::Console(ConsoleMessage {
                level: ConsoleLevel::Error,
                text,
                source: None,
            }));
        }
        self.to_parent(EngineEvent::LoadFinished);
    }

    fn address(&self) -> Option<Url> {
        Some(self.top())
    }

    fn shows(&self) -> Option<Url> {
        lock(&self.state).url.clone()
    }

    /// In the name of the page it is in, if that passed the permission on.
    fn speaks_as(&self, name: PermissionName) -> Option<String> {
        let top = lock(&self.state).start.top.clone();
        let own = self.has(name.as_str());
        lumen_common::permissions::origin_key(&top).filter(|_| own)
    }

    fn route(&self) -> Option<Arc<Route>> {
        self.route.upgrade()
    }

    fn frame(&self, from: &Arc<Process>, url: &Url) -> Option<Arc<Nest>> {
        let state = lock(&self.state);
        let on = (state.seat.as_ref()).is_some_and(|(p, _)| Arc::ptr_eq(p, from));
        let going = state.going.as_ref();
        if !on || !going.is_some_and(|going| without_fragment(&going.url) == *url) {
            return None;
        }
        self.own.upgrade()
    }
}

/// The frames of other processes in the pages of one tab.
pub struct Inlays {
    pub sites: Weak<Sites>,
    pub route: Weak<Route>,
}

impl Inlays {
    pub(crate) fn nest(&self, frame: u32) -> Option<Arc<Nest>> {
        let nest = lock(&self.sites.upgrade()?.windows)
            .nests
            .get(&frame)
            .cloned();
        // (A page may only say where its own frames are.)
        nest.filter(|n| n.route.ptr_eq(&self.route))
    }
}

impl Inlay for Inlays {
    fn is_transparent(&self, frame: u32) -> bool {
        self.nest(frame).is_some_and(|n| n.is_transparent())
    }

    fn draw(
        &self,
        frame: u32,
        target: &mut FrameBufferMut<'_>,
        params: &InlayParams,
        parts: &[Rect],
        under: Color,
    ) -> bool {
        self.nest(frame)
            .is_none_or(|n| n.draw(target, params, parts, under))
    }
}

/// The nest of `frame` in the tab of `route`.
pub fn nest(sites: &Sites, frame: u32) -> Option<Arc<Nest>> {
    lock(&sites.windows).nests.get(&frame).cloned()
}

/// The nest that the window or frame `id` is in, or is itself.
pub(crate) fn nest_around(sites: &Sites, id: u32) -> Option<Arc<Nest>> {
    let windows = lock(&sites.windows);
    let mut at = id;
    for _ in 0..64 {
        if let Some(nest) = windows.nests.get(&at) {
            return Some(Arc::clone(nest));
        }
        at = windows.held.get(&at)?.window.parent?;
    }
    None
}

/// All nests in the tab of `route`.
pub(crate) fn nests_in(sites: &Sites, route: &Weak<Route>) -> Vec<Arc<Nest>> {
    let windows = lock(&sites.windows);
    let nests = windows.nests.values();
    let nests = nests.filter(|nest| nest.route.ptr_eq(route));
    nests.cloned().collect()
}

/// Whether the developer tools hear of the document in `id` from `process`.
pub(crate) fn answers_for(sites: &Sites, process: &Arc<Process>, id: u32) -> bool {
    let windows = lock(&sites.windows);
    match windows.held.get(&id) {
        Some(held) => held.is_of(process),
        None => id >> NUMBERS == process.number,
    }
}

/// Whose file chooser `id` is.
pub fn chooser(sites: &Sites, id: u64) -> Option<Arc<Nest>> {
    let nests: Vec<_> = lock(&sites.windows).nests.values().cloned().collect();
    nests.into_iter().find(|n| n.chose(id))
}

/// `process` is no more: neither are its windows, nor the frames in them.
pub fn lost(sites: &Sites, process: &Arc<Process>) {
    let nests = {
        let mut windows = lock(&sites.windows);
        let gone: Vec<(u32, u64)> = (windows.held.iter())
            .filter(|(_, h)| h.is_of(process))
            .map(|(id, h)| (*id, h.family))
            .collect();
        for (id, family) in gone {
            windows.held.remove(&id);
            for other in windows.others(family, process) {
                say(&other, &Word::Gone(id));
            }
        }
        let ports: Vec<String> = windows.links.keys().cloned().collect();
        for link in ports {
            if let Some(other) = windows.linked(process, &link) {
                let (link, news) = (link.clone(), PortNews::Closed);
                say(&other, &Word::Port { link, news });
            }
            let gone = |end: &Weak<Process>| end.as_ptr() == Arc::as_ptr(process);
            if windows.links[&link].iter().any(gone) {
                windows.links.remove(&link);
            }
        }
        windows
            .home
            .retain(|w| w.from.as_ptr() != Arc::as_ptr(process));
        windows
            .waiting
            .retain(|_, w| w.from.as_ptr() != Arc::as_ptr(process));
        let inside: Vec<u32> = (windows.nests.iter())
            .filter(|(_, n)| n.is_in(process))
            .map(|(id, _)| *id)
            .collect();
        (inside.iter())
            .filter_map(|id| windows.nests.remove(id))
            .collect::<Vec<_>>()
    };
    for nest in nests {
        nest.end();
    }
}
