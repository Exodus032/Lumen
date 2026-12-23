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
    ChannelInit, Configuration, Event, Peer, Result, RtcError, SdpKind, Shown, Which,
};

use crate::agent::{self, Command, Handle};
use crate::candidate::Remote;
use crate::cert::{Certificate, DEFAULT_LIFETIME, Fingerprint};
use crate::dtls::Role;
use crate::ice::Credentials;
use crate::sctp::MAX_MESSAGE;
use crate::sdp::{Description, Media, Setup, Transport, Writer, with_candidates};
use crate::wire::random_array;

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
    handle: Option<Handle>,
    /// Remote candidates that wait for the transport or for their credentials.
    waiting: Vec<(Remote, String)>,
    remote_done: bool,
    /// Candidates of this side so far, with their credentials' ufrag.
    gathered: Vec<(String, String)>,
    gathering_done: bool,
    /// Received bytes the page has not seen yet.
    backlog: Arc<AtomicUsize>,
    events: VecDeque<Event>,
}

fn error<T>(name: &'static str, message: impl Into<String>) -> Result<T> {
    Err(RtcError::new(name, message))
}

const CLOSED: &str = "The RTCPeerConnection's signalingState is 'closed'.";

impl Session {
    pub fn new(config: Configuration, cert: Option<Arc<Certificate>>, waker: Waker) -> Session {
        let id = u64::from_be_bytes(random_array());
        Session {
            config,
            cert: cert.unwrap_or_else(|| Arc::new(Certificate::generate(DEFAULT_LIFETIME))),
            waker,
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

    fn describe(&mut self, sections: &[Section], creds: &Credentials, setup: Setup) -> String {
        let bundle: Vec<&str> = sections
            .iter()
            .filter(|s| !s.rejected)
            .map(|s| s.mid.as_str())
            .collect();
        self.version += 1;
        let mut w = Writer::new(self.id, self.version, &bundle, &[]);
        for s in sections {
            if s.rejected {
                w.media(&Self::rejected_section(s));
            } else {
                w.media(&self.data_section(s, creds, setup));
            }
        }
        w.finish()
    }

    /// The sections of the next offer.
    fn offered(&self) -> Vec<Section> {
        let mut sections = self.sections.clone();
        if self.data && !sections.iter().any(|s| s.data && !s.rejected) {
            let mut n = 0;
            let mid = loop {
                let mid = n.to_string();
                if sections.iter().all(|s| s.mid != mid) {
                    break mid;
                }
                n += 1;
            };
            let section = Section {
                mid,
                data: true,
                kind: "application".to_owned(),
                protocol: "UDP/DTLS/SCTP".to_owned(),
                formats: vec!["webrtc-datachannel".to_owned()],
                rejected: false,
            };
            // A rejected section is used again (RFC 9429 §5.2.2).
            match sections.iter_mut().find(|s| s.rejected) {
                Some(old) => *old = section,
                None => sections.push(section),
            }
        }
        sections
    }

    /// The sections of an answer to `offer`.
    fn answered(offer: &Description) -> Vec<Section> {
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
                let open = m.port != 0 || m.transport.ufrag.is_empty() && offer.bundled(m);
                let accept = acceptable(m) && bundled && open && !data;
                data |= accept;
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
    m.is_data()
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
        let sdp = self.describe(&sections, &creds, Setup::ActPass);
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
        let sections = Self::answered(&offer);
        let theirs = self.remote.as_ref().and_then(|r| r.setup);
        let setup = match (self.role, theirs) {
            (_, Some(Setup::Active)) | (Some(Role::Server), _) => Setup::Passive,
            _ => Setup::Active,
        };
        let sdp = self.describe(&sections, &creds, setup);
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
        self.restart_wanted || self.data && !self.sections.iter().any(|s| s.data && !s.rejected)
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
            None => self.handle.as_ref()?.next_event()?,
        };
        Some(match event {
            Event::Candidate(mut c) => {
                (c.mid, c.index) = self.main_mid();
                // `line` has no ufrag inside a description.
                let plain = c.line.replacen(&format!(" ufrag {}", c.ufrag), "", 1);
                self.gathered.push((plain, c.ufrag.clone()));
                Event::Candidate(c)
            }
            Event::ChannelMessage {
                channel,
                text,
                data,
            } => {
                let before = self.backlog.fetch_sub(data.len(), Ordering::AcqRel);
                if before >= agent::BACKLOG_STOP && before - data.len() < agent::BACKLOG_STOP {
                    self.command(Command::Taken);
                }
                Event::ChannelMessage {
                    channel,
                    text,
                    data,
                }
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
        self.events.clear();
        self.channels.clear();
        self.waiting.clear();
    }
}
