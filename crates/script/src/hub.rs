//! Process-wide hub for cross-realm messaging: `MessagePort`s (entangled
//! pairs, transferable across the page and workers) and `BroadcastChannel`
//! (same origin, across the page, its workers and other tabs).
//!
//! Realms (one `JsContext`, one worker) register a channel with a waker; the
//! hub routes port packets and broadcast messages to the owning realm's
//! channel and wakes its event loop. Port ownership moves when a port is
//! transferred; packets addressed to a port in transit are queued until the
//! receiving realm binds it.

use std::collections::{BTreeSet, HashMap};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

/// One event delivered to a realm.
#[derive(Clone, Debug)]
pub(crate) enum HubEvent {
    /// `port` received `wire` (structured-clone payload).
    PortMessage { port: u64, wire: String },
    /// `port` was closed by its transferred-away owner.
    PortClosed { port: u64 },
    /// Broadcast channel `sub` received `wire`.
    Broadcast {
        sub: u64,
        wire: String,
        origin: String,
    },
    /// `localStorage` of the realm's origin changed in another document
    /// (`key: None` = cleared).
    Storage {
        key: Option<String>,
        old: Option<String>,
        new: Option<String>,
        url: String,
    },
    /// Permission decisions of the realm's origin may have changed;
    /// `dismissed`: that prompt was closed unanswered (see
    /// `lumen_common::permissions::SiteEvent`).
    Permission { dismissed: Option<u64> },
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

/// A registered realm: its event channel + a way to wake its loop.
#[derive(Clone)]
struct RealmSink {
    tx: Sender<HubEvent>,
    waker: Option<Arc<dyn Fn() + Send + Sync>>,
}

struct Port {
    peer: u64,
    /// Owning realm; `None` while a transfer is in flight.
    owner: Option<u64>,
    closed: bool,
    /// Packets that arrived while the port was in transit.
    pending: Vec<HubEvent>,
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
}

/// The hub shared by every script context of the process.
#[derive(Default)]
pub(crate) struct Hub {
    state: Mutex<State>,
}

impl std::fmt::Debug for Hub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Hub { .. }")
    }
}

impl Hub {
    fn with<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        f(&mut self.state.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Register a realm's event channel; returns its id.
    pub fn register(
        &self,
        waker: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> (u64, Receiver<HubEvent>) {
        let (tx, rx) = channel();
        let id = self.with(|st| {
            st.next_realm = st.next_realm.wrapping_add(1).max(1);
            let id = st.next_realm;
            st.realms.insert(id, RealmSink { tx, waker });
            id
        });
        (id, rx)
    }

    /// A realm is gone: its ports go away (a live peer hears `PortClosed`)
    /// and its broadcast subscriptions are dropped.
    pub fn unregister(&self, realm: u64) {
        self.with(|st| {
            st.realms.remove(&realm);
            let ports: Vec<u64> = st
                .ports
                .iter()
                .filter(|(_, p)| p.owner == Some(realm))
                .map(|(&id, _)| id)
                .collect();
            for id in ports {
                let Some(p) = st.ports.remove(&id) else {
                    continue;
                };
                let peer_owner = st.ports.get(&p.peer).and_then(|q| q.owner);
                match peer_owner.and_then(|o| st.realms.get(&o)) {
                    Some(sink) => {
                        let _ = sink.tx.send(HubEvent::PortClosed { port: p.peer });
                        if let Some(wake) = &sink.waker {
                            wake();
                        }
                        if let Some(q) = st.ports.get_mut(&p.peer) {
                            q.closed = true;
                        }
                    }
                    // Nobody holds the other end (in transit or gone).
                    None => {
                        if st
                            .ports
                            .get(&p.peer)
                            .is_some_and(|q| q.owner.is_none() && q.closed)
                        {
                            st.ports.remove(&p.peer);
                        }
                    }
                }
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
            st.next_port = st.next_port.wrapping_add(1).max(1);
            let a = st.next_port;
            st.next_port = st.next_port.wrapping_add(1).max(1);
            let b = st.next_port;
            st.ports.insert(
                a,
                Port {
                    peer: b,
                    owner: Some(realm),
                    closed: false,
                    pending: Vec::new(),
                },
            );
            st.ports.insert(
                b,
                Port {
                    peer: a,
                    owner: Some(realm),
                    closed: false,
                    pending: Vec::new(),
                },
            );
            (a, b)
        })
    }

    /// `port` (owned by `realm`) posts `wire` to its peer.
    pub fn post(&self, realm: u64, port: u64, wire: String) {
        self.with(|st| {
            let Some(p) = st.ports.get(&port) else { return };
            if p.owner != Some(realm) || p.closed {
                return;
            }
            let peer = p.peer;
            let Some(target) = st.ports.get_mut(&peer) else {
                return;
            };
            if target.closed {
                return;
            }
            let event = HubEvent::PortMessage { port: peer, wire };
            match target.owner {
                Some(owner) => send(st, owner, event),
                None => target.pending.push(event),
            }
        });
    }

    /// Move `port` out of `realm` (transfer); the receiver binds it.
    pub fn move_port(&self, realm: u64, port: u64) -> bool {
        self.with(|st| {
            let Some(p) = st.ports.get_mut(&port) else {
                return false;
            };
            if p.owner != Some(realm) || p.closed {
                return false;
            }
            p.owner = None;
            true
        })
    }

    /// Bind a transferred `port` to `realm` and flush its queued packets.
    pub fn bind_port(&self, realm: u64, port: u64) -> bool {
        self.with(|st| {
            let Some(p) = st.ports.get_mut(&port) else {
                return false;
            };
            if p.closed && p.owner.is_some() {
                return false;
            }
            p.owner = Some(realm);
            let pending = std::mem::take(&mut p.pending);
            for event in pending {
                send(st, realm, event);
            }
            true
        })
    }

    /// Close `port` (posts to it are dropped; the peer stays usable).
    pub fn close_port(&self, realm: u64, port: u64) {
        self.with(|st| {
            if let Some(p) = st.ports.get_mut(&port)
                && p.owner == Some(realm)
            {
                p.closed = true;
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

    pub fn unsubscribe(&self, sub: u64) {
        self.with(|st| drop_sub(st, sub));
    }

    /// Post `wire` to every other subscriber of the same channel.
    pub fn broadcast(&self, sub: u64, wire: String) {
        self.with(|st| {
            let Some((origin, name, realm)) = st.subs.get(&sub).cloned() else {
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
                let _ = realm;
                send(
                    st,
                    target_realm,
                    HubEvent::Broadcast {
                        sub: id,
                        wire: wire.clone(),
                        origin: origin.clone(),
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

fn send(st: &mut State, realm: u64, event: HubEvent) {
    let Some(sink) = st.realms.get(&realm) else {
        return;
    };
    let ok = sink.tx.send(event).is_ok();
    if ok && let Some(wake) = &sink.waker {
        wake();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ports_route_and_transfer() {
        let hub = Hub::default();
        let (a_realm, a_rx) = hub.register(None);
        let (b_realm, b_rx) = hub.register(None);
        let (p1, p2) = hub.pair(a_realm);
        hub.post(a_realm, p1, "one".into());
        match a_rx.recv().unwrap() {
            HubEvent::PortMessage { port, wire } => {
                assert_eq!(port, p2);
                assert_eq!(wire, "one");
            }
            _ => panic!("unexpected event"),
        }
        assert!(hub.move_port(a_realm, p1));
        assert!(hub.bind_port(b_realm, p1));
        hub.post(b_realm, p1, "two".into());
        match a_rx.recv().unwrap() {
            HubEvent::PortMessage { port, wire } => {
                assert_eq!(port, p2);
                assert_eq!(wire, "two");
            }
            _ => panic!("unexpected event"),
        }
        hub.post(a_realm, p2, "three".into());
        match b_rx.recv().unwrap() {
            HubEvent::PortMessage { port, wire } => {
                assert_eq!(port, p1);
                assert_eq!(wire, "three");
            }
            _ => panic!("unexpected event"),
        }
    }

    #[test]
    fn broadcast_reaches_other_realm() {
        let hub = Hub::default();
        let (a, _a_rx) = hub.register(None);
        let (b, b_rx) = hub.register(None);
        let s1 = hub.subscribe(a, "https://x".into(), "ch".into());
        let s2 = hub.subscribe(b, "https://x".into(), "ch".into());
        hub.broadcast(s1, "hi".into());
        match b_rx.recv().unwrap() {
            HubEvent::Broadcast { sub, wire, .. } => {
                assert_eq!(sub, s2);
                assert_eq!(wire, "hi");
            }
            _ => panic!("unexpected event"),
        }
        hub.unsubscribe(s2);
        hub.broadcast(s1, "none".into());
    }
}
