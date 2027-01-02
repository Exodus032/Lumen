//! Browsing contexts that can reach each other: the frames of a tab, the
//! windows opened from them, and so on. Their engines share the list, on
//! whatever threads they are. It says who is whose parent and opener, what a
//! target names, who may navigate whom (Blink's `Frame::CanNavigate`) and which
//! thread has the documents of an origin.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Instant;

use lumen_common::msg::{
    Disposition, EngineCommand, EngineEvent, FramePoint, LoadKind, PostData, WindowPlace,
};
use lumen_common::net::{Initiator, Response};
use lumen_common::script::{ContextInfo, PostedMessage};
use lumen_common::security::Sandbox;
use lumen_common::web_storage::SessionStorage;
use lumen_common::{Origin, Point, Url, site};

use crate::abroad::{self, Window, Word};
use crate::engine::{Outbox, Waker};
use crate::host::{HostLink, Reservation};
use crate::inspect::Line;

/// The value of a header without its parameters.
fn token<'a>(response: &'a Response, name: &str) -> &'a str {
    let value = response.header(name).unwrap_or_default();
    value.split(';').next().unwrap_or_default().trim()
}

/// Whether `Cross-Origin-Embedder-Policy` asks for nothing but what agrees to
/// be embedded.
pub(crate) fn embeds_carefully(response: &Response) -> bool {
    let policy = token(response, "cross-origin-embedder-policy");
    matches!(policy, "require-corp" | "credentialless")
}

/// `Cross-Origin-Opener-Policy`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum OpenerPolicy {
    #[default]
    UnsafeNone,
    SameOrigin,
    /// `same-origin` with a `Cross-Origin-Embedder-Policy`.
    SameOriginIsolated,
    AllowPopups,
    NoopenerAllowPopups,
}

const POLICIES: [OpenerPolicy; 5] = [
    OpenerPolicy::UnsafeNone,
    OpenerPolicy::SameOrigin,
    OpenerPolicy::SameOriginIsolated,
    OpenerPolicy::AllowPopups,
    OpenerPolicy::NoopenerAllowPopups,
];

impl OpenerPolicy {
    /// Of the document `response` becomes in a tab.
    pub fn of_response(response: &Response) -> OpenerPolicy {
        let local = lumen_common::net::on_this_computer(&response.url);
        if response.url.scheme() != "https" && !(response.url.scheme() == "http" && local) {
            return OpenerPolicy::UnsafeNone;
        }
        match token(response, "cross-origin-opener-policy") {
            "same-origin" if embeds_carefully(response) => OpenerPolicy::SameOriginIsolated,
            "same-origin" => OpenerPolicy::SameOrigin,
            "same-origin-allow-popups" => OpenerPolicy::AllowPopups,
            "noopener-allow-popups" => OpenerPolicy::NoopenerAllowPopups,
            _ => OpenerPolicy::UnsafeNone,
        }
    }

    /// Whether a window that shows a document of `origin` with this policy
    /// (`initial`: the empty one it opened with) keeps those it is connected
    /// with when it goes to one of `next_origin` with the policy `next`.
    fn keeps(
        self,
        origin: &Origin,
        next: OpenerPolicy,
        next_origin: &Origin,
        initial: bool,
    ) -> bool {
        use OpenerPolicy::{AllowPopups, NoopenerAllowPopups, UnsafeNone};
        if initial {
            if next == NoopenerAllowPopups {
                return false;
            }
            if matches!(self, AllowPopups | NoopenerAllowPopups) && next == UnsafeNone {
                return true;
            }
        }
        self == next && (self == UnsafeNone || origin == next_origin)
    }
}

/// What the contexts of one tab have in common.
struct Tab {
    /// Navigations of the tab itself are the shell's business.
    out: Outbox,
    /// Entries in its history (`history.length`).
    length: AtomicU32,
    session_storage: Mutex<SessionStorage>,
    window: Mutex<WindowPlace>,
    /// When a document here last used the user's gesture up.
    gesture_used: Mutex<Option<Instant>>,
    /// To the developer tools, should they look at the tab.
    line: Arc<Line>,
}

/// The place of a discarded tab among the windows connected with it, until
/// the tab has an engine again.
pub(crate) struct Sleeper(Place);

impl Sleeper {
    /// The tab's new engine is there.
    pub fn wake(&self, out: Outbox, engine: Waker, host: HostLink) -> Place {
        let tab = Arc::new(Tab {
            line: Line::new(out.clone()),
            out,
            length: AtomicU32::new(self.0.history_length()),
            session_storage: Mutex::default(),
            window: Mutex::new(self.0.window()),
            gesture_used: Mutex::default(),
        });
        let place = self.0.succeed(engine, host);
        place.update(|n| n.tab = Arc::clone(&tab));
        Place { tab, ..place }
    }
}

impl Drop for Sleeper {
    fn drop(&mut self) {
        self.0.leave();
    }
}

struct Node {
    /// Unique in the process. Stays when an engine on another thread takes
    /// over with a document of another origin.
    id: u32,
    /// Which of its engines this is ([`Place::succeed`]).
    seat: u32,
    parent: Option<u32>,
    opener: Option<u32>,
    /// Script opened the window: it may close it.
    opened: bool,
    /// Script has closed the window, or its frame has left the document.
    closed: bool,
    tab: Arc<Tab>,
    name: String,
    url: Url,
    origin: Origin,
    policy: OpenerPolicy,
    /// The user did something in its document, or in the one of the same site
    /// before it.
    used: bool,
    /// Reaches its engine, which runs on `host`.
    engine: Waker,
    host: HostLink,
    /// A frame's place in the viewport around it, CSS px.
    corner: Point,
    /// The origin of the document it shows or is about to: others of that
    /// origin go to the same thread.
    seated: Option<Origin>,
}

type Nodes = Vec<Node>;

/// The list, and whether other processes have it too ([`crate::abroad`]).
#[derive(Default)]
struct Group(Mutex<Nodes>, AtomicBool);

impl Group {
    fn lock(&self) -> MutexGuard<'_, Nodes> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The other processes learn what `id` of `nodes` is now. (With the list
    /// locked: they hear of changes in their order.)
    fn tell(&self, nodes: &Nodes, id: u32) {
        if self.1.load(Ordering::Relaxed) {
            abroad::say(match node(nodes, id) {
                Some(node) => Word::Put(outline(node)),
                None => Word::Gone(id),
            });
        }
    }
}

/// The groups that other processes know too.
fn shared() -> MutexGuard<'static, Vec<Weak<Group>>> {
    static SHARED: Mutex<Vec<Weak<Group>>> = Mutex::new(Vec::new());
    SHARED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The shared group with one of `ids`.
fn shared_with(ids: &[u32]) -> Option<Arc<Group>> {
    let groups: Vec<_> = shared().iter().filter_map(Weak::upgrade).collect();
    groups
        .into_iter()
        .find(|g| g.lock().iter().any(|n| ids.contains(&n.id)))
}

fn share(group: &Arc<Group>) {
    if !group.1.swap(true, Ordering::Relaxed) {
        {
            let nodes = group.lock();
            for node in nodes.iter().filter(|n| !n.engine.is_abroad()) {
                group.tell(&nodes, node.id);
            }
        }
        let mut groups = shared();
        groups.retain(|g| g.strong_count() > 0);
        groups.push(Arc::downgrade(group));
    }
}

fn outline(n: &Node) -> Window {
    Window {
        id: n.id,
        tab: n.tab.out.tab_id().0,
        parent: n.parent,
        opener: n.opener,
        opened: n.opened,
        closed: n.closed,
        name: n.name.clone(),
        origin: n.origin.clone(),
        policy: POLICIES.iter().position(|p| *p == n.policy).unwrap_or(0) as u8,
        used: n.used,
        corner: n.corner,
        history: n.tab.length.load(Ordering::Relaxed),
    }
}

/// A command from another process for the engine of `to`.
pub(crate) fn deliver(to: u32, command: EngineCommand) {
    if let Some(group) = shared_with(&[to])
        && let Some(node) = node(&group.lock(), to)
        && !node.engine.is_abroad()
    {
        node.engine.send(command);
    }
}

/// Another process has this window or frame, or has changed it.
pub(crate) fn put(window: Window) {
    let around = [Some(window.id), window.parent, window.opener];
    let around: Vec<u32> = around.into_iter().flatten().collect();
    if let Some(group) = shared_with(&around) {
        enter(&mut group.lock(), window);
    }
}

pub(crate) fn gone(id: u32) {
    if let Some(group) = shared_with(&[id]) {
        group.lock().retain(|n| n.id != id || !n.engine.is_abroad());
    }
}

/// The page of the window `id` is in another process now.
pub(crate) fn away(id: u32) {
    let Some(group) = shared_with(&[id]) else {
        return;
    };
    if let Some(node) = group.lock().iter_mut().find(|n| n.id == id) {
        node.seat += 1;
        node.engine = Waker::abroad(id);
        node.host = HostLink::nowhere();
        node.seated = None;
        // (What it shows now is not for the documents here, nor whose it is
        // as long as nobody says so.)
        node.origin = Origin::new_opaque();
        node.url = blank();
        // (A frame stays in its tab.)
        if node.parent.is_none() {
            node.tab = far_tab(id, node.tab.length.load(Ordering::Relaxed));
        }
    }
}

/// Of a tab whose page is in another process.
fn far_tab(id: u32, length: u32) -> Arc<Tab> {
    let out = abroad::far(id);
    Arc::new(Tab {
        line: Line::new(out.clone()),
        out,
        length: AtomicU32::new(length),
        session_storage: Mutex::default(),
        window: Mutex::default(),
        gesture_used: Mutex::default(),
    })
}

fn enter(nodes: &mut Nodes, window: Window) {
    let address = |origin: &Origin| match origin.is_tuple() {
        true => Url::parse(&origin.ascii_serialization()).unwrap_or_else(|_| blank()),
        false => blank(),
    };
    let policy = POLICIES
        .get(usize::from(window.policy))
        .copied()
        .unwrap_or_default();
    if let Some(node) = nodes.iter_mut().find(|n| n.id == window.id) {
        // (What runs here is known better here.)
        if node.engine.is_abroad() {
            node.url = address(&window.origin);
            node.origin = window.origin;
            node.name = window.name;
            node.policy = policy;
            node.used = window.used;
            node.opener = window.opener;
            if node.parent.is_none() {
                node.tab.length.store(window.history, Ordering::Relaxed);
            }
        }
        node.closed = window.closed;
        node.corner = window.corner;
        return;
    }
    let around = window.parent.and_then(|id| node(nodes, id));
    let tab = match around {
        Some(parent) => Arc::clone(&parent.tab),
        None => far_tab(window.id, window.history),
    };
    nodes.push(Node {
        id: window.id,
        seat: 0,
        parent: window.parent,
        opener: window.opener,
        opened: window.opened,
        closed: window.closed,
        tab,
        name: window.name,
        url: address(&window.origin),
        origin: window.origin,
        policy,
        used: window.used,
        engine: Waker::abroad(window.id),
        host: HostLink::nowhere(),
        corner: window.corner,
        seated: None,
    });
}

/// An engine's place among them.
#[derive(Clone)]
pub(crate) struct Place {
    group: Arc<Group>,
    tab: Arc<Tab>,
    id: u32,
    seat: u32,
}

/// What a target means in some document.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Found {
    Here,
    Context(u32),
    /// `_blank`, or nothing has this name.
    Nowhere,
}

fn blank() -> Url {
    Url::parse("about:blank").expect("valid URL")
}

static NEXT: AtomicU32 = AtomicU32::new(1);

fn next_id() -> u32 {
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Numbers begin at `first` in this process.
pub(crate) fn number_from(first: u32) {
    NEXT.store(first.max(1), Ordering::Relaxed);
}

fn node(nodes: &[Node], id: u32) -> Option<&Node> {
    nodes.iter().find(|n| n.id == id)
}

/// The chain from `id` to its tab's own node, both included.
fn line(nodes: &[Node], id: u32) -> impl Iterator<Item = &Node> {
    std::iter::successors(node(nodes, id), move |n| node(nodes, n.parent?))
}

fn top(nodes: &[Node], id: u32) -> Option<&Node> {
    line(nodes, id).last()
}

/// It, or something around it, is gone for script.
fn closed(nodes: &[Node], id: u32) -> bool {
    let mut any = false;
    line(nodes, id).any(|n| {
        any = true;
        n.closed
    }) || !any
}

impl Place {
    fn new(tab: Arc<Tab>, node: Node, group: Arc<Group>) -> Place {
        let (id, seat) = (node.id, node.seat);
        {
            let mut nodes = group.lock();
            nodes.push(node);
            group.tell(&nodes, id);
        }
        Place {
            group,
            tab,
            id,
            seat,
        }
    }

    /// Of a tab's own engine.
    pub fn of_tab(out: Outbox, engine: Waker, host: HostLink) -> Place {
        let tab = Arc::new(Tab {
            line: Line::new(out.clone()),
            out,
            length: AtomicU32::new(1),
            session_storage: Mutex::default(),
            window: Mutex::default(),
            gesture_used: Mutex::default(),
        });
        let node = Node {
            id: next_id(),
            seat: 0,
            parent: None,
            opener: None,
            opened: false,
            closed: false,
            tab: Arc::clone(&tab),
            name: String::new(),
            url: blank(),
            origin: Origin::new_opaque(),
            policy: OpenerPolicy::UnsafeNone,
            used: false,
            engine,
            host,
            corner: Point::ZERO,
            seated: None,
        };
        Place::new(tab, node, Arc::default())
    }

    /// Of a window `name` opened from here, with an engine on this thread for
    /// its empty document of `origin`.
    pub fn of_window(
        &self,
        name: &str,
        out: Outbox,
        engine: Waker,
        host: HostLink,
        origin: Origin,
    ) -> Place {
        let tab = Arc::new(Tab {
            line: Line::new(out.clone()),
            out,
            length: AtomicU32::new(0),
            session_storage: Mutex::default(),
            window: Mutex::default(),
            gesture_used: Mutex::default(),
        });
        // The empty document has the policy of the tab it was opened from,
        // unless a frame of another origin did.
        let policy = {
            let nodes = self.group.lock();
            let top = top(&nodes, self.id).filter(|t| t.origin == origin);
            top.map_or(OpenerPolicy::UnsafeNone, |t| t.policy)
        };
        let node = Node {
            id: next_id(),
            seat: 0,
            parent: None,
            opener: Some(self.id),
            opened: true,
            closed: false,
            tab: Arc::clone(&tab),
            name: name.to_owned(),
            url: blank(),
            seated: Some(origin.clone()),
            origin,
            policy,
            used: false,
            engine,
            host,
            corner: Point::ZERO,
        };
        // (They may part ways into different processes.)
        if abroad::installed() {
            share(&self.group);
        }
        Place::new(tab, node, Arc::clone(&self.group))
    }

    /// Of a new frame `name` in this place's document.
    pub fn of_frame(&self, name: &str, origin: Origin, engine: Waker, host: HostLink) -> Place {
        let node = Node {
            id: next_id(),
            seat: 0,
            parent: Some(self.id),
            opener: None,
            opened: false,
            closed: false,
            tab: Arc::clone(&self.tab),
            name: name.to_owned(),
            url: blank(),
            origin,
            policy: OpenerPolicy::UnsafeNone,
            used: false,
            engine,
            host,
            corner: Point::ZERO,
            seated: None,
        };
        Place::new(Arc::clone(&self.tab), node, Arc::clone(&self.group))
    }

    /// Of the frame `frame` of a document in another process: the group is
    /// `windows`.
    pub fn from_abroad(windows: &[Window], frame: u32, engine: Waker, host: HostLink) -> Place {
        let ids: Vec<u32> = windows.iter().map(|w| w.id).collect();
        let group = shared_with(&ids).unwrap_or_default();
        let there = {
            let mut nodes = group.lock();
            for window in windows {
                enter(&mut nodes, window.clone());
            }
            node(&nodes, frame).map(|n| (Arc::clone(&n.tab), n.seat))
        };
        share(&group);
        let (tab, seat) = there.unwrap_or_else(|| (far_tab(frame, 1), 0));
        let place = Place {
            tab,
            group,
            id: frame,
            seat,
        };
        place.succeed(engine, host)
    }

    /// Of a window that comes from another process.
    pub fn window_from_abroad(
        windows: &[Window],
        id: u32,
        out: Outbox,
        engine: Waker,
        host: HostLink,
    ) -> Place {
        let place = Place::from_abroad(windows, id, engine, host);
        let tab = Arc::new(Tab {
            line: Line::new(out.clone()),
            out,
            length: AtomicU32::new(place.history_length()),
            session_storage: Mutex::default(),
            window: Mutex::default(),
            gesture_used: Mutex::default(),
        });
        place.update(|n| n.tab = Arc::clone(&tab));
        Place { tab, ..place }
    }

    /// The place of the frame `id` of this document.
    pub fn of(&self, id: u32) -> Option<Place> {
        let nodes = self.group.lock();
        let node = node(&nodes, id)?;
        Some(Place {
            group: Arc::clone(&self.group),
            tab: Arc::clone(&node.tab),
            id,
            seat: node.seat,
        })
    }

    /// The whole group, for a process that gets a part of it.
    pub fn outlines(&self) -> Vec<Window> {
        share(&self.group);
        self.group.lock().iter().map(outline).collect()
    }

    /// Another engine for this browsing context: it takes over.
    pub fn succeed(&self, engine: Waker, host: HostLink) -> Place {
        let seat = self.seat + 1;
        self.update(|n| {
            n.engine = engine;
            n.host = host;
            n.seat = seat;
        });
        Place {
            seat,
            ..self.clone()
        }
    }

    pub fn id(&self) -> u32 {
        self.id
    }

    fn update<R>(&self, change: impl FnOnce(&mut Node) -> R) -> Option<R> {
        let mut nodes = self.group.lock();
        let changed = nodes.iter_mut().find(|n| n.id == self.id).map(change);
        self.group.tell(&nodes, self.id);
        changed
    }

    fn read<R>(&self, read: impl FnOnce(&Node) -> R) -> Option<R> {
        node(&self.group.lock(), self.id).map(read)
    }

    pub fn name(&self) -> String {
        self.read(|n| n.name.clone()).unwrap_or_default()
    }

    /// Deliver `message` of a document of `origin` here to the context `to`.
    pub fn post(&self, to: u32, message: PostedMessage, origin: &Origin, target: &str) {
        let origin = origin.ascii_serialization();
        let target = match target {
            "" | "/" => origin.clone(),
            target => target.to_owned(),
        };
        self.send(
            to,
            EngineCommand::ContextMessage {
                message,
                origin,
                from: self.id,
                target,
            },
        );
    }

    pub fn set_name(&self, name: &str) {
        self.update(|n| name.clone_into(&mut n.name));
    }

    /// It shows a document at `url` of `origin` now. (Another site in a tab
    /// nobody opened does not learn its `window.name`.)
    pub fn set_document(&self, url: &Url, origin: &Origin) {
        self.update(|n| {
            if n.parent.is_none()
                && n.opener.is_none()
                && n.origin.is_tuple()
                && !site::same_site(&n.origin, origin)
            {
                n.name.clear();
            }
            n.url = url.clone();
            n.origin = origin.clone();
        });
    }

    /// Whether the user did something in its document ([`Node::used`]).
    pub fn set_used(&self, used: bool) {
        if self.read(|n| n.used) != Some(used) {
            self.update(|n| n.used = used);
        }
    }

    /// The user did something in a document around this one.
    pub fn used_around(&self) -> bool {
        line(&self.group.lock(), self.id).skip(1).any(|n| n.used)
    }

    /// The tab goes to a document of `origin` with the policy `policy`: if
    /// that ends its connections, the place it has from now on. `initial`: it
    /// shows the empty document it opened with.
    pub fn follow_policy(
        &self,
        policy: OpenerPolicy,
        origin: &Origin,
        initial: bool,
    ) -> Option<Place> {
        let mut nodes = self.group.lock();
        let at = nodes.iter().position(|n| n.id == self.id)?;
        let node = &mut nodes[at];
        let keeps = node.policy.keeps(&node.origin, policy, origin, initial);
        node.policy = policy;
        let opened = node.opener.is_some();
        if keeps || (!opened && nodes.iter().all(|n| self.within(n, &nodes))) {
            return None;
        }
        let mut node = nodes.remove(at);
        self.group.tell(&nodes, self.id);
        drop(nodes);
        node.opener = None;
        node.seated = None;
        node.name.clear();
        node.id = next_id();
        Some(Place::new(Arc::clone(&self.tab), node, Arc::default()))
    }

    /// `n` belongs to the tab of this place.
    fn within(&self, n: &Node, nodes: &[Node]) -> bool {
        line(nodes, n.id).any(|n| n.id == self.id)
    }

    /// The document that arrives is one of `origin`. If another thread has the
    /// documents of that origin, or none has and it must not `stay` on this
    /// one, a place there.
    pub fn claim(&self, origin: &Origin, stay: bool) -> Option<Reservation> {
        let mut nodes = self.group.lock();
        let at = nodes.iter().position(|n| n.id == self.id)?;
        let theirs = Some(origin);
        if nodes[at].seated.as_ref() == theirs {
            return None;
        }
        let own = nodes[at].host.clone();
        let taken = nodes
            .iter()
            .find(|n| n.id != self.id && n.seated.as_ref() == theirs)
            .map(|n| n.host.clone());
        nodes[at].seated = theirs.cloned();
        let there = match taken {
            Some(host) if host == own => return None,
            Some(host) => host.reserve(),
            None if stay => return None,
            None => None,
        };
        // (A thread for it starts: whoever looks for this origin next finds
        // it.)
        let there = there.unwrap_or_else(HostLink::fresh);
        nodes[at].host = there.link().clone();
        Some(there)
    }

    /// Another engine has the browsing context now.
    pub fn left(&self) -> bool {
        self.read(|n| n.seat != self.seat).unwrap_or(false)
    }

    /// The tab is discarded: if other windows know this one, it stays known.
    pub fn sleep(&self) -> Option<Sleeper> {
        let (engine, host) = {
            let nodes = self.group.lock();
            if nodes.iter().all(|n| Arc::ptr_eq(&n.tab, &self.tab)) {
                return None;
            }
            let own = node(&nodes, self.id).filter(|n| n.parent.is_none())?;
            (own.engine.clone(), own.host.clone())
        };
        let place = self.succeed(engine, host);
        place.update(|n| n.seated = None);
        Some(Sleeper(place))
    }

    /// The contexts in the frames of this document, of `origin`, that show
    /// one of that origin with one of another in between. (They are on this
    /// thread.)
    pub fn beyond_foreign(&self, origin: &Origin) -> Vec<u32> {
        let nodes = self.group.lock();
        let beyond = |n: &&Node| {
            let mut around = line(&nodes, n.id).skip(1);
            let foreign = around
                .by_ref()
                .take_while(|n| n.id != self.id)
                .any(|n| n.origin != *origin);
            n.id != self.id && n.origin == *origin && foreign && self.within(n, &nodes)
        };
        nodes.iter().filter(beyond).map(|n| n.id).collect()
    }

    /// The user's gesture is used up for every document of the tab.
    pub fn use_gesture(&self) {
        let used = &self.tab.gesture_used;
        *used.lock().unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
    }

    pub fn gesture_used(&self, at: Instant) -> bool {
        let used = &self.tab.gesture_used;
        let used = *used.lock().unwrap_or_else(PoisonError::into_inner);
        used.is_some_and(|used| used >= at)
    }

    /// Where the browser's window is.
    pub fn window(&self) -> WindowPlace {
        *(self.tab.window.lock()).unwrap_or_else(PoisonError::into_inner)
    }

    pub fn set_window(&self, place: WindowPlace) {
        *(self.tab.window.lock()).unwrap_or_else(PoisonError::into_inner) = place;
    }

    /// The frame `id` is at `corner` of this viewport.
    pub fn set_corner(&self, id: u32, corner: Point) {
        let mut nodes = self.group.lock();
        if let Some(n) = nodes.iter_mut().find(|n| n.id == id)
            && n.corner != corner
        {
            n.corner = corner;
            self.group.tell(&nodes, id);
        }
    }

    /// Where this viewport is in the tab's.
    pub fn corner(&self) -> Point {
        let nodes = self.group.lock();
        line(&nodes, self.id).fold(Point::ZERO, |at, n| {
            Point::new(at.x + n.corner.x, at.y + n.corner.y)
        })
    }

    /// The engine ends.
    pub fn leave(&self) {
        let own = |n: &Node| n.id == self.id && n.seat == self.seat;
        let window = {
            let mut nodes = self.group.lock();
            let window = nodes.iter().any(|n| own(n) && n.parent.is_none());
            let before = nodes.len();
            nodes.retain(|n| !own(n));
            if nodes.len() < before {
                self.group.tell(&nodes, self.id);
            }
            window
        };
        if window {
            self.tell_windows();
        }
    }

    /// The other windows here learn that this one's document is gone: its
    /// whole realm may be garbage of theirs.
    pub fn tell_windows(&self) {
        let nodes = self.group.lock();
        for n in nodes
            .iter()
            .filter(|n| n.parent.is_none() && n.id != self.id)
        {
            n.engine.send(EngineCommand::WindowLeft);
        }
    }

    pub fn send(&self, to: u32, command: EngineCommand) {
        // (With the list locked: an engine that hands its context on has got
        // everything meant for it by then.)
        if let Some(node) = node(&self.group.lock(), to) {
            node.engine.send(command);
        }
    }

    /// Whether the developer tools look at the tab.
    pub fn inspected(&self) -> bool {
        self.tab.line.on()
    }

    pub fn line(&self) -> Arc<Line> {
        Arc::clone(&self.tab.line)
    }

    pub fn parent(&self) -> Option<u32> {
        self.read(|n| n.parent).flatten()
    }

    /// Send `command` to every other engine of the tab.
    pub fn tell_all(&self, command: &EngineCommand) {
        for n in self.group.lock().iter() {
            if Arc::ptr_eq(&n.tab, &self.tab) && n.id != self.id {
                n.engine.send(command.clone());
            }
        }
    }

    /// The tab's `sessionStorage`, whichever document it is for.
    pub fn session_storage(&self) -> SessionStorage {
        let storage = &self.tab.session_storage;
        storage
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn set_session_storage(&self, storage: SessionStorage) {
        let own = &self.tab.session_storage;
        *own.lock().unwrap_or_else(PoisonError::into_inner) = storage;
    }

    pub fn history_length(&self) -> u32 {
        self.tab.length.load(Ordering::Relaxed)
    }

    pub fn set_history_length(&self, length: u32) {
        self.tab.length.store(length, Ordering::Relaxed);
        self.update(|_| ());
    }

    /// This frame went on `from` one place `to` another.
    pub fn pushed(&self, from: FramePoint, to: FramePoint) {
        let (from, to) = (Box::new(from), Box::new(to));
        let frame = self.id;
        if let Some(top) = self.top() {
            self.send(top, EngineCommand::FramePushed { frame, from, to });
        }
    }

    /// Have the frame `id` show `point` again.
    pub fn show(&self, id: u32, point: &FramePoint) {
        self.send(id, EngineCommand::Revisit(Box::new(point.clone())));
    }

    pub fn is_frame(&self) -> bool {
        self.read(|n| n.parent.is_some()).unwrap_or(false)
    }

    /// The tab's own context.
    fn top(&self) -> Option<u32> {
        top(&self.group.lock(), self.id).map(|n| n.id)
    }

    /// The origin and policy of the tab's own document.
    pub fn top_policy(&self) -> Option<(Origin, OpenerPolicy)> {
        top(&self.group.lock(), self.id).map(|n| (n.origin.clone(), n.policy))
    }

    /// The frames `ids` of this document, in tree order.
    pub fn order_frames(&self, ids: &[u32]) {
        let mut nodes = self.group.lock();
        let own = |n: &Node| ids.contains(&n.id);
        if nodes
            .iter()
            .filter(|n| own(n))
            .map(|n| n.id)
            .eq(ids.iter().copied())
        {
            return;
        }
        let places: Vec<usize> = (0..nodes.len()).filter(|&i| own(&nodes[i])).collect();
        for (&place, id) in places.iter().zip(ids) {
            if let Some(now) = nodes.iter().position(|n| n.id == *id) {
                nodes.swap(place, now);
            }
        }
    }

    pub fn info(&self, id: u32) -> Option<ContextInfo> {
        let nodes = self.group.lock();
        if line(&nodes, id).any(|n| n.closed && !self.leaves(&nodes, n)) {
            return None;
        }
        let own = node(&nodes, id)?;
        let there = |id: &u32| !closed(&nodes, *id);
        let frames = nodes.iter().filter(|n| n.parent == Some(id) && !n.closed);
        Some(ContextInfo {
            parent: own.parent,
            top: top(&nodes, id)?.id,
            opener: own.opener.filter(there),
            frames: frames.map(|n| (n.id, n.name.clone())).collect(),
        })
    }

    /// Whether `n`, which is closed, still has everything for this document: a
    /// window that closes does until its documents have been told, and so does
    /// a frame around this document that another thread took out. Its scripts
    /// run until that is heard here, and expect to have a parent.
    fn leaves(&self, nodes: &[Node], n: &Node) -> bool {
        match n.parent {
            None => Arc::ptr_eq(&n.tab, &self.tab),
            Some(parent) => {
                node(nodes, parent).is_none_or(|parent| parent.host != n.host)
                    && line(nodes, self.id).any(|around| around.id == n.id)
            }
        }
    }

    pub fn closed(&self, id: u32) -> bool {
        closed(&self.group.lock(), id)
    }

    pub fn disown_opener(&self) {
        self.update(|n| n.opener = None);
    }

    /// The frame `id` has left its document.
    pub fn detach(&self, id: u32) {
        let mut nodes = self.group.lock();
        if let Some(node) = nodes.iter_mut().find(|n| n.id == id) {
            node.closed = true;
            self.group.tell(&nodes, id);
        }
    }

    /// Whether script of this document may close the window `id`; the error
    /// is for the console.
    pub fn may_close(&self, id: u32, origin: &Origin, sandbox: Sandbox) -> Result<(), String> {
        if self
            .may_navigate(id, None, origin, sandbox, false, true)
            .is_err()
        {
            return Err(String::new());
        }
        let nodes = self.group.lock();
        match node(&nodes, id) {
            Some(n) if n.parent.is_some() => Err(String::new()),
            Some(n) if n.opened || n.tab.length.load(Ordering::Relaxed) <= 1 => Ok(()),
            Some(_) => {
                Err("Scripts may close only the windows that were opened by them.".to_owned())
            }
            None => Err(String::new()),
        }
    }

    /// The window `id` closes; `asked`: its page has agreed.
    pub fn close(&self, id: u32, asked: bool) {
        let window = {
            let mut nodes = self.group.lock();
            let Some(node) = nodes.iter_mut().find(|n| n.id == id && !n.closed) else {
                return;
            };
            node.closed = true;
            let window = (Arc::clone(&node.tab), node.engine.clone());
            self.group.tell(&nodes, id);
            window
        };
        if asked {
            window.0.out.emit(EngineEvent::CloseWindow);
        } else {
            window.1.send(EngineCommand::CloseWindow);
        }
    }

    /// The page objected to being closed.
    pub fn stay_open(&self) {
        self.update(|n| n.closed = false);
    }

    /// The context `id` runs on one of `hosts`.
    pub fn on_any(&self, id: u32, hosts: &[HostLink]) -> bool {
        node(&self.group.lock(), id).is_some_and(|n| hosts.contains(&n.host))
    }

    /// The contexts on `host` below this one with a foreign one in between.
    pub fn below(&self, host: &HostLink) -> Vec<u32> {
        let nodes = self.group.lock();
        let inside = |n: &&Node| {
            let mut between = line(&nodes, n.id).skip(1);
            let foreign = |n: &Node| n.id != self.id && n.host != *host;
            n.id != self.id
                && n.host == *host
                && between
                    .by_ref()
                    .take_while(|n| n.id != self.id)
                    .any(foreign)
                && line(&nodes, n.id).any(|n| n.id == self.id)
        };
        nodes.iter().filter(inside).map(|n| n.id).collect()
    }

    /// Bring the window `id` to the front; `acted`: the user has just used
    /// this document. A window's opener always may.
    pub fn focus(&self, id: u32, acted: bool) {
        let nodes = self.group.lock();
        if let Some(node) = node(&nodes, id)
            && node.parent.is_none()
            && (acted || node.opener == Some(self.id))
        {
            node.tab.out.emit(EngineEvent::FocusWindow);
        }
    }

    /// HTML "rules for choosing a navigable": this context, its descendants,
    /// the whole tab, then the windows connected with it.
    pub fn find(&self, target: &str) -> Found {
        let nodes = self.group.lock();
        let here = |id: u32| {
            if id == self.id {
                Found::Here
            } else {
                Found::Context(id)
            }
        };
        let is = |keyword: &str| target.eq_ignore_ascii_case(keyword);
        if target.is_empty() || is("_self") {
            return Found::Here;
        }
        if is("_blank") {
            return Found::Nowhere;
        }
        if is("_parent") {
            return here(line(&nodes, self.id).nth(1).map_or(self.id, |n| n.id));
        }
        let own_top = top(&nodes, self.id).map_or(self.id, |n| n.id);
        if is("_top") {
            return here(own_top);
        }
        let named = |n: &&Node| n.name == target && !closed(&nodes, n.id);
        let below = |n: &&Node| line(&nodes, n.id).any(|a| a.id == self.id);
        let in_tab = |n: &&Node| Arc::ptr_eq(&n.tab, &self.tab);
        let all = || nodes.iter().filter(named);
        all()
            .find(below)
            .or_else(|| all().find(in_tab))
            .or_else(|| all().next())
            .map_or(Found::Nowhere, |n| here(n.id))
    }

    /// Whether a document of `origin` here, restricted by `sandbox`, may
    /// navigate the context `to` to `url`; the error is for the console.
    /// `active`: the user is clicking right now, `touched`: ever did.
    pub fn may_navigate(
        &self,
        to: u32,
        url: Option<&Url>,
        origin: &Origin,
        sandbox: Sandbox,
        active: bool,
        touched: bool,
    ) -> Result<(), String> {
        let nodes = self.group.lock();
        let (Some(target), Some(own)) = (node(&nodes, to), node(&nodes, self.id)) else {
            return Err(String::new());
        };
        let refuse = |why: &str| {
            Err(format!(
                "Unsafe attempt to initiate navigation for frame with URL '{}' from frame with URL '{}'. {why}",
                target.url, own.url
            ))
        };
        let own_top = top(&nodes, self.id).map(|n| n.id) == Some(to);
        // (Any `sandbox` restricts navigation to the frame's own subtree and
        // the windows it opened.)
        if sandbox != Sandbox::NONE && to != self.id {
            // (Chromium's console says nothing about opaque origins.)
            let refuse = |why: &str| {
                if sandbox.contains(Sandbox::ORIGIN) {
                    Err(String::new())
                } else {
                    refuse(why)
                }
            };
            if own_top {
                if sandbox.contains(Sandbox::TOP_NAVIGATION | Sandbox::TOP_NAVIGATION_BY_USER) {
                    return refuse(
                        "The frame attempting navigation of the top-level window is sandboxed, but the flag of 'allow-top-navigation' or 'allow-top-navigation-by-user-activation' is not set.",
                    );
                }
                if sandbox.contains(Sandbox::TOP_NAVIGATION) && !active {
                    return refuse(
                        "The frame attempting navigation of the top-level window is sandboxed with the 'allow-top-navigation-by-user-activation' flag, but has no user activation (aka gesture). See https://www.chromestatus.com/feature/5629582019395584.",
                    );
                }
                return Ok(());
            }
            if target.parent.is_none() {
                if sandbox.contains(Sandbox::POPUPS_INHERIT)
                    && (sandbox.contains(Sandbox::POPUPS) || target.opener != Some(self.id))
                {
                    return refuse(
                        "The frame attempting navigation is sandboxed and is trying to navigate a popup, but is not the popup's opener and is not set to propagate sandboxing to popups.",
                    );
                }
            } else if !line(&nodes, to).any(|n| n.id == self.id) {
                return refuse(
                    "The frame attempting navigation is sandboxed, and is therefore disallowed from navigating its ancestors.",
                );
            }
        }
        // Whoever could script an ancestor of the target could do it anyway.
        let scripts = |id: u32| line(&nodes, id).any(|n| n.origin == *origin || n.id == self.id);
        if scripts(to) {
            return Ok(());
        }
        if target.parent.is_none()
            && !own_top
            && (own.opener == Some(to) || target.opener.is_some_and(scripts))
        {
            return Ok(());
        }
        if !own_top {
            return refuse(
                "The frame attempting navigation is neither same-origin with the target, nor is it the target's parent or opener.",
            );
        }
        let same_site = url.is_some_and(|url| {
            url.domain().is_some()
                && url.scheme() == target.url.scheme()
                && site::same_site(&url.origin(), &target.origin)
        });
        if touched || same_site {
            return Ok(());
        }
        refuse(
            "The frame attempting navigation is targeting its top-level window, but is neither same-origin with its target nor has it received a user gesture. See https://www.chromestatus.com/feature/5851021045661696.",
        )
    }

    /// Have the context `to` load `url` (`replace`: in its current entry).
    pub fn navigate(
        &self,
        to: u32,
        url: Url,
        post: Option<Arc<PostData>>,
        initiator: Initiator,
        replace: bool,
    ) {
        // (A `javascript:` URL replaces nothing: it runs in the document
        // there, if the initiator may.)
        if url.scheme() != "javascript" {
            let tab = {
                let nodes = self.group.lock();
                let tab = node(&nodes, to).filter(|n| n.parent.is_none());
                tab.map(|n| Arc::clone(&n.tab))
            };
            if let Some(tab) = tab {
                tab.out.emit(EngineEvent::OpenUrl {
                    url,
                    disposition: match replace {
                        true => Disposition::CurrentTabReplace,
                        false => Disposition::CurrentTab,
                    },
                    post,
                    initiator,
                });
                return;
            }
        }
        self.send(
            to,
            EngineCommand::Navigate {
                url,
                kind: LoadKind::Normal,
                post,
                initiator,
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use lumen_common::msg::{EventSink, TabId};

    use super::*;

    struct Nobody;

    impl EventSink for Nobody {
        fn send(&self, _: TabId, _: EngineEvent) {}
    }

    fn origin(s: &str) -> Origin {
        Url::parse(s).unwrap().origin()
    }

    fn waker() -> Waker {
        Waker::new(mpsc::channel().0, None)
    }

    fn thread() -> HostLink {
        HostLink::fresh().link().clone()
    }

    fn outbox() -> Outbox {
        Outbox::new(Arc::new(Nobody), TabId(1))
    }

    fn frame(parent: &Place, name: &str, url: &str) -> Place {
        let place = parent.of_frame(name, Origin::new_opaque(), waker(), thread());
        place.set_document(&Url::parse(url).unwrap(), &origin(url));
        place
    }

    fn tab(url: &str) -> Place {
        let place = Place::of_tab(outbox(), waker(), thread());
        place.set_document(&Url::parse(url).unwrap(), &origin(url));
        place
    }

    fn window(opener: &Place, name: &str, url: &str) -> Place {
        let place = opener.of_window(name, outbox(), waker(), thread(), Origin::new_opaque());
        place.set_document(&Url::parse(url).unwrap(), &origin(url));
        place
    }

    #[test]
    fn names_are_looked_up_below_first() {
        let top = tab("https://a.test/");
        let left = frame(&top, "left", "https://b.test/");
        let twin = frame(&top, "deep", "https://b.test/");
        let deep = frame(&left, "deep", "https://b.test/");
        assert_eq!(left.find("deep"), Found::Context(deep.id), "its own first");
        assert_eq!(top.find("deep"), Found::Context(twin.id));
        assert_eq!(deep.find("left"), Found::Context(left.id));
        assert_eq!(left.find("left"), Found::Here);
        assert_eq!(deep.find("_PARENT"), Found::Context(left.id));
        assert_eq!(deep.find("_top"), Found::Context(top.id));
        assert_eq!(top.find("_top"), Found::Here);
        assert_eq!(top.find("_parent"), Found::Here);
        assert_eq!(top.find("Left"), Found::Nowhere, "names have case");
        deep.set_name("other");
        assert_eq!(top.find("other"), Found::Context(deep.id));
        // Windows are found from each other, one's own tab first.
        let popup = window(&deep, "other", "https://a.test/");
        assert_eq!(top.find("other"), Found::Context(deep.id));
        assert_eq!(popup.find("other"), Found::Here);
        assert_eq!(popup.find("left"), Found::Context(left.id));
        assert_eq!(popup.find("_top"), Found::Here);
        deep.leave();
        assert_eq!(top.find("other"), Found::Context(popup.id));
        popup.leave();
        assert_eq!(top.find("other"), Found::Nowhere);
    }

    #[test]
    fn who_may_navigate_whom() {
        let top = tab("https://a.test/");
        let left = frame(&top, "left", "https://b.test/");
        let right = frame(&top, "right", "https://c.test/");
        let deep = frame(&right, "deep", "https://b.test/x");
        let to = Url::parse("https://elsewhere.test/").unwrap();
        let may = |from: &Place, target: &Place, sandbox, active, touched| {
            let own = from.read(|n| n.origin.clone()).unwrap();
            from.may_navigate(target.id, Some(&to), &own, sandbox, active, touched)
                .is_ok()
        };
        let free = Sandbox::NONE;
        assert!(may(&top, &deep, free, false, false), "every descendant");
        assert!(may(&left, &deep, free, false, false), "own origin");
        assert!(!may(&left, &right, free, true, true));
        assert!(!may(&deep, &right, free, true, true), "a foreign parent");
        assert!(
            !may(&left, &top, free, false, false),
            "frame busting needs the user"
        );
        assert!(may(&left, &top, free, false, true));
        let own_top = Url::parse("https://www.a.test/").unwrap();
        assert!(
            left.may_navigate(
                top.id,
                Some(&own_top),
                &origin("https://b.test/"),
                free,
                false,
                false
            )
            .is_ok(),
            "within the tab's site"
        );
        let sandbox = Sandbox::parse;
        assert!(!may(&left, &top, sandbox("allow-scripts"), true, true));
        assert!(may(
            &left,
            &top,
            sandbox("allow-top-navigation"),
            false,
            false
        ));
        let by_user = sandbox("allow-top-navigation-by-user-activation");
        assert!(!may(&left, &top, by_user, false, true) && may(&left, &top, by_user, true, true));
        assert!(!may(&left, &deep, sandbox("allow-same-origin"), true, true));
        assert!(may(&right, &deep, sandbox(""), false, false));
        // A window: its opener, and whoever could script that one; it may
        // navigate its opener's tab.
        let popup = window(&left, "", "https://d.test/");
        assert!(may(&left, &popup, free, false, false));
        assert!(may(&top, &popup, free, false, false), "around the opener");
        assert!(!may(&right, &popup, free, true, true));
        assert!(!may(&popup, &right, free, true, true));
        let other = window(&top, "", "https://d.test/");
        assert!(may(&other, &top, free, false, false));
        let popups = sandbox("allow-popups");
        assert!(may(&left, &popup, popups, false, false));
        assert!(!may(&left, &other, popups, true, true), "not its own");
    }

    #[test]
    fn opener_policies_cut_as_specified() {
        use OpenerPolicy::*;
        let (a, b) = (origin("https://a.test/"), origin("https://b.test/"));
        for own in [UnsafeNone, SameOrigin, AllowPopups, NoopenerAllowPopups] {
            for next in [UnsafeNone, SameOrigin, AllowPopups, NoopenerAllowPopups] {
                for to in [&a, &b] {
                    // (Measured: `coop*` in tests/popups/windows/chromium.txt.)
                    let keeps = match (own, next) {
                        (_, NoopenerAllowPopups) => false,
                        (UnsafeNone | AllowPopups | NoopenerAllowPopups, UnsafeNone) => true,
                        (own, next) => own == next && *to == a,
                    };
                    let what = format!("{own:?} opens {next:?}, {}", *to == a);
                    assert_eq!(own.keeps(&a, next, to, true), keeps, "{what}");
                }
            }
        }
        assert!(NoopenerAllowPopups.keeps(&a, NoopenerAllowPopups, &a, false));
        assert!(!AllowPopups.keeps(&a, UnsafeNone, &a, false));
    }

    #[test]
    fn a_policy_cuts_both_ways() {
        let top = tab("https://a.test/");
        let popup = window(&top, "p", "https://a.test/");
        let inner = window(&popup, "", "https://a.test/");
        let a = origin("https://a.test/");
        assert!(
            popup
                .follow_policy(OpenerPolicy::UnsafeNone, &a, true)
                .is_none()
        );
        let cut = popup
            .follow_policy(OpenerPolicy::SameOrigin, &a, false)
            .unwrap();
        assert!(top.closed(popup.id));
        assert_eq!(cut.info(cut.id).unwrap().opener, None);
        assert_eq!(inner.info(inner.id).unwrap().opener, None);
        assert!(cut.closed(top.id));
        // Alone, there is nothing to cut.
        assert!(
            cut.follow_policy(OpenerPolicy::UnsafeNone, &a, false)
                .is_none()
        );
    }

    #[test]
    fn an_origin_has_one_thread() {
        let (a, b) = (origin("https://a.test/"), origin("https://b.test/"));
        let top = tab("https://a.test/");
        assert!(top.claim(&a, true).is_none(), "alone it stays");
        let foreign = frame(&top, "", "https://b.test/");
        assert!(foreign.claim(&b, true).is_none());
        let back = frame(&foreign, "", "https://a.test/");
        let there = back.claim(&a, true).expect("moves to the top's thread");
        assert!(Some(there.link()) == top.read(|n| n.host.clone()).as_ref());
        // Two of one origin that arrive together.
        let c = origin("https://c.test/");
        let (one, two) = (
            frame(&top, "", "https://x.test/"),
            frame(&top, "", "https://x.test/"),
        );
        let first = one.claim(&c, false).expect("a new thread");
        let second = two.claim(&c, false).expect("the same one");
        assert!(first.link() == second.link());
        assert!(one.claim(&c, false).is_none(), "it is there");
    }

    /// Another thread took the frame out of its document: what runs in it
    /// before it hears of that has its parent still, all others miss it.
    #[test]
    fn a_removed_frame_keeps_its_parent_until_it_is_told() {
        let top = tab("https://a.test/");
        let left = frame(&top, "left", "https://b.test/");
        let host = top
            .group
            .lock()
            .iter()
            .find(|n| n.id == left.id)
            .unwrap()
            .host
            .clone();
        let inner = left.of_frame("inner", Origin::new_opaque(), waker(), host.clone());
        let beside = left.of_frame("beside", Origin::new_opaque(), waker(), host);
        top.detach(left.id);
        for place in [&left, &inner] {
            let info = place.info(place.id).unwrap();
            assert_eq!(info.top, top.id);
            assert_eq!(place.info(left.id).unwrap().parent, Some(top.id));
        }
        assert!(top.info(left.id).is_none() && top.info(inner.id).is_none());
        assert!(top.info(top.id).unwrap().frames.is_empty());
        // (A frame on the thread that removes it knows at once.)
        left.detach(beside.id);
        assert!(beside.info(beside.id).is_none());
        left.leave();
        assert!(left.info(left.id).is_none());
    }

    #[test]
    fn frames_are_listed_in_tree_order() {
        let top = tab("https://a.test/");
        let ids: Vec<u32> = ["x", "y", "z"]
            .iter()
            .map(|n| frame(&top, n, "https://b.test/").id)
            .collect();
        top.order_frames(&[ids[2], ids[0], ids[1]]);
        let names = |p: &Place| -> Vec<String> {
            let info = p.info(top.id).unwrap();
            info.frames.into_iter().map(|(_, name)| name).collect()
        };
        assert_eq!(names(&top), ["z", "x", "y"]);
        top.detach(ids[0]);
        assert_eq!(names(&top), ["z", "y"]);
        assert!(top.closed(ids[0]) && !top.closed(ids[1]));
    }
}
