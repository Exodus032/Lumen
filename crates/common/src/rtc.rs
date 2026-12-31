//! WebRTC contract between script (`RTCPeerConnection` and its objects) and
//! the engine behind it (`lumen-rtc`), reached through
//! [`Fetcher::rtc`](crate::net::Fetcher::rtc).
//!
//! A [`Peer`] lives on the tab thread and answers every call at once (offers,
//! answers and state changes are pure bookkeeping). Sockets and cryptography
//! run on a thread that starts when a description is applied; what happens
//! there arrives as [`Event`]s.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::msg::TabId;
use crate::tracks::Track;

/// Direction of a transceiver or media section.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Direction {
    #[default]
    SendRecv,
    SendOnly,
    RecvOnly,
    Inactive,
}

impl Direction {
    pub fn new(send: bool, receive: bool) -> Direction {
        match (send, receive) {
            (true, true) => Direction::SendRecv,
            (true, false) => Direction::SendOnly,
            (false, true) => Direction::RecvOnly,
            (false, false) => Direction::Inactive,
        }
    }

    pub fn parse(s: &str) -> Option<Direction> {
        Some(match s {
            "sendrecv" => Direction::SendRecv,
            "sendonly" => Direction::SendOnly,
            "recvonly" => Direction::RecvOnly,
            "inactive" => Direction::Inactive,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Direction::SendRecv => "sendrecv",
            Direction::SendOnly => "sendonly",
            Direction::RecvOnly => "recvonly",
            Direction::Inactive => "inactive",
        }
    }

    pub fn sends(self) -> bool {
        matches!(self, Direction::SendRecv | Direction::SendOnly)
    }

    pub fn receives(self) -> bool {
        matches!(self, Direction::SendRecv | Direction::RecvOnly)
    }

    /// The other side's view.
    pub fn reversed(self) -> Direction {
        Direction::new(self.receives(), self.sends())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MediaKind {
    Audio,
    Video,
}

impl MediaKind {
    pub fn parse(s: &str) -> Option<MediaKind> {
        match s {
            "audio" => Some(MediaKind::Audio),
            "video" => Some(MediaKind::Video),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            MediaKind::Audio => "audio",
            MediaKind::Video => "video",
        }
    }
}

/// An entry of `RTCRtpCapabilities.codecs` or `RTCRtpParameters.codecs`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodecInfo {
    /// `audio/opus`
    pub mime: String,
    pub payload: u8,
    pub clock: u32,
    /// 0: not given.
    pub channels: u8,
    /// `a=b;c=d`
    pub params: String,
}

/// `RTCRtpEncodingParameters`.
#[derive(Clone, Debug, PartialEq)]
pub struct Encoding {
    /// The layer's name when there are several.
    pub rid: String,
    pub active: bool,
    pub max_bitrate: Option<u32>,
    pub max_rate: Option<u32>,
    /// `scaleResolutionDownBy`, at least 1.
    pub scale: f64,
}

impl Default for Encoding {
    fn default() -> Encoding {
        Encoding {
            rid: String::new(),
            active: true,
            max_bitrate: None,
            max_rate: None,
            scale: 1.0,
        }
    }
}

/// How a transceiver starts.
#[derive(Clone, Debug, Default)]
pub struct TransceiverInit {
    pub direction: Direction,
    /// The `MediaStreamTrack.id` and what stands behind it.
    pub track: Option<(String, Arc<Track>)>,
    pub streams: Vec<String>,
    /// One per layer to send (simulcast); none: one as it comes.
    pub encodings: Vec<Encoding>,
    /// Made by `addTrack`.
    pub by_track: bool,
}

/// What script sees of a transceiver.
#[derive(Clone, Debug, PartialEq)]
pub struct Transceiver {
    pub id: u32,
    pub kind: MediaKind,
    pub mid: Option<String>,
    pub direction: Direction,
    pub current: Option<Direction>,
    pub stopped: bool,
    /// Id of the received track.
    pub track_id: String,
    /// Negotiated codecs and header extensions.
    pub codecs: Vec<CodecInfo>,
    pub extensions: Vec<(u8, String)>,
    /// RTCP's name for the sender.
    pub cname: String,
}

/// The received track of a transceiver came or went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrackChange {
    pub transceiver: u32,
    pub added: bool,
    /// The streams the peer put it into.
    pub streams: Vec<String>,
}

/// `RTCRtpSynchronizationSource`.
#[derive(Clone, Debug)]
pub struct SourceInfo {
    pub ssrc: u32,
    pub rtp_timestamp: u32,
    /// Decibels below full scale.
    pub level: Option<u8>,
    pub at: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SdpKind {
    Offer,
    Pranswer,
    Answer,
    Rollback,
}

impl SdpKind {
    pub fn parse(s: &str) -> Option<SdpKind> {
        Some(match s {
            "offer" => SdpKind::Offer,
            "pranswer" => SdpKind::Pranswer,
            "answer" => SdpKind::Answer,
            "rollback" => SdpKind::Rollback,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            SdpKind::Offer => "offer",
            SdpKind::Pranswer => "pranswer",
            SdpKind::Answer => "answer",
            SdpKind::Rollback => "rollback",
        }
    }
}

/// Becomes a `DOMException` called `name`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RtcError {
    pub name: &'static str,
    pub message: String,
}

impl RtcError {
    pub fn new(name: &'static str, message: impl Into<String>) -> RtcError {
        RtcError {
            name,
            message: message.into(),
        }
    }
}

pub type Result<T> = std::result::Result<T, RtcError>;

/// An entry of `iceServers`, one per URL. `Debug` hides the credentials.
#[derive(Clone, PartialEq, Eq)]
pub struct IceServer {
    pub url: String,
    pub username: String,
    pub credential: String,
}

impl std::fmt::Debug for IceServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "IceServer({})", self.url)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Configuration {
    pub servers: Vec<IceServer>,
    /// `iceTransportPolicy: "relay"`.
    pub relay_only: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChannelInit {
    pub label: String,
    pub protocol: String,
    pub unordered: bool,
    /// Milliseconds.
    pub max_lifetime: Option<u16>,
    pub max_retransmits: Option<u16>,
    /// The stream number of a channel both sides create themselves.
    pub negotiated: Option<u16>,
}

/// A key pair with its certificate.
pub trait Certificate: Send + Sync {
    /// Milliseconds since the Unix epoch.
    fn expires_ms(&self) -> u64;
    /// `AB:CD:…` (SHA-256).
    fn fingerprint(&self) -> String;
    fn as_any(self: Arc<Self>) -> Arc<dyn std::any::Any + Send + Sync>;
}

/// A candidate of this side.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Candidate {
    /// `candidate:…`
    pub line: String,
    pub mid: String,
    pub index: u16,
    pub ufrag: String,
    pub url: String,
    pub relay_protocol: Option<&'static str>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum StatValue {
    Number(f64),
    Text(String),
    Flag(bool),
}

/// One dictionary of an `RTCStatsReport`.
#[derive(Clone, Debug, PartialEq)]
pub struct Stat {
    pub id: String,
    pub kind: &'static str,
    pub values: Vec<(&'static str, StatValue)>,
}

#[derive(Debug, PartialEq)]
pub enum Event {
    /// `gathering`/`complete`.
    Gathering(&'static str),
    Candidate(Candidate),
    CandidateError {
        url: String,
        code: u16,
        text: String,
    },
    /// `RTCIceConnectionState`.
    Ice(&'static str),
    /// The pair in use, as candidate lines: ours and the peer's.
    Selected(String, String),
    /// `RTCPeerConnectionState`.
    Connection(&'static str),
    /// `RTCDtlsTransportState`, with the peer's certificate once connected.
    Dtls(&'static str, Vec<u8>),
    /// `RTCSctpTransportState`.
    Sctp(&'static str),
    /// The peer opened a channel: its number here, its stream.
    ChannelIncoming(u32, u16, ChannelInit),
    ChannelOpen(u32),
    ChannelMessage {
        channel: u32,
        text: bool,
        data: Vec<u8>,
    },
    /// Bytes left the queue of a channel.
    ChannelSent(u32, usize),
    /// The peer is closing the channel.
    ChannelClosing(u32),
    /// `Some`: an error came first.
    ChannelClosed(u32, Option<String>),
    /// The answer to [`Peer::request_stats`].
    Stats(u32, Vec<Stat>),
}

/// Which description [`Peer::description`] returns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Which {
    CurrentLocal,
    PendingLocal,
    CurrentRemote,
    PendingRemote,
}

/// What the page wants of the next description.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Shown {
    /// The page may capture audio or video, so it may see this host's
    /// addresses; otherwise candidates carry random mDNS names.
    pub addresses: bool,
}

/// One connection. Dropping it closes it.
pub trait Peer {
    fn configure(&mut self, configuration: Configuration);
    fn certificates(&self) -> Vec<Arc<dyn Certificate>>;
    fn create_offer(&mut self, restart: bool) -> Result<String>;
    fn create_answer(&mut self) -> Result<String>;
    /// `None`: whatever the signaling state asks for (`offer` or `answer`),
    /// made now.
    fn set_local(&mut self, kind: Option<SdpKind>, sdp: &str, shown: Shown) -> Result<()>;
    fn set_remote(&mut self, kind: SdpKind, sdp: &str) -> Result<()>;
    /// An empty `line` ends the candidates.
    fn add_candidate(
        &mut self,
        line: &str,
        mid: Option<&str>,
        index: Option<u16>,
        ufrag: Option<&str>,
    ) -> Result<()>;
    fn restart_ice(&mut self);
    /// `RTCSignalingState`.
    fn signaling(&self) -> &'static str;
    fn description(&self, which: Which) -> Option<(SdpKind, String)>;
    fn needs_negotiation(&self) -> bool;
    /// The peer understood `trickle`.
    fn can_trickle(&self) -> Option<bool>;
    /// A new channel's number.
    fn create_channel(&mut self, init: ChannelInit) -> Result<u32>;
    /// The channel's stream, once it is known.
    fn channel_stream(&self, channel: u32) -> Option<u16>;
    fn send(&mut self, channel: u32, text: bool, data: Vec<u8>);
    fn close_channel(&mut self, channel: u32);
    /// Largest message the peer takes (0: no limit), once negotiated.
    fn max_message(&self) -> Option<u64>;
    fn add_transceiver(&mut self, kind: MediaKind, init: TransceiverInit) -> Result<u32>;
    /// All that are not stopped for good, in order.
    fn transceivers(&self) -> Vec<Transceiver>;
    /// The track a transceiver receives; it is muted until media arrives.
    fn received_track(&self, transceiver: u32) -> Option<Arc<Track>>;
    fn set_direction(&mut self, transceiver: u32, direction: Direction);
    fn stop_transceiver(&mut self, transceiver: u32);
    /// `replaceTrack`: no negotiation.
    fn set_track(&mut self, transceiver: u32, track: Option<(String, Arc<Track>)>);
    fn set_streams(&mut self, transceiver: u32, streams: Vec<String>);
    /// As many as there are, in the same order.
    fn set_encodings(&mut self, transceiver: u32, encodings: Vec<Encoding>);
    /// Codecs of [`RtcService::codecs`] by payload type; none: the default.
    fn set_codecs(&mut self, transceiver: u32, payloads: Vec<u8>);
    fn source_info(&self, transceiver: u32) -> Option<SourceInfo>;
    /// What the last description changed about received tracks.
    fn take_track_changes(&mut self) -> Vec<TrackChange>;
    fn request_stats(&mut self, request: u32);
    fn next_event(&mut self) -> Option<Event>;
    fn close(&mut self);
}

/// Creates connections.
pub trait RtcService: Send + Sync {
    /// `waker` runs on the connection's thread after an event was queued.
    fn open(
        &self,
        configuration: Configuration,
        certificate: Option<Arc<dyn Certificate>>,
        waker: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Box<dyn Peer>;

    /// What this side can receive or, `sending`, send, best first. A repair
    /// format (`rtx`) follows what it repairs.
    fn codecs(&self, kind: MediaKind, sending: bool) -> Vec<CodecInfo>;

    /// URIs of the RTP header extensions.
    fn header_extensions(&self, kind: MediaKind) -> Vec<String>;

    /// A new ECDSA P-256 certificate (`RTCPeerConnection.generateCertificate`).
    fn generate_certificate(&self, lifetime: Duration) -> Arc<dyn Certificate>;

    /// The network its connections use.
    fn net(&self) -> Option<Arc<dyn Net>> {
        None
    }
}

/// Takes the datagrams of a socket; `false`: no more.
pub type Got = Box<dyn FnMut(SocketAddr, &[u8]) -> bool + Send>;

/// The network under connections: this process's own, or the browser's for a
/// process without one. Every call may block.
pub trait Net: Send + Sync {
    /// Nothing but [`Net::stream`] may be used (there is a proxy).
    fn streams_only(&self) -> bool;

    /// The addresses to use: those of the default routes (all a page may
    /// learn of in Chrome without capture permission), loopback without any.
    fn addresses(&self) -> Vec<IpAddr>;

    /// A socket for the address `at`, and its port.
    fn bind(&self, at: IpAddr, got: Got) -> Option<(Box<dyn Datagrams>, u16)>;

    /// A name for `at` that says nothing of it, until dropped.
    fn name(&self, at: IpAddr) -> Option<Box<dyn Alias>>;

    /// The addresses behind such a name of a peer.
    fn find(&self, name: &str) -> Vec<IpAddr>;

    /// Those of a server.
    fn resolve(&self, host: &str, port: u16) -> Vec<SocketAddr>;

    /// Connect to a TURN server, inside TLS if `secure`; hand its address and
    /// the way there to `up`, then what it says to `data`, until either says
    /// no or the connection ends.
    fn stream(
        &self,
        server: (&str, u16),
        secure: bool,
        up: &mut dyn FnMut(SocketAddr, Box<dyn StreamWriter>) -> bool,
        data: &mut dyn FnMut(&[u8]) -> bool,
    ) -> std::io::Result<()>;
}

/// A socket, until dropped.
pub trait Datagrams: Send {
    /// (One that cannot be sent is a lost one.)
    fn send_to(&self, data: &[u8], to: SocketAddr);
}

/// The way to a server. Dropping it ends the connection.
pub trait StreamWriter: Send {
    fn send(&mut self, data: &[u8]) -> std::io::Result<()>;
}

pub trait Alias: Send {
    fn as_str(&self) -> &str;
}

// --- tabs in use --------------------------------------------------------------

/// Connected peers by tab: such a tab is not discarded in the background.
fn connected() -> MutexGuard<'static, HashMap<TabId, u32>> {
    static CONNECTED: LazyLock<Mutex<HashMap<TabId, u32>>> = LazyLock::new(Mutex::default);
    CONNECTED.lock().unwrap_or_else(|e| e.into_inner())
}

/// Is `tab` connected to a peer?
pub fn in_use(tab: TabId) -> bool {
    connected().contains_key(&tab)
}

type Listener = Arc<dyn Fn(TabId, bool) + Send + Sync>;

static LISTENER: Mutex<Option<Listener>> = Mutex::new(None);

/// Call `listener` whenever a tab gets its first connection or loses its last
/// one (one listener).
pub fn listen(listener: impl Fn(TabId, bool) + Send + Sync + 'static) {
    *LISTENER.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(listener));
}

fn changed(tab: TabId, used: bool) {
    let listener = (LISTENER.lock().unwrap_or_else(|e| e.into_inner())).clone();
    if let Some(listener) = listener {
        listener(tab, used);
    }
}

/// A connection of a tab, until dropped.
#[derive(Debug)]
pub struct InUse(TabId);

impl InUse {
    pub fn new(tab: TabId) -> InUse {
        let first = {
            let mut all = connected();
            let count = all.entry(tab).or_default();
            *count += 1;
            *count == 1
        };
        if first {
            changed(tab, true);
        }
        InUse(tab)
    }
}

impl Drop for InUse {
    fn drop(&mut self) {
        let mut all = connected();
        if let Some(n) = all.get_mut(&self.0) {
            *n -= 1;
            if *n == 0 {
                all.remove(&self.0);
                drop(all);
                changed(self.0, false);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tab_is_in_use_until_its_last_connection_ends() {
        let tab = TabId(990_002);
        let (a, b) = (InUse::new(tab), InUse::new(tab));
        drop(a);
        assert!(in_use(tab) && !in_use(TabId(990_003)));
        drop(b);
        assert!(!in_use(tab));
    }
}
