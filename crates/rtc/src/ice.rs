//! The ICE agent (RFC 8445, trickle RFC 8838, consent RFC 7675) without IO.
//!
//! One component (RTP and RTCP share it, BUNDLE is always used). Checks run
//! per pair with their own back-off, paced over all pairs; the controlling
//! side nominates the best pair that works and moves to a better one when it
//! starts working. Nothing but checks is sent to an address before it
//! answered one, and a pair that stops answering for 30 s is not used again.

use std::collections::VecDeque;
use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

use ring::hmac;

use crate::candidate::{Kind, Local, RelayProtocol, foundation, may_contact, priority};
use crate::stun::{self, Attr, Class, Message, TxId};
use crate::turn::{self, Turn};
use crate::wire::{random_array, random_ice_chars};

/// Time between two checks (RFC 8445 §14.2: 50 ms).
const PACE: Duration = Duration::from_millis(50);
/// Waits after the first checks of a pair; about 15 s in all.
const RETRIES: [u64; 9] = [250, 250, 500, 1000, 2000, 2000, 3000, 3000, 3000];
/// Consent checks of the pair in use, and of the others that work.
const KEEP_ALIVE: Duration = Duration::from_millis(2500);
const KEEP_SPARE: Duration = Duration::from_secs(15);
/// After a lost consent check, and how long until the pair counts as lost.
const HURRY: Duration = Duration::from_millis(500);
const SILENCE: Duration = Duration::from_secs(5);
const CONSENT: Duration = Duration::from_secs(30);
/// Without any working pair the agent fails after this time.
const GIVE_UP: Duration = Duration::from_secs(15);
const MAX_REMOTES: usize = 100;
const MAX_PAIRS: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    New,
    Checking,
    Connected,
    Completed,
    Disconnected,
    Failed,
}

/// Where a datagram enters or leaves this host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Via {
    /// A UDP socket, by number.
    Socket(usize),
    /// The relayed address of a TURN server, by number.
    Relay(usize),
}

/// A datagram for a UDP socket, or bytes for the TCP connection of a relay.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Transmit {
    Datagram(usize, SocketAddr, Vec<u8>),
    Stream(usize, Vec<u8>),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Event {
    Candidate(Local),
    /// No more candidates of this side.
    GatheringDone,
    State(State),
    /// Another pair is in use.
    Selected,
    /// A server could not be used: URL, code, text.
    ServerError(String, u16, String),
}

/// `ufrag` and `pwd` of one side.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Credentials {
    pub ufrag: String,
    pub pwd: String,
}

impl Credentials {
    /// Chrome's lengths: 4 and 24 characters.
    pub fn random() -> Credentials {
        Credentials {
            ufrag: random_ice_chars(4),
            pwd: random_ice_chars(24),
        }
    }
}

struct Base {
    addr: SocketAddr,
    /// The mDNS name that hides the address.
    name: Option<String>,
}

/// A binding request to a STUN server.
struct Probe {
    socket: usize,
    server: SocketAddr,
    url: String,
    tx: TxId,
    tries: u32,
    next_at: Instant,
}

#[derive(Clone, Debug)]
pub(crate) struct RemoteCandidate {
    pub addr: SocketAddr,
    pub priority: u32,
    pub kind: Kind,
    pub foundation: String,
    /// The page signalled this address itself (else it stays hidden).
    pub known: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PairState {
    Waiting,
    Checking,
    Succeeded,
    Failed,
}

struct Check {
    tx: TxId,
    at: Instant,
    controlling: bool,
}

pub(crate) struct Pair {
    pub via: Via,
    pub remote: RemoteCandidate,
    /// Priority of the local candidate, as sent in checks.
    local_priority: u32,
    pub state: PairState,
    pub nominated: bool,
    /// Checks without an answer, the newest last.
    checks: Vec<Check>,
    attempts: usize,
    next_at: Instant,
    /// Last answer to a check: until when we may send.
    pub answered: Option<Instant>,
    pub rtt: Option<Duration>,
    pub total_rtt: Duration,
    pub requests_sent: u64,
    pub responses: u64,
    pub requests: u64,
    pub sent: (u64, u64),
    pub received: (u64, u64),
    /// Created after an ICE restart began?
    generation: u32,
    pub id: u32,
}

impl Pair {
    fn stale(&self, now: Instant) -> bool {
        self.answered
            .is_none_or(|at| now.saturating_duration_since(at) > SILENCE)
    }
}

pub(crate) struct Ice {
    pub controlling: bool,
    tie_breaker: u64,
    /// Of the foundations. (The peer is told the tie-breaker.)
    secret: hmac::Key,
    local: Credentials,
    /// The credentials before a restart, valid until the new ones work.
    old: Option<Credentials>,
    remote: Option<Credentials>,
    relay_only: bool,
    bases: Vec<Option<Base>>,
    probes: Vec<Probe>,
    turns: Vec<Turn>,
    /// Servers whose names are still being resolved.
    unresolved: usize,
    gathering: bool,
    announced: Vec<(Kind, SocketAddr)>,
    remotes: Vec<RemoteCandidate>,
    remote_done: bool,
    pairs: Vec<Pair>,
    /// Identity of the pair in use.
    selected: Option<u32>,
    next_pair: u32,
    generation: u32,
    next_check: Instant,
    started: Option<Instant>,
    state: State,
    out: VecDeque<Transmit>,
    events: VecDeque<Event>,
}

impl Ice {
    pub fn new(controlling: bool, local: Credentials, relay_only: bool, now: Instant) -> Ice {
        Ice {
            controlling,
            tie_breaker: u64::from_be_bytes(random_array()),
            secret: hmac::Key::new(hmac::HMAC_SHA256, &random_array::<32>()),
            local,
            old: None,
            remote: None,
            relay_only,
            bases: Vec::new(),
            probes: Vec::new(),
            turns: Vec::new(),
            unresolved: 0,
            gathering: true,
            announced: Vec::new(),
            remotes: Vec::new(),
            remote_done: false,
            pairs: Vec::new(),
            selected: None,
            next_pair: 0,
            generation: 0,
            next_check: now,
            started: None,
            state: State::New,
            out: VecDeque::new(),
            events: VecDeque::new(),
        }
    }

    pub fn poll_out(&mut self) -> Option<Transmit> {
        self.out.pop_front()
    }

    pub fn poll_event(&mut self) -> Option<Event> {
        self.events.pop_front()
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn pairs(&self) -> &[Pair] {
        &self.pairs
    }

    pub fn selected(&self) -> Option<&Pair> {
        self.pairs.iter().find(|p| Some(p.id) == self.selected)
    }

    /// The pair in use as candidate lines, hidden addresses left out.
    pub fn selected_lines(&self) -> Option<(String, String)> {
        let pair = self.selected()?;
        let line = |foundation: &str, priority: u32, address: &str, port: u16, kind: Kind| {
            let kind = kind.as_str();
            format!("candidate:{foundation} 1 udp {priority} {address} {port} typ {kind}")
        };
        let local = match pair.via {
            Via::Socket(s) => {
                let (at, name) = self.base(s)?;
                let ip = at.ip().to_string();
                let own = foundation(&self.secret, Kind::Host, at.ip(), None);
                let address = name.unwrap_or(&ip);
                line(&own, pair.local_priority, address, at.port(), Kind::Host)
            }
            Via::Relay(r) => {
                let (at, protocol, _) = self.relay(r)?;
                let own = foundation(&self.secret, Kind::Relay, at.ip(), Some(protocol));
                let address = at.ip().to_string();
                line(&own, pair.local_priority, &address, at.port(), Kind::Relay)
            }
        };
        let r = &pair.remote;
        let address = if r.known {
            r.addr.ip().to_string()
        } else {
            "redacted-ip.invalid".to_owned() // libwebrtc's word for it
        };
        let own = if r.foundation.is_empty() {
            "0"
        } else {
            &r.foundation
        };
        let remote = line(own, r.priority, &address, r.addr.port(), r.kind);
        Some((local, remote))
    }

    /// Base address and mDNS name of a socket.
    pub fn base(&self, socket: usize) -> Option<(SocketAddr, Option<&str>)> {
        let base = self.bases.get(socket)?.as_ref()?;
        Some((base.addr, base.name.as_deref()))
    }

    pub fn relay(&self, relay: usize) -> Option<(SocketAddr, RelayProtocol, &str)> {
        let turn = self.turns.get(relay)?;
        Some((turn.relayed?, turn.config.protocol, &turn.config.url))
    }

    // ----------------------------------------------------------- gathering

    /// Add a bound socket: a host candidate.
    pub fn add_socket(&mut self, socket: usize, addr: SocketAddr, name: Option<String>) {
        if self.bases.len() <= socket {
            self.bases.resize_with(socket + 1, || None);
        }
        self.bases[socket] = Some(Base { addr, name });
        self.announce_host(socket);
    }

    fn announce_host(&mut self, socket: usize) {
        let Some(base) = self.bases.get(socket).and_then(Option::as_ref) else {
            return;
        };
        if self.relay_only {
            return;
        }
        let local = Local {
            kind: Kind::Host,
            address: match &base.name {
                Some(name) => name.clone(),
                None => base.addr.ip().to_string(),
            },
            port: base.addr.port(),
            priority: priority(Kind::Host, base.addr.ip(), None),
            foundation: foundation(&self.secret, Kind::Host, base.addr.ip(), None),
            related: None,
            relay: None,
            url: String::new(),
        };
        self.events.push_back(Event::Candidate(local));
        self.pair_up(Via::Socket(socket), base_family(&self.bases, socket));
    }

    /// A server's name is being resolved: gathering is not over.
    pub fn expect_server(&mut self) {
        self.unresolved += 1;
    }

    /// The name was resolved (or could not be).
    pub fn server_resolved(&mut self) {
        self.unresolved = self.unresolved.saturating_sub(1);
    }

    pub fn server_error(&mut self, url: &str, code: u16, text: &str) {
        self.events
            .push_back(Event::ServerError(url.to_owned(), code, text.to_owned()));
    }

    /// Ask a STUN server for the public address of each socket.
    pub fn add_stun(&mut self, server: SocketAddr, url: &str, now: Instant) {
        if self.relay_only {
            return;
        }
        for (socket, base) in self.bases.iter().enumerate() {
            if base
                .as_ref()
                .is_some_and(|b| b.addr.is_ipv4() == server.is_ipv4())
            {
                self.probes.push(Probe {
                    socket,
                    server,
                    url: url.to_owned(),
                    tx: stun::new_tx(),
                    tries: 0,
                    next_at: now,
                });
            }
        }
    }

    /// Ask a TURN server for a relayed address; the number names the TCP
    /// connection of [`Transmit::Stream`].
    pub fn add_turn(&mut self, config: turn::Config, now: Instant) -> usize {
        self.turns.push(Turn::new(config, now));
        self.turns.len() - 1
    }

    pub fn turn_failed(&mut self, relay: usize, why: &str) {
        if let Some(turn) = self.turns.get_mut(relay) {
            turn.fail(701, why);
        }
    }

    fn reflexive(&mut self, socket: usize, mapped: SocketAddr, url: &str) {
        let Some(base) = self.bases.get(socket).and_then(Option::as_ref) else {
            return;
        };
        if self.relay_only
            || mapped == base.addr
            || self.announced.contains(&(Kind::ServerReflexive, mapped))
        {
            return;
        }
        self.announced.push((Kind::ServerReflexive, mapped));
        let hidden = base.name.is_some();
        let related = if hidden {
            (unspecified(mapped.ip()), 0)
        } else {
            (base.addr.ip().to_string(), base.addr.port())
        };
        self.events.push_back(Event::Candidate(Local {
            kind: Kind::ServerReflexive,
            address: mapped.ip().to_string(),
            port: mapped.port(),
            priority: priority(Kind::ServerReflexive, mapped.ip(), None),
            foundation: foundation(&self.secret, Kind::ServerReflexive, base.addr.ip(), None),
            related: Some(related),
            relay: None,
            url: url.to_owned(),
        }));
    }

    fn announce_relay(&mut self, relay: usize, mapped: Option<SocketAddr>) {
        let turn = &self.turns[relay];
        let Some(relayed) = turn.relayed else {
            return;
        };
        let protocol = turn.config.protocol;
        // The server's view of us is as telling as a reflexive candidate.
        let related = match mapped {
            Some(at) if !self.relay_only => (at.ip().to_string(), at.port()),
            _ => (unspecified(relayed.ip()), 0),
        };
        self.events.push_back(Event::Candidate(Local {
            kind: Kind::Relay,
            address: relayed.ip().to_string(),
            port: relayed.port(),
            priority: priority(Kind::Relay, relayed.ip(), Some(protocol)),
            foundation: foundation(&self.secret, Kind::Relay, relayed.ip(), Some(protocol)),
            related: Some(related),
            relay: Some(protocol),
            url: turn.config.url.clone(),
        }));
        self.pair_up(Via::Relay(relay), Some(relayed.is_ipv4()));
    }

    /// Start over with new credentials (RFC 8445 §9); the pair in use keeps
    /// carrying data until a new one works.
    pub fn restart(&mut self, local: Credentials) {
        self.old = Some(std::mem::replace(&mut self.local, local));
        self.remote = None;
        self.remotes.clear();
        self.remote_done = false;
        self.generation += 1;
        self.started = None;
        let keep = self.selected;
        self.pairs.retain(|p| Some(p.id) == keep);
        self.gathering = true;
        for socket in 0..self.bases.len() {
            self.announce_host(socket);
        }
        let reflexive = std::mem::take(&mut self.announced);
        for (_, mapped) in reflexive {
            let socket = (0..self.bases.len())
                .find(|s| base_family(&self.bases, *s) == Some(mapped.is_ipv4()));
            if let Some(socket) = socket {
                self.reflexive(socket, mapped, "");
            }
        }
        for relay in 0..self.turns.len() {
            self.announce_relay(relay, None);
        }
    }

    // -------------------------------------------------------------- remote

    pub fn set_remote(&mut self, remote: Credentials, now: Instant) {
        if self.remote.as_ref() == Some(&remote) {
            return;
        }
        if self.remote.is_some() {
            // The peer restarted; its old candidates are gone.
            let keep = self.selected;
            self.pairs.retain(|p| Some(p.id) == keep);
            self.remotes.clear();
            self.remote_done = false;
        }
        self.remote = Some(remote);
        self.next_check = now;
        for p in &mut self.pairs {
            p.next_at = now;
        }
        self.begin(now);
    }

    fn begin(&mut self, now: Instant) {
        if self.remote.is_some() && !self.remotes.is_empty() && self.started.is_none() {
            self.started = Some(now);
        }
    }

    pub fn end_of_candidates(&mut self) {
        self.remote_done = true;
    }

    pub fn add_remote(&mut self, c: RemoteCandidate, now: Instant) {
        if !may_contact(c.addr) || self.remotes.len() >= MAX_REMOTES {
            return;
        }
        if let Some(old) = self.remotes.iter_mut().find(|r| r.addr == c.addr) {
            old.known |= c.known;
            // A signalled candidate says more than the one its checks showed.
            if old.kind == Kind::PeerReflexive && c.kind != Kind::PeerReflexive {
                old.clone_from(&c);
                for p in self.pairs.iter_mut().filter(|p| p.remote.addr == c.addr) {
                    p.remote.clone_from(&c);
                }
            }
            return;
        }
        self.remotes.push(c);
        self.begin(now);
        for socket in 0..self.bases.len() {
            if !self.relay_only {
                self.pair_up(Via::Socket(socket), base_family(&self.bases, socket));
            }
        }
        for relay in 0..self.turns.len() {
            let family = self.turns[relay].relayed.map(|at| at.is_ipv4());
            self.pair_up(Via::Relay(relay), family);
        }
        for turn in &mut self.turns {
            for remote in &self.remotes {
                turn.permit(remote.addr.ip(), now);
            }
        }
    }

    /// Pair the local candidate with every remote one of its family.
    fn pair_up(&mut self, via: Via, ipv4: Option<bool>) {
        let Some(ipv4) = ipv4 else { return };
        for i in 0..self.remotes.len() {
            if self.remotes[i].addr.is_ipv4() == ipv4 {
                let remote = self.remotes[i].clone();
                self.pair(via, remote);
            }
        }
    }

    fn local_priority(&self, via: Via) -> u32 {
        match via {
            Via::Socket(s) => {
                let ip = self.bases[s]
                    .as_ref()
                    .map_or(IpAddr::from([0; 4]), |b| b.addr.ip());
                priority(Kind::Host, ip, None)
            }
            Via::Relay(r) => {
                let turn = &self.turns[r];
                let ip = turn.relayed.map_or(IpAddr::from([0; 4]), |a| a.ip());
                priority(Kind::Relay, ip, Some(turn.config.protocol))
            }
        }
    }

    fn pair(&mut self, via: Via, remote: RemoteCandidate) -> Option<usize> {
        let generation = self.generation;
        if let Some(at) = self
            .pairs
            .iter()
            .position(|p| p.via == via && p.remote.addr == remote.addr)
        {
            self.pairs[at].generation = generation;
            return Some(at);
        }
        if self.pairs.len() >= MAX_PAIRS {
            return None;
        }
        let local_priority = self.local_priority(via);
        self.next_pair += 1;
        self.pairs.push(Pair {
            via,
            remote,
            local_priority,
            state: PairState::Waiting,
            nominated: false,
            checks: Vec::new(),
            attempts: 0,
            next_at: self.next_check,
            answered: None,
            rtt: None,
            total_rtt: Duration::ZERO,
            requests_sent: 0,
            responses: 0,
            requests: 0,
            sent: (0, 0),
            received: (0, 0),
            generation,
            id: self.next_pair,
        });
        Some(self.pairs.len() - 1)
    }

    /// RFC 8445 §6.1.2.3.
    pub fn pair_priority(&self, pair: &Pair) -> u64 {
        let (g, d) = if self.controlling {
            (pair.local_priority, pair.remote.priority)
        } else {
            (pair.remote.priority, pair.local_priority)
        };
        let (g, d) = (u64::from(g), u64::from(d));
        (g.min(d) << 32) + 2 * g.max(d) + u64::from(g > d)
    }

    // --------------------------------------------------------------- input

    /// A datagram from a UDP socket: `Some` is data for the layers above.
    pub fn handle(
        &mut self,
        socket: usize,
        from: SocketAddr,
        data: &[u8],
        now: Instant,
    ) -> Option<Vec<u8>> {
        let udp_turn =
            |t: &Turn| t.config.protocol == RelayProtocol::Udp && t.config.server == from;
        if let Some(relay) = self.turns.iter().position(udp_turn) {
            // (The same server may also answer the reflexive probe.)
            let probe =
                Message::parse(data).is_some_and(|m| self.probes.iter().any(|p| p.tx == m.tx));
            if !probe {
                self.turns[relay].handle(data, now);
                return self.take_relayed(relay, now);
            }
        }
        self.receive(Via::Socket(socket), from, data, now)
    }

    /// Bytes from the TCP connection of a relay. A call may complete more
    /// than one message; all but the last are returned by [`Ice::more`].
    pub fn handle_stream(&mut self, relay: usize, data: &[u8], now: Instant) -> Option<Vec<u8>> {
        self.turns.get_mut(relay)?.handle_stream(data, now);
        self.take_relayed(relay, now)
    }

    /// Data still waiting in a relay after [`Ice::handle_stream`].
    pub fn more(&mut self, relay: usize, now: Instant) -> Option<Vec<u8>> {
        self.take_relayed(relay, now)
    }

    fn take_relayed(&mut self, relay: usize, now: Instant) -> Option<Vec<u8>> {
        while let Some(event) = self.turns.get_mut(relay)?.poll_event() {
            match event {
                turn::Event::Data(from, data) => {
                    if let Some(up) = self.receive(Via::Relay(relay), from, &data, now) {
                        return Some(up);
                    }
                }
                other => self.turn_event(relay, other, now),
            }
        }
        None
    }

    fn turn_event(&mut self, relay: usize, event: turn::Event, now: Instant) {
        match event {
            turn::Event::Allocated(relayed, mapped) => {
                if self.relay_only || self.turns[relay].config.protocol != RelayProtocol::Udp {
                    self.announce_relay(relay, mapped);
                } else {
                    if let Some(mapped) = mapped {
                        let socket = (0..self.bases.len())
                            .find(|s| base_family(&self.bases, *s) == Some(mapped.is_ipv4()));
                        if let Some(socket) = socket {
                            let url = self.turns[relay].config.url.clone();
                            self.reflexive(socket, mapped, &url);
                        }
                    }
                    self.announce_relay(relay, mapped);
                }
                for remote in &self.remotes {
                    if remote.addr.is_ipv4() == relayed.is_ipv4() {
                        self.turns[relay].permit(remote.addr.ip(), now);
                    }
                }
            }
            turn::Event::Failed(code, text) => {
                let url = self.turns[relay].config.url.clone();
                self.server_error(&url, code, &text);
                for p in &mut self.pairs {
                    if p.via == Via::Relay(relay) {
                        p.state = PairState::Failed;
                    }
                }
            }
            turn::Event::Data(..) => {}
        }
    }

    fn receive(
        &mut self,
        via: Via,
        from: SocketAddr,
        data: &[u8],
        now: Instant,
    ) -> Option<Vec<u8>> {
        if !stun::is_stun(data) {
            // Only from an address that proved to be the peer's.
            let pair = self
                .pairs
                .iter_mut()
                .find(|p| p.via == via && p.remote.addr == from && p.answered.is_some())?;
            pair.received.0 += 1;
            pair.received.1 += data.len() as u64;
            return Some(data.to_vec());
        }
        let m = Message::parse(data)?;
        if m.method != stun::BINDING {
            return None;
        }
        match m.class {
            Class::Request => self.on_request(via, from, &m, now),
            Class::Success | Class::Error => self.on_response(via, from, &m, now),
            Class::Indication => {}
        }
        None
    }

    fn transmit(&mut self, via: Via, to: SocketAddr, data: Vec<u8>) {
        match via {
            Via::Socket(s) => self.out.push_back(Transmit::Datagram(s, to, data)),
            Via::Relay(r) => {
                if let Some(turn) = self.turns.get_mut(r) {
                    turn.send(to, &data);
                }
                self.drain_turn(r);
            }
        }
    }

    fn drain_turn(&mut self, relay: usize) {
        let turn = &mut self.turns[relay];
        let udp = turn.config.protocol == RelayProtocol::Udp;
        let server = turn.config.server;
        let socket =
            (0..self.bases.len()).find(|s| base_family(&self.bases, *s) == Some(server.is_ipv4()));
        while let Some(data) = turn.poll_out() {
            if !udp {
                self.out.push_back(Transmit::Stream(relay, data));
            } else if let Some(socket) = socket {
                self.out.push_back(Transmit::Datagram(socket, server, data));
            }
        }
    }

    fn on_request(&mut self, via: Via, from: SocketAddr, m: &Message<'_>, now: Instant) {
        let user = m.find(|a| match a {
            Attr::Username(u) => Some(*u),
            _ => None,
        });
        let Some(ufrag) = user.and_then(|u| u.split(|b| *b == b':').next()) else {
            return;
        };
        let current = ufrag == self.local.ufrag.as_bytes();
        let pwd = if current {
            &self.local.pwd
        } else {
            match &self.old {
                Some(old) if ufrag == old.ufrag.as_bytes() => &old.pwd,
                _ => return,
            }
        };
        if !m.verify(pwd.as_bytes()) {
            return;
        }
        let pwd = pwd.clone();
        // Role conflict (RFC 8445 §7.3.1.1): the larger tie-breaker controls.
        let theirs = m.find(|a| match a {
            Attr::Controlling(t) => Some((true, *t)),
            Attr::Controlled(t) => Some((false, *t)),
            _ => None,
        });
        if let Some((controlling, tie)) = theirs
            && controlling == self.controlling
        {
            if (self.tie_breaker >= tie) == self.controlling {
                let attrs = [Attr::Error(487, b"Role Conflict")];
                let reply = stun::encode(
                    Class::Error,
                    stun::BINDING,
                    &m.tx,
                    &attrs,
                    Some(pwd.as_bytes()),
                    true,
                );
                self.transmit(via, from, reply);
                return;
            }
            self.controlling = !self.controlling;
        }
        let reply = stun::encode(
            Class::Success,
            stun::BINDING,
            &m.tx,
            &[Attr::XorMapped(from)],
            Some(pwd.as_bytes()),
            true,
        );
        self.transmit(via, from, reply);
        if !current {
            return;
        }
        if self.relay_only && matches!(via, Via::Socket(_)) {
            return;
        }
        if !self.remotes.iter().any(|r| r.addr == from) {
            if self.remotes.len() >= MAX_REMOTES || !may_contact(from) {
                return;
            }
            let priority = m.find(|a| match a {
                Attr::Priority(p) => Some(*p),
                _ => None,
            });
            self.remotes.push(RemoteCandidate {
                addr: from,
                priority: priority.unwrap_or(0),
                kind: Kind::PeerReflexive,
                foundation: String::new(),
                known: false,
            });
            self.begin(now);
        }
        let Some(remote) = self.remotes.iter().find(|r| r.addr == from).cloned() else {
            return;
        };
        let use_it = m
            .find(|a| (*a == Attr::UseCandidate).then_some(()))
            .is_some();
        let controlling = self.controlling;
        let Some(pair) = self.pair(via, remote).map(|at| &mut self.pairs[at]) else {
            return;
        };
        pair.requests += 1;
        if use_it && !controlling {
            pair.nominated = true;
        }
        // A check in return, right away: the peer's opened its side.
        if pair.state != PairState::Succeeded {
            if pair.state == PairState::Failed {
                pair.attempts = 0;
                pair.state = PairState::Waiting;
            }
            let recent = pair
                .checks
                .last()
                .is_some_and(|c| now.saturating_duration_since(c.at) < PACE);
            if !recent {
                pair.next_at = now;
                self.next_check = self.next_check.min(now);
            }
        }
        self.choose(now);
    }

    fn on_response(&mut self, via: Via, from: SocketAddr, m: &Message<'_>, now: Instant) {
        if let Some(at) = self.probes.iter().position(|p| p.tx == m.tx) {
            if self.probes[at].server == from {
                let probe = self.probes.remove(at);
                match m.mapped() {
                    Some(mapped) => self.reflexive(probe.socket, mapped, &probe.url),
                    None => {
                        let (code, text) = m.error().unwrap_or((701, b""));
                        let text = String::from_utf8_lossy(text).into_owned();
                        self.server_error(&probe.url, code, &text);
                    }
                }
            }
            return;
        }
        let Some(remote) = &self.remote else { return };
        if !m.verify(remote.pwd.as_bytes()) {
            return;
        }
        let Some(pair) = self
            .pairs
            .iter_mut()
            .find(|p| p.checks.iter().any(|c| c.tx == m.tx))
        else {
            return;
        };
        let Some(at) = pair.checks.iter().position(|c| c.tx == m.tx) else {
            return;
        };
        let check = pair.checks.remove(at);
        if pair.via != via || pair.remote.addr != from {
            pair.state = PairState::Failed; // not symmetric
            return;
        }
        if let Some((code, _)) = m.error() {
            if code == 487 && check.controlling == self.controlling {
                self.controlling = !self.controlling;
            }
            pair.next_at = now;
            return;
        }
        // Older checks were answered or lost.
        pair.checks.retain(|c| c.at > check.at);
        let rtt = now.saturating_duration_since(check.at);
        pair.rtt = Some(rtt);
        pair.total_rtt += rtt;
        pair.responses += 1;
        pair.answered = Some(now);
        pair.state = PairState::Succeeded;
        pair.attempts = 0;
        pair.next_at = now + KEEP_ALIVE;
        if pair.generation == self.generation && Some(pair.id) != self.selected {
            self.old = None;
        }
        self.choose(now);
    }

    // ------------------------------------------------------------ decisions

    /// Pick the pair to use and update the state.
    fn choose(&mut self, now: Instant) {
        let nominated = self
            .pairs
            .iter()
            .any(|p| p.nominated && p.state == PairState::Succeeded && !p.stale(now));
        let best = self
            .pairs
            .iter()
            .filter(|p| p.state == PairState::Succeeded)
            .max_by_key(|p| {
                (
                    p.generation == self.generation,
                    !p.stale(now),
                    // The controlled side follows the other's choice.
                    self.controlling || !nominated || p.nominated,
                    self.pair_priority(p),
                )
            })
            .map(|p| (p.id, p.via, p.remote.addr));
        match best {
            Some((id, via, remote)) if self.selected != Some(id) => {
                self.selected = Some(id);
                if let Via::Relay(r) = via {
                    self.turns[r].bind(remote, now);
                    self.drain_turn(r);
                }
                self.events.push_back(Event::Selected);
                // Nominate it with the next check.
                if self.controlling
                    && let Some(p) = self.pairs.iter_mut().find(|p| p.id == id)
                {
                    p.nominated = true;
                    p.next_at = now;
                    self.next_check = self.next_check.min(now);
                }
            }
            None => self.selected = None,
            _ => {}
        }
        self.update_state(now);
    }

    fn update_state(&mut self, now: Instant) {
        let working = self.selected();
        let state = if let Some(pair) = working {
            let better = self.pair_priority(pair);
            let open = self.pairs.iter().any(|p| {
                matches!(p.state, PairState::Waiting | PairState::Checking)
                    && self.pair_priority(p) > better
            });
            if pair.stale(now) {
                State::Disconnected
            } else if self.controlling && !self.gathering && !open || self.state == State::Completed
            {
                State::Completed
            } else {
                State::Connected
            }
        } else {
            let Some(started) = self.started else {
                return self.set_state(match self.state {
                    State::New => State::New,
                    other => other,
                });
            };
            let over = self.pairs.iter().all(|p| p.state == PairState::Failed);
            let late = now.saturating_duration_since(started) >= GIVE_UP;
            if over && (late || self.remote_done && !self.gathering) {
                State::Failed
            } else if self.state == State::Disconnected {
                State::Disconnected
            } else {
                State::Checking
            }
        };
        self.set_state(state);
    }

    fn set_state(&mut self, state: State) {
        if self.state != state {
            if state == State::Completed && self.state != State::Connected {
                // Pages wait for `connected`.
                self.events.push_back(Event::State(State::Connected));
            }
            self.state = state;
            self.events.push_back(Event::State(state));
        }
    }

    // --------------------------------------------------------------- output

    /// Send data over the pair in use; `false`: there is none.
    pub fn send(&mut self, data: Vec<u8>) -> bool {
        let Some(pair) = self.pairs.iter_mut().find(|p| Some(p.id) == self.selected) else {
            return false;
        };
        pair.sent.0 += 1;
        pair.sent.1 += data.len() as u64;
        let (via, to) = (pair.via, pair.remote.addr);
        self.transmit(via, to, data);
        true
    }

    fn check(&mut self, at: usize, now: Instant) {
        let Some(remote) = &self.remote else { return };
        let pair = &mut self.pairs[at];
        let tx = stun::new_tx();
        let user = format!("{}:{}", remote.ufrag, self.local.ufrag);
        // The priority a peer-reflexive candidate would have.
        let prflx = (pair.local_priority & 0x00ff_ffff) | 110 << 24;
        let mut attrs = vec![
            Attr::Username(user.as_bytes()),
            Attr::Priority(prflx),
            if self.controlling {
                Attr::Controlling(self.tie_breaker)
            } else {
                Attr::Controlled(self.tie_breaker)
            },
        ];
        if self.controlling && Some(pair.id) == self.selected {
            attrs.push(Attr::UseCandidate);
        }
        let key = Some(remote.pwd.as_bytes());
        let data = stun::encode(Class::Request, stun::BINDING, &tx, &attrs, key, true);
        if pair.checks.len() >= 16 {
            pair.checks.remove(0);
        }
        pair.checks.push(Check {
            tx,
            at: now,
            controlling: self.controlling,
        });
        pair.requests_sent += 1;
        if pair.state == PairState::Succeeded {
            let wait = if Some(pair.id) == self.selected {
                KEEP_ALIVE
            } else {
                KEEP_SPARE
            };
            // Unanswered checks are repeated soon.
            let late = pair.checks.len() > 1
                || pair
                    .answered
                    .is_none_or(|a| now.saturating_duration_since(a) > KEEP_ALIVE * 2);
            pair.next_at = now
                + if late || wait == KEEP_ALIVE {
                    HURRY
                } else {
                    wait
                };
        } else {
            pair.state = PairState::Checking;
            let wait = RETRIES[pair.attempts.min(RETRIES.len() - 1)];
            pair.next_at = now + Duration::from_millis(wait);
            pair.attempts += 1;
        }
        let (via, to) = (pair.via, pair.remote.addr);
        self.transmit(via, to, data);
    }

    pub fn timeout(&self) -> Option<Instant> {
        let checks = self.remote.as_ref().and_then(|_| {
            self.pairs
                .iter()
                .filter(|p| p.state != PairState::Failed)
                .map(|p| p.next_at)
                .min()
                .map(|at| at.max(self.next_check))
        });
        let stale = self
            .selected()
            .and_then(|p| p.answered)
            .filter(|_| self.state != State::Disconnected)
            .map(|at| at + SILENCE + Duration::from_millis(1));
        let late = self
            .started
            .filter(|_| matches!(self.state, State::Checking))
            .map(|at| at + GIVE_UP);
        let probes = self.probes.iter().map(|p| p.next_at).min();
        let turns = self.turns.iter().filter_map(Turn::timeout).min();
        [checks, stale, late, probes, turns]
            .into_iter()
            .flatten()
            .min()
    }

    pub fn on_timeout(&mut self, now: Instant) {
        let mut silent = Vec::new();
        for p in &mut self.probes {
            if p.next_at <= now {
                if p.tries == 5 {
                    silent.push(p.tx);
                    continue;
                }
                p.next_at = now + Duration::from_millis(500) * 2u32.pow(p.tries.min(3));
                p.tries += 1;
                let data = stun::encode(Class::Request, stun::BINDING, &p.tx, &[], None, false);
                self.out
                    .push_back(Transmit::Datagram(p.socket, p.server, data));
            }
        }
        for tx in silent {
            if let Some(at) = self.probes.iter().position(|p| p.tx == tx) {
                let probe = self.probes.remove(at);
                self.server_error(&probe.url, 701, "STUN binding request timed out.");
            }
        }
        for relay in 0..self.turns.len() {
            self.turns[relay].on_timeout(now);
            while let Some(event) = self.turns[relay].poll_event() {
                self.turn_event(relay, event, now);
            }
            self.drain_turn(relay);
        }
        self.finish_gathering();
        for p in &mut self.pairs {
            if p.next_at > now {
                continue;
            }
            let silent = p
                .answered
                .is_some_and(|at| now.saturating_duration_since(at) >= CONSENT);
            let hopeless = p.state == PairState::Checking && p.attempts >= RETRIES.len();
            if p.state == PairState::Succeeded && silent || hopeless {
                p.state = PairState::Failed;
                p.answered = None;
                p.checks.clear();
            }
        }
        if self.remote.is_some() && self.next_check <= now {
            let due = (0..self.pairs.len())
                .filter(|i| {
                    let p = &self.pairs[*i];
                    p.state != PairState::Failed && p.next_at <= now
                })
                .max_by_key(|i| {
                    let p = &self.pairs[*i];
                    (Some(p.id) == self.selected, self.pair_priority(p))
                });
            if let Some(at) = due {
                self.check(at, now);
                self.next_check = now + PACE;
            }
        }
        self.choose(now);
    }

    /// Say so once every server answered or was given up; call after any
    /// change.
    pub fn finish_gathering(&mut self) {
        let busy = |t: &Turn| t.relayed.is_none() && t.timeout().is_some();
        if self.gathering
            && self.unresolved == 0
            && self.probes.is_empty()
            && !self.turns.iter().any(busy)
        {
            self.gathering = false;
            self.events.push_back(Event::GatheringDone);
        }
    }

    /// Give the relays back.
    pub fn close(&mut self) {
        for relay in 0..self.turns.len() {
            self.turns[relay].release();
            self.drain_turn(relay);
        }
    }
}

/// Is the socket's address IPv4?
fn base_family(bases: &[Option<Base>], socket: usize) -> Option<bool> {
    bases.get(socket)?.as_ref().map(|b| b.addr.is_ipv4())
}

fn unspecified(ip: IpAddr) -> String {
    if ip.is_ipv4() { "0.0.0.0" } else { "::" }.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::turn::tests::{FakeServer, Out};

    fn at(s: &str) -> SocketAddr {
        s.parse().unwrap()
    }

    fn remote_of(c: &Local) -> Option<RemoteCandidate> {
        Some(RemoteCandidate {
            addr: SocketAddr::new(c.address.parse().ok()?, c.port),
            priority: c.priority,
            kind: c.kind,
            foundation: c.foundation.clone(),
            known: true,
        })
    }

    struct Side {
        ice: Ice,
        addr: SocketAddr,
        states: Vec<State>,
        candidates: Vec<Local>,
        data: Vec<Vec<u8>>,
    }

    struct Net {
        sides: [Side; 2],
        now: Instant,
        /// Datagrams between these two addresses vanish.
        blocked: Vec<(SocketAddr, SocketAddr)>,
        relay: Option<FakeServer>,
        trickle: bool,
    }

    const TURN: &str = "203.0.113.1:3478";

    impl Net {
        fn new() -> Net {
            let now = Instant::now();
            let side = |controlling, addr: &str| {
                let mut ice = Ice::new(controlling, Credentials::random(), false, now);
                ice.add_socket(0, at(addr), None);
                Side {
                    ice,
                    addr: at(addr),
                    states: Vec::new(),
                    candidates: Vec::new(),
                    data: Vec::new(),
                }
            };
            Net {
                sides: [
                    side(true, "192.0.2.10:1000"),
                    side(false, "192.0.2.20:2000"),
                ],
                now,
                blocked: Vec::new(),
                relay: None,
                trickle: true,
            }
        }

        fn signal(&mut self) {
            let [a, b] = &mut self.sides;
            a.ice.set_remote(b.ice.local.clone(), self.now);
            b.ice.set_remote(a.ice.local.clone(), self.now);
        }

        fn run(&mut self, span: Duration) {
            let end = self.now + span;
            loop {
                let mut moved = false;
                for i in 0..2 {
                    while let Some(t) = self.sides[i].ice.poll_out() {
                        moved = true;
                        let Transmit::Datagram(_, to, data) = t else {
                            panic!("no streams here")
                        };
                        let from = self.sides[i].addr;
                        self.deliver(from, to, data);
                    }
                    while let Some(e) = self.sides[i].ice.poll_event() {
                        moved = true;
                        match e {
                            Event::State(s) => self.sides[i].states.push(s),
                            Event::Candidate(c) => {
                                if self.trickle
                                    && let Some(r) = remote_of(&c)
                                {
                                    self.sides[1 - i].ice.add_remote(r, self.now);
                                }
                                self.sides[i].candidates.push(c);
                            }
                            _ => {}
                        }
                    }
                }
                if !moved {
                    let next = self.sides.iter().filter_map(|s| s.ice.timeout()).min();
                    // The first call also ends the gathering.
                    let next = next.unwrap_or(end).max(self.now + Duration::from_millis(1));
                    if next > end {
                        self.now = end;
                        return;
                    }
                    self.now = next;
                    for s in &mut self.sides {
                        s.ice.on_timeout(self.now);
                    }
                }
            }
        }

        fn deliver(&mut self, from: SocketAddr, to: SocketAddr, data: Vec<u8>) {
            if self.blocked.contains(&(from, to)) || self.blocked.contains(&(to, from)) {
                return;
            }
            if let Some(relay) = &mut self.relay {
                if to == at(TURN) {
                    match relay.handle(from, &data) {
                        Out::Reply(r) => self.deliver(to, from, r),
                        Out::Relay(peer, data) => {
                            let from = relay.relayed;
                            self.deliver(from, peer, data);
                        }
                        Out::Nothing => {}
                    }
                    return;
                }
                if to == relay.relayed {
                    if let Some(d) = relay.inbound(from, &data) {
                        self.deliver(at(TURN), self.sides[0].addr, d);
                    }
                    return;
                }
            }
            if let Some(s) = self.sides.iter_mut().find(|s| s.addr == to)
                && let Some(up) = s.ice.handle(0, from, &data, self.now)
            {
                s.data.push(up);
            }
        }

        fn ping(&mut self) -> bool {
            for i in 0..2 {
                self.sides[1 - i].data.clear();
                self.sides[i].ice.send(b"\x80data".to_vec());
            }
            self.run(Duration::from_millis(100));
            self.sides.iter().all(|s| s.data.len() == 1)
        }
    }

    const SECOND: Duration = Duration::from_secs(1);

    #[test]
    fn hosts_connect_and_carry_data() {
        let mut net = Net::new();
        net.signal();
        net.run(SECOND);
        assert_eq!(net.sides[0].states.first(), Some(&State::Checking));
        assert_eq!(net.sides[0].ice.state(), State::Completed);
        assert_eq!(net.sides[1].ice.state(), State::Connected);
        assert!(net.ping());
        assert!(net.sides[1].ice.selected().unwrap().nominated);
        net.run(SECOND * 120);
        assert!(net.ping(), "consent stays fresh");
        assert_eq!(
            net.sides[0].states.len(),
            2 + usize::from(net.sides[0].states.contains(&State::Connected))
        );
    }

    #[test]
    fn one_side_that_cannot_be_named_is_found_by_its_checks() {
        // Like a peer whose mDNS name does not resolve here.
        let mut net = Net::new();
        net.trickle = false;
        net.signal();
        let named = RemoteCandidate {
            addr: net.sides[1].addr,
            priority: 5,
            kind: Kind::Host,
            foundation: String::new(),
            known: true,
        };
        net.sides[0].ice.add_remote(named, net.now);
        net.run(SECOND);
        assert!(net.ping());
        let found = &net.sides[1].ice.selected().unwrap().remote;
        assert_eq!((found.kind, found.known), (Kind::PeerReflexive, false));
    }

    #[test]
    fn a_role_conflict_is_settled() {
        for controlling in [true, false] {
            let mut net = Net::new();
            for s in &mut net.sides {
                s.ice.controlling = controlling;
            }
            net.signal();
            net.run(SECOND * 3);
            assert!(net.ping());
            assert_ne!(net.sides[0].ice.controlling, net.sides[1].ice.controlling);
        }
    }

    #[test]
    fn silence_disconnects_then_fails_and_a_restart_recovers() {
        let mut net = Net::new();
        net.signal();
        net.run(SECOND);
        let cut = (net.sides[0].addr, net.sides[1].addr);
        net.blocked.push(cut);
        net.run(SECOND * 9);
        assert_eq!(net.sides[0].ice.state(), State::Disconnected);
        net.run(SECOND * 60);
        assert_eq!(net.sides[0].ice.state(), State::Failed);
        assert!(!net.sides[0].ice.send(vec![0x80]), "no consent, no data");
        net.blocked.clear();
        for s in &mut net.sides {
            s.ice.restart(Credentials::random());
        }
        net.signal();
        net.run(SECOND * 5);
        assert!(net.ping());
        assert!(matches!(
            net.sides[0].ice.state(),
            State::Completed | State::Connected
        ));
    }

    #[test]
    fn a_restart_keeps_the_connection_usable() {
        let mut net = Net::new();
        net.signal();
        net.run(SECOND);
        for s in &mut net.sides {
            s.ice.restart(Credentials::random());
        }
        assert!(net.ping(), "before the new credentials are exchanged");
        net.signal();
        net.run(SECOND * 2);
        assert!(net.ping());
        assert!(
            net.sides
                .iter()
                .all(|s| !s.states.contains(&State::Disconnected))
        );
    }

    #[test]
    fn unreachable_peers_fail() {
        let mut net = Net::new();
        let cut = (net.sides[0].addr, net.sides[1].addr);
        net.blocked.push(cut);
        net.signal();
        net.run(SECOND * 40);
        assert_eq!(net.sides[0].states, [State::Checking, State::Failed]);
    }

    #[test]
    fn blocked_hosts_connect_through_a_relay() {
        for relay_only in [false, true] {
            let mut net = Net::new();
            net.sides[0].ice.relay_only = relay_only;
            let cut = (net.sides[0].addr, net.sides[1].addr);
            net.blocked.push(cut);
            net.relay = Some(FakeServer::new(at("203.0.113.5:6000"), "u", "p"));
            let config = turn::Config {
                server: at(TURN),
                protocol: RelayProtocol::Udp,
                username: "u".into(),
                password: "p".into(),
                url: "turn:relay".into(),
            };
            net.sides[0].ice.add_turn(config, net.now);
            net.signal();
            net.run(SECOND * 4);
            assert!(net.ping());
            let candidates = &net.sides[0].candidates;
            let relay = candidates.iter().find(|c| c.kind == Kind::Relay).unwrap();
            assert_eq!((relay.address.as_str(), relay.port), ("203.0.113.5", 6000));
            if relay_only {
                assert_eq!(relay.related, Some(("0.0.0.0".into(), 0)));
            }
            net.run(SECOND * 700);
            assert!(net.ping(), "allocation, permission and channel are renewed");
            net.sides[0].ice.close();
            net.run(Duration::ZERO);
            assert!(!net.relay.as_ref().unwrap().allocated);
        }
    }

    #[test]
    fn hidden_addresses_stay_hidden() {
        let now = Instant::now();
        let mut ice = Ice::new(true, Credentials::random(), false, now);
        ice.add_socket(0, at("192.168.1.2:1000"), Some("abc.local".into()));
        ice.add_stun(at("203.0.113.1:3478"), "stun:x", now);
        ice.on_timeout(now);
        let Some(Transmit::Datagram(0, server, request)) = ice.poll_out() else {
            panic!("no binding request")
        };
        let tx = Message::parse(&request).unwrap().tx;
        let mapped = [Attr::XorMapped(at("198.51.100.7:4444"))];
        let reply = stun::encode(Class::Success, stun::BINDING, &tx, &mapped, None, false);
        ice.handle(0, server, &reply, now);
        ice.on_timeout(now);
        let mut lines = String::new();
        let mut done = false;
        while let Some(e) = ice.poll_event() {
            match e {
                Event::Candidate(c) => lines += &c.line(None),
                Event::GatheringDone => done = true,
                _ => {}
            }
        }
        assert!(done && lines.contains("abc.local 1000 typ host"));
        assert!(lines.contains("198.51.100.7 4444 typ srflx raddr 0.0.0.0 rport 0"));
        assert!(!lines.contains("192.168"));
    }

    /// Foundations group the candidates of one connection and are worth
    /// nothing outside it: nobody can try addresses against them.
    #[test]
    fn foundations_are_the_connections_own() {
        let gather = || {
            let now = Instant::now();
            let mut ice = Ice::new(true, Credentials::random(), false, now);
            let mut out = Vec::new();
            for socket in 0..3 {
                let base = ["192.168.1.2:1000", "192.168.1.2:1001", "10.0.0.1:1000"][socket];
                ice.add_socket(socket, at(base), Some(format!("{socket}.local")));
                if socket == 1 {
                    ice.restart(Credentials::random());
                }
            }
            while let Some(e) = ice.poll_event() {
                if let Event::Candidate(c) = e {
                    out.push(c.foundation);
                }
            }
            out
        };
        let (a, b) = (gather(), gather());
        assert_eq!(a[0], a[a.len() - 2], "stable, also over a restart: {a:?}");
        assert_ne!(a[0], a[a.len() - 1]);
        assert_ne!(a[0], b[0]);
    }

    #[test]
    fn checks_of_strangers_and_unproven_data_are_ignored() {
        let mut net = Net::new();
        net.signal();
        net.run(SECOND);
        let stranger = at("198.51.100.99:9");
        let user = format!("{}:x", net.sides[0].ice.local.ufrag);
        let attrs = [Attr::Username(user.as_bytes()), Attr::Controlling(1)];
        let forged = stun::encode(
            Class::Request,
            stun::BINDING,
            &stun::new_tx(),
            &attrs,
            Some(b"guess"),
            true,
        );
        let ice = &mut net.sides[0].ice;
        assert_eq!(ice.handle(0, stranger, &forged, net.now), None);
        assert_eq!(ice.handle(0, stranger, b"\x80data", net.now), None);
        assert_eq!(ice.poll_out(), None);
        assert_eq!(ice.pairs.len(), 1);
    }
}
