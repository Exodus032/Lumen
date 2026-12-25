//! JSEP (RFC 9429) for one connection: offers, answers, the signaling state
//! and what a description changes. Lives on the tab thread; the transport
//! runs in [`crate::agent`], started when the first description is applied.
//!
//! Everything shares one transport (BUNDLE), as `bundlePolicy: "max-bundle"`
//! would have it: sections a peer refuses to bundle are rejected.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use lumen_common::rtc::{
    ChannelInit, Configuration, Direction, Encoding, Event, MediaKind, Peer, Result, RtcError,
    SdpKind, Shown, SourceInfo, TrackChange, Transceiver as Info, TransceiverInit, Which,
};
use lumen_common::tracks::Track;

use crate::Tunnel;
use crate::agent::{self, Command, Handle};
use crate::candidate::Remote;
use crate::cert::{Certificate, DEFAULT_LIFETIME, Fingerprint};
use crate::dtls::Role;
use crate::ice::Credentials;
use crate::sctp::MAX_MESSAGE;
use crate::sdp::{Description, Media, Setup, Transport, Writer, with_candidates};
use crate::transceiver::{self, Transceiver, kind_of};
use crate::wire::{random_array, random_ice_chars};

pub(crate) type Waker = Option<Arc<dyn Fn() + Send + Sync>>;

/// Streams a peer may use, as Chrome announces (`maxChannels`).
const MAX_STREAMS: u16 = 1024;
const MAX_WAITING: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Signaling {
    Stable,
    LocalOffer,
    RemoteOffer,
    LocalPranswer,
    RemotePranswer,
    Closed,
}

impl Signaling {
    fn as_str(self) -> &'static str {
        match self {
            Signaling::Stable => "stable",
            Signaling::LocalOffer => "have-local-offer",
            Signaling::RemoteOffer => "have-remote-offer",
            Signaling::LocalPranswer => "have-local-pranswer",
            Signaling::RemotePranswer => "have-remote-pranswer",
            Signaling::Closed => "closed",
        }
    }
}

#[derive(Clone)]
struct Applied {
    kind: SdpKind,
    text: String,
    parsed: Arc<Description>,
}

/// A media section as negotiated so far.
#[derive(Clone, Debug)]
struct Section {
    mid: String,
    /// The data channels' section; else a transceiver has its mid.
    data: bool,
    kind: String,
    protocol: String,
    formats: Vec<String>,
    rejected: bool,
}

/// What a rollback restores.
#[derive(Clone)]
struct Stable {
    sections: Vec<Section>,
    creds: Credentials,
    remote: Option<Transport>,
    role: Option<Role>,
    transceivers: Vec<Transceiver>,
}

struct Channel {
    init: ChannelInit,
    stream: Option<u16>,
    /// The transport knows it.
    opened: bool,
}

pub(crate) struct Session {
    config: Configuration,
    cert: Arc<Certificate>,
    waker: Waker,
    tunnel: Option<Tunnel>,
    id: u64,
    version: u64,
    signaling: Signaling,
    current_local: Option<Applied>,
    pending_local: Option<Applied>,
    current_remote: Option<Applied>,
    pending_remote: Option<Applied>,
    sections: Vec<Section>,
    creds: Credentials,
    /// The credentials the next offer will carry (an ICE restart).
    next_creds: Option<Credentials>,
    restart_wanted: bool,
    role: Option<Role>,
    /// The peer's transport as applied.
    remote: Option<Transport>,
    max_message: Option<u64>,
    stable: Option<Stable>,
    last_offer: String,
    last_answer: String,
    channels: HashMap<u32, Channel>,
    next_channel: u32,
    /// A data section is wanted.
    data: bool,
    transceivers: Vec<Transceiver>,
    next_transceiver: u32,
    changes: Vec<TrackChange>,
    cname: String,
    handle: Option<Handle>,
    /// Remote candidates that wait for the transport or for their credentials.
    waiting: Vec<(Remote, String)>,
    remote_done: bool,
    /// Candidates of this side so far, with their credentials' ufrag.
    gathered: Vec<(String, String)>,
    gathering_done: bool,
    /// What the page has not seen yet ([`agent::cost`]).
    backlog: Arc<AtomicUsize>,
    events: VecDeque<Event>,
}

fn error<T>(name: &'static str, message: impl Into<String>) -> Result<T> {
    Err(RtcError::new(name, message))
}

const CLOSED: &str = "The RTCPeerConnection's signalingState is 'closed'.";

impl Session {
    pub fn new(
        config: Configuration,
        cert: Option<Arc<Certificate>>,
        waker: Waker,
        tunnel: Option<Tunnel>,
    ) -> Session {
        let id = u64::from_be_bytes(random_array());
        Session {
            config,
            cert: cert.unwrap_or_else(|| Arc::new(Certificate::generate(DEFAULT_LIFETIME))),
            waker,
            tunnel,
            id: id >> 1,
            version: 1,
            signaling: Signaling::Stable,
            current_local: None,
            pending_local: None,
            current_remote: None,
            pending_remote: None,
            sections: Vec::new(),
            creds: Credentials::random(),
            next_creds: None,
            restart_wanted: false,
            role: None,
            remote: None,
            max_message: None,
            stable: None,
            last_offer: String::new(),
            last_answer: String::new(),
            channels: HashMap::new(),
            next_channel: 0,
            data: false,
            transceivers: Vec::new(),
            next_transceiver: 0,
            changes: Vec::new(),
            cname: random_ice_chars(16),
            handle: None,
            waiting: Vec::new(),
            remote_done: false,
            gathered: Vec::new(),
            gathering_done: false,
            backlog: Arc::new(AtomicUsize::new(0)),
            events: VecDeque::new(),
        }
    }

    fn command(&self, command: Command) {
        if let Some(handle) = &self.handle {
            handle.send(command);
        }
    }

    fn check_open(&self) -> Result<()> {
        if self.signaling == Signaling::Closed {
            return error("InvalidStateError", CLOSED);
        }
        Ok(())
    }

    // --------------------------------------------------------- descriptions

    fn transport(&self, creds: &Credentials, setup: Setup) -> Transport {
        Transport {
            ufrag: creds.ufrag.clone(),
            pwd: creds.pwd.clone(),
            fingerprints: Fingerprint::parse(&format!("sha-256 {}", self.cert.fingerprint()))
                .into_iter()
                .collect(),
            setup: Some(setup),
        }
    }

    fn data_section(&self, s: &Section, creds: &Credentials, setup: Setup) -> Media {
        Media {
            kind: s.kind.clone(),
            protocol: s.protocol.clone(),
            formats: s.formats.clone(),
            mid: s.mid.clone(),
            transport: self.transport(creds, setup),
            sctp_port: Some(5000),
            max_message: MAX_MESSAGE as u64,
            ..Media::default()
        }
    }

    fn rejected_section(s: &Section) -> Media {
        Media {
            kind: s.kind.clone(),
            port: 0,
            protocol: s.protocol.clone(),
            formats: s.formats.clone(),
            mid: s.mid.clone(),
            direction: lumen_common::rtc::Direction::Inactive,
            ..Media::default()
        }
    }

    /// Write a description of `sections`; `offer`: the one being answered.
    fn describe(
        &mut self,
        sections: &[Section],
        creds: &Credentials,
        setup: Setup,
        offer: Option<&Description>,
    ) -> String {
        let bundle: Vec<&str> = sections
            .iter()
            .filter(|s| !s.rejected)
            .map(|s| s.mid.as_str())
            .collect();
        self.version += 1;
        let mut media = Vec::new();
        let mut streams: Vec<String> = Vec::new();
        let mut taken = Vec::new();
        for s in sections {
            if s.rejected {
                media.push(Self::rejected_section(s));
                continue;
            }
            let mut m = self.data_section(s, creds, setup);
            let of = |t: &&Transceiver| {
                t.mid.as_ref() == Some(&s.mid)
                    || offer.is_none() && t.proposed.as_ref() == Some(&s.mid)
            };
            if let Some(t) = self.transceivers.iter().find(of).filter(|_| !s.data) {
                match offer.and_then(|o| o.media.iter().find(|m| m.mid == s.mid)) {
                    Some(theirs) => t.answer(&mut m, theirs, &self.cname),
                    None => t.offer(&mut m, &self.cname, &mut taken),
                }
            }
            for (stream, _) in &m.msids {
                if stream != "-" && !streams.contains(stream) {
                    streams.push(stream.clone());
                }
            }
            media.push(m);
        }
        let streams: Vec<&str> = streams.iter().map(String::as_str).collect();
        let mut w = Writer::new(self.id, self.version, &bundle, &streams);
        media.iter().for_each(|m| w.media(m));
        w.finish()
    }

    /// The sections of the next offer; new transceivers get their mids.
    fn offered(&mut self) -> Vec<Section> {
        let mut sections = self.sections.clone();
        for t in self.transceivers.iter().filter(|t| t.stopping) {
            if let Some(s) = sections.iter_mut().find(|s| Some(&s.mid) == t.mid.as_ref()) {
                s.rejected = true;
            }
        }
        let mut n = 0;
        let mut add = |sections: &mut Vec<Section>, kind: &str, data: bool| {
            let mid = loop {
                let mid = n.to_string();
                n += 1;
                if sections.iter().all(|s| s.mid != mid) {
                    break mid;
                }
            };
            let (protocol, formats) = if data {
                ("UDP/DTLS/SCTP", vec!["webrtc-datachannel".to_owned()])
            } else {
                ("UDP/TLS/RTP/SAVPF", vec!["0".to_owned()])
            };
            let section = Section {
                mid: mid.clone(),
                data,
                kind: kind.to_owned(),
                protocol: protocol.to_owned(),
                formats,
                rejected: false,
            };
            // A rejected section is used again (RFC 9429 §5.2.2), once its
            // transceiver is gone.
            let negotiated = &self.sections;
            let free =
                |s: &Section| s.rejected && negotiated.iter().any(|o| o.mid == s.mid && o.rejected);
            match sections.iter_mut().find(|s| free(s)) {
                Some(old) => *old = section,
                None => sections.push(section),
            }
            mid
        };
        for t in &mut self.transceivers {
            if t.mid.is_none() && !t.stopping {
                t.proposed = Some(add(&mut sections, t.kind.as_str(), false));
            }
        }
        if self.data && !sections.iter().any(|s| s.data && !s.rejected) {
            add(&mut sections, "application", true);
        }
        sections
    }

    /// The sections of an answer to `offer`.
    fn answered(&self, offer: &Description) -> Vec<Section> {
        // Only the group's transport is used; without a group it is the
        // first section's.
        let main = offer
            .media
            .iter()
            .find(|m| m.port != 0 && acceptable(m))
            .map(|m| m.mid.as_str());
        let mut data = false;
        offer
            .media
            .iter()
            .map(|m| {
                let bundled = Some(m.mid.as_str()) == main
                    || offer.bundled(m)
                        && main.is_some_and(|a| offer.bundle.iter().any(|b| b == a));
                // (Inside a group a zero port only means "bundled".)
                let open = m.port != 0 || offer.bundled(m);
                let ours = if m.is_data() {
                    !data
                } else {
                    self.transceivers
                        .iter()
                        .any(|t| t.mid.as_ref() == Some(&m.mid) && t.can_answer(m))
                };
                let accept = acceptable(m) && bundled && open && ours;
                data |= accept && m.is_data();
                Section {
                    mid: m.mid.clone(),
                    data: m.is_data(),
                    kind: m.kind.clone(),
                    protocol: m.protocol.clone(),
                    formats: m.formats.clone(),
                    rejected: !accept,
                }
            })
            .collect()
    }

    fn wrong_state<T>(&self, side: &str, kind: SdpKind) -> Result<T> {
        error(
            "InvalidStateError",
            format!(
                "Failed to set {side} {} sdp: Called in wrong state: {}",
                kind.as_str(),
                self.signaling.as_str()
            ),
        )
    }

    fn remember_stable(&mut self) {
        if self.signaling == Signaling::Stable {
            self.stable = Some(Stable {
                sections: self.sections.clone(),
                creds: self.creds.clone(),
                remote: self.remote.clone(),
                role: self.role,
                transceivers: self.transceivers.clone(),
            });
        }
    }

    fn rollback(&mut self) {
        self.pending_local = None;
        self.pending_remote = None;
        self.signaling = Signaling::Stable;
        let Some(stable) = self.stable.take() else {
            return;
        };
        self.sections = stable.sections;
        self.restore(stable.transceivers);
        self.role = stable.role;
        let had = self.remote.take();
        self.remote = stable.remote;
        if self.remote.is_none() {
            self.max_message = None;
        }
        self.waiting.clear();
        if self.current_local.is_none() {
            // The candidates of the withdrawn offer were never used: the
            // next description starts afresh.
            if self.handle.take().is_some() {
                self.gathered.clear();
                self.gathering_done = false;
                self.creds = Credentials::random();
                self.events.push_back(Event::Gathering("new"));
            }
            for c in self.channels.values_mut() {
                c.opened = false;
            }
            return;
        }
        if self.creds != stable.creds {
            self.creds = stable.creds;
            self.command(Command::Restart(self.creds.clone()));
            self.restart_wanted = true;
        }
        if had != self.remote {
            self.apply_remote();
        }
    }

    fn commit(&mut self, local: Option<Applied>, remote: Option<Applied>) {
        if let Some(l) = local {
            self.current_local = Some(l);
        }
        if let Some(r) = remote {
            self.current_remote = Some(r);
        }
        self.pending_local = None;
        self.pending_remote = None;
        self.stable = None;
        self.signaling = Signaling::Stable;
    }

    /// Undo what the withdrawn description did to the transceivers; what the
    /// page did to them stays.
    fn restore(&mut self, old: Vec<Transceiver>) {
        for mut t in std::mem::take(&mut self.transceivers) {
            let was = old.iter().find(|o| o.id == t.id);
            let announced = was.is_some_and(|o| o.announced);
            if t.announced && !announced {
                t.mute();
                self.changes.push(TrackChange {
                    transceiver: t.id,
                    added: false,
                    streams: std::mem::take(&mut t.remote_streams),
                });
            }
            t.announced = announced;
            match was {
                Some(o) => {
                    t.mid.clone_from(&o.mid);
                    t.current = o.current;
                    t.remote_streams.clone_from(&o.remote_streams);
                    t.negotiate_like(o);
                }
                // Made by the withdrawn offer; one the page used stays.
                None if !t.local && !t.by_track => {
                    t.end();
                    continue;
                }
                None => {
                    t.mid = None;
                    t.current = None;
                }
            }
            self.transceivers.push(t);
        }
    }

    fn transceiver(&mut self, id: u32) -> Option<&mut Transceiver> {
        self.transceivers.iter_mut().find(|t| t.id == id)
    }

    /// Tell the media engine what is to be sent and received.
    fn configure_media(&self) {
        let configs = self
            .transceivers
            .iter()
            .filter_map(|t| t.config(&self.cname))
            .collect();
        self.command(Command::Media(configs));
    }

    /// Find or make the transceiver of each section of the peer's
    /// description, and note which tracks come and go (W3C §4.4.1.5).
    fn associate(&mut self, d: &Description, offer: bool) {
        for m in &d.media {
            let Some(kind) = kind_of(m) else { continue };
            let known = self
                .transceivers
                .iter()
                .position(|t| t.mid.as_ref() == Some(&m.mid));
            let at = known.or_else(|| {
                if !offer || m.port == 0 && !d.bundled(m) {
                    return None;
                }
                let free = |t: &Transceiver| {
                    t.mid.is_none()
                        && t.kind == kind
                        && t.by_track
                        && !t.stopping
                        && t.direction.sends()
                };
                // (Only a section that brings or takes media.)
                self.transceivers.iter().position(free).or_else(|| {
                    self.next_transceiver += 1;
                    let init = TransceiverInit {
                        direction: Direction::RecvOnly,
                        ..TransceiverInit::default()
                    };
                    self.transceivers.push(Transceiver::new(
                        self.next_transceiver,
                        kind,
                        init,
                        false,
                    ));
                    Some(self.transceivers.len() - 1)
                })
            });
            let Some(t) = at.map(|at| &mut self.transceivers[at]) else {
                continue;
            };
            t.mid = Some(m.mid.clone());
            t.adopt(m);
            let rejected = m.port == 0 && !(offer && d.bundled(m));
            let comes = !rejected && m.direction.sends();
            let streams: Vec<String> = m
                .msids
                .iter()
                .filter(|s| s.0 != "-")
                .map(|s| s.0.clone())
                .collect();
            if comes != t.announced || comes && streams != t.remote_streams {
                let gone = std::mem::replace(&mut t.remote_streams, streams.clone());
                if !comes {
                    t.mute();
                }
                self.changes.push(TrackChange {
                    transceiver: t.id,
                    added: comes,
                    streams: if comes { streams } else { gone },
                });
                t.announced = comes;
            }
        }
    }

    /// The directions both descriptions agree on, and what was stopped.
    fn settle(&mut self) {
        let (Some(local), Some(remote)) = (&self.current_local, &self.current_remote) else {
            return;
        };
        let (local, remote) = (Arc::clone(&local.parsed), Arc::clone(&remote.parsed));
        self.transceivers.retain_mut(|t| {
            let Some(mid) = &t.mid else {
                return !t.stopping;
            };
            let find = |d: &Description| d.media.iter().find(|m| m.mid == *mid).cloned();
            let (Some(ours), Some(theirs)) = (find(&local), find(&remote)) else {
                return true;
            };
            let open = !self.sections.iter().any(|s| s.mid == *mid && s.rejected);
            if !open {
                if t.announced {
                    self.changes.push(TrackChange {
                        transceiver: t.id,
                        added: false,
                        streams: std::mem::take(&mut t.remote_streams),
                    });
                }
                t.end();
                return false;
            }
            t.current = Some(Direction::new(
                ours.direction.sends() && theirs.direction.receives(),
                ours.direction.receives() && theirs.direction.sends(),
            ));
            true
        });
        self.configure_media();
    }

    // ------------------------------------------------------------ transport

    /// Start (or restart) gathering with the credentials of a description.
    fn apply_local(&mut self, creds: Credentials, controlling: bool, shown: Shown) {
        match &self.handle {
            None => {
                self.creds = creds.clone();
                self.gathering_done = false;
                self.handle = Some(agent::start(agent::Start {
                    creds,
                    controlling,
                    config: self.config.clone(),
                    shown,
                    cert: Arc::clone(&self.cert),
                    waker: self.waker.clone(),
                    tunnel: self.tunnel.clone(),
                    backlog: Arc::clone(&self.backlog),
                }));
            }
            Some(_) if self.creds != creds => {
                self.creds = creds.clone();
                self.gathering_done = false;
                self.command(Command::Restart(creds));
            }
            Some(_) => {}
        }
    }

    /// Hand the peer's transport to ours once both sides are known.
    fn apply_remote(&mut self) {
        let (Some(remote), Some(role)) = (&self.remote, self.role) else {
            return;
        };
        self.command(Command::Remote {
            creds: Credentials {
                ufrag: remote.ufrag.clone(),
                pwd: remote.pwd.clone(),
            },
            fingerprints: remote.fingerprints.clone(),
            role,
            data: self.max_message.is_some(),
        });
        let ufrag = remote.ufrag.clone();
        for (candidate, of) in std::mem::take(&mut self.waiting) {
            if of.is_empty() || of == ufrag {
                self.command(Command::Candidate(candidate));
            }
        }
        if self.remote_done {
            self.command(Command::EndOfCandidates);
        }
        self.open_channels();
    }

    fn open_channels(&mut self) {
        let Some(role) = self.role.filter(|_| self.handle.is_some()) else {
            return;
        };
        if self.max_message.is_none() {
            return; // no data section agreed on
        }
        let mut ready: Vec<u32> = self
            .channels
            .iter()
            .filter(|(_, c)| !c.opened)
            .map(|(id, _)| *id)
            .collect();
        ready.sort_unstable();
        for id in ready {
            let taken = |n: u16| self.channels.values().any(|c| c.stream == Some(n));
            let stream = match self.channels[&id].stream {
                Some(n) => Some(n),
                // The DTLS client opens even streams (RFC 8832 §6).
                None => (u16::from(role == Role::Server)..MAX_STREAMS)
                    .step_by(2)
                    .find(|n| !taken(*n)),
            };
            let Some(stream) = stream else {
                self.channels.remove(&id);
                self.events.push_back(Event::ChannelClosed(
                    id,
                    Some("No stream is left for the channel.".to_owned()),
                ));
                continue;
            };
            if let Some(c) = self.channels.get_mut(&id) {
                c.stream = Some(stream);
                c.opened = true;
                let init = c.init.clone();
                self.command(Command::Open {
                    channel: id,
                    stream,
                    init,
                });
            }
        }
    }

    /// Checks every remote description has to pass.
    fn check_remote(&self, kind: SdpKind, d: &Description) -> Result<()> {
        let fail = |why: String| {
            error(
                "InvalidAccessError",
                format!("Failed to set remote {} sdp: {why}", kind.as_str()),
            )
        };
        for m in d.media.iter().filter(|m| m.port != 0) {
            if m.transport.fingerprints.is_empty() {
                return fail("Called with SDP without DTLS fingerprint.".into());
            }
            if m.transport.ufrag.is_empty() || m.transport.pwd.is_empty() {
                return fail("Called with SDP without ice-ufrag and ice-pwd.".into());
            }
        }
        let old: Vec<(&str, &str)> = match kind {
            SdpKind::Offer => self
                .current_remote
                .as_ref()
                .or(self.current_local.as_ref())
                .map(|a| a.parsed.media.iter().map(|m| (&*m.kind, &*m.mid)).collect())
                .unwrap_or_default(),
            _ => self
                .pending_local
                .as_ref()
                .map(|a| a.parsed.media.iter().map(|m| (&*m.kind, &*m.mid)).collect())
                .unwrap_or_default(),
        };
        if kind == SdpKind::Offer {
            if d.media.len() < old.len() {
                return fail(
                    "The order of m-lines in subsequent offer doesn't match order from previous \
                     offer/answer."
                        .into(),
                );
            }
        } else {
            let same =
                d.media.len() == old.len() && d.media.iter().zip(&old).all(|(m, o)| m.kind == o.0);
            if !same {
                return fail(
                    "The order of m-lines in answer doesn't match order in offer. Rejecting \
                     answer."
                        .into(),
                );
            }
            if d.media
                .iter()
                .any(|m| m.port != 0 && m.transport.setup == Some(Setup::ActPass))
            {
                return fail(
                    "Answerer must use either active or passive value for setup attribute.".into(),
                );
            }
        }
        Ok(())
    }

    /// Take over what the peer's description says about the transport.
    fn adopt_remote(&mut self, d: &Description, answer: bool) {
        let Some(main) = d.media.iter().find(|m| m.port != 0 && acceptable(m)) else {
            return;
        };
        let transport = main.transport.clone();
        let changed = self
            .remote
            .as_ref()
            .is_none_or(|r| r.fingerprints != transport.fingerprints);
        if answer && (changed || self.role.is_none()) {
            self.role = Some(match transport.setup {
                Some(Setup::Passive) => Role::Client,
                _ => Role::Server,
            });
        } else if changed {
            // As the answerer we choose when the answer is made.
            self.role = None;
        }
        if self
            .remote
            .as_ref()
            .is_none_or(|r| r.ufrag != transport.ufrag)
        {
            self.remote_done = false;
        }
        self.remote = Some(transport);
        self.max_message = d
            .media
            .iter()
            .find(|m| m.is_data() && m.port != 0)
            .map(|m| m.max_message);
        let candidates: Vec<(String, String)> = d
            .media
            .iter()
            .filter(|m| m.port != 0)
            .flat_map(|m| {
                m.candidates
                    .iter()
                    .map(|c| (c.clone(), m.transport.ufrag.clone()))
            })
            .collect();
        for (line, ufrag) in candidates {
            if let Some(c) = Remote::parse(&line) {
                self.add_remote_candidate(c, ufrag);
            }
        }
        if d.media.iter().any(|m| m.port != 0 && m.candidates_done) {
            self.remote_done = true;
        }
    }

    fn add_remote_candidate(&mut self, c: Remote, ufrag: String) {
        // Until both descriptions are applied the transport has no use for it.
        let ready = matches!(self.signaling, Signaling::Stable)
            && self.handle.is_some()
            && self
                .remote
                .as_ref()
                .is_some_and(|r| ufrag.is_empty() || r.ufrag == ufrag);
        if ready {
            self.command(Command::Candidate(c));
        } else if self.waiting.len() < MAX_WAITING {
            self.waiting.push((c, ufrag));
        }
    }

    fn main_mid(&self) -> (String, u16) {
        let local = self.pending_local.as_ref().or(self.current_local.as_ref());
        local
            .and_then(|a| {
                let at = a.parsed.media.iter().position(|m| m.port != 0)?;
                Some((a.parsed.media[at].mid.clone(), at as u16))
            })
            .unwrap_or_default()
    }

    fn shown_description(&self, a: &Applied, local: bool) -> String {
        if !local {
            return a.text.clone();
        }
        let Some(main) = a.parsed.media.iter().find(|m| m.port != 0) else {
            return a.text.clone();
        };
        let lines: Vec<String> = self
            .gathered
            .iter()
            .filter(|(_, ufrag)| *ufrag == main.transport.ufrag)
            .map(|(l, _)| l.clone())
            .collect();
        with_candidates(&a.text, &main.mid, &lines, false)
    }
}

/// A section this build can use.
fn acceptable(m: &Media) -> bool {
    m.is_data() || transceiver::acceptable(m)
}

impl Peer for Session {
    fn configure(&mut self, configuration: Configuration) {
        self.config = configuration;
        self.command(Command::Configure(self.config.clone()));
    }

    fn certificates(&self) -> Vec<Arc<dyn lumen_common::rtc::Certificate>> {
        vec![Arc::clone(&self.cert) as Arc<dyn lumen_common::rtc::Certificate>]
    }

    fn create_offer(&mut self, restart: bool) -> Result<String> {
        self.check_open()?;
        let creds = if restart || self.restart_wanted {
            let fresh = self.current_local.is_some();
            self.next_creds
                .get_or_insert_with(|| {
                    if fresh {
                        Credentials::random()
                    } else {
                        self.creds.clone()
                    }
                })
                .clone()
        } else {
            self.creds.clone()
        };
        let sections = self.offered();
        let sdp = self.describe(&sections, &creds, Setup::ActPass, None);
        self.last_offer.clone_from(&sdp);
        Ok(sdp)
    }

    fn create_answer(&mut self) -> Result<String> {
        self.check_open()?;
        let offer = match (&self.pending_remote, self.signaling) {
            (Some(o), Signaling::RemoteOffer | Signaling::LocalPranswer) => Arc::clone(&o.parsed),
            _ => {
                return error(
                    "InvalidStateError",
                    "PeerConnection cannot create an answer in a state other than \
                     have-remote-offer or have-local-pranswer.",
                );
            }
        };
        // A restarted peer gets new credentials too (RFC 8839 §4.4.1.1.1).
        let restarted = match (&self.stable, &self.remote) {
            (
                Some(Stable {
                    remote: Some(old), ..
                }),
                Some(new),
            ) => old.ufrag != new.ufrag || old.pwd != new.pwd,
            _ => false,
        };
        let creds = if restarted {
            self.next_creds
                .get_or_insert_with(Credentials::random)
                .clone()
        } else {
            self.creds.clone()
        };
        let sections = self.answered(&offer);
        let theirs = self.remote.as_ref().and_then(|r| r.setup);
        let setup = match (self.role, theirs) {
            (_, Some(Setup::Active)) | (Some(Role::Server), _) => Setup::Passive,
            _ => Setup::Active,
        };
        let sdp = self.describe(&sections, &creds, setup, Some(&offer));
        self.last_answer.clone_from(&sdp);
        Ok(sdp)
    }

    fn set_local(&mut self, kind: Option<SdpKind>, sdp: &str, shown: Shown) -> Result<()> {
        self.check_open()?;
        let kind = kind.unwrap_or(match self.signaling {
            Signaling::RemoteOffer | Signaling::LocalPranswer => SdpKind::Answer,
            _ => SdpKind::Offer,
        });
        if kind == SdpKind::Rollback {
            if !matches!(
                self.signaling,
                Signaling::LocalOffer | Signaling::RemoteOffer
            ) {
                return error(
                    "InvalidStateError",
                    format!(
                        "Failed to set local rollback sdp: Called in wrong state: {}",
                        self.signaling.as_str()
                    ),
                );
            }
            self.rollback();
            return Ok(());
        }
        let offer = kind == SdpKind::Offer;
        let allowed = if offer {
            matches!(self.signaling, Signaling::Stable | Signaling::LocalOffer)
        } else {
            matches!(
                self.signaling,
                Signaling::RemoteOffer | Signaling::LocalPranswer
            )
        };
        if !allowed {
            return self.wrong_state("local", kind);
        }
        let text = if !sdp.is_empty() {
            sdp.to_owned()
        } else if offer {
            // What `createOffer` said last still holds unless something changed.
            self.create_offer(false)?
        } else {
            self.create_answer()?
        };
        let made = if offer {
            &self.last_offer
        } else {
            &self.last_answer
        };
        let parsed = Description::parse(&text).map_err(|m| RtcError::new("OperationError", m))?;
        let ours = Description::parse(made).unwrap_or_default();
        let same = parsed.media.len() == ours.media.len()
            && parsed.media.iter().zip(&ours.media).all(|(a, b)| {
                a.kind == b.kind
                    && a.mid == b.mid
                    && a.transport.fingerprints == b.transport.fingerprints
                    && a.transport.ufrag == b.transport.ufrag
                    && a.transport.pwd == b.transport.pwd
            });
        if !same {
            return error(
                "InvalidModificationError",
                format!(
                    "Failed to set local {} sdp: The SDP does not match the previously generated \
                     SDP for this type",
                    kind.as_str()
                ),
            );
        }
        self.remember_stable();
        self.sections = parsed
            .media
            .iter()
            .map(|m| Section {
                mid: m.mid.clone(),
                data: m.is_data(),
                kind: m.kind.clone(),
                protocol: m.protocol.clone(),
                formats: m.formats.clone(),
                rejected: m.port == 0,
            })
            .collect();
        let main = parsed
            .media
            .iter()
            .find(|m| m.port != 0)
            .map(|m| m.transport.clone());
        let applied = Applied {
            kind,
            text,
            parsed: Arc::new(parsed),
        };
        if let Some(t) = &main {
            let creds = Credentials {
                ufrag: t.ufrag.clone(),
                pwd: t.pwd.clone(),
            };
            if self.next_creds.as_ref() == Some(&creds) {
                self.next_creds = None;
                self.restart_wanted = false;
            }
            // The offerer controls (RFC 8445 §6.1.1).
            self.apply_local(creds, offer, shown);
        }
        if offer {
            for t in &mut self.transceivers {
                let proposed = t.proposed.take();
                if t.mid.is_none()
                    && proposed
                        .as_ref()
                        .is_some_and(|p| applied.parsed.media.iter().any(|m| m.mid == *p))
                {
                    t.mid = proposed;
                }
            }
            self.pending_local = Some(applied);
            self.signaling = Signaling::LocalOffer;
            return Ok(());
        }
        if let Some(t) = &main {
            self.role = Some(match t.setup {
                Some(Setup::Passive) => Role::Server,
                _ => Role::Client,
            });
        }
        if !self.sections.iter().any(|s| s.data && !s.rejected) {
            self.max_message = None;
        }
        if kind == SdpKind::Answer {
            let remote = self.pending_remote.take();
            self.commit(Some(applied), remote);
            self.settle();
        } else {
            self.pending_local = Some(applied);
            self.signaling = Signaling::LocalPranswer;
        }
        self.last_answer.clear();
        if main.is_some() {
            self.apply_remote();
        }
        Ok(())
    }

    fn set_remote(&mut self, kind: SdpKind, sdp: &str) -> Result<()> {
        self.check_open()?;
        if kind == SdpKind::Rollback {
            if !matches!(
                self.signaling,
                Signaling::LocalOffer | Signaling::RemoteOffer
            ) {
                return self.wrong_state("remote", kind);
            }
            self.rollback();
            return Ok(());
        }
        let parsed = Description::parse(sdp).map_err(|m| RtcError::new("OperationError", m))?;
        let offer = kind == SdpKind::Offer;
        let allowed = if offer {
            // An offer in return for ours withdraws ours (perfect negotiation).
            matches!(
                self.signaling,
                Signaling::Stable | Signaling::RemoteOffer | Signaling::LocalOffer
            )
        } else {
            matches!(
                self.signaling,
                Signaling::LocalOffer | Signaling::RemotePranswer
            )
        };
        if !allowed {
            return self.wrong_state("remote", kind);
        }
        self.check_remote(kind, &parsed)?;
        if offer && self.signaling == Signaling::LocalOffer {
            self.rollback();
        }
        self.remember_stable();
        let applied = Applied {
            kind,
            text: sdp.to_owned(),
            parsed: Arc::new(parsed),
        };
        let d = Arc::clone(&applied.parsed);
        self.associate(&d, offer);
        if offer {
            self.last_answer.clear();
            self.pending_remote = Some(applied);
            self.signaling = Signaling::RemoteOffer;
            self.adopt_remote(&d, false);
            return Ok(());
        }
        for (s, m) in self.sections.iter_mut().zip(&d.media) {
            s.rejected |= m.port == 0;
        }
        self.adopt_remote(&d, true);
        if kind == SdpKind::Answer {
            let local = self.pending_local.take();
            self.commit(local, Some(applied));
            self.settle();
        } else {
            self.pending_remote = Some(applied);
            self.signaling = Signaling::RemotePranswer;
        }
        self.apply_remote();
        Ok(())
    }

    fn add_candidate(
        &mut self,
        line: &str,
        mid: Option<&str>,
        index: Option<u16>,
        ufrag: Option<&str>,
    ) -> Result<()> {
        self.check_open()?;
        let remote = self
            .pending_remote
            .as_ref()
            .or(self.current_remote.as_ref());
        let Some(remote) = remote else {
            return error("InvalidStateError", "The remote description was null");
        };
        let d = Arc::clone(&remote.parsed);
        let current = self.current_remote.as_ref().map(|r| Arc::clone(&r.parsed));
        const BAD: &str = "Error processing ICE candidate";
        let section = match (mid, index) {
            (Some(mid), _) => d.media.iter().find(|m| m.mid == mid),
            (None, Some(index)) => d.media.get(usize::from(index)),
            // Only the end of all candidates needs no section.
            (None, None) if line.is_empty() => d.media.first(),
            (None, None) => None,
        };
        let Some(section) = section else {
            return error("OperationError", BAD);
        };
        let line = line.trim();
        let parsed = if line.is_empty() {
            None
        } else {
            Some(Remote::parse(line).ok_or_else(|| RtcError::new("OperationError", BAD))?)
        };
        let of = parsed
            .as_ref()
            .and_then(|c| c.ufrag.as_deref())
            .or(ufrag)
            .unwrap_or("")
            .to_owned();
        let known = |d: &Description| d.media.iter().any(|m| m.transport.ufrag == of);
        if !of.is_empty() && !known(&d) && !current.is_some_and(|c| known(&c)) {
            return error("OperationError", BAD);
        }
        match parsed {
            Some(c) => {
                if section.port != 0 && c.component == 1 {
                    let of = if of.is_empty() {
                        section.transport.ufrag.clone()
                    } else {
                        of
                    };
                    self.add_remote_candidate(c, of);
                }
            }
            None => {
                self.remote_done = true;
                if self.signaling == Signaling::Stable {
                    self.command(Command::EndOfCandidates);
                }
            }
        }
        Ok(())
    }

    fn restart_ice(&mut self) {
        if self.current_local.is_some() {
            self.restart_wanted = true;
        }
    }

    fn signaling(&self) -> &'static str {
        self.signaling.as_str()
    }

    fn description(&self, which: Which) -> Option<(SdpKind, String)> {
        let (applied, local) = match which {
            Which::CurrentLocal => (&self.current_local, true),
            Which::PendingLocal => (&self.pending_local, true),
            Which::CurrentRemote => (&self.current_remote, false),
            Which::PendingRemote => (&self.pending_remote, false),
        };
        let applied = applied.as_ref()?;
        Some((applied.kind, self.shown_description(applied, local)))
    }

    fn needs_negotiation(&self) -> bool {
        if self.restart_wanted || self.data && !self.sections.iter().any(|s| s.data && !s.rejected)
        {
            return true;
        }
        let find = |a: &'_ Option<Applied>, mid: &str| {
            let a = a.as_ref()?;
            a.parsed.media.iter().find(|m| m.mid == mid).cloned()
        };
        let offered = self
            .current_local
            .as_ref()
            .is_some_and(|a| a.kind == SdpKind::Offer);
        self.transceivers.iter().any(|t| {
            let Some(mid) = &t.mid else { return true };
            let Some(ours) = find(&self.current_local, mid) else {
                return true;
            };
            t.stopping || t.differs(&ours, find(&self.current_remote, mid).as_ref(), offered)
        })
    }

    fn add_transceiver(&mut self, kind: MediaKind, init: TransceiverInit) -> Result<u32> {
        self.check_open()?;
        if self.transceivers.len() >= 512 {
            return error("OperationError", "Too many transceivers");
        }
        self.next_transceiver += 1;
        let id = self.next_transceiver;
        self.transceivers
            .push(Transceiver::new(id, kind, init, true));
        Ok(id)
    }

    fn transceivers(&self) -> Vec<Info> {
        self.transceivers
            .iter()
            .map(|t| t.info(&self.cname))
            .collect()
    }

    fn received_track(&self, transceiver: u32) -> Option<Arc<Track>> {
        let t = self.transceivers.iter().find(|t| t.id == transceiver)?;
        Some(Arc::clone(&t.track))
    }

    fn set_direction(&mut self, transceiver: u32, direction: Direction) {
        if let Some(t) = self.transceiver(transceiver) {
            t.direction = direction;
        }
    }

    fn stop_transceiver(&mut self, transceiver: u32) {
        let Some(t) = self.transceiver(transceiver) else {
            return;
        };
        t.stopping = true;
        t.direction = Direction::Inactive;
        t.end();
        self.transceivers.retain(|t| !t.stopping || t.mid.is_some());
        self.configure_media();
    }

    fn set_track(&mut self, transceiver: u32, track: Option<(String, Arc<Track>)>) {
        if let Some(t) = self.transceiver(transceiver) {
            match track {
                Some((id, track)) => {
                    // The id was signalled once and stays (RFC 9429 §5.2.1).
                    if t.mid.is_none() {
                        t.sender_id = id;
                    }
                    t.sender_track = Some(track);
                }
                None => t.sender_track = None,
            }
            self.configure_media();
        }
    }

    fn set_streams(&mut self, transceiver: u32, streams: Vec<String>) {
        if let Some(t) = self.transceiver(transceiver) {
            t.streams = streams;
        }
    }

    fn set_encodings(&mut self, transceiver: u32, encodings: Vec<Encoding>) {
        if let Some(t) = self.transceiver(transceiver)
            && t.encodings.len() == encodings.len()
        {
            t.encodings = encodings;
            self.configure_media();
        }
    }

    fn set_codecs(&mut self, transceiver: u32, payloads: Vec<u8>) {
        if let Some(t) = self.transceiver(transceiver) {
            t.prefer(payloads);
        }
    }

    fn source_info(&self, transceiver: u32) -> Option<SourceInfo> {
        self.transceivers
            .iter()
            .find(|t| t.id == transceiver)?
            .source_info()
    }

    fn take_track_changes(&mut self) -> Vec<TrackChange> {
        std::mem::take(&mut self.changes)
    }

    fn can_trickle(&self) -> Option<bool> {
        let remote = self
            .pending_remote
            .as_ref()
            .or(self.current_remote.as_ref())?;
        Some(
            remote
                .text
                .lines()
                .any(|l| l.starts_with("a=ice-options:") && l.contains("trickle")),
        )
    }

    fn create_channel(&mut self, init: ChannelInit) -> Result<u32> {
        self.check_open()?;
        if let Some(stream) = init.negotiated
            && self.channels.values().any(|c| c.stream == Some(stream))
        {
            return error("OperationError", "RTCDataChannel creation failed");
        }
        self.next_channel += 1;
        let id = self.next_channel;
        self.channels.insert(
            id,
            Channel {
                stream: init.negotiated,
                init,
                opened: false,
            },
        );
        self.data = true;
        self.open_channels();
        Ok(id)
    }

    fn channel_stream(&self, channel: u32) -> Option<u16> {
        self.channels.get(&channel)?.stream
    }

    fn send(&mut self, channel: u32, text: bool, data: Vec<u8>) {
        self.command(Command::Send {
            channel,
            text,
            data,
        });
    }

    fn close_channel(&mut self, channel: u32) {
        let Some(c) = self.channels.get(&channel) else {
            return;
        };
        if c.opened && self.handle.is_some() {
            self.command(Command::CloseChannel(channel));
        } else {
            self.channels.remove(&channel);
            self.events.push_back(Event::ChannelClosed(channel, None));
        }
    }

    fn max_message(&self) -> Option<u64> {
        self.max_message
    }

    fn request_stats(&mut self, request: u32) {
        match &self.handle {
            Some(h) => h.send(Command::Stats(request)),
            None => self.events.push_back(Event::Stats(
                request,
                vec![agent::certificate_stat(&self.cert)],
            )),
        }
    }

    fn next_event(&mut self) -> Option<Event> {
        let event = match self.events.pop_front() {
            Some(e) => e,
            None => {
                let e = self.handle.as_ref()?.next_event()?;
                let cost = agent::cost(&e);
                let before = self.backlog.fetch_sub(cost, Ordering::AcqRel);
                if before >= agent::BACKLOG_STOP && before - cost < agent::BACKLOG_STOP {
                    self.command(Command::Taken);
                }
                e
            }
        };
        Some(match event {
            Event::Candidate(mut c) => {
                (c.mid, c.index) = self.main_mid();
                // `line` has no ufrag inside a description.
                let plain = c.line.replacen(&format!(" ufrag {}", c.ufrag), "", 1);
                self.gathered.push((plain, c.ufrag.clone()));
                Event::Candidate(c)
            }
            Event::ChannelIncoming(channel, stream, init) => {
                self.data = true;
                self.channels.insert(
                    channel,
                    Channel {
                        init: init.clone(),
                        stream: Some(stream),
                        opened: true,
                    },
                );
                Event::ChannelIncoming(channel, stream, init)
            }
            Event::ChannelClosed(channel, why) => {
                self.channels.remove(&channel);
                Event::ChannelClosed(channel, why)
            }
            Event::Gathering(state) => {
                self.gathering_done = state == "complete";
                Event::Gathering(state)
            }
            other => other,
        })
    }

    fn close(&mut self) {
        self.signaling = Signaling::Closed;
        self.handle = None;
        self.transceivers.iter_mut().for_each(Transceiver::end);
        self.events.clear();
        self.channels.clear();
        self.waiting.clear();
    }
}
