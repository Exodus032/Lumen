//! A TURN client (RFC 8656) without IO: one allocation of a relayed UDP
//! address, its permissions and channels.

use std::collections::VecDeque;
use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

use crate::candidate::RelayProtocol;
use crate::hash::md5;
use crate::stun::{self, Attr, Class, Message, TxId};
use crate::wire::put16;

const FIRST_RETRY: Duration = Duration::from_millis(500);
/// Transmissions of a request over UDP (about 15 s in all).
const TRIES: u32 = 5;
/// Give up on a request over TCP after this time.
const STREAM_WAIT: Duration = Duration::from_secs(15);
/// Permissions last five minutes, channels ten (RFC 8656 §9, §12).
const PERMISSION_REFRESH: Duration = Duration::from_secs(4 * 60);
const MAX_PEERS: usize = 128;
/// Bytes of an unfinished message from a TCP connection.
const MAX_BUFFER: usize = 70 * 1024;

/// Server and credentials. (`Debug` never shows the credentials.)
#[derive(Clone)]
pub(crate) struct Config {
    pub server: SocketAddr,
    pub protocol: RelayProtocol,
    pub username: String,
    pub password: String,
    /// The page's name for the server.
    pub url: String,
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Turn({})", self.url)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ask {
    Allocate,
    Refresh,
    Permission(IpAddr),
    Channel(u16, SocketAddr),
}

struct Pending {
    tx: TxId,
    ask: Ask,
    data: Vec<u8>,
    tries: u32,
    next_at: Instant,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Event {
    /// The relayed address, and ours as the server sees it.
    Allocated(SocketAddr, Option<SocketAddr>),
    /// No (more) relaying; error code (701: unreachable) and text.
    Failed(u16, String),
    Data(SocketAddr, Vec<u8>),
}

struct Channel {
    number: u16,
    peer: SocketAddr,
    bound: bool,
    refresh_at: Instant,
}

pub(crate) struct Turn {
    pub config: Config,
    username: Vec<u8>,
    realm: Vec<u8>,
    nonce: Vec<u8>,
    key: Option<[u8; 16]>,
    pub relayed: Option<SocketAddr>,
    dead: bool,
    /// Addresses the relay lets through, and when to renew that.
    permissions: Vec<(IpAddr, Instant)>,
    channels: Vec<Channel>,
    pending: Vec<Pending>,
    refresh_at: Option<Instant>,
    /// Bytes of a TCP connection that make no whole message yet.
    buffer: Vec<u8>,
    out: VecDeque<Vec<u8>>,
    events: VecDeque<Event>,
}

impl Turn {
    pub fn new(config: Config, now: Instant) -> Turn {
        let mut turn = Turn {
            username: config.username.clone().into_bytes(),
            config,
            realm: Vec::new(),
            nonce: Vec::new(),
            key: None,
            relayed: None,
            dead: false,
            permissions: Vec::new(),
            channels: Vec::new(),
            pending: Vec::new(),
            refresh_at: None,
            buffer: Vec::new(),
            out: VecDeque::new(),
            events: VecDeque::new(),
        };
        turn.ask(Ask::Allocate, now);
        turn
    }

    fn stream(&self) -> bool {
        self.config.protocol != RelayProtocol::Udp
    }

    pub fn poll_out(&mut self) -> Option<Vec<u8>> {
        self.out.pop_front()
    }

    pub fn poll_event(&mut self) -> Option<Event> {
        self.events.pop_front()
    }

    pub fn timeout(&self) -> Option<Instant> {
        let refresh = self.relayed.and(self.refresh_at);
        self.pending
            .iter()
            .map(|p| p.next_at)
            .chain(refresh)
            .chain(self.permissions.iter().map(|p| p.1))
            .chain(self.channels.iter().map(|c| c.refresh_at))
            .min()
    }

    pub fn on_timeout(&mut self, now: Instant) {
        if self.dead {
            return;
        }
        let stream = self.stream();
        let mut lost = Vec::new();
        for (i, p) in self.pending.iter_mut().enumerate() {
            if p.next_at > now {
                continue;
            }
            if stream || p.tries == TRIES {
                lost.push(i);
                continue;
            }
            p.next_at = now + FIRST_RETRY * 2u32.pow(p.tries);
            p.tries += 1;
            self.out.push_back(p.data.clone());
        }
        for i in lost.into_iter().rev() {
            let p = self.pending.remove(i);
            if matches!(p.ask, Ask::Allocate | Ask::Refresh) {
                self.fail(701, "TURN allocate request timed out.");
                return;
            }
        }
        if self.relayed.is_some() && self.refresh_at.is_some_and(|at| at <= now) {
            self.refresh_at = None;
            self.ask(Ask::Refresh, now);
        }
        let mut renew = Vec::new();
        for (ip, at) in &mut self.permissions {
            if *at <= now {
                *at = now + PERMISSION_REFRESH;
                renew.push(Ask::Permission(*ip));
            }
        }
        for c in &mut self.channels {
            if c.refresh_at <= now {
                c.refresh_at = now + PERMISSION_REFRESH;
                renew.push(Ask::Channel(c.number, c.peer));
            }
        }
        for ask in renew {
            self.ask(ask, now);
        }
    }

    pub fn fail(&mut self, code: u16, why: &str) {
        if !self.dead {
            self.dead = true;
            self.relayed = None;
            self.pending.clear();
            self.permissions.clear();
            self.channels.clear();
            self.refresh_at = None;
            self.events.push_back(Event::Failed(code, why.to_owned()));
        }
    }

    fn ask(&mut self, ask: Ask, now: Instant) {
        let tx = stun::new_tx();
        let mut attrs = Vec::new();
        let method = match ask {
            Ask::Allocate => {
                attrs.push(Attr::Transport(17));
                stun::ALLOCATE
            }
            Ask::Refresh => {
                attrs.push(Attr::Lifetime(600));
                stun::REFRESH
            }
            Ask::Permission(ip) => {
                attrs.push(Attr::XorPeer(SocketAddr::new(ip, 0)));
                stun::CREATE_PERMISSION
            }
            Ask::Channel(number, peer) => {
                attrs.extend([Attr::Channel(number), Attr::XorPeer(peer)]);
                stun::CHANNEL_BIND
            }
        };
        if self.key.is_some() {
            attrs.extend([
                Attr::Username(&self.username),
                Attr::Realm(&self.realm),
                Attr::Nonce(&self.nonce),
            ]);
        }
        let key = self.key.as_ref().map(|k| &k[..]);
        let data = stun::encode(Class::Request, method, &tx, &attrs, key, false);
        self.out.push_back(data.clone());
        let wait = if self.stream() {
            STREAM_WAIT
        } else {
            FIRST_RETRY
        };
        self.pending.push(Pending {
            tx,
            ask,
            data,
            tries: 1,
            next_at: now + wait,
        });
    }

    /// Let packets from and to `ip` through.
    pub fn permit(&mut self, ip: IpAddr, now: Instant) {
        if self.relayed.is_some()
            && self.permissions.len() < MAX_PEERS
            && self.permissions.iter().all(|p| p.0 != ip)
        {
            self.permissions.push((ip, now + PERMISSION_REFRESH));
            self.ask(Ask::Permission(ip), now);
        }
    }

    /// Use the short header for packets to `peer` from now on.
    pub fn bind(&mut self, peer: SocketAddr, now: Instant) {
        if self.relayed.is_some()
            && self.channels.len() < MAX_PEERS
            && self.channels.iter().all(|c| c.peer != peer)
        {
            let number = 0x4000 + self.channels.len() as u16;
            self.channels.push(Channel {
                number,
                peer,
                bound: false,
                refresh_at: now + PERMISSION_REFRESH,
            });
            self.ask(Ask::Channel(number, peer), now);
        }
    }

    pub fn send(&mut self, peer: SocketAddr, data: &[u8]) {
        if self.relayed.is_none() {
            return;
        }
        let packet = match self.channels.iter().find(|c| c.bound && c.peer == peer) {
            Some(c) => {
                let mut p = Vec::with_capacity(data.len() + 7);
                put16(&mut p, c.number);
                put16(&mut p, data.len() as u16);
                p.extend_from_slice(data);
                if self.stream() {
                    p.resize(p.len().next_multiple_of(4), 0);
                }
                p
            }
            None => stun::encode(
                Class::Indication,
                stun::SEND,
                &stun::new_tx(),
                &[Attr::XorPeer(peer), Attr::Data(data)],
                None,
                false,
            ),
        };
        self.out.push_back(packet);
    }

    /// Free the allocation (the connection is closing).
    pub fn release(&mut self) {
        if self.relayed.take().is_some() {
            let tx = stun::new_tx();
            let attrs = [
                Attr::Lifetime(0),
                Attr::Username(&self.username),
                Attr::Realm(&self.realm),
                Attr::Nonce(&self.nonce),
            ];
            let key = self.key.as_ref().map(|k| &k[..]);
            let data = stun::encode(Class::Request, stun::REFRESH, &tx, &attrs, key, false);
            self.out.push_back(data);
        }
        self.dead = true;
    }

    /// Bytes from a TCP connection: whole messages are handled, the rest waits.
    pub fn handle_stream(&mut self, bytes: &[u8], now: Instant) {
        self.buffer.extend_from_slice(bytes);
        loop {
            let b = &self.buffer;
            if self.dead || b.len() < 4 {
                break;
            }
            let len = usize::from(u16::from_be_bytes([b[2], b[3]]));
            let whole = match b[0] >> 6 {
                0 => 20 + len,
                1 => 4 + len.next_multiple_of(4),
                _ => {
                    self.fail(701, "The TURN server sent an unknown message.");
                    break;
                }
            };
            if b.len() < whole {
                if b.len() > MAX_BUFFER {
                    self.fail(701, "The TURN server sent too large a message.");
                }
                break;
            }
            let rest = self.buffer.split_off(whole);
            let message = std::mem::replace(&mut self.buffer, rest);
            self.handle(&message, now);
        }
    }

    /// A message from the server.
    pub fn handle(&mut self, data: &[u8], now: Instant) {
        if self.dead {
            return;
        }
        if data.first().is_some_and(|b| b >> 6 == 1) {
            let Some((head, body)) = data.split_first_chunk::<4>() else {
                return;
            };
            let number = u16::from_be_bytes([head[0], head[1]]);
            let len = usize::from(u16::from_be_bytes([head[2], head[3]]));
            let peer = self.channels.iter().find(|c| c.number == number);
            if let (Some(channel), Some(body)) = (peer, body.get(..len)) {
                self.events
                    .push_back(Event::Data(channel.peer, body.to_vec()));
            }
            return;
        }
        let Some(m) = Message::parse(data) else {
            return;
        };
        if m.class == Class::Indication {
            let peer = m.find(|a| match a {
                Attr::XorPeer(at) => Some(*at),
                _ => None,
            });
            let body = m.find(|a| match a {
                Attr::Data(d) => Some(*d),
                _ => None,
            });
            if let (stun::DATA, Some(peer), Some(body)) = (m.method, peer, body)
                && self.permissions.iter().any(|p| p.0 == peer.ip())
            {
                self.events.push_back(Event::Data(peer, body.to_vec()));
            }
            return;
        }
        let Some(at) = self.pending.iter().position(|p| p.tx == m.tx) else {
            return;
        };
        let ask = self.pending[at].ask;
        match (m.class, m.error()) {
            (Class::Success, _) => {
                if self.key.is_some_and(|k| !m.verify(&k)) {
                    return; // forged
                }
                self.pending.remove(at);
                self.granted(ask, &m, now);
            }
            (Class::Error, Some((code, reason))) => {
                self.pending.remove(at);
                self.refused(ask, code, reason, &m, now);
            }
            _ => {}
        }
    }

    fn granted(&mut self, ask: Ask, m: &Message<'_>, now: Instant) {
        let lifetime = m
            .find(|a| match a {
                Attr::Lifetime(s) => Some(*s),
                _ => None,
            })
            .unwrap_or(600);
        match ask {
            Ask::Allocate => {
                let relayed = m.find(|a| match a {
                    Attr::XorRelayed(at) => Some(*at),
                    _ => None,
                });
                let Some(relayed) = relayed else {
                    self.fail(701, "The TURN server gave no address.");
                    return;
                };
                self.relayed = Some(relayed);
                self.events.push_back(Event::Allocated(relayed, m.mapped()));
            }
            Ask::Channel(number, _) => {
                if let Some(c) = self.channels.iter_mut().find(|c| c.number == number) {
                    c.bound = true;
                }
                return;
            }
            Ask::Refresh => {}
            Ask::Permission(_) => return,
        }
        let refresh = Duration::from_secs(u64::from(lifetime.saturating_sub(60).max(30)));
        self.refresh_at = Some(now + refresh);
    }

    fn refused(&mut self, ask: Ask, code: u16, reason: &[u8], m: &Message<'_>, now: Instant) {
        let text = |pick: fn(&Attr<'_>) -> Option<Vec<u8>>| m.find(|a| pick(a));
        let nonce = text(|a| match a {
            Attr::Nonce(n) => Some(n.to_vec()),
            _ => None,
        });
        let realm = text(|a| match a {
            Attr::Realm(r) => Some(r.to_vec()),
            _ => None,
        });
        match (code, nonce) {
            // The first answer names realm and nonce; wrong credentials get
            // the same answer again.
            (401, Some(nonce)) if self.key.is_none() => {
                self.realm = realm.unwrap_or_default();
                self.nonce = nonce;
                let secret = [
                    &self.username,
                    &b":"[..],
                    &self.realm,
                    b":",
                    self.config.password.as_bytes(),
                ]
                .concat();
                self.key = Some(md5(&secret));
                self.ask(ask, now);
            }
            (438, Some(nonce)) if nonce != self.nonce => {
                self.nonce = nonce;
                self.ask(ask, now);
            }
            _ if matches!(ask, Ask::Allocate | Ask::Refresh) => {
                self.fail(code, &String::from_utf8_lossy(reason));
            }
            _ => {}
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The server side of one allocation, for tests.
    pub(crate) struct FakeServer {
        pub relayed: SocketAddr,
        pub user: &'static str,
        pub password: &'static str,
        nonce: Vec<u8>,
        pub permitted: Vec<IpAddr>,
        channels: Vec<(u16, SocketAddr)>,
        pub allocated: bool,
    }

    pub(crate) enum Out {
        /// To the client.
        Reply(Vec<u8>),
        /// Relayed to a peer.
        Relay(SocketAddr, Vec<u8>),
        Nothing,
    }

    impl FakeServer {
        pub fn new(relayed: SocketAddr, user: &'static str, password: &'static str) -> FakeServer {
            FakeServer {
                relayed,
                user,
                password,
                nonce: b"n1".to_vec(),
                permitted: Vec::new(),
                channels: Vec::new(),
                allocated: false,
            }
        }

        pub fn expire_nonce(&mut self) {
            self.nonce = b"n2".to_vec();
        }

        pub fn handle(&mut self, from: SocketAddr, data: &[u8]) -> Out {
            if data[0] >> 6 == 1 {
                let number = u16::from_be_bytes([data[0], data[1]]);
                let len = usize::from(u16::from_be_bytes([data[2], data[3]]));
                let c = self.channels.iter().find(|c| c.0 == number).unwrap();
                return Out::Relay(c.1, data[4..4 + len].to_vec());
            }
            let m = Message::parse(data).unwrap();
            let peer = m.find(|a| match a {
                Attr::XorPeer(at) => Some(*at),
                _ => None,
            });
            if m.class == Class::Indication {
                let body = m.find(|a| match a {
                    Attr::Data(d) => Some(d.to_vec()),
                    _ => None,
                });
                let peer = peer.unwrap();
                if !self.permitted.contains(&peer.ip()) {
                    return Out::Nothing;
                }
                return Out::Relay(peer, body.unwrap());
            }
            let key = md5(format!("{}:realm:{}", self.user, self.password).as_bytes());
            let nonce = m.find(|a| match a {
                Attr::Nonce(n) => Some(n.to_vec()),
                _ => None,
            });
            let refuse = |code, nonce: &[u8]| {
                let attrs = [
                    Attr::Error(code, b"No"),
                    Attr::Realm(b"realm"),
                    Attr::Nonce(nonce),
                ];
                Out::Reply(stun::encode(
                    Class::Error,
                    m.method,
                    &m.tx,
                    &attrs,
                    None,
                    false,
                ))
            };
            if !m.verify(&key) {
                return refuse(401, &self.nonce);
            }
            if nonce.as_deref() != Some(&self.nonce[..]) {
                return refuse(438, &self.nonce);
            }
            let mut attrs = Vec::new();
            match m.method {
                stun::ALLOCATE => {
                    self.allocated = true;
                    attrs.extend([
                        Attr::XorRelayed(self.relayed),
                        Attr::XorMapped(from),
                        Attr::Lifetime(600),
                    ]);
                }
                stun::REFRESH => {
                    let zero = m.find(|a| matches!(a, Attr::Lifetime(0)).then_some(()));
                    self.allocated = zero.is_none();
                    attrs.push(Attr::Lifetime(600));
                }
                stun::CREATE_PERMISSION => self.permitted.push(peer.unwrap().ip()),
                stun::CHANNEL_BIND => {
                    let number = m.find(|a| match a {
                        Attr::Channel(n) => Some(*n),
                        _ => None,
                    });
                    self.permitted.push(peer.unwrap().ip());
                    self.channels.push((number.unwrap(), peer.unwrap()));
                }
                other => panic!("method {other}"),
            }
            Out::Reply(stun::encode(
                Class::Success,
                m.method,
                &m.tx,
                &attrs,
                Some(&key),
                false,
            ))
        }

        /// A peer's packet to the relayed address, as the client gets it.
        pub fn inbound(&self, peer: SocketAddr, data: &[u8]) -> Option<Vec<u8>> {
            if let Some(c) = self.channels.iter().find(|c| c.1 == peer) {
                let mut p = c.0.to_be_bytes().to_vec();
                put16(&mut p, data.len() as u16);
                p.extend_from_slice(data);
                return Some(p);
            }
            self.permitted.contains(&peer.ip()).then(|| {
                let attrs = [Attr::XorPeer(peer), Attr::Data(data)];
                stun::encode(
                    Class::Indication,
                    stun::DATA,
                    &stun::new_tx(),
                    &attrs,
                    None,
                    false,
                )
            })
        }
    }

    fn config(protocol: RelayProtocol) -> Config {
        Config {
            server: "192.0.2.1:3478".parse().unwrap(),
            protocol,
            username: "user".into(),
            password: "secret".into(),
            url: "turn:192.0.2.1".into(),
        }
    }

    fn exchange(
        turn: &mut Turn,
        server: &mut FakeServer,
        now: Instant,
    ) -> Vec<(SocketAddr, Vec<u8>)> {
        let client = "198.51.100.1:4000".parse().unwrap();
        let mut relayed = Vec::new();
        while let Some(d) = turn.poll_out() {
            match server.handle(client, &d) {
                Out::Reply(r) if turn.stream() => {
                    // TCP cuts messages anywhere.
                    for part in r.chunks(7) {
                        turn.handle_stream(part, now);
                    }
                }
                Out::Reply(r) => turn.handle(&r, now),
                Out::Relay(to, data) => relayed.push((to, data)),
                Out::Nothing => {}
            }
        }
        relayed
    }

    #[test]
    fn allocation_permissions_channels_and_refresh() {
        for protocol in [RelayProtocol::Udp, RelayProtocol::Tls] {
            let mut now = Instant::now();
            let relayed = "203.0.113.5:6000".parse().unwrap();
            let peer: SocketAddr = "198.51.100.9:7000".parse().unwrap();
            let mut server = FakeServer::new(relayed, "user", "secret");
            let mut turn = Turn::new(config(protocol), now);
            exchange(&mut turn, &mut server, now);
            assert_eq!(
                turn.poll_event(),
                Some(Event::Allocated(relayed, "198.51.100.1:4000".parse().ok()))
            );
            turn.permit(peer.ip(), now);
            exchange(&mut turn, &mut server, now);
            turn.send(peer, b"one");
            assert_eq!(
                exchange(&mut turn, &mut server, now),
                [(peer, b"one".to_vec())]
            );
            let inbound = server.inbound(peer, b"two").unwrap();
            turn.handle(&inbound, now);
            assert_eq!(turn.poll_event(), Some(Event::Data(peer, b"two".to_vec())));
            // With a new nonce the channel is bound at the second attempt.
            server.expire_nonce();
            turn.bind(peer, now);
            exchange(&mut turn, &mut server, now);
            turn.send(peer, b"three");
            assert_eq!(turn.out[0][0] >> 6, 1);
            assert_eq!(
                exchange(&mut turn, &mut server, now),
                [(peer, b"three".to_vec())]
            );
            let mut inbound = server.inbound(peer, b"four").unwrap();
            if turn.stream() {
                inbound.resize(inbound.len().next_multiple_of(4), 0);
                turn.handle_stream(&inbound, now);
            } else {
                turn.handle(&inbound, now);
            }
            assert_eq!(turn.poll_event(), Some(Event::Data(peer, b"four".to_vec())));
            now += Duration::from_secs(560);
            turn.on_timeout(now);
            exchange(&mut turn, &mut server, now);
            assert!(turn.relayed.is_some() && turn.poll_event().is_none());
            turn.release();
            exchange(&mut turn, &mut server, now);
            assert!(!server.allocated);
        }
    }

    #[test]
    fn wrong_credentials_and_silence_fail_and_leave_no_trace_of_the_password() {
        let mut now = Instant::now();
        let mut server = FakeServer::new("203.0.113.5:6000".parse().unwrap(), "user", "other");
        let mut turn = Turn::new(config(RelayProtocol::Udp), now);
        exchange(&mut turn, &mut server, now);
        assert_eq!(turn.poll_event(), Some(Event::Failed(401, "No".into())));
        assert!(!format!("{:?}", turn.config).contains("secret"));
        assert!(!format!("{:?}", turn.config).contains("user"));

        let mut turn = Turn::new(config(RelayProtocol::Udp), now);
        while let Some(at) = turn.timeout() {
            now = at;
            turn.on_timeout(now);
        }
        assert!(matches!(turn.poll_event(), Some(Event::Failed(701, _))));
        assert_eq!(turn.out.len(), TRIES as usize);
    }

    #[test]
    fn hostile_servers_cannot_break_the_client() {
        let now = Instant::now();
        let mut x = 7u32;
        for _ in 0..3000 {
            let mut turn = Turn::new(config(RelayProtocol::Tcp), now);
            let mut data = Vec::new();
            for _ in 0..x % 200 {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                data.push((x >> 24) as u8 & if x & 256 == 0 { 0x43 } else { 0xff });
            }
            x = x.wrapping_add(1);
            for part in data.chunks(9) {
                turn.handle_stream(part, now);
            }
            turn.handle(&data, now);
        }
    }
}
