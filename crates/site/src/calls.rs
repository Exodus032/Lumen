//! The network of WebRTC for a process without one: datagrams, TURN servers
//! and names. The connections themselves (ICE, DTLS, SRTP) are in the page's
//! process, which gets a [`Net`] that asks the browser ([`RemoteNet`]).
//!
//! What a process could do with a bare socket the browser prevents as Chrome
//! does: until an address has answered with STUN, only STUN goes there, and a
//! server connection begins with STUN.

use std::collections::{HashMap, HashSet};
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use lumen_common::rtc::{Alias, Datagrams, Got, Net, StreamWriter};

use crate::choice;
use crate::fetch::{Ask, Bytes, Flow, Send, Tell, next_id};
use crate::wire::{Get, Malformed, Put, Result, Wire};

/// Most sockets, servers and names of one process, and questions at a time.
const MOST: usize = 256;

/// Bytes that arrived there before the browser hears of it.
const STEP: usize = 64 << 10;

/// Most addresses that a socket knows.
const PEERS: usize = 4096;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A site's process → the browser.
#[derive(Debug, PartialEq)]
pub enum Call {
    Addresses,
    Bind(IpAddr),
    Name(IpAddr),
    Find(String),
    Resolve(String, u16),
    Stream {
        host: String,
        port: u16,
        secure: bool,
    },
    /// Through the socket (to an address) or to the server.
    Send(Option<SocketAddr>, Bytes),
    /// So many bytes have arrived.
    Taken(usize),
    /// Nobody needs it any more.
    Over,
}
choice!(Call {
    0 => Addresses,
    1 => Bind(a),
    2 => Name(a),
    3 => Find(a),
    4 => Resolve(a, b),
    5 => Stream { host, port, secure },
    6 => Send(a, b),
    7 => Taken(a),
    8 => Over,
});

/// The browser → a site's process.
#[derive(Debug, PartialEq)]
pub enum Said {
    Addresses(bool, Vec<IpAddr>),
    /// The port.
    Bound(Option<u16>),
    Named(Option<String>),
    Found(Vec<IpAddr>),
    Resolved(Vec<SocketAddr>),
    Packet(SocketAddr, Bytes),
    /// The server's address: it is connected.
    Up(SocketAddr),
    Data(Bytes),
    /// The connection is over, or came to nothing.
    Down(Option<String>),
}
choice!(Said {
    0 => Addresses(a, b),
    1 => Bound(a),
    2 => Named(a),
    3 => Found(a),
    4 => Resolved(a),
    5 => Packet(a, b),
    6 => Up(a),
    7 => Data(a),
    8 => Down(a),
});

impl Wire for IpAddr {
    fn put(&self, to: &mut Put<'_>) {
        match self {
            IpAddr::V4(ip) => {
                to.out.u8(4);
                ip.octets().put(to);
            }
            IpAddr::V6(ip) => {
                to.out.u8(6);
                ip.octets().put(to);
            }
        }
    }
    fn get(from: &mut Get<'_>) -> Result<IpAddr> {
        match from.from.u8()? {
            4 => <[u8; 4]>::get(from).map(IpAddr::from),
            6 => <[u8; 16]>::get(from).map(IpAddr::from),
            _ => Err(Malformed),
        }
    }
}

impl Wire for SocketAddr {
    fn put(&self, to: &mut Put<'_>) {
        self.ip().put(to);
        self.port().put(to);
    }
    fn get(from: &mut Get<'_>) -> Result<SocketAddr> {
        Ok(SocketAddr::new(Wire::get(from)?, Wire::get(from)?))
    }
}

// --- the site's process ------------------------------------------------------

/// The browser's network.
pub struct RemoteNet {
    send: Send<Ask>,
    waiting: Mutex<HashMap<u64, Waits>>,
}

struct Waits {
    /// Takes answers.
    answer: Sender<Said>,
    /// … and datagrams.
    got: Option<Got>,
    /// Bytes that arrived and were not told.
    taken: usize,
}

/// Something of ours that the browser holds.
struct Held {
    net: Arc<RemoteNet>,
    id: u64,
}

impl Drop for Held {
    fn drop(&mut self) {
        lock(&self.net.waiting).remove(&self.id);
        self.net.call(self.id, Call::Over);
    }
}

struct Named {
    _held: Held,
    name: String,
}

impl Alias for Named {
    fn as_str(&self) -> &str {
        &self.name
    }
}

impl Datagrams for Held {
    fn send_to(&self, data: &[u8], to: SocketAddr) {
        let data = Bytes(data.to_vec());
        self.net.call(self.id, Call::Send(Some(to), data));
    }
}

impl StreamWriter for Held {
    fn send(&mut self, data: &[u8]) -> io::Result<()> {
        let data = Bytes(data.to_vec());
        match self.net.call(self.id, Call::Send(None, data)) {
            true => Ok(()),
            false => Err(io::ErrorKind::BrokenPipe.into()),
        }
    }
}

/// [`RemoteNet`] for those who hold on to it.
pub struct Line(pub Arc<RemoteNet>);

impl RemoteNet {
    pub fn new(send: Send<Ask>) -> Arc<RemoteNet> {
        Arc::new(RemoteNet {
            send,
            waiting: Mutex::default(),
        })
    }

    fn call(&self, id: u64, call: Call) -> bool {
        (self.send)(Ask::Call { id, call })
    }

    /// The browser is gone.
    pub fn over(&self) {
        let waiting = std::mem::take(&mut *lock(&self.waiting));
        drop(waiting);
    }

    pub fn told(&self, id: u64, said: Said) {
        let mut waiting = lock(&self.waiting);
        let Some(waits) = waiting.get_mut(&id) else {
            return;
        };
        let Said::Packet(from, data) = said else {
            let _ = waits.answer.send(said);
            return;
        };
        waits.taken += data.0.len();
        let taken = (waits.taken >= STEP).then(|| std::mem::take(&mut waits.taken));
        let goes_on = waits.got.as_mut().is_some_and(|got| got(from, &data.0));
        if !goes_on {
            waits.got = None;
        }
        drop(waiting);
        if let Some(bytes) = taken {
            self.call(id, Call::Taken(bytes));
        }
    }
}

impl Line {
    fn start(&self, call: Call, got: Option<Got>) -> (Held, Receiver<Said>) {
        let id = next_id();
        let (answer, answers) = channel();
        let waits = Waits {
            answer,
            got,
            taken: 0,
        };
        lock(&self.0.waiting).insert(id, waits);
        let held = Held {
            net: Arc::clone(&self.0),
            id,
        };
        if !self.0.call(id, call) {
            lock(&self.0.waiting).remove(&id);
        }
        (held, answers)
    }

    fn ask(&self, call: Call) -> Option<Said> {
        let (_held, answers) = self.start(call, None);
        answers.recv().ok()
    }

    fn own(&self) -> (bool, Vec<IpAddr>) {
        match self.ask(Call::Addresses) {
            Some(Said::Addresses(streams_only, all)) => (streams_only, all),
            _ => (true, Vec::new()),
        }
    }
}

impl Net for Line {
    fn streams_only(&self) -> bool {
        self.own().0
    }

    fn addresses(&self) -> Vec<IpAddr> {
        self.own().1
    }

    fn bind(&self, at: IpAddr, got: Got) -> Option<(Box<dyn Datagrams>, u16)> {
        let (held, answers) = self.start(Call::Bind(at), Some(got));
        match answers.recv() {
            Ok(Said::Bound(Some(port))) => Some((Box::new(held), port)),
            _ => None,
        }
    }

    fn name(&self, at: IpAddr) -> Option<Box<dyn Alias>> {
        let (held, answers) = self.start(Call::Name(at), None);
        match answers.recv() {
            Ok(Said::Named(Some(name))) => Some(Box::new(Named { _held: held, name })),
            _ => None,
        }
    }

    fn find(&self, name: &str) -> Vec<IpAddr> {
        match self.ask(Call::Find(name.to_owned())) {
            Some(Said::Found(all)) => all,
            _ => Vec::new(),
        }
    }

    fn resolve(&self, host: &str, port: u16) -> Vec<SocketAddr> {
        match self.ask(Call::Resolve(host.to_owned(), port)) {
            Some(Said::Resolved(all)) => all,
            _ => Vec::new(),
        }
    }

    fn stream(
        &self,
        (host, port): (&str, u16),
        secure: bool,
        up: &mut dyn FnMut(SocketAddr, Box<dyn StreamWriter>) -> bool,
        data: &mut dyn FnMut(&[u8]) -> bool,
    ) -> io::Result<()> {
        let call = Call::Stream {
            host: host.to_owned(),
            port,
            secure,
        };
        let (held, answers) = self.start(call, None);
        let (net, id) = (Arc::clone(&self.0), held.id);
        let mut held = Some(held);
        let mut taken = 0;
        loop {
            match answers.recv() {
                Ok(Said::Up(at)) => {
                    // (Dropping it ends the connection.)
                    let Some(writer) = held.take() else {
                        return Ok(());
                    };
                    if !up(at, Box::new(writer)) {
                        return Ok(());
                    }
                }
                Ok(Said::Data(bytes)) => {
                    if !data(&bytes.0) {
                        return Ok(());
                    }
                    taken += bytes.0.len();
                    if taken >= STEP {
                        net.call(id, Call::Taken(std::mem::take(&mut taken)));
                    }
                }
                Ok(Said::Down(Some(why))) => return Err(io::Error::other(why)),
                _ => return Ok(()),
            }
        }
    }
}

// --- the browser -------------------------------------------------------------

/// What a process has open.
pub struct Calls {
    net: Option<Arc<dyn Net>>,
    send: Send<Tell>,
    open: Arc<Mutex<HashMap<u64, Open>>>,
    busy: Arc<AtomicUsize>,
}

enum Open {
    Socket(
        Box<dyn Datagrams>,
        Arc<Mutex<HashSet<SocketAddr>>>,
        Arc<Flow>,
    ),
    Name(#[allow(dead_code)] Box<dyn Alias>),
    /// The way there, once it is up, and whether anything was sent.
    Stream(Option<Box<dyn StreamWriter>>, bool, Arc<Flow>),
}

/// A STUN message (RFC 8489 §5).
fn is_stun(data: &[u8]) -> bool {
    data.len() >= 20 && data[0] < 4 && data[4..8] == [0x21, 0x12, 0xA4, 0x42]
}

/// Chrome's rule against talking to other local or system services.
fn port_allowed(port: u16) -> bool {
    matches!(port, 53 | 80 | 443) || port >= 1024
}

/// Counts a question that is being answered.
struct Busy(Arc<AtomicUsize>);

impl Drop for Busy {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Calls {
    pub fn new(net: Option<Arc<dyn Net>>, send: Send<Tell>) -> Calls {
        Calls {
            net,
            send,
            open: Arc::default(),
            busy: Arc::default(),
        }
    }

    /// The process is gone.
    pub fn over(&self) {
        let open = std::mem::take(&mut *lock(&self.open));
        for open in open.values() {
            if let Open::Stream(_, _, flow) | Open::Socket(_, _, flow) = open {
                flow.stop();
            }
        }
        // (Some wake their threads as they go: not under the lock.)
        drop(open);
    }

    /// Never waits.
    pub fn called(&self, id: u64, call: Call) {
        match call {
            Call::Send(to, data) => self.sends(id, to, &data.0),
            Call::Taken(bytes) => {
                if let Some(Open::Socket(_, _, flow) | Open::Stream(_, _, flow)) =
                    lock(&self.open).get(&id)
                {
                    flow.taken(bytes);
                }
            }
            Call::Over => {
                let open = lock(&self.open).remove(&id);
                if let Some(Open::Stream(_, _, flow) | Open::Socket(_, _, flow)) = &open {
                    flow.stop();
                }
                drop(open);
            }
            call => self.ask(id, call),
        }
    }

    fn sends(&self, id: u64, to: Option<SocketAddr>, data: &[u8]) {
        let mut open = lock(&self.open);
        match (open.get_mut(&id), to) {
            (Some(Open::Socket(socket, peers, _)), Some(to)) => {
                if is_stun(data) || lock(peers).contains(&to) {
                    socket.send_to(data, to);
                }
            }
            (Some(Open::Stream(Some(way), begun, _)), None) => {
                if !*begun && !is_stun(data) {
                    return;
                }
                *begun = true;
                if way.send(data).is_err() {
                    open.remove(&id);
                }
            }
            _ => {}
        }
    }

    fn ask(&self, id: u64, call: Call) {
        let nothing = match &call {
            Call::Addresses => Said::Addresses(true, Vec::new()),
            Call::Bind(_) => Said::Bound(None),
            Call::Name(_) => Said::Named(None),
            Call::Find(_) => Said::Found(Vec::new()),
            Call::Resolve(..) => Said::Resolved(Vec::new()),
            _ => Said::Down(None),
        };
        let refuse = |said| {
            (self.send)(Tell::Call { id, said });
        };
        let Some(net) = self.net.clone() else {
            return refuse(nothing);
        };
        self.busy.fetch_add(1, Ordering::AcqRel);
        let busy = Busy(Arc::clone(&self.busy));
        let many = busy.0.load(Ordering::Acquire) > MOST || lock(&self.open).len() >= MOST;
        if many || lock(&self.open).contains_key(&id) {
            return refuse(nothing);
        }
        let (send, open) = (Arc::clone(&self.send), Arc::clone(&self.open));
        let started = std::thread::Builder::new()
            .name("lumen-call".to_owned())
            .stack_size(512 << 10)
            .spawn(move || {
                let _busy = busy;
                let say = |said| send(Tell::Call { id, said });
                match call {
                    Call::Addresses => {
                        say(Said::Addresses(net.streams_only(), net.addresses()));
                    }
                    Call::Bind(at) => {
                        say(Said::Bound(bind(&*net, id, at, &send, &open)));
                    }
                    Call::Name(at) => {
                        let name = net.name(at);
                        let text = name.as_ref().map(|name| name.as_str().to_owned());
                        if let Some(name) = name {
                            lock(&open).insert(id, Open::Name(name));
                        }
                        say(Said::Named(text));
                    }
                    Call::Find(name) => {
                        say(Said::Found(net.find(&name)));
                    }
                    Call::Resolve(host, port) if port_allowed(port) => {
                        say(Said::Resolved(net.resolve(&host, port)));
                    }
                    Call::Stream { host, port, secure } if port_allowed(port) => {
                        let ended = stream(&*net, id, (&host, port), secure, &send, &open);
                        lock(&open).remove(&id);
                        say(Said::Down(ended.err().map(|e| e.to_string())));
                    }
                    _ => {
                        say(nothing);
                    }
                }
            });
        if let Err(e) = started {
            eprintln!("lumen: no thread for a call: {e}");
        }
    }
}

fn bind(
    net: &dyn Net,
    id: u64,
    at: IpAddr,
    send: &Send<Tell>,
    open: &Mutex<HashMap<u64, Open>>,
) -> Option<u16> {
    let (peers, flow) = (Arc::<Mutex<HashSet<_>>>::default(), Arc::<Flow>::default());
    let (known, way, send) = (Arc::clone(&peers), Arc::clone(&flow), Arc::clone(send));
    let got = move |from: SocketAddr, data: &[u8]| {
        if is_stun(data) {
            let mut known = lock(&known);
            if known.len() < PEERS {
                known.insert(from);
            }
        }
        let said = |data: &[u8]| Said::Packet(from, Bytes(data.to_vec()));
        // (A process that is behind loses some, as with any socket.)
        !way.is_stopped()
            && (!way.try_take(data.len())
                || send(Tell::Call {
                    id,
                    said: said(data),
                }))
    };
    let (socket, port) = net.bind(at, Box::new(got))?;
    lock(open).insert(id, Open::Socket(socket, peers, flow));
    Some(port)
}

fn stream(
    net: &dyn Net,
    id: u64,
    server: (&str, u16),
    secure: bool,
    send: &Send<Tell>,
    open: &Mutex<HashMap<u64, Open>>,
) -> io::Result<()> {
    let flow = Arc::<Flow>::default();
    lock(open).insert(id, Open::Stream(None, false, Arc::clone(&flow)));
    let mut up = |at, writer: Box<dyn StreamWriter>| {
        match lock(open).get_mut(&id) {
            Some(Open::Stream(way, ..)) => *way = Some(writer),
            // (It was given up meanwhile.)
            _ => return false,
        }
        send(Tell::Call {
            id,
            said: Said::Up(at),
        })
    };
    let mut data = |data: &[u8]| {
        flow.take(data.len())
            && send(Tell::Call {
                id,
                said: Said::Data(Bytes(data.to_vec())),
            })
    };
    net.stream(server, secure, &mut up, &mut data)
}

#[cfg(test)]
mod tests {
    use std::sync::OnceLock;
    use std::sync::Weak;
    use std::time::Duration;

    use super::*;

    /// Everything sent comes back from where it went; the first by itself.
    struct Echo;

    struct Back(Arc<Mutex<Got>>);

    impl Datagrams for Back {
        fn send_to(&self, data: &[u8], to: SocketAddr) {
            lock(&self.0)(to, data);
        }
    }

    struct Name;

    impl Alias for Name {
        fn as_str(&self) -> &str {
            "name.local"
        }
    }

    struct There(Sender<Vec<u8>>);

    impl StreamWriter for There {
        fn send(&mut self, data: &[u8]) -> io::Result<()> {
            self.0.send(data.to_vec()).map_err(io::Error::other)
        }
    }

    impl Net for Echo {
        fn streams_only(&self) -> bool {
            false
        }
        fn addresses(&self) -> Vec<IpAddr> {
            vec!["10.1.2.3".parse().unwrap(), "fe80::1".parse().unwrap()]
        }
        fn bind(&self, _: IpAddr, got: Got) -> Option<(Box<dyn Datagrams>, u16)> {
            Some((Box::new(Back(Arc::new(Mutex::new(got)))), 777))
        }
        fn name(&self, _: IpAddr) -> Option<Box<dyn Alias>> {
            Some(Box::new(Name))
        }
        fn find(&self, name: &str) -> Vec<IpAddr> {
            assert_eq!(name, "other.local");
            vec!["10.9.9.9".parse().unwrap()]
        }
        fn resolve(&self, _: &str, port: u16) -> Vec<SocketAddr> {
            vec![SocketAddr::new("10.0.0.1".parse().unwrap(), port)]
        }
        fn stream(
            &self,
            server: (&str, u16),
            secure: bool,
            up: &mut dyn FnMut(SocketAddr, Box<dyn StreamWriter>) -> bool,
            data: &mut dyn FnMut(&[u8]) -> bool,
        ) -> io::Result<()> {
            assert_eq!((server, secure), (("turn.test", 443), true));
            let (to, from) = channel();
            if up("10.0.0.2:443".parse().unwrap(), Box::new(There(to))) {
                while let Ok(sent) = from.recv() {
                    if !data(&sent) {
                        break;
                    }
                }
            }
            Ok(())
        }
    }

    /// Both ends, with threads for the pipes.
    fn line() -> (Line, Arc<Calls>) {
        let (asks, asked) = channel();
        let asks = Mutex::new(asks);
        let there = RemoteNet::new(Arc::new(move |ask| lock(&asks).send(ask).is_ok()));
        let (tells, told) = channel();
        let tells = Mutex::new(tells);
        let calls = Arc::new(Calls::new(
            Some(Arc::new(Echo)),
            Arc::new(move |tell| lock(&tells).send(tell).is_ok()),
        ));
        let browser = Arc::downgrade(&calls);
        std::thread::spawn(move || {
            while let Ok(Ask::Call { id, call }) = asked.recv() {
                let Some(calls) = browser.upgrade() else {
                    return;
                };
                calls.called(id, call);
            }
        });
        let site: Weak<RemoteNet> = Arc::downgrade(&there);
        std::thread::spawn(move || {
            while let Ok(Tell::Call { id, said }) = told.recv() {
                let Some(net) = site.upgrade() else { return };
                net.told(id, said);
            }
        });
        (Line(there), calls)
    }

    fn stun(end: u8) -> Vec<u8> {
        let mut data = vec![0; 20];
        data[4..8].copy_from_slice(&[0x21, 0x12, 0xA4, 0x42]);
        data[19] = end;
        data
    }

    #[test]
    fn datagrams_go_only_where_somebody_answered() {
        let (line, calls) = line();
        assert!(!line.streams_only());
        assert_eq!(line.addresses(), Echo.addresses());
        assert_eq!(line.find("other.local"), Echo.find("other.local"));
        assert_eq!(line.resolve("stun.test", 3478).len(), 1);
        assert!(line.resolve("mail.test", 25).is_empty());
        let (heard, hears) = channel();
        let got = move |from, data: &[u8]| heard.send((from, data.to_vec())).is_ok();
        let at = "10.1.2.3".parse().unwrap();
        let (socket, port) = line.bind(at, Box::new(got)).unwrap();
        assert_eq!(port, 777);
        let peer: SocketAddr = "10.7.7.7:9".parse().unwrap();
        let other: SocketAddr = "10.7.7.7:10".parse().unwrap();
        socket.send_to(b"nobody asked for this", peer);
        socket.send_to(&stun(1), peer);
        socket.send_to(b"media", peer);
        socket.send_to(b"elsewhere", other);
        socket.send_to(&stun(2), other);
        let next = || hears.recv_timeout(Duration::from_secs(20)).unwrap();
        assert_eq!(next(), (peer, stun(1)));
        assert_eq!(next(), (peer, b"media".to_vec()));
        assert_eq!(next(), (other, stun(2)));
        let name = line.name(at).unwrap();
        assert_eq!(name.as_str(), "name.local");
        assert_eq!(lock(&calls.open).len(), 2);
        drop((name, socket));
        for _ in 0..2000 {
            if lock(&calls.open).is_empty() {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("still open");
    }

    #[test]
    fn servers_are_talked_to_until_somebody_hangs_up() {
        let (line, _calls) = line();
        let writer: OnceLock<Mutex<Box<dyn StreamWriter>>> = OnceLock::new();
        let mut heard = Vec::new();
        let ended = line.stream(
            ("turn.test", 443),
            true,
            &mut |at, mut way| {
                assert_eq!(at, "10.0.0.2:443".parse().unwrap());
                way.send(b"HELO").unwrap();
                way.send(&stun(3)).unwrap();
                way.send(b"more").unwrap();
                writer.set(Mutex::new(way)).is_ok()
            },
            &mut |data| {
                heard.push(data.to_vec());
                heard.len() < 2
            },
        );
        assert!(ended.is_ok());
        assert_eq!(heard, [stun(3), b"more".to_vec()]);
        let refused = line.stream(("a.test", 25), false, &mut |_, _| true, &mut |_| true);
        assert!(refused.is_ok(), "over at once");
    }
}
