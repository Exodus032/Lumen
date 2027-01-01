//! Process-wide hub for cross-realm messaging: `MessagePort`s (entangled
//! pairs, transferable across the page and workers) and `BroadcastChannel`
//! (same origin, across the page, its workers and other tabs).
//!
//! Realms (one `JsContext`, one worker) register a sink that puts an event
//! into their event loop's queue. A port's messages stay in the hub, in the
//! port's own queue: the loop only gets a note per message
//! ([`HubEvent::PortReady`]) once the port is started, and takes the message
//! when it runs the task ([`Hub::take`]). So a transferred port brings the
//! messages it has not delivered yet along, whichever realm it goes to, and
//! a realm that starts a port late misses nothing.
//!
//! A port that goes to another process ([`PortLinks`]) stays behind as well:
//! what comes to it is sent on over its link, as is its end. Over there the
//! other side of the link is the peer of a new port.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::{Arc, Mutex, Weak};

use lumen_common::script::{PortLinks, PortNews, PortWay, PostedMessage};

/// The origin a realm's shared state (`BroadcastChannel`, CacheStorage,
/// IndexedDB) is keyed by. Every opaque origin serializes to `"null"`, so
/// each opaque document or `data:` worker gets a key of its own: unrelated
/// `data:` pages must not reach each other's state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OriginKey {
    key: String,
    opaque: bool,
}

impl OriginKey {
    /// A tuple origin (or `file://`), by its serialization.
    pub fn tuple(origin: String) -> OriginKey {
        OriginKey {
            key: origin,
            opaque: false,
        }
    }

    /// The one `file:` documents share.
    pub fn local_files() -> OriginKey {
        OriginKey::tuple("file://".to_owned())
    }

    /// The key of `origin`; that of an opaque one is equal only for its
    /// clones.
    pub fn of(origin: &lumen_common::Origin) -> OriginKey {
        if origin.is_tuple() {
            return OriginKey::tuple(origin.ascii_serialization());
        }
        // (The identity of an opaque origin shows only in its hash.)
        let mut id = std::hash::DefaultHasher::new();
        std::hash::Hash::hash(origin, &mut id);
        OriginKey {
            key: format!("null:{:x}", std::hash::Hasher::finish(&id)),
            opaque: true,
        }
    }

    /// A new opaque origin.
    pub fn opaque() -> OriginKey {
        OriginKey::of(&lumen_common::Origin::new_opaque())
    }

    pub fn as_str(&self) -> &str {
        &self.key
    }

    /// The origin persistent storage may use; `None` = opaque, no storage.
    pub fn storage(&self) -> Option<&str> {
        (!self.opaque).then_some(self.key.as_str())
    }
}

/// The serialization of the origin behind a subscription key
/// (`MessageEvent.origin`).
fn serialized_origin(key: &str) -> &str {
    if key.starts_with("null:") || key == "file://" {
        "null"
    } else {
        key
    }
}

/// One event delivered to a realm.
#[derive(Clone, Debug)]
pub(crate) enum HubEvent {
    /// A started `port` has a message to take ([`Hub::take`]).
    PortReady { port: u64 },
    /// The other end of a started `port` is gone and everything it sent was
    /// announced: nothing will arrive any more.
    PortDone { port: u64 },
    /// Broadcast channel `sub` received `wire`.
    Broadcast {
        sub: u64,
        wire: String,
        origin: String,
    },
    /// `localStorage` of the realm's origin, or its tab's `sessionStorage`
    /// (`session`), changed in another document (`key: None` = cleared).
    Storage {
        session: bool,
        key: Option<String>,
        old: Option<String>,
        new: Option<String>,
        url: String,
    },
    /// Permission decisions of the realm's origin may have changed;
    /// `dismissed`: that prompt was closed unanswered (see
    /// `lumen_common::permissions::SiteEvent`).
    Permission { dismissed: Option<u64> },
    /// A WebGL context of the realm was lost to a newer one of its tab.
    WebGlEvicted,
    /// A picture of the graphics card reached a canvas of the realm.
    WebGlShown,
    /// Loops that draw WebGL may run sooner than they were told.
    WebGlPace,
    /// Media track `id` was muted, unmuted or ended by its source.
    Track { id: u32 },
    /// What codec `id` reports.
    Codec {
        id: u32,
        event: crate::codecs::Delivery,
    },
    /// Reader `id` of a media track has something, or the track is over.
    TrackData { id: u32 },
    /// The media devices changed.
    MediaDevices,
    /// What recording `id` reports.
    Recorder {
        id: u32,
        event: lumen_common::media::RecorderEvent,
    },
    /// Notification `id` was clicked (`click: true`) or closed.
    NotificationEvent { id: u64, click: bool },
    /// A platform answer for this realm (`permissions.rs`): a position
    /// fix, the device list or the clipboard text for request `request`.
    Platform {
        request: u32,
        answer: crate::permissions::PlatformAnswer,
    },
}

/// The channel permission changes and notification events of an origin
/// go to (one subscription per document realm that asked).
pub(crate) const PERMISSION_CHANNEL: &str = "\0permission";

/// The channel `localStorage` change subscriptions use (one per document
/// realm). It shares the group map with `BroadcastChannel` names; the NUL
/// keeps pages from picking it by accident.
pub(crate) const STORAGE_CHANNEL: &str = "\0storage";

/// Puts an event into a realm's event loop queue and wakes the loop. Called
/// with the hub locked: it must not call back into the hub.
pub(crate) type RealmSink = Arc<dyn Fn(HubEvent) + Send + Sync>;

/// Names one thing in transit between realms (a port, a canvas surface). It
/// travels in the message, and whoever shows it gets the thing, once: 128
/// random bits, since the hub serves every tab and nothing else tells the
/// receiver from a page that guesses.
pub(crate) fn ticket() -> String {
    crate::natives::random_bytes(TICKET_LEN / 2)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Characters of a [`ticket`] (`TICKET` in messaging.js).
const TICKET_LEN: usize = 32;

/// A packed message (`pack` in messaging.js) on its way, with what it
/// transfers: dropping it closes whatever nobody claimed, so a message for a
/// window that is gone or has another origin leaves nothing behind.
#[derive(Debug)]
pub(crate) struct Parcel {
    text: String,
    hub: Weak<Hub>,
    tickets: Vec<String>,
}

impl Parcel {
    pub fn new(hub: &Arc<Hub>, text: String) -> Parcel {
        Parcel {
            tickets: tickets_of(&text),
            text,
            hub: Arc::downgrade(hub),
        }
    }

    /// Only what the message `text` transfers; `None`: nothing.
    pub fn cargo(hub: &Arc<Hub>, text: &str) -> Option<Parcel> {
        let tickets = tickets_of(text);
        (!tickets.is_empty()).then(|| Parcel {
            text: String::new(),
            hub: Arc::downgrade(hub),
            tickets,
        })
    }

    /// A lone port: `realm` gives `port` away.
    pub fn port(hub: &Arc<Hub>, realm: u64, port: u64) -> Parcel {
        let ticket = ticket();
        hub.move_port(realm, port, ticket.clone());
        Parcel {
            text: ticket.clone(),
            hub: Arc::downgrade(hub),
            tickets: vec![ticket],
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    fn unload(mut self) -> Vec<String> {
        std::mem::take(&mut self.tickets)
    }
}

/// The tickets of a packed message: `P`, those of its ports, `|`, its other
/// ones, `;`, the data.
fn tickets_of(text: &str) -> Vec<String> {
    let head = text.strip_prefix('P').and_then(|t| t.split_once(';'));
    head.map_or("", |(head, _)| head)
        .split('|')
        .flat_map(|list| list.as_bytes().chunks_exact(TICKET_LEN))
        .map(|t| String::from_utf8_lossy(t).into_owned())
        .collect()
}

impl Drop for Parcel {
    fn drop(&mut self) {
        let tickets = std::mem::take(&mut self.tickets);
        if tickets.is_empty() {
            return;
        }
        match self.hub.upgrade() {
            Some(hub) => hub.discard(tickets),
            None => tickets.iter().for_each(|t| crate::canvas::discard(t)),
        }
    }
}

struct Port {
    peer: u64,
    /// Owning realm; `None` while a transfer is in flight.
    owner: Option<u64>,
    /// `start()` was called (or `onmessage` set) since the port got its owner.
    started: bool,
    /// Messages (wire form) its owner has not taken yet, oldest first.
    queue: VecDeque<Parcel>,
    /// Its owner is in another process: the link that leads there.
    link: Option<String>,
}

impl Port {
    fn new(peer: u64, owner: Option<u64>) -> Port {
        Port {
            peer,
            owner,
            started: false,
            queue: VecDeque::new(),
            link: None,
        }
    }
}

/// Process-wide state behind [`Hub`]'s mutex.
#[derive(Default)]
struct State {
    realms: HashMap<u64, RealmSink>,
    ports: HashMap<u64, Port>,
    next_port: u64,
    next_realm: u64,
    /// Subscription id → (origin, name, realm).
    subs: HashMap<u64, (String, String, u64)>,
    groups: HashMap<(String, String), BTreeSet<u64>>,
    next_sub: u64,
    /// Ports without an owner, by the ticket that claims each.
    transit: HashMap<String, u64>,
    /// Ports whose owners are in other processes, by their links.
    links: HashMap<String, u64>,
    way: Option<PortWay>,
    /// Undeliverable messages, dropped once the lock is free.
    trash: Vec<Parcel>,
}

/// The hub shared by every script context of the process.
#[derive(Default)]
pub(crate) struct Hub {
    state: Mutex<State>,
    pub gl_tabs: crate::webgl::tabs::Tabs,
}

impl std::fmt::Debug for Hub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Hub { .. }")
    }
}

impl Hub {
    fn with<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        let (out, trash) = self.locked(f);
        if !trash.is_empty() {
            self.discard(trash.into_iter().flat_map(Parcel::unload).collect());
        }
        out
    }

    fn locked<R>(&self, f: impl FnOnce(&mut State) -> R) -> (R, Vec<Parcel>) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let out = f(&mut state);
        (out, std::mem::take(&mut state.trash))
    }

    /// Close what `tickets` name and nobody claimed, and what those ports
    /// had waiting. (A loop: ports can hold ports to any depth.)
    pub fn discard(&self, mut tickets: Vec<String>) {
        while !tickets.is_empty() {
            let ((), trash) = self.locked(|st| {
                tickets.retain(|ticket| match st.transit.remove(ticket) {
                    Some(port) => {
                        remove_port(st, port);
                        false
                    }
                    None => true,
                });
            });
            tickets.iter().for_each(|t| crate::canvas::discard(t));
            tickets = trash.into_iter().flat_map(Parcel::unload).collect();
        }
    }

    /// Tells `realm` that it lost a WebGL context.
    pub fn eviction_notice(self: &Arc<Hub>, realm: u64) -> Box<dyn Fn() + Send> {
        let hub = self.clone();
        Box::new(move || hub.send_to(realm, HubEvent::WebGlEvicted))
    }

    pub fn arrival_notice(self: &Arc<Hub>, realm: u64) -> Box<dyn Fn() + Send> {
        let hub = self.clone();
        Box::new(move || hub.send_to(realm, HubEvent::WebGlShown))
    }

    pub fn pace_notice(self: &Arc<Hub>, realm: u64) -> Box<dyn Fn() + Send> {
        let hub = self.clone();
        Box::new(move || hub.send_to(realm, HubEvent::WebGlPace))
    }

    /// Register a realm by its event sink; returns its id.
    pub fn register(&self, sink: RealmSink) -> u64 {
        self.with(|st| {
            st.next_realm = st.next_realm.wrapping_add(1).max(1);
            let id = st.next_realm;
            st.realms.insert(id, sink);
            id
        })
    }

    /// A realm is gone, and its ports and broadcast subscriptions with it.
    pub fn unregister(&self, realm: u64) {
        self.gl_tabs.leave(realm);
        self.with(|st| {
            st.realms.remove(&realm);
            let ports: Vec<u64> = st
                .ports
                .iter()
                .filter(|(_, p)| p.owner == Some(realm))
                .map(|(&id, _)| id)
                .collect();
            for id in ports {
                remove_port(st, id);
            }
            let subs: Vec<u64> = st
                .subs
                .iter()
                .filter(|(_, (_, _, r))| *r == realm)
                .map(|(&id, _)| id)
                .collect();
            for id in subs {
                drop_sub(st, id);
            }
        });
    }

    /// Create an entangled port pair owned by `realm`.
    pub fn pair(&self, realm: u64) -> (u64, u64) {
        self.with(|st| {
            let a = st.next_port + 1;
            let b = st.next_port + 2;
            st.next_port = b;
            st.ports.insert(a, Port::new(b, Some(realm)));
            st.ports.insert(b, Port::new(a, Some(realm)));
            (a, b)
        })
    }

    /// `port` (owned by `realm`) posts `wire` to its peer.
    pub fn post(&self, realm: u64, port: u64, wire: Parcel) {
        self.with(|st| {
            let Some(peer) = st
                .ports
                .get(&port)
                .filter(|p| p.owner == Some(realm))
                .map(|p| p.peer)
            else {
                st.trash.push(wire);
                return;
            };
            arrive(st, peer, wire);
        });
    }

    /// The next message of `port`, if `realm` (still) owns it: a note can
    /// outlive the port's transfer or `close()`.
    pub fn take(&self, realm: u64, port: u64) -> Option<Parcel> {
        self.with(|st| {
            let p = st.ports.get_mut(&port)?;
            if p.owner != Some(realm) || !p.started {
                return None;
            }
            p.queue.pop_front()
        })
    }

    /// Start delivering `port`'s messages to its owner `realm`.
    pub fn start_port(&self, realm: u64, port: u64) {
        self.with(|st| {
            let Some(p) = st.ports.get_mut(&port) else {
                return;
            };
            if p.owner != Some(realm) || std::mem::replace(&mut p.started, true) {
                return;
            }
            let (waiting, peer) = (p.queue.len(), p.peer);
            for _ in 0..waiting {
                send(st, realm, HubEvent::PortReady { port });
            }
            if !st.ports.contains_key(&peer) {
                send(st, realm, HubEvent::PortDone { port });
            }
        });
    }

    /// Move `port` out of `realm` (transfer) with its undelivered messages;
    /// whoever shows `ticket` binds it. `false`: the port is closed, or not
    /// this realm's to give.
    pub fn move_port(&self, realm: u64, port: u64, ticket: String) -> bool {
        self.with(|st| match st.ports.get_mut(&port) {
            Some(p) if p.owner == Some(realm) => {
                p.owner = None;
                p.started = false;
                st.transit.insert(ticket, port);
                true
            }
            _ => false,
        })
    }

    /// Give the port transferred under `ticket` to `realm`. `None`: it is
    /// closed or was claimed.
    pub fn bind_port(&self, realm: u64, ticket: &str) -> Option<u64> {
        self.with(|st| {
            let port = st.transit.remove(ticket)?;
            st.ports.get_mut(&port)?.owner = Some(realm);
            Some(port)
        })
    }

    /// Close `port`: its undelivered messages are dropped, what it sent
    /// still arrives.
    pub fn close_port(&self, realm: u64, port: u64) {
        self.with(|st| {
            if st.ports.get(&port).is_some_and(|p| p.owner == Some(realm)) {
                remove_port(st, port);
            }
        });
    }

    /// Subscribe a realm to `(origin, name)`; returns the subscription id.
    pub fn subscribe(&self, realm: u64, origin: String, name: String) -> u64 {
        self.with(|st| {
            st.next_sub = st.next_sub.wrapping_add(1).max(1);
            let id = st.next_sub;
            st.subs.insert(id, (origin.clone(), name.clone(), realm));
            st.groups.entry((origin, name)).or_default().insert(id);
            id
        })
    }

    /// `realm` leaves its subscription `sub`.
    pub fn unsubscribe(&self, realm: u64, sub: u64) {
        self.with(|st| {
            if st.subs.get(&sub).is_some_and(|s| s.2 == realm) {
                drop_sub(st, sub);
            }
        });
    }

    /// Post `wire` to every other subscriber of the channel of `realm`'s
    /// subscription `sub`.
    pub fn broadcast(&self, realm: u64, sub: u64, wire: String) {
        self.with(|st| {
            let Some((origin, name, _)) = st.subs.get(&sub).filter(|s| s.2 == realm).cloned()
            else {
                return;
            };
            let Some(group) = st.groups.get(&(origin.clone(), name)) else {
                return;
            };
            let targets: Vec<u64> = group.iter().copied().collect();
            for id in targets {
                if id == sub {
                    continue;
                }
                let Some((_, _, target_realm)) = st.subs.get(&id).cloned() else {
                    continue;
                };
                send(
                    st,
                    target_realm,
                    HubEvent::Broadcast {
                        sub: id,
                        wire: wire.clone(),
                        origin: serialized_origin(&origin).to_owned(),
                    },
                );
            }
        });
    }
}

impl Hub {
    /// Whether other subscriptions share `sub`'s channel.
    pub fn has_peers(&self, sub: u64) -> bool {
        self.with(|st| {
            let Some((origin, name, _)) = st.subs.get(&sub) else {
                return false;
            };
            st.groups
                .get(&(origin.clone(), name.clone()))
                .is_some_and(|g| g.iter().any(|&id| id != sub))
        })
    }

    /// Deliver `event` to every subscriber of `(origin, name)`.
    pub fn post_group(&self, origin: &str, name: &str, event: HubEvent) {
        self.with(|st| {
            let Some(group) = st.groups.get(&(origin.to_owned(), name.to_owned())) else {
                return;
            };
            let realms: Vec<u64> = group
                .iter()
                .filter_map(|id| st.subs.get(id).map(|s| s.2))
                .collect();
            for realm in realms {
                send(st, realm, event.clone());
            }
        });
    }

    /// Deliver `event` to `realm` (if it still exists) and wake it.
    pub fn send_to(&self, realm: u64, event: HubEvent) {
        self.with(|st| send(st, realm, event));
    }

    /// Send `event` to the realm of every other subscription of `sub`'s
    /// channel.
    pub fn post_peers(&self, sub: u64, event: HubEvent) {
        self.with(|st| {
            let Some((origin, name, _)) = st.subs.get(&sub).cloned() else {
                return;
            };
            let Some(group) = st.groups.get(&(origin, name)) else {
                return;
            };
            let realms: Vec<u64> = group
                .iter()
                .filter(|&&id| id != sub)
                .filter_map(|id| st.subs.get(id).map(|s| s.2))
                .collect();
            for realm in realms {
                send(st, realm, event.clone());
            }
        });
    }
}

fn drop_sub(st: &mut State, id: u64) {
    if let Some((origin, name, _)) = st.subs.remove(&id) {
        if let Some(group) = st.groups.get_mut(&(origin.clone(), name.clone())) {
            group.remove(&id);
        }
        if st
            .groups
            .get(&(origin.clone(), name.clone()))
            .is_some_and(BTreeSet::is_empty)
        {
            st.groups.remove(&(origin, name));
        }
    }
}

/// Drop `port`; a started peer hears that nothing more will come.
fn remove_port(st: &mut State, port: u64) {
    let Some(p) = st.ports.remove(&port) else {
        return;
    };
    st.trash.extend(p.queue);
    if let Some(link) = p.link {
        st.links.remove(&link);
    }
    let Some(peer) = st.ports.get(&p.peer) else {
        return;
    };
    if let Some(link) = peer.link.clone() {
        st.ports.remove(&p.peer);
        st.links.remove(&link);
        say(st, &link, PortNews::Closed);
    } else if let (true, Some(owner)) = (peer.started, peer.owner) {
        send(st, owner, HubEvent::PortDone { port: p.peer });
    }
}

/// `wire` comes to `port`.
fn arrive(st: &mut State, port: u64, wire: Parcel) {
    let Some(target) = st.ports.get_mut(&port) else {
        st.trash.push(wire);
        return;
    };
    if let Some(link) = target.link.clone() {
        return forward(st, Waiting::from([(link, Some(wire))]));
    }
    target.queue.push_back(wire);
    if let (true, Some(owner)) = (target.started, target.owner) {
        send(st, owner, HubEvent::PortReady { port });
    }
}

fn say(st: &State, link: &str, news: PortNews) {
    if let Some(way) = &st.way {
        way(link, news);
    }
}

/// What waits to be sent over a link: a message, or that link's end.
type Waiting = VecDeque<(String, Option<Parcel>)>;

/// Send what is `waiting`, and after it what waits at the ports it brings
/// along. (A loop: those can bring ports to any depth.)
fn forward(st: &mut State, mut waiting: Waiting) {
    while let Some((link, wire)) = waiting.pop_front() {
        let Some(mut wire) = wire else {
            if let Some(port) = st.links.remove(&link) {
                st.ports.remove(&port);
            }
            say(st, &link, PortNews::Closed);
            continue;
        };
        let text = std::mem::take(&mut wire.text);
        let links = leave(st, &mut wire.tickets, &mut waiting);
        let message = PostedMessage::linked(text, links);
        say(st, &link, PortNews::Message(message));
        // (What cannot leave the process ends here.)
        stays(&wire.tickets);
        st.trash.push(wire);
    }
}

/// Pictures of canvases, frames of films, shared memory and compiled modules
/// do not get to other processes.
fn stays(tickets: &[String]) {
    if !tickets.is_empty() {
        let number = tickets.len();
        eprintln!("lumen: {number} things in a message do not leave their process");
    }
}

/// The ports under `tickets` go to another process: their links. What their
/// peers have sent goes to `waiting`.
fn leave(st: &mut State, tickets: &mut Vec<String>, waiting: &mut Waiting) -> Vec<String> {
    let mut links = Vec::new();
    tickets.retain(|ticket| {
        let Some(port) = st.transit.remove(ticket) else {
            return true;
        };
        let Some(p) = st.ports.get_mut(&port) else {
            return true;
        };
        let peer = p.peer;
        let queue = std::mem::take(&mut p.queue);
        p.link = Some(ticket.clone());
        st.links.insert(ticket.clone(), port);
        links.push(ticket.clone());
        let sent = queue.into_iter().map(|wire| (ticket.clone(), Some(wire)));
        waiting.extend(sent);
        if !st.ports.contains_key(&peer) {
            waiting.push_back((ticket.clone(), None));
        }
        false
    });
    links
}

/// The ports that `message` brings from another process get a place here.
fn settle(st: &mut State, message: &PostedMessage) {
    let brought = tickets_of(message.json());
    for link in &message.links {
        let known = st.links.contains_key(link) || st.transit.contains_key(link);
        if known || !brought.contains(link) {
            continue;
        }
        let (port, end) = (st.next_port + 1, st.next_port + 2);
        st.next_port = end;
        st.ports.insert(port, Port::new(end, None));
        let far = Port {
            link: Some(link.clone()),
            ..Port::new(port, None)
        };
        st.ports.insert(end, far);
        st.transit.insert(link.clone(), port);
        st.links.insert(link.clone(), end);
    }
}

/// The hub for a browser with several processes. (What goes over the links is
/// sent with the hub locked: in the order it was posted.)
pub(crate) struct Links(pub Arc<Hub>);

impl PortLinks for Links {
    fn connect(&self, way: PortWay) {
        self.0.with(|st| st.way = Some(way));
    }

    fn ship(&self, message: PostedMessage, send: &mut dyn FnMut(PostedMessage)) {
        self.0.with(|st| {
            let mut waiting = Waiting::new();
            let mut tickets = tickets_of(message.json());
            let links = leave(st, &mut tickets, &mut waiting);
            stays(&tickets);
            send(PostedMessage::linked(message.json().to_owned(), links));
            forward(st, waiting);
        });
        // (Dropped with the lock free: what it carries beside ports ends.)
        drop(message);
    }

    fn land(&self, message: PostedMessage) -> PostedMessage {
        self.0.with(|st| settle(st, &message));
        let json = message.json().to_owned();
        let cargo = Parcel::cargo(&self.0, &json);
        PostedMessage::new(json, cargo.map(|c| Arc::new(c) as _))
    }

    fn told(&self, link: &str, news: PortNews) {
        self.0.with(|st| {
            let Some(&end) = st.links.get(link) else {
                return;
            };
            match news {
                PortNews::Closed => remove_port(st, end),
                PortNews::Message(message) => {
                    settle(st, &message);
                    if let Some(port) = st.ports.get(&end).map(|p| p.peer) {
                        arrive(st, port, Parcel::new(&self.0, message.json().to_owned()));
                    }
                }
            }
        });
    }
}

fn send(st: &State, realm: u64, event: HubEvent) {
    if let Some(sink) = st.realms.get(&realm) {
        sink(event);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{Receiver, channel};

    fn realm(hub: &Hub) -> (u64, Receiver<HubEvent>) {
        let (tx, rx) = channel();
        let id = hub.register(Arc::new(move |event| {
            let _ = tx.send(event);
        }));
        (id, rx)
    }

    /// What `realm`'s loop delivers for the notes received so far.
    fn deliver(hub: &Hub, (realm, rx): &(u64, Receiver<HubEvent>)) -> Vec<(u64, String)> {
        rx.try_iter()
            .filter_map(|event| match event {
                HubEvent::PortReady { port } => {
                    hub.take(*realm, port).map(|w| (port, w.text().to_owned()))
                }
                HubEvent::PortDone { port } => Some((port, "done".into())),
                other => panic!("unexpected {other:?}"),
            })
            .collect()
    }

    fn post(hub: &Arc<Hub>, realm: u64, port: u64, text: &str) {
        hub.post(realm, port, Parcel::new(hub, text.to_owned()));
    }

    #[test]
    fn messages_wait_for_start_and_follow_a_transfer() {
        let hub = Arc::new(Hub::default());
        let (a, b) = (realm(&hub), realm(&hub));
        let (p, q) = hub.pair(a.0);
        post(&hub, a.0, p, "1");
        assert_eq!(deliver(&hub, &a), [], "not started");
        hub.start_port(a.0, q);
        post(&hub, a.0, p, "2");
        // Announced to `a` but not taken when the port moves: they go along.
        let t = ticket();
        assert!(!hub.move_port(b.0, q, ticket()), "not `b`'s to give");
        assert!(hub.move_port(a.0, q, t.clone()));
        post(&hub, a.0, p, "3");
        assert_eq!(hub.bind_port(b.0, &t), Some(q));
        assert_eq!(hub.bind_port(a.0, &t), None, "a ticket works once");
        assert_eq!(deliver(&hub, &a), []);
        assert_eq!(deliver(&hub, &b), []);
        hub.start_port(b.0, q);
        post(&hub, a.0, p, "4");
        let texts: Vec<String> = deliver(&hub, &b).into_iter().map(|m| m.1).collect();
        assert_eq!(texts, ["1", "2", "3", "4"]);
        post(&hub, a.0, q, "forged");
        hub.start_port(a.0, p);
        assert_eq!(deliver(&hub, &a), [], "`a` no longer owns `q`");
    }

    #[test]
    fn a_closed_end_still_delivers_what_it_sent() {
        let hub = Arc::new(Hub::default());
        let (a, b) = (realm(&hub), realm(&hub));
        let (p, q) = hub.pair(a.0);
        let t = ticket();
        assert!(hub.move_port(a.0, q, t.clone()) && hub.bind_port(b.0, &t).is_some());
        post(&hub, b.0, q, "last");
        hub.unregister(b.0);
        hub.start_port(a.0, p);
        assert_eq!(
            deliver(&hub, &a),
            [(p, "last".to_owned()), (p, "done".to_owned())]
        );
        hub.close_port(a.0, p);
        assert!(!hub.move_port(a.0, p, ticket()), "closed");
        assert_eq!(hub.with(|st| st.ports.len()), 0);
    }

    /// Ports nobody received close with the message, and the ones waiting in
    /// their queues with them, however deep.
    #[test]
    fn an_undelivered_message_closes_its_ports() {
        let hub = Arc::new(Hub::default());
        let a = realm(&hub);
        let (first, q) = hub.pair(a.0);
        hub.start_port(a.0, first);
        let mut last = ticket();
        hub.move_port(a.0, q, last.clone());
        for _ in 0..50_000 {
            let (p, q) = hub.pair(a.0);
            post(&hub, a.0, p, &format!("P{last}|;"));
            last = ticket();
            hub.move_port(a.0, q, last.clone());
            hub.close_port(a.0, p);
        }
        let message = Parcel::new(&hub, format!("P|{last};null"));
        assert_eq!(deliver(&hub, &a), []);
        drop(message);
        assert_eq!(deliver(&hub, &a), [(first, "done".to_owned())]);
        assert_eq!(hub.bind_port(a.0, &last), None);
        hub.with(|st| assert_eq!((st.ports.len(), st.transit.len()), (1, 0)));
    }

    #[test]
    fn broadcast_reaches_other_realm() {
        let hub = Hub::default();
        let (a, b) = (realm(&hub), realm(&hub));
        let s1 = hub.subscribe(a.0, "https://x".into(), "ch".into());
        let s2 = hub.subscribe(b.0, "https://x".into(), "ch".into());
        hub.broadcast(b.0, s1, "forged".into());
        hub.unsubscribe(a.0, s2);
        hub.broadcast(a.0, s1, "hi".into());
        match b.1.try_recv().unwrap() {
            HubEvent::Broadcast { sub, wire, .. } => {
                assert_eq!(sub, s2);
                assert_eq!(wire, "hi");
            }
            _ => panic!("unexpected event"),
        }
        hub.unsubscribe(b.0, s2);
        hub.broadcast(a.0, s1, "none".into());
        assert!(b.1.try_recv().is_err());
    }

    /// Two processes, and the browser between them (which passes on what one
    /// has for the other).
    #[test]
    fn a_port_works_in_another_process() {
        type Post = Arc<Mutex<VecDeque<(String, PortNews)>>>;
        let process = || {
            let (hub, post) = (Arc::new(Hub::default()), Post::default());
            let out = Arc::clone(&post);
            Links(Arc::clone(&hub)).connect(Arc::new(move |link, news| {
                out.lock().unwrap().push_back((link.to_owned(), news));
            }));
            (hub, post)
        };
        let ((here, out), (there, back)) = (process(), process());
        let pass = || loop {
            let news = out.lock().unwrap().pop_front();
            let answer = back.lock().unwrap().pop_front();
            if news.is_none() && answer.is_none() {
                break;
            }
            if let Some((link, news)) = news {
                Links(there.clone()).told(&link, news);
            }
            if let Some((link, news)) = answer {
                Links(here.clone()).told(&link, news);
            }
        };
        // A message that `realm` of `from` gives the port away with.
        let give = |from: &Arc<Hub>, to: &Arc<Hub>, realm: u64, port: u64| {
            let t = ticket();
            assert!(from.move_port(realm, port, t.clone()));
            let text = format!("P{t}|;null");
            let cargo = Parcel::cargo(from, &text).map(|c| Arc::new(c) as _);
            let mut gone = None;
            let message = PostedMessage::new(text, cargo);
            Links(from.clone()).ship(message, &mut |m| gone = Some(m));
            (t, Links(to.clone()).land(gone.expect("sent at once")))
        };
        let texts = |hub: &Arc<Hub>, realm: &(u64, Receiver<HubEvent>)| -> Vec<String> {
            deliver(hub, realm).into_iter().map(|m| m.1).collect()
        };
        let (a, b) = (realm(&here), realm(&there));
        let (p, q) = here.pair(a.0);
        here.start_port(a.0, p);
        post(&here, a.0, p, "1");
        let (t, message) = give(&here, &there, a.0, q);
        post(&here, a.0, p, "2");
        let far = there.bind_port(b.0, &t).expect("the port has come along");
        drop(message);
        pass();
        there.start_port(b.0, far);
        post(&there, b.0, far, "3");
        pass();
        assert_eq!(texts(&there, &b), ["1", "2"]);
        assert_eq!(texts(&here, &a), ["3"]);

        // A port in a message of a port, with a message of its own.
        let (r, s) = here.pair(a.0);
        let t = ticket();
        post(&here, a.0, r, "deep");
        here.move_port(a.0, s, t.clone());
        post(&here, a.0, p, &format!("P{t}|;null"));
        here.close_port(a.0, r);
        pass();
        assert_eq!(texts(&there, &b).len(), 1);
        // (`take` in `deliver` dropped the message, and its port with it.)
        assert_eq!(there.bind_port(b.0, &t), None);

        // … back, and back again: through all of them in the same order.
        let (t, _message) = give(&there, &here, b.0, far);
        let home = here.bind_port(a.0, &t).expect("home");
        here.start_port(a.0, home);
        for n in 0..3 {
            post(&here, a.0, p, &format!("{n}"));
        }
        pass();
        assert_eq!(texts(&here, &a), ["0", "1", "2"]);
        here.close_port(a.0, p);
        pass();
        assert_eq!(texts(&here, &a), ["done"]);
        here.close_port(a.0, home);
        pass();
        for hub in [&here, &there] {
            hub.with(|st| {
                assert_eq!(
                    (st.ports.len(), st.links.len(), st.transit.len()),
                    (0, 0, 0)
                )
            });
        }

        // A message nobody gets closes the other end.
        let (p, q) = here.pair(a.0);
        here.start_port(a.0, p);
        let (_, message) = give(&here, &there, a.0, q);
        drop(message);
        pass();
        assert_eq!(texts(&here, &a), ["done"]);
    }
}
