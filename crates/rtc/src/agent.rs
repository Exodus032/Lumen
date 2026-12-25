//! The transport of one connection: a thread that owns the sockets and
//! drives ICE, DTLS, SCTP and the data channels.
//!
//! Every socket has a small reader thread; they, the tab thread and the
//! helpers that resolve names all feed one queue, so the thread sleeps until
//! something happens or a timer is due. Dropping the [`Handle`] ends it all.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Condvar, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use lumen_common::rtc::{Candidate, ChannelInit, Configuration, Event, Shown, Stat, StatValue};

use crate::candidate::{self, Kind, RelayProtocol, Remote};
use crate::cert::{Certificate, Fingerprint, hex};
use crate::dtls::{self, Dtls, Role};
use crate::ice::{self, Credentials, Ice, PairState, RemoteCandidate, Transmit, Via};
use crate::mdns;
use crate::media::{Feed, Media, MediaConfig, Out};
use crate::rtp;
use crate::sctp::{self, Delivery, Sctp};
use crate::servers::{self, ServerUrl};
use crate::session::Waker;
use crate::srtp::{self, Srtp};
use crate::wire::{Reader, put16, put32};
use crate::{Tunnel, turn};

/// Received bytes the page may lag behind before the peer is slowed down.
pub(crate) const BACKLOG_STOP: usize = 512 * 1024;
/// Received bytes waiting for the thread: more datagrams are dropped, and
/// relay connections are not read until there is room.
const MAX_QUEUED: usize = 4 << 20;
/// All a page hears when a server cannot be used: it chooses the address, so
/// the reason would tell it what is there.
const UNREACHABLE: &str = "The server could not be reached.";
/// Names of remote candidates looked up per connection.
const MAX_LOOKUPS: usize = 32;
const MAX_SERVERS: usize = 32;
/// Channels the peer may open.
const MAX_CHANNELS: usize = 1024;
const SMALL_STACK: usize = 128 * 1024;

const PPID_CONTROL: u32 = 50;
const PPID_TEXT: u32 = 51;
const PPID_BINARY: u32 = 53;
const PPID_TEXT_EMPTY: u32 = 56;
const PPID_BINARY_EMPTY: u32 = 57;

pub(crate) enum Command {
    Restart(Credentials),
    Configure(Configuration),
    Remote {
        creds: Credentials,
        fingerprints: Vec<Fingerprint>,
        role: Role,
        data: bool,
    },
    Candidate(Remote),
    EndOfCandidates,
    Open {
        channel: u32,
        stream: u16,
        init: ChannelInit,
    },
    Send {
        channel: u32,
        text: bool,
        data: Vec<u8>,
    },
    CloseChannel(u32),
    /// What to send and receive, all of it.
    Media(Vec<MediaConfig>),
    /// The page caught up with received messages.
    Taken,
    Stats(u32),
}

enum Input {
    Command(Command),
    Close,
    Packet(usize, SocketAddr, Vec<u8>),
    /// A name of a remote candidate has these addresses.
    Found(Remote, Vec<IpAddr>),
    /// A STUN or TURN/UDP server has these addresses.
    Server(usize, Vec<SocketAddr>),
    StreamUp(usize, SocketAddr, servers::Writer),
    StreamData(usize, Vec<u8>),
    StreamDown(usize, String),
    /// A media thread's frame or request: transceiver and epoch.
    Media(u32, u32, Feed),
}

/// What `event` adds to the backlog until the page takes it: its data, and
/// something for itself, or a peer could queue empty messages for ever.
pub(crate) fn cost(event: &Event) -> usize {
    const EVENT: usize = 128;
    EVENT
        + match event {
            Event::ChannelMessage { data, .. } => data.len(),
            Event::ChannelIncoming(_, _, init) => init.label.len() + init.protocol.len(),
            _ => 0,
        }
}

/// Bytes on their way from the reader threads to the agent.
#[derive(Default)]
struct Queued {
    /// How many, and whether the agent is gone.
    bytes: Mutex<(usize, bool)>,
    room: Condvar,
}

impl Queued {
    fn lock(&self) -> std::sync::MutexGuard<'_, (usize, bool)> {
        self.bytes.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Count a datagram; `false`: no room, drop it.
    fn add(&self, n: usize) -> bool {
        let mut q = self.lock();
        let room = q.0 <= MAX_QUEUED;
        if room {
            q.0 += n;
        }
        room
    }

    /// Count bytes of a stream once there is room; `false`: too late.
    fn add_waiting(&self, n: usize) -> bool {
        let full = |q: &mut (usize, bool)| q.0 > MAX_QUEUED && !q.1;
        let mut q = self
            .room
            .wait_while(self.lock(), full)
            .unwrap_or_else(PoisonError::into_inner);
        q.0 += n;
        !q.1
    }

    fn remove(&self, n: usize) {
        self.lock().0 -= n;
        self.room.notify_all();
    }

    fn close(&self) {
        self.lock().1 = true;
        self.room.notify_all();
    }
}

pub(crate) struct Start {
    pub creds: Credentials,
    pub controlling: bool,
    pub config: Configuration,
    pub shown: Shown,
    pub cert: Arc<Certificate>,
    pub waker: Waker,
    /// The way through a proxy, when there is one: then nothing else is
    /// used, and nothing but relays over TCP and TLS works.
    pub tunnel: Option<Tunnel>,
    pub backlog: Arc<AtomicUsize>,
}

/// The tab thread's end.
pub(crate) struct Handle {
    tx: Sender<Input>,
    rx: Receiver<Event>,
}

impl Handle {
    pub fn send(&self, command: Command) {
        let _ = self.tx.send(Input::Command(command));
    }

    pub fn next_event(&self) -> Option<Event> {
        self.rx.try_recv().ok()
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        let _ = self.tx.send(Input::Close);
    }
}

pub(crate) fn start(start: Start) -> Handle {
    let (tx, inputs) = mpsc::channel();
    let (events, rx) = mpsc::channel();
    let own = tx.clone();
    let spawned = thread::Builder::new()
        .name("lumen-rtc".into())
        .stack_size(512 * 1024)
        .spawn(move || {
            let (last_words, waker) = (events.clone(), start.waker.clone());
            let run = AssertUnwindSafe(|| Agent::new(start, own, events).run(&inputs));
            if catch_unwind(run).is_err() {
                // The page must not wait for a connection that nobody runs.
                for event in [Event::Ice("failed"), Event::Connection("failed")] {
                    let _ = last_words.send(event);
                }
                if let Some(waker) = waker {
                    waker();
                }
            }
        });
    if let Err(e) = spawned {
        // Out of threads: the connection stays unconnected.
        eprintln!("WebRTC: cannot start a thread: {e}");
    }
    Handle { tx, rx }
}

// ----------------------------------------------------------------- sockets

struct Socket {
    udp: Arc<UdpSocket>,
    local: SocketAddr,
    stop: Arc<AtomicBool>,
}

impl Drop for Socket {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // Wakes the reader.
        let own: IpAddr = if self.local.is_ipv4() {
            Ipv4Addr::LOCALHOST.into()
        } else {
            Ipv6Addr::LOCALHOST.into()
        };
        let _ = self.udp.send_to(&[], (own, self.local.port()));
    }
}

/// The addresses to use: those of the default routes (all a page may learn
/// of in Chrome without capture permission), loopback without any.
fn local_addresses() -> Vec<IpAddr> {
    if std::env::var_os("LUMEN_RTC_LOOPBACK").is_some() {
        return vec![Ipv4Addr::LOCALHOST.into()];
    }
    // Connecting a UDP socket sends nothing; it asks for the route.
    let route = |bind: &str, to: &str| -> Option<IpAddr> {
        let s = UdpSocket::bind(bind).ok()?;
        s.connect(to).ok()?;
        let ip = s.local_addr().ok()?.ip();
        (!ip.is_unspecified() && !ip.is_loopback()).then_some(ip)
    };
    let mut out: Vec<IpAddr> = [
        route("0.0.0.0:0", "8.8.8.8:53"),
        route("[::]:0", "[2001:4860:4860::8888]:53"),
    ]
    .into_iter()
    .flatten()
    .collect();
    if out.is_empty() {
        out.push(Ipv4Addr::LOCALHOST.into());
    }
    out
}

fn read_socket(
    number: usize,
    udp: &UdpSocket,
    stop: &AtomicBool,
    tx: &Sender<Input>,
    queued: &Queued,
) {
    let mut buf = [0; 2048];
    let mut errors = 0;
    loop {
        let got = udp.recv_from(&mut buf);
        if stop.load(Ordering::Acquire) {
            return;
        }
        match got {
            Ok((0, _)) => {}
            Ok((n, from)) => {
                errors = 0;
                if !queued.add(n) {
                    continue;
                }
                if tx
                    .send(Input::Packet(number, from, buf[..n].to_vec()))
                    .is_err()
                {
                    return;
                }
            }
            // An unreachable peer or an oversized datagram shows up here;
            // only a socket that never works again ends the thread.
            Err(_) => {
                errors += 1;
                if errors > 1000 {
                    return;
                }
                if errors > 10 {
                    thread::sleep(Duration::from_millis(10));
                }
            }
        }
    }
}

// ---------------------------------------------------------------- channels

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChannelState {
    /// Waits for the association.
    Pending,
    Open,
    Closing,
}

struct Channel {
    id: u32,
    init: ChannelInit,
    state: ChannelState,
    /// The peer knows the channel, so unordered messages cannot overtake
    /// its opening.
    confirmed: bool,
    /// Bytes in the queue that are not the page's.
    overhead: usize,
    our_reset: bool,
    peer_reset: bool,
    sent: (u64, u64),
    received: (u64, u64),
}

/// `DATA_CHANNEL_OPEN` (RFC 8832 §5.1).
fn encode_open(init: &ChannelInit) -> Vec<u8> {
    let (kind, value) = match (init.max_retransmits, init.max_lifetime) {
        (Some(n), _) => (1, u32::from(n)),
        (_, Some(ms)) => (2, u32::from(ms)),
        _ => (0, 0),
    };
    let mut b = vec![3, kind | u8::from(init.unordered) << 7, 0, 0];
    put32(&mut b, value);
    put16(&mut b, init.label.len() as u16);
    put16(&mut b, init.protocol.len() as u16);
    b.extend_from_slice(init.label.as_bytes());
    b.extend_from_slice(init.protocol.as_bytes());
    b
}

fn decode_open(data: &[u8]) -> Option<ChannelInit> {
    let mut r = Reader::new(data);
    if r.u8()? != 3 {
        return None;
    }
    let kind = r.u8()?;
    r.u16()?;
    let value = r.u32()?.min(u32::from(u16::MAX)) as u16;
    let (label, protocol) = (r.u16()?, r.u16()?);
    let text = |b: &[u8]| String::from_utf8(b.to_vec()).ok();
    Some(ChannelInit {
        label: text(r.take(label.into())?)?,
        protocol: text(r.take(protocol.into())?)?,
        unordered: kind & 0x80 != 0,
        max_retransmits: (kind & 0x7f == 1).then_some(value),
        max_lifetime: (kind & 0x7f == 2).then_some(value),
        negotiated: None,
    })
}

// ------------------------------------------------------------------- agent

struct Agent {
    config: Configuration,
    cert: Arc<Certificate>,
    ufrag: String,
    tx: Sender<Input>,
    events: Sender<Event>,
    waker: Waker,
    tunnel: Option<Tunnel>,
    backlog: Arc<AtomicUsize>,
    queued: Arc<Queued>,
    sockets: Vec<Socket>,
    _names: Vec<mdns::Name>,
    ice: Ice,
    servers: Vec<(ServerUrl, lumen_common::rtc::IceServer)>,
    /// TCP connections by server: the relay's number and the writer.
    streams: HashMap<usize, (usize, servers::Writer)>,
    lookups: usize,
    remote: Option<(Vec<Fingerprint>, Role)>,
    data: bool,
    dtls: Option<Dtls>,
    dtls_state: &'static str,
    /// Handshake datagrams that came before the peer's description.
    early: Vec<Vec<u8>>,
    media: Media,
    media_wanted: Vec<MediaConfig>,
    /// Keys of the media, once DTLS made them.
    srtp: Option<Srtp>,
    sctp: Option<Sctp>,
    sctp_state: &'static str,
    channels: HashMap<u16, Channel>,
    incoming: u32,
    opened: u32,
    closed: u32,
    connection: &'static str,
    gathering: &'static str,
    bytes: (u64, u64),
    packets: (u64, u64),
    awake: bool,
}

impl Drop for Agent {
    fn drop(&mut self) {
        self.queued.close();
    }
}

impl Agent {
    fn new(start: Start, tx: Sender<Input>, events: Sender<Event>) -> Agent {
        let now = Instant::now();
        let ufrag = start.creds.ufrag.clone();
        let feed = tx.clone();
        let feed = move |id, epoch, f| feed.send(Input::Media(id, epoch, f)).is_ok();
        let media = Media::new(Arc::new(feed), now);
        let relay_only = start.config.relay_only || start.tunnel.is_some();
        let mut agent = Agent {
            ice: Ice::new(start.controlling, start.creds, relay_only, now),
            config: start.config,
            cert: start.cert,
            ufrag,
            tx,
            events,
            waker: start.waker,
            tunnel: start.tunnel,
            backlog: start.backlog,
            queued: Arc::default(),
            sockets: Vec::new(),
            _names: Vec::new(),
            servers: Vec::new(),
            streams: HashMap::new(),
            lookups: 0,
            remote: None,
            data: false,
            dtls: None,
            dtls_state: "new",
            early: Vec::new(),
            media,
            media_wanted: Vec::new(),
            srtp: None,
            sctp: None,
            sctp_state: "connecting",
            channels: HashMap::new(),
            incoming: 0x4000_0000,
            opened: 0,
            closed: 0,
            connection: "new",
            gathering: "new",
            bytes: (0, 0),
            packets: (0, 0),
            awake: false,
        };
        agent.set_gathering("gathering");
        agent.open_sockets(start.shown);
        agent.contact_servers();
        agent
    }

    fn emit(&mut self, event: Event) {
        self.backlog.fetch_add(cost(&event), Ordering::AcqRel);
        let _ = self.events.send(event);
        self.awake = true;
    }

    fn set_gathering(&mut self, state: &'static str) {
        if self.gathering != state {
            self.gathering = state;
            self.emit(Event::Gathering(state));
        }
    }

    fn open_sockets(&mut self, shown: Shown) {
        if self.tunnel.is_some() {
            return;
        }
        for ip in local_addresses() {
            // Bound to every interface, like Chrome's: the candidate names
            // the default route's address, but a peer on another network
            // (beside a VPN, say) is still reached from there.
            let any: IpAddr = match ip {
                _ if ip.is_loopback() => ip,
                IpAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
                IpAddr::V6(_) => Ipv6Addr::UNSPECIFIED.into(),
            };
            let Ok(udp) = UdpSocket::bind((any, 0)) else {
                continue;
            };
            let Ok(port) = udp.local_addr().map(|a| a.port()) else {
                continue;
            };
            let local = SocketAddr::new(ip, port);
            let (udp, stop) = (Arc::new(udp), Arc::new(AtomicBool::new(false)));
            let number = self.sockets.len();
            let reader = {
                let (udp, stop) = (Arc::clone(&udp), Arc::clone(&stop));
                let (tx, queued) = (self.tx.clone(), Arc::clone(&self.queued));
                thread::Builder::new()
                    .name("lumen-rtc-udp".into())
                    .stack_size(SMALL_STACK)
                    .spawn(move || read_socket(number, &udp, &stop, &tx, &queued))
            };
            if reader.is_err() {
                continue;
            }
            let name = (!shown.addresses).then(|| mdns::Name::new(ip));
            self.ice
                .add_socket(number, local, name.as_ref().map(|n| n.0.clone()));
            self._names.extend(name);
            self.sockets.push(Socket { udp, local, stop });
        }
    }

    /// Look the servers up; the answers come back as inputs.
    fn contact_servers(&mut self) {
        for server in self.config.servers.iter().take(MAX_SERVERS) {
            let Some(url) = ServerUrl::parse(&server.url) else {
                continue;
            };
            if self.servers.iter().any(|(_, s)| s == server) {
                continue;
            }
            if !url.port_allowed() {
                self.ice
                    .server_error(&server.url, 701, "The port is not allowed.");
                continue;
            }
            let datagrams = matches!(url.relay, None | Some(RelayProtocol::Udp));
            let tunnel = self.tunnel.clone();
            if datagrams && tunnel.is_some() {
                continue;
            }
            let number = self.servers.len();
            self.servers.push((url.clone(), server.clone()));
            self.ice.expect_server();
            let (tx, queued) = (self.tx.clone(), Arc::clone(&self.queued));
            let run = move || {
                if datagrams {
                    let _ = tx.send(Input::Server(number, url.resolve()));
                    return;
                }
                let connection = match tunnel {
                    Some(dial) => dial(&url.host, url.port),
                    None => servers::connect(&url.resolve()),
                };
                let secure = url.relay == Some(RelayProtocol::Tls);
                let result = connection.and_then(|c| {
                    servers::run_stream(
                        c,
                        secure.then(|| servers::tls_to(&url.host)).transpose()?,
                        |at, writer| tx.send(Input::StreamUp(number, at, writer)).is_ok(),
                        |data| {
                            queued.add_waiting(data.len())
                                && tx.send(Input::StreamData(number, data.to_vec())).is_ok()
                        },
                    )
                });
                let why = match result {
                    Ok(()) => "The TURN server closed the connection.".to_owned(),
                    Err(e) => format!("Cannot reach the TURN server: {e}"),
                };
                let _ = tx.send(Input::StreamDown(number, why));
            };
            let spawned = thread::Builder::new()
                .name("lumen-rtc-server".into())
                .stack_size(4 * SMALL_STACK)
                .spawn(run);
            if spawned.is_err() {
                self.ice.server_resolved();
            }
        }
    }

    fn run(mut self, inputs: &Receiver<Input>) {
        loop {
            self.pump(Instant::now());
            let input = match self.timeout() {
                Some(at) => {
                    let wait = at.saturating_duration_since(Instant::now());
                    match inputs.recv_timeout(wait) {
                        Ok(i) => Some(i),
                        Err(RecvTimeoutError::Timeout) => None,
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                }
                None => match inputs.recv() {
                    Ok(i) => Some(i),
                    Err(_) => break,
                },
            };
            let now = Instant::now();
            // Whatever else is there already, up to a batch.
            let more = std::iter::from_fn(|| inputs.try_recv().ok()).take(64);
            for input in input.into_iter().chain(more) {
                if matches!(input, Input::Close) {
                    self.shut_down(now);
                    return;
                }
                self.input(input, now);
            }
            self.ice.on_timeout(now);
            self.media.on_timeout(now);
            if let Some(dtls) = &mut self.dtls {
                dtls.on_timeout(now);
            }
            if let Some(sctp) = &mut self.sctp {
                sctp.on_timeout(now);
            }
        }
    }

    fn timeout(&self) -> Option<Instant> {
        [
            self.ice.timeout(),
            self.dtls.as_ref().and_then(Dtls::timeout),
            self.sctp.as_ref().and_then(Sctp::timeout),
            self.srtp.as_ref().and_then(|_| self.media.timeout()),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    fn shut_down(&mut self, now: Instant) {
        if let Some(sctp) = &mut self.sctp {
            sctp.abort("closed");
        }
        self.pump(now);
        if let Some(dtls) = &mut self.dtls {
            dtls.close();
            while let Some(d) = dtls.poll_out() {
                self.ice.send(d);
            }
        }
        self.ice.close();
        self.transmit();
    }

    // -------------------------------------------------------------- inputs

    fn input(&mut self, input: Input, now: Instant) {
        match input {
            Input::Command(c) => self.command(c, now),
            Input::Close => {}
            Input::Packet(socket, from, data) => {
                self.queued.remove(data.len());
                if let Some(data) = self.ice.handle(socket, from, &data, now) {
                    self.receive(data, now);
                }
            }
            Input::Found(c, ips) => {
                for ip in ips {
                    let addr = SocketAddr::new(ip, c.port);
                    self.add_remote(&c, addr, false, now);
                }
            }
            Input::Server(number, addrs) => {
                let (url, server) = self.servers[number].clone();
                if addrs.is_empty() {
                    self.ice
                        .server_error(&server.url, 701, "The host name cannot be resolved.");
                }
                // One address per family is enough.
                let v4 = addrs.iter().find(|a| a.is_ipv4());
                let v6 = addrs.iter().find(|a| a.is_ipv6());
                for addr in [v4, v6].into_iter().flatten() {
                    let usable = self
                        .sockets
                        .iter()
                        .any(|s| s.local.is_ipv4() == addr.is_ipv4());
                    if !usable {
                        continue;
                    }
                    if url.relay.is_none() {
                        self.ice.add_stun(*addr, &server.url, now);
                    } else {
                        let config = turn_config(*addr, &url, &server);
                        self.ice.add_turn(config, now);
                        break;
                    }
                }
                self.ice.server_resolved();
            }
            Input::StreamUp(number, addr, writer) => {
                let (url, server) = self.servers[number].clone();
                let relay = self.ice.add_turn(turn_config(addr, &url, &server), now);
                self.streams.insert(number, (relay, writer));
                self.ice.server_resolved();
            }
            Input::StreamData(number, data) => {
                self.queued.remove(data.len());
                let Some(relay) = self.streams.get(&number).map(|s| s.0) else {
                    return;
                };
                let mut up = self.ice.handle_stream(relay, &data, now);
                while let Some(data) = up {
                    self.receive(data, now);
                    up = self.ice.more(relay, now);
                }
            }
            Input::Media(id, epoch, feed) => {
                // (Before there are keys nothing can be sent.)
                if self.srtp.is_some() || matches!(feed, Feed::KeyWanted) {
                    self.media.feed(id, epoch, feed, now);
                }
            }
            Input::StreamDown(number, why) => match self.streams.remove(&number) {
                Some((relay, _)) => self.ice.turn_failed(relay, &why),
                None => {
                    let url = self.servers[number].1.url.clone();
                    self.ice.server_error(&url, 701, &why);
                    self.ice.server_resolved();
                }
            },
        }
    }

    fn command(&mut self, command: Command, now: Instant) {
        match command {
            Command::Restart(creds) => {
                self.ufrag.clone_from(&creds.ufrag);
                self.ice.restart(creds);
                self.set_gathering("gathering");
                self.contact_servers();
            }
            Command::Configure(config) => self.config = config,
            Command::Remote {
                creds,
                fingerprints,
                role,
                data,
            } => {
                self.ice.set_remote(creds, now);
                self.data |= data;
                let fresh = self
                    .remote
                    .as_ref()
                    .is_none_or(|r| r.0 != fingerprints || r.1 != role);
                if fresh {
                    // Another peer (or the first): a new DTLS connection.
                    self.remote = Some((fingerprints, role));
                    self.dtls = None;
                    self.stop_media();
                    self.close_channels(Some("The peer changed."));
                    self.sctp = None;
                    self.start_dtls(now);
                }
                self.start_sctp(now);
            }
            Command::Candidate(c) => self.remote_candidate(c, now),
            Command::EndOfCandidates => self.ice.end_of_candidates(),
            Command::Open {
                channel,
                stream,
                init,
            } => {
                self.channels.insert(
                    stream,
                    Channel {
                        id: channel,
                        confirmed: init.negotiated.is_some(),
                        init,
                        state: ChannelState::Pending,
                        overhead: 0,
                        our_reset: false,
                        peer_reset: false,
                        sent: (0, 0),
                        received: (0, 0),
                    },
                );
                self.open_pending(now);
            }
            Command::Send {
                channel,
                text,
                data,
            } => self.send(channel, text, data, now),
            Command::CloseChannel(id) => {
                let Some((stream, c)) = self.channels.iter_mut().find(|(_, c)| c.id == id) else {
                    return;
                };
                let stream = *stream;
                match c.state {
                    ChannelState::Pending => {
                        self.channels.remove(&stream);
                        self.emit(Event::ChannelClosed(id, None));
                    }
                    ChannelState::Open => {
                        c.state = ChannelState::Closing;
                        if let Some(sctp) = &mut self.sctp {
                            sctp.reset(stream, now);
                        }
                    }
                    ChannelState::Closing => {}
                }
            }
            Command::Media(configs) => {
                self.media_wanted = configs;
                if self.srtp.is_some() {
                    self.media.configure(self.media_wanted.clone());
                }
            }
            Command::Taken => {
                let lag = self.lag();
                if let Some(sctp) = &mut self.sctp {
                    sctp.set_backlog(lag, now);
                }
            }
            Command::Stats(request) => {
                let stats = self.stats();
                self.emit(Event::Stats(request, stats));
            }
        }
    }

    /// What the unread messages cost of the receive window.
    fn lag(&self) -> usize {
        2 * self.backlog.load(Ordering::Acquire)
    }

    fn remote_candidate(&mut self, c: Remote, now: Instant) {
        if !c.udp {
            return;
        }
        if let Some(addr) = c.socket_address() {
            self.add_remote(&c, addr, true, now);
        } else if self.tunnel.is_none() && mdns::is_name(&c.address) && self.lookups < MAX_LOOKUPS {
            self.lookups += 1;
            let tx = self.tx.clone();
            let _ = thread::Builder::new()
                .name("lumen-rtc-mdns".into())
                .stack_size(4 * SMALL_STACK)
                .spawn(move || {
                    // Our own names are lower case, the peer's as it says.
                    let ips = mdns::resolve(&c.address);
                    let _ = tx.send(Input::Found(c, ips));
                });
        }
    }

    fn add_remote(&mut self, c: &Remote, addr: SocketAddr, known: bool, now: Instant) {
        let kind = match c.kind {
            "host" => Kind::Host,
            "srflx" => Kind::ServerReflexive,
            "relay" => Kind::Relay,
            _ => Kind::PeerReflexive,
        };
        let candidate = RemoteCandidate {
            addr,
            priority: c.priority,
            kind,
            foundation: c.foundation.clone(),
            known,
        };
        self.ice.add_remote(candidate, now);
    }

    // -------------------------------------------------------------- layers

    fn start_dtls(&mut self, now: Instant) {
        let Some((fingerprints, role)) = &self.remote else {
            return;
        };
        // The client's first message needs a way to travel.
        if self.dtls.is_some() || *role == Role::Client && self.ice.selected().is_none() {
            return;
        }
        let dtls = Dtls::new(
            *role,
            Arc::clone(&self.cert),
            fingerprints.clone(),
            srtp::PROFILES,
            now,
        );
        self.dtls = Some(dtls);
        self.set_dtls("connecting", Vec::new());
        for data in std::mem::take(&mut self.early) {
            self.receive(data, now);
        }
    }

    fn set_dtls(&mut self, state: &'static str, certificate: Vec<u8>) {
        if self.dtls_state != state {
            self.dtls_state = state;
            self.emit(Event::Dtls(state, certificate));
            self.update_connection();
        }
    }

    fn update_connection(&mut self) {
        let ice = self.ice.state();
        let state = match (ice, self.dtls_state) {
            (ice::State::Failed, _) | (_, "failed") => "failed",
            (ice::State::Disconnected, _) => "disconnected",
            (ice::State::New, _) => "new",
            (ice::State::Connected | ice::State::Completed, "connected" | "closed") => "connected",
            _ => "connecting",
        };
        if self.connection != state {
            self.connection = state;
            self.emit(Event::Connection(state));
        }
    }

    /// Data from the peer that is not ICE's (RFC 7983 tells them apart).
    fn receive(&mut self, data: Vec<u8>, now: Instant) {
        self.packets.1 += 1;
        self.bytes.1 += data.len() as u64;
        match data.first() {
            Some(20..=63) => {}
            Some(128..=191) => {
                if let Some(srtp) = &mut self.srtp {
                    if rtp::is_rtcp(&data) {
                        if let Some(plain) = srtp.unprotect_rtcp(&data) {
                            self.media.rtcp(&plain, now);
                        }
                    } else if let Some(plain) = srtp.unprotect(&data) {
                        self.media.rtp(&plain, now);
                    }
                }
                return;
            }
            _ => return,
        }
        match &mut self.dtls {
            Some(dtls) => dtls.handle(&data, now),
            None => {
                if self.early.len() < 8 {
                    self.early.push(data);
                }
                return;
            }
        }
        self.dtls_events(now);
    }

    fn dtls_events(&mut self, now: Instant) {
        while let Some(event) = self.dtls.as_mut().and_then(Dtls::poll_event) {
            match event {
                dtls::Event::Connected => {
                    let cert = self
                        .dtls
                        .as_ref()
                        .map(|d| d.peer_certificate().to_vec())
                        .unwrap_or_default();
                    self.set_dtls("connected", cert);
                    // Media starts with its keys.
                    let keys = self.dtls.as_ref().and_then(Dtls::srtp_keys);
                    self.srtp = keys.as_ref().and_then(Srtp::new);
                    if self.srtp.is_some() {
                        self.media.configure(self.media_wanted.clone());
                    }
                    self.start_sctp(now);
                }
                dtls::Event::Data(data) => {
                    let lag = self.lag();
                    if let Some(sctp) = &mut self.sctp {
                        sctp.set_backlog(lag, now);
                        sctp.handle(&data, now);
                    }
                    self.sctp_events(now);
                }
                dtls::Event::Closed => {
                    self.set_dtls("closed", Vec::new());
                    self.stop_media();
                    self.close_channels(Some(ABORTED));
                    self.sctp = None;
                    self.set_sctp("closed");
                }
                dtls::Event::Failed(_) => {
                    self.set_dtls("failed", Vec::new());
                    self.stop_media();
                    self.close_channels(Some("The transport failed."));
                    self.sctp = None;
                }
            }
        }
    }

    fn stop_media(&mut self) {
        self.srtp = None;
        self.media.configure(Vec::new());
    }

    fn start_sctp(&mut self, now: Instant) {
        let up = self.dtls.as_ref().is_some_and(Dtls::connected);
        if self.data && up && self.sctp.is_none() {
            self.sctp = Some(Sctp::new(now));
            self.sctp_state = "connecting";
        }
    }

    fn set_sctp(&mut self, state: &'static str) {
        if self.sctp_state != state {
            self.sctp_state = state;
            self.emit(Event::Sctp(state));
        }
    }

    fn sctp_events(&mut self, now: Instant) {
        while let Some(event) = self.sctp.as_mut().and_then(Sctp::poll_event) {
            match event {
                sctp::Event::Connected => {
                    self.set_sctp("connected");
                    self.open_pending(now);
                }
                sctp::Event::Message { stream, ppid, data } => {
                    self.message(stream, ppid, data, now);
                }
                sctp::Event::PeerReset(stream) => {
                    let Some(c) = self.channels.get_mut(&stream) else {
                        continue;
                    };
                    c.peer_reset = true;
                    let id = c.id;
                    if c.state == ChannelState::Open {
                        c.state = ChannelState::Closing;
                        if let Some(sctp) = &mut self.sctp {
                            sctp.reset(stream, now);
                        }
                        self.emit(Event::ChannelClosing(id));
                    }
                    self.finish_close(stream);
                }
                sctp::Event::ResetDone(stream) => {
                    if let Some(c) = self.channels.get_mut(&stream) {
                        c.our_reset = true;
                        self.finish_close(stream);
                    }
                }
                sctp::Event::Sent { stream, bytes } => {
                    let Some(c) = self.channels.get_mut(&stream) else {
                        continue;
                    };
                    let own = c.overhead.min(bytes);
                    c.overhead -= own;
                    if bytes > own {
                        let id = c.id;
                        self.emit(Event::ChannelSent(id, bytes - own));
                    }
                }
                sctp::Event::Closed(_) => {
                    self.close_channels(Some(ABORTED));
                    self.sctp = None;
                    self.set_sctp("closed");
                }
            }
        }
    }

    fn finish_close(&mut self, stream: u16) {
        if let Some(c) = self.channels.get(&stream)
            && c.our_reset
            && c.peer_reset
        {
            let id = c.id;
            self.channels.remove(&stream);
            self.closed += 1;
            self.emit(Event::ChannelClosed(id, None));
        }
    }

    fn close_channels(&mut self, why: Option<&str>) {
        let mut all: Vec<Channel> = self.channels.drain().map(|(_, c)| c).collect();
        all.sort_by_key(|c| c.id);
        for c in all {
            self.closed += 1;
            // A channel that was closing anyway has no error.
            let why = why.filter(|_| c.state != ChannelState::Closing);
            self.emit(Event::ChannelClosed(c.id, why.map(str::to_owned)));
        }
    }

    fn open_pending(&mut self, now: Instant) {
        if self.sctp_state != "connected" {
            return;
        }
        let Some(sctp) = &mut self.sctp else { return };
        let mut opened = Vec::new();
        for (stream, c) in &mut self.channels {
            if c.state == ChannelState::Pending {
                c.state = ChannelState::Open;
                if c.init.negotiated.is_none() {
                    let open = encode_open(&c.init);
                    c.overhead += open.len();
                    sctp.send(*stream, PPID_CONTROL, open, Delivery::default(), now);
                }
                opened.push(c.id);
            }
        }
        opened.sort_unstable();
        self.opened += opened.len() as u32;
        for id in opened {
            self.emit(Event::ChannelOpen(id));
        }
        self.sctp_events(now);
    }

    fn message(&mut self, stream: u16, ppid: u32, data: Vec<u8>, now: Instant) {
        if ppid == PPID_CONTROL {
            match data.first() {
                Some(2) => {
                    if let Some(c) = self.channels.get_mut(&stream) {
                        c.confirmed = true;
                    }
                }
                Some(3) if !self.channels.contains_key(&stream) => {
                    let Some(init) = decode_open(&data) else {
                        return;
                    };
                    let Some(sctp) = &mut self.sctp else { return };
                    if self.channels.len() >= MAX_CHANNELS {
                        sctp.reset(stream, now);
                        return;
                    }
                    self.incoming += 1;
                    let id = self.incoming;
                    sctp.send(stream, PPID_CONTROL, vec![2], Delivery::default(), now);
                    self.channels.insert(
                        stream,
                        Channel {
                            id,
                            init: init.clone(),
                            state: ChannelState::Open,
                            confirmed: true,
                            overhead: 1,
                            our_reset: false,
                            peer_reset: false,
                            sent: (0, 0),
                            received: (0, 0),
                        },
                    );
                    self.opened += 1;
                    self.emit(Event::ChannelIncoming(id, stream, init));
                    self.emit(Event::ChannelOpen(id));
                }
                _ => {}
            }
            return;
        }
        let (text, data) = match ppid {
            PPID_TEXT => (true, data),
            PPID_BINARY => (false, data),
            PPID_TEXT_EMPTY => (true, Vec::new()),
            PPID_BINARY_EMPTY => (false, Vec::new()),
            _ => return,
        };
        let Some(c) = self.channels.get_mut(&stream) else {
            return;
        };
        c.confirmed = true;
        c.received.0 += 1;
        c.received.1 += data.len() as u64;
        let channel = c.id;
        self.emit(Event::ChannelMessage {
            channel,
            text,
            data,
        });
    }

    fn send(&mut self, id: u32, text: bool, data: Vec<u8>, now: Instant) {
        let Some((stream, c)) = self.channels.iter_mut().find(|(_, c)| c.id == id) else {
            return;
        };
        let Some(sctp) = &mut self.sctp else { return };
        if c.state != ChannelState::Open {
            return;
        }
        c.sent.0 += 1;
        c.sent.1 += data.len() as u64;
        // SCTP has no empty messages: one byte with its own type.
        let (ppid, data) = match (text, data.is_empty()) {
            (true, false) => (PPID_TEXT, data),
            (false, false) => (PPID_BINARY, data),
            (text, true) => {
                c.overhead += 1;
                let ppid = if text {
                    PPID_TEXT_EMPTY
                } else {
                    PPID_BINARY_EMPTY
                };
                (ppid, vec![0])
            }
        };
        let how = Delivery {
            unordered: c.init.unordered && c.confirmed,
            max_retransmits: c.init.max_retransmits,
            lifetime: c
                .init
                .max_lifetime
                .map(|ms| Duration::from_millis(ms.into())),
        };
        sctp.send(*stream, ppid, data, how, now);
    }

    // -------------------------------------------------------------- output

    fn transmit(&mut self) {
        while let Some(t) = self.ice.poll_out() {
            match t {
                Transmit::Datagram(socket, to, data) => {
                    if let Some(s) = self.sockets.get(socket) {
                        // A datagram that cannot be sent is a lost one.
                        let _ = s.udp.send_to(&data, to);
                    }
                }
                Transmit::Stream(relay, data) => {
                    let stream = self.streams.iter_mut().find(|(_, s)| s.0 == relay);
                    if let Some((number, (_, writer))) = stream
                        && writer.send(&data).is_err()
                    {
                        let number = *number;
                        self.streams.remove(&number);
                        self.ice
                            .turn_failed(relay, "The connection to the TURN server broke.");
                    }
                }
            }
        }
    }

    /// Move everything the layers have to say until all are quiet.
    fn pump(&mut self, now: Instant) {
        self.ice.finish_gathering();
        loop {
            self.dtls_events(now);
            self.sctp_events(now);
            let mut moved = false;
            while let Some(p) = self.sctp.as_mut().and_then(Sctp::poll_out) {
                if let Some(dtls) = &mut self.dtls {
                    dtls.send(&p);
                }
            }
            if let Some(srtp) = &mut self.srtp {
                while let Some(out) = self.media.poll_out(now) {
                    let sealed = match out {
                        Out::Rtp(mut p) => srtp.protect(&mut p, false).map(|()| p),
                        Out::Repeat(mut p) => srtp.protect(&mut p, true).map(|()| p),
                        Out::Rtcp(mut p) => srtp.protect_rtcp(&mut p).map(|()| p),
                    };
                    if let Some(p) = sealed {
                        self.packets.0 += 1;
                        self.bytes.0 += p.len() as u64;
                        self.ice.send(p);
                    }
                }
            }
            while let Some(d) = self.dtls.as_mut().and_then(Dtls::poll_out) {
                moved = true;
                self.packets.0 += 1;
                self.bytes.0 += d.len() as u64;
                self.ice.send(d);
            }
            self.transmit();
            while let Some(event) = self.ice.poll_event() {
                moved = true;
                self.ice_event(event, now);
            }
            if !moved {
                break;
            }
        }
        if std::mem::take(&mut self.awake)
            && let Some(waker) = &self.waker
        {
            waker();
        }
    }

    fn ice_event(&mut self, event: ice::Event, now: Instant) {
        match event {
            ice::Event::Candidate(c) => {
                let candidate = Candidate {
                    line: c.line(Some(&self.ufrag)),
                    ufrag: self.ufrag.clone(),
                    relay_protocol: c.relay.map(RelayProtocol::as_str),
                    url: c.url,
                    ..Candidate::default()
                };
                self.emit(Event::Candidate(candidate));
            }
            ice::Event::GatheringDone => self.set_gathering("complete"),
            ice::Event::State(state) => {
                self.emit(Event::Ice(match state {
                    ice::State::New => "new",
                    ice::State::Checking => "checking",
                    ice::State::Connected => "connected",
                    ice::State::Completed => "completed",
                    ice::State::Disconnected => "disconnected",
                    ice::State::Failed => "failed",
                }));
                self.update_connection();
            }
            ice::Event::Selected => {
                self.start_dtls(now);
                if let Some((local, remote)) = self.ice.selected_lines() {
                    self.emit(Event::Selected(local, remote));
                }
            }
            ice::Event::ServerError(url, 701, why) => {
                eprintln!("WebRTC: {url}: {why}");
                let text = UNREACHABLE.to_owned();
                self.emit(Event::CandidateError {
                    url,
                    code: 701,
                    text,
                });
            }
            ice::Event::ServerError(url, code, text) => {
                self.emit(Event::CandidateError { url, code, text });
            }
        }
    }

    // --------------------------------------------------------------- stats

    fn stats(&self) -> Vec<Stat> {
        use StatValue::{Flag, Number, Text};
        let mut out = vec![certificate_stat(&self.cert)];
        let local_cert = out[0].id.clone();
        let mut remote_cert = None;
        if let Some(dtls) = self.dtls.as_ref().filter(|d| d.connected()) {
            let stat = certificate(dtls.peer_certificate());
            remote_cert = Some(stat.id.clone());
            out.push(stat);
        }
        let selected = self.ice.selected().map(|p| p.id);
        let mut locals = Vec::new();
        let mut remotes = Vec::new();
        for pair in self.ice.pairs() {
            let local = match pair.via {
                Via::Socket(n) => format!("IL{n}"),
                Via::Relay(n) => format!("IR{n}"),
            };
            if !locals.contains(&(pair.via, local.clone())) {
                locals.push((pair.via, local.clone()));
            }
            let at = remotes
                .iter()
                .position(|r: &&RemoteCandidate| r.addr == pair.remote.addr)
                .unwrap_or_else(|| {
                    remotes.push(&pair.remote);
                    remotes.len() - 1
                });
            let mut values = vec![
                ("transportId", Text("T01".into())),
                ("localCandidateId", Text(local)),
                ("remoteCandidateId", Text(format!("IX{at}"))),
                (
                    "state",
                    Text(
                        match pair.state {
                            PairState::Waiting => "waiting",
                            PairState::Checking => "in-progress",
                            PairState::Succeeded => "succeeded",
                            PairState::Failed => "failed",
                        }
                        .into(),
                    ),
                ),
                ("priority", Number(self.ice.pair_priority(pair) as f64)),
                ("nominated", Flag(pair.nominated)),
                ("writable", Flag(pair.answered.is_some())),
                ("packetsSent", Number(pair.sent.0 as f64)),
                ("bytesSent", Number(pair.sent.1 as f64)),
                ("packetsReceived", Number(pair.received.0 as f64)),
                ("bytesReceived", Number(pair.received.1 as f64)),
                ("totalRoundTripTime", Number(pair.total_rtt.as_secs_f64())),
                ("requestsReceived", Number(pair.requests as f64)),
                ("requestsSent", Number(pair.requests_sent as f64)),
                ("responsesReceived", Number(pair.responses as f64)),
                ("responsesSent", Number(pair.requests as f64)),
            ];
            if let Some(rtt) = pair.rtt {
                values.push(("currentRoundTripTime", Number(rtt.as_secs_f64())));
            }
            out.push(Stat {
                id: format!("CP{}", pair.id),
                kind: "candidate-pair",
                values,
            });
        }
        for (via, id) in locals {
            let mut values = vec![
                ("transportId", Text("T01".into())),
                ("protocol", Text("udp".into())),
                ("isRemote", Flag(false)),
            ];
            let mut address = |ip: Option<IpAddr>, port: u16, kind: Kind, p: u32| {
                if let Some(ip) = ip {
                    values.push(("address", Text(ip.to_string())));
                    values.push(("ip", Text(ip.to_string())));
                }
                values.push(("port", Number(port.into())));
                values.push(("candidateType", Text(kind.as_str().into())));
                values.push(("priority", Number(p.into())));
                values.push(("usernameFragment", Text(self.ufrag.clone())));
            };
            match via {
                Via::Socket(n) => {
                    if let Some((at, name)) = self.ice.base(n) {
                        let p = candidate::priority(Kind::Host, at.ip(), None);
                        // The page knows only the name.
                        address(name.is_none().then(|| at.ip()), at.port(), Kind::Host, p);
                    }
                }
                Via::Relay(n) => {
                    if let Some((at, protocol, url)) = self.ice.relay(n) {
                        let p = candidate::priority(Kind::Relay, at.ip(), Some(protocol));
                        address(Some(at.ip()), at.port(), Kind::Relay, p);
                        values.push(("relayProtocol", Text(protocol.as_str().into())));
                        values.push(("url", Text(url.to_owned())));
                    }
                }
            }
            out.push(Stat {
                id,
                kind: "local-candidate",
                values,
            });
        }
        for (i, r) in remotes.iter().enumerate() {
            let mut values = vec![
                ("transportId", Text("T01".into())),
                ("protocol", Text("udp".into())),
                ("isRemote", Flag(true)),
                ("port", Number(r.addr.port().into())),
                ("candidateType", Text(r.kind.as_str().into())),
                ("priority", Number(r.priority.into())),
                ("foundation", Text(r.foundation.clone())),
            ];
            // An address learned from checks or mDNS stays with us.
            if r.known {
                values.push(("address", Text(r.addr.ip().to_string())));
                values.push(("ip", Text(r.addr.ip().to_string())));
            }
            out.push(Stat {
                id: format!("IX{i}"),
                kind: "remote-candidate",
                values,
            });
        }
        let mut transport = vec![
            ("bytesSent", Number(self.bytes.0 as f64)),
            ("bytesReceived", Number(self.bytes.1 as f64)),
            ("packetsSent", Number(self.packets.0 as f64)),
            ("packetsReceived", Number(self.packets.1 as f64)),
            ("dtlsState", Text(self.dtls_state.into())),
            (
                "iceRole",
                Text(
                    if self.ice.controlling {
                        "controlling"
                    } else {
                        "controlled"
                    }
                    .into(),
                ),
            ),
            ("iceLocalUsernameFragment", Text(self.ufrag.clone())),
            ("localCertificateId", Text(local_cert)),
        ];
        if let Some(id) = selected {
            transport.push(("selectedCandidatePairId", Text(format!("CP{id}"))));
        }
        if let Some(id) = remote_cert {
            transport.push(("remoteCertificateId", Text(id)));
        }
        if let Some(dtls) = self.dtls.as_ref().filter(|d| d.connected()) {
            transport.push(("tlsVersion", Text("FEFD".into())));
            transport.push((
                "dtlsCipher",
                Text("TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256".into()),
            ));
            transport.push((
                "dtlsRole",
                Text(
                    match dtls.role() {
                        Role::Client => "client",
                        Role::Server => "server",
                    }
                    .into(),
                ),
            ));
        }
        out.push(Stat {
            id: "T01".into(),
            kind: "transport",
            values: transport,
        });
        for (stream, c) in &self.channels {
            out.push(Stat {
                id: format!("D{}", c.id),
                kind: "data-channel",
                values: vec![
                    ("label", Text(c.init.label.clone())),
                    ("protocol", Text(c.init.protocol.clone())),
                    ("dataChannelIdentifier", Number((*stream).into())),
                    (
                        "state",
                        Text(
                            match c.state {
                                ChannelState::Pending => "connecting",
                                ChannelState::Open => "open",
                                ChannelState::Closing => "closing",
                            }
                            .into(),
                        ),
                    ),
                    ("messagesSent", Number(c.sent.0 as f64)),
                    ("bytesSent", Number(c.sent.1 as f64)),
                    ("messagesReceived", Number(c.received.0 as f64)),
                    ("bytesReceived", Number(c.received.1 as f64)),
                ],
            });
        }
        self.media.stats(&mut out);
        out.push(Stat {
            id: "P".into(),
            kind: "peer-connection",
            values: vec![
                ("dataChannelsOpened", Number(self.opened.into())),
                ("dataChannelsClosed", Number(self.closed.into())),
            ],
        });
        out
    }
}

/// What libwebrtc reports when the other side closes the connection.
const ABORTED: &str = "User-Initiated Abort, reason=Close called";

fn turn_config(
    server: SocketAddr,
    url: &ServerUrl,
    given: &lumen_common::rtc::IceServer,
) -> turn::Config {
    turn::Config {
        server,
        protocol: url.relay.unwrap_or(RelayProtocol::Udp),
        username: given.username.clone(),
        password: given.credential.clone(),
        url: given.url.clone(),
    }
}

fn certificate(der: &[u8]) -> Stat {
    let digest = ring::digest::digest(&ring::digest::SHA256, der);
    let fingerprint = hex(digest.as_ref());
    Stat {
        id: format!("CF{fingerprint}"),
        kind: "certificate",
        values: vec![
            ("fingerprint", StatValue::Text(fingerprint)),
            ("fingerprintAlgorithm", StatValue::Text("sha-256".into())),
            ("base64Certificate", StatValue::Text(base64(der))),
        ],
    }
}

pub(crate) fn certificate_stat(cert: &Certificate) -> Stat {
    certificate(cert.der())
}

fn base64(data: &[u8]) -> String {
    const CHARS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for part in data.chunks(3) {
        let n = part
            .iter()
            .chain([0, 0].iter())
            .take(3)
            .fold(0u32, |n, b| n << 8 | u32::from(*b));
        for i in 0..4 {
            out.push(if i <= part.len() {
                char::from(CHARS[(n >> (18 - 6 * i) & 63) as usize])
            } else {
                '='
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_relay_is_read_only_while_there_is_room() {
        const PART: usize = 64 * 1024;
        let queued = Arc::new(Queued::default());
        let (tx, rx) = mpsc::channel();
        let reader = {
            let queued = Arc::clone(&queued);
            thread::spawn(move || {
                while queued.add_waiting(PART) {
                    tx.send(PART).unwrap();
                }
            })
        };
        let mut taken = 0;
        while taken <= MAX_QUEUED {
            taken += rx.recv().unwrap();
        }
        assert!(!queued.add(1), "datagrams are dropped");
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
        queued.remove(PART);
        assert_eq!(rx.recv(), Ok(PART));
        queued.close();
        reader.join().unwrap();
    }

    #[test]
    fn events_without_data_fill_the_window_too() {
        let now = Instant::now();
        let (events, rx) = mpsc::channel();
        let backlog = Arc::new(AtomicUsize::new(0));
        let nowhere: Tunnel = Arc::new(|_, _| Err(std::io::ErrorKind::Other.into()));
        let start = Start {
            creds: Credentials::random(),
            controlling: true,
            config: Configuration::default(),
            shown: Shown { addresses: false },
            cert: Arc::new(Certificate::generate(Duration::from_secs(60))),
            waker: None,
            tunnel: Some(nowhere),
            backlog: Arc::clone(&backlog),
        };
        let mut agent = Agent::new(start, mpsc::channel().0, events);
        agent.sctp = Some(Sctp::new(now));
        let open = encode_open(&ChannelInit::default());
        agent.message(1, PPID_CONTROL, open, now);
        for _ in 0..BACKLOG_STOP / 100 {
            agent.message(1, PPID_TEXT_EMPTY, vec![0], now);
        }
        assert!(agent.lag() > 2 * BACKLOG_STOP);
        let taken: usize = rx.try_iter().map(|e| cost(&e)).sum();
        assert_eq!(taken, backlog.load(Ordering::Acquire));
    }
}
