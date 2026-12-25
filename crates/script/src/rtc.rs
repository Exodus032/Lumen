//! WebRTC natives (`N.rtc()`, built when the `rtc` chunk first loads):
//! connections of the engine behind [`Fetcher::rtc`], by number, and nothing
//! that would open a socket by itself. Their events are delivered next to
//! those of WebSockets (`crate::socket::next_call`).
//!
//! [`Fetcher::rtc`]: lumen_common::net::Fetcher::rtc

use std::collections::BTreeMap;
use std::ops::Bound;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use lumen_common::msg::TabId;
use lumen_common::permissions::{PermissionName, PermissionState};
use lumen_common::rtc::{
    Certificate, ChannelInit, CodecInfo, Configuration, Direction, Encoding, Event, IceServer,
    InUse, MediaKind, Peer, RtcError, SdpKind, Shown, Stat, StatValue, Transceiver,
    TransceiverInit, Which,
};
use rquickjs::prelude::Rest;
use rquickjs::{Array, ArrayBuffer, Ctx, Exception, Function, IntoJs, Object, Result, Value};

use crate::natives::{Nullable, js_bytes, private_object};
use crate::shared::Shared;

/// Connections one document may have (Chrome's limit).
const MAX_PEERS: usize = 500;

#[derive(Default)]
pub(crate) struct RtcState {
    peers: BTreeMap<u32, Box<dyn Peer>>,
    certificates: BTreeMap<u32, Arc<dyn Certificate>>,
    next: u32,
    /// Queued tasks of the chunk (`R.task()`).
    tasks: usize,
    /// The connection whose turn it is, so that a busy one cannot starve
    /// the others.
    turn: u32,
    /// Connections with a peer, which keep the tab from being discarded.
    in_use: BTreeMap<u32, InUse>,
    tab: Option<TabId>,
}

type Call<'js> = (&'static str, Result<Vec<Value<'js>>>);

impl RtcState {
    pub fn is_empty(&self) -> bool {
        self.peers.is_empty() && self.tasks == 0
    }

    /// The next task or event as a call of the chunk's hooks.
    pub fn next_call<'js>(&mut self, ctx: &Ctx<'js>) -> Option<Call<'js>> {
        if self.tasks > 0 {
            self.tasks -= 1;
            return Some(("rtcTask", Ok(Vec::new())));
        }
        let mut next = |range: (Bound<u32>, Bound<u32>)| {
            self.peers
                .range_mut(range)
                .find_map(|(id, p)| Some((*id, p.next_event()?)))
        };
        let (id, event) = next((Bound::Excluded(self.turn), Bound::Unbounded))
            .or_else(|| next((Bound::Unbounded, Bound::Included(self.turn))))?;
        self.turn = id;
        match (&event, self.tab) {
            (Event::Connection("connected"), Some(tab)) => {
                self.in_use.entry(id).or_insert_with(|| InUse::new(tab));
            }
            (Event::Connection("failed" | "closed"), _) => {
                self.in_use.remove(&id);
            }
            _ => {}
        }
        Some(("rtcEvent", event_args(ctx, id, event)))
    }
}

fn event_args<'js>(ctx: &Ctx<'js>, id: u32, event: Event) -> Result<Vec<Value<'js>>> {
    macro_rules! args {
        ($($arg:expr),*) => { Ok(vec![$($arg.into_js(ctx)?),*]) };
    }
    match event {
        Event::Gathering(state) => args!(id, "gathering", state),
        Event::Candidate(c) => args!(
            id,
            "candidate",
            c.line,
            c.mid,
            c.index,
            c.ufrag,
            c.url,
            c.relay_protocol
        ),
        Event::CandidateError { url, code, text } => {
            args!(id, "candidateerror", url, code, text)
        }
        Event::Ice(state) => args!(id, "ice", state),
        Event::Selected(local, remote) => args!(id, "selected", local, remote),
        Event::Connection(state) => args!(id, "connection", state),
        Event::Dtls(state, der) => {
            args!(id, "dtls", state, ArrayBuffer::new(ctx.clone(), der)?)
        }
        Event::Sctp(state) => args!(id, "sctp", state),
        Event::ChannelIncoming(channel, _, init) => args!(
            id,
            "incoming",
            channel,
            init.label,
            init.protocol,
            !init.unordered,
            init.max_lifetime,
            init.max_retransmits
        ),
        Event::ChannelOpen(channel) => args!(id, "open", channel),
        Event::ChannelMessage {
            channel,
            text: true,
            data,
        } => {
            // (Invalid UTF-8 becomes U+FFFD, as in Chrome.)
            let text = String::from_utf8(data)
                .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
            args!(id, "message", channel, text)
        }
        Event::ChannelMessage { channel, data, .. } => {
            args!(id, "message", channel, ArrayBuffer::new(ctx.clone(), data)?)
        }
        Event::ChannelSent(channel, bytes) => args!(id, "sent", channel, bytes as f64),
        Event::ChannelClosing(channel) => args!(id, "closing", channel),
        Event::ChannelClosed(channel, why) => args!(id, "closed", channel, why),
        Event::Stats(request, stats) => args!(id, "stats", request, stats_array(ctx, stats)?),
    }
}

/// `[id, type, key, value, …]` per entry.
fn stats_array<'js>(ctx: &Ctx<'js>, stats: Vec<Stat>) -> Result<Array<'js>> {
    let out = Array::new(ctx.clone())?;
    for (i, stat) in stats.into_iter().enumerate() {
        let row = Array::new(ctx.clone())?;
        row.set(0, stat.id)?;
        row.set(1, stat.kind)?;
        for (n, (key, value)) in stat.values.into_iter().enumerate() {
            row.set(2 + 2 * n, key)?;
            let value = match value {
                StatValue::Number(v) => v.into_js(ctx)?,
                StatValue::Text(v) => v.into_js(ctx)?,
                StatValue::Flag(v) => v.into_js(ctx)?,
            };
            row.set(3 + 2 * n, value)?;
        }
        out.set(i, row)?;
    }
    Ok(out)
}

/// `[name, message]` for the chunk to throw, or `ok`'s value.
fn outcome<'js, T: IntoJs<'js>>(
    ctx: &Ctx<'js>,
    result: std::result::Result<T, RtcError>,
) -> Result<Value<'js>> {
    match result {
        Ok(v) => v.into_js(ctx),
        Err(e) => {
            let out = Array::new(ctx.clone())?;
            out.set(0, e.name)?;
            out.set(1, e.message)?;
            out.into_js(ctx)
        }
    }
}

fn configuration(servers: Vec<String>, relay_only: bool) -> Configuration {
    Configuration {
        servers: servers
            .chunks_exact(3)
            .map(|s| IceServer {
                url: s[0].clone(),
                username: s[1].clone(),
                credential: s[2].clone(),
            })
            .collect(),
        relay_only,
    }
}

/// May the page see this host's addresses? (It may once it may capture:
/// then it knows more about the user anyway.)
fn shown(sh: &Shared) -> Shown {
    let granted = |name| crate::permissions::state_of(sh, name) == PermissionState::Granted;
    Shown {
        addresses: granted(PermissionName::Camera) || granted(PermissionName::Microphone),
    }
}

pub(crate) fn install<'js>(ctx: &Ctx<'js>, s: &Rc<Shared>) -> Result<Object<'js>> {
    let n = private_object(ctx)?;
    macro_rules! def {
        ($name:literal, |$sh:ident $(, $arg:ident : $ty:ty)*| $(-> $ret:ty)? $body:block) => {{
            let sh = s.clone();
            n.set(
                $name,
                Function::new(ctx.clone(), move |$($arg: $ty),*| $(-> $ret)? {
                    let $sh = &sh;
                    $body
                })?,
            )?;
        }};
    }
    /// Run `f` on the connection; `None` once it is gone.
    macro_rules! peer {
        ($sh:ident, $id:ident, $f:expr) => {
            $sh.sockets.borrow_mut().rtc.peers.get_mut(&$id).map(|p| {
                #[allow(clippy::redundant_closure_call)]
                $f(p.as_mut())
            })
        };
    }
    fn gone<T>(r: Option<std::result::Result<T, RtcError>>) -> std::result::Result<T, RtcError> {
        r.unwrap_or_else(|| {
            Err(RtcError::new(
                "InvalidStateError",
                "The RTCPeerConnection's signalingState is 'closed'.",
            ))
        })
    }

    // `open(servers, relayOnly, certificate)`: a number, 0 without WebRTC or
    // -1 when there are too many.
    def!("open", |sh,
                  servers: Vec<String>,
                  relay_only: bool,
                  certificate: u32|
     -> i32 {
        let Some(service) = sh.services.fetcher.rtc() else {
            return 0;
        };
        let tab = sh.host.borrow().tab();
        let mut sockets = sh.sockets.borrow_mut();
        let state = &mut sockets.rtc;
        state.tab = tab;
        if state.peers.len() >= MAX_PEERS {
            return -1;
        }
        let certificate = state.certificates.get(&certificate).cloned();
        let waker = sh.waker.borrow().clone();
        let peer = service.open(configuration(servers, relay_only), certificate, waker);
        state.next += 1;
        let id = state.next;
        state.peers.insert(id, peer);
        id as i32
    });
    // The connection closes when its number is given back.
    def!("release", |sh, id: u32| {
        let mut sockets = sh.sockets.borrow_mut();
        sockets.rtc.peers.remove(&id);
        sockets.rtc.in_use.remove(&id);
    });
    def!("configure", |sh,
                       id: u32,
                       servers: Vec<String>,
                       relay_only: bool| {
        peer!(sh, id, |p: &mut dyn Peer| p
            .configure(configuration(servers, relay_only)));
    });
    // `task()`: run the chunk's next queued task from the event loop.
    def!("task", |sh| {
        sh.sockets.borrow_mut().rtc.tasks += 1;
        sh.wake();
    });
    def!("certificate", |sh, lifetime: f64| -> Vec<String> {
        let Some(service) = sh.services.fetcher.rtc() else {
            return Vec::new();
        };
        let lifetime = Duration::from_millis(lifetime.max(0.0) as u64);
        let cert = service.generate_certificate(lifetime);
        let mut sockets = sh.sockets.borrow_mut();
        let state = &mut sockets.rtc;
        state.next += 1;
        let id = state.next;
        let row = vec![
            id.to_string(),
            cert.expires_ms().to_string(),
            cert.fingerprint(),
        ];
        state.certificates.insert(id, cert);
        row
    });
    def!("dropCertificate", |sh, id: u32| {
        sh.sockets.borrow_mut().rtc.certificates.remove(&id);
    });
    def!("createOffer", |sh,
                         ctx: Ctx<'js>,
                         id: u32,
                         restart: bool|
     -> Result<Value<'js>> {
        let result = gone(peer!(sh, id, |p: &mut dyn Peer| p.create_offer(restart)));
        outcome(&ctx, result)
    });
    def!("createAnswer", |sh,
                          ctx: Ctx<'js>,
                          id: u32|
     -> Result<Value<'js>> {
        let result = gone(peer!(sh, id, |p: &mut dyn Peer| p.create_answer()));
        outcome(&ctx, result)
    });
    def!("setLocal", |sh,
                      ctx: Ctx<'js>,
                      id: u32,
                      kind: String,
                      sdp: String|
     -> Result<Value<'js>> {
        let shown = shown(sh);
        let kind = SdpKind::parse(&kind);
        let result = gone(peer!(sh, id, |p: &mut dyn Peer| p.set_local(kind, &sdp, shown)));
        outcome(&ctx, result)
    });
    def!("setRemote", |sh,
                       ctx: Ctx<'js>,
                       id: u32,
                       kind: String,
                       sdp: String|
     -> Result<Value<'js>> {
        let kind = SdpKind::parse(&kind).unwrap_or(SdpKind::Offer);
        let result = gone(peer!(sh, id, |p: &mut dyn Peer| p.set_remote(kind, &sdp)));
        outcome(&ctx, result)
    });
    def!("addCandidate", |sh,
                          ctx: Ctx<'js>,
                          id: u32,
                          line: String,
                          mid: Option<String>,
                          index: Option<u16>,
                          ufrag: Option<String>|
     -> Result<Value<'js>> {
        let result = gone(peer!(sh, id, |p: &mut dyn Peer| {
            p.add_candidate(&line, mid.as_deref(), index, ufrag.as_deref())
        }));
        outcome(&ctx, result)
    });
    def!("restart", |sh, id: u32| {
        peer!(sh, id, |p: &mut dyn Peer| p.restart_ice());
    });
    def!("signaling", |sh, id: u32| -> &'static str {
        peer!(sh, id, |p: &mut dyn Peer| p.signaling()).unwrap_or("closed")
    });
    // `description(id, which)`: `[type, sdp]` or nothing.
    def!("description", |sh, id: u32, which: u32| -> Vec<String> {
        let which = match which {
            0 => Which::CurrentLocal,
            1 => Which::PendingLocal,
            2 => Which::CurrentRemote,
            _ => Which::PendingRemote,
        };
        peer!(sh, id, |p: &mut dyn Peer| p.description(which))
            .flatten()
            .map_or(Vec::new(), |(kind, sdp)| {
                vec![kind.as_str().to_owned(), sdp]
            })
    });
    def!("needsNegotiation", |sh, id: u32| -> bool {
        peer!(sh, id, |p: &mut dyn Peer| p.needs_negotiation()).unwrap_or(false)
    });
    def!("canTrickle", |sh, id: u32| -> Option<bool> {
        peer!(sh, id, |p: &mut dyn Peer| p.can_trickle()).flatten()
    });
    // `maxMessage(id)`: -1 before negotiation, 0 without a limit.
    def!("maxMessage", |sh, id: u32| -> f64 {
        peer!(sh, id, |p: &mut dyn Peer| p.max_message())
            .flatten()
            .map_or(-1.0, |n| n as f64)
    });
    def!("createChannel", |sh,
                           ctx: Ctx<'js>,
                           id: u32,
                           label: String,
                           protocol: String,
                           numbers: Vec<i32>|
     -> Result<Value<'js>> {
        // Unordered, lifetime, retransmits, stream; -1: not given.
        let get = |i: usize| numbers.get(i).and_then(|n| u16::try_from(*n).ok());
        let init = ChannelInit {
            label,
            protocol,
            unordered: get(0) == Some(1),
            max_lifetime: get(1),
            max_retransmits: get(2),
            negotiated: get(3),
        };
        let result = gone(peer!(sh, id, |p: &mut dyn Peer| p.create_channel(init)));
        outcome(&ctx, result)
    });
    def!("stream", |sh, id: u32, channel: u32| -> Option<u16> {
        peer!(sh, id, |p: &mut dyn Peer| p.channel_stream(channel)).flatten()
    });
    def!("sendText", |sh, id: u32, channel: u32, text: String| {
        peer!(sh, id, |p: &mut dyn Peer| p.send(
            channel,
            true,
            text.into_bytes()
        ));
    });
    def!("sendBytes", |sh,
                       id: u32,
                       channel: u32,
                       data: Value<'js>| {
        if let Some(data) = js_bytes(data) {
            peer!(sh, id, |p: &mut dyn Peer| p.send(channel, false, data));
        }
    });
    def!("closeChannel", |sh, id: u32, channel: u32| {
        peer!(sh, id, |p: &mut dyn Peer| p.close_channel(channel));
        sh.wake();
    });
    def!("stats", |sh, id: u32, request: u32| {
        peer!(sh, id, |p: &mut dyn Peer| p.request_stats(request));
        sh.wake();
    });
    // --- transceivers: `kind`, directions and ids as script spells them.
    // `codecs(kind, sending)`: a repair format follows what it repairs.
    def!("codecs", |sh, kind: String, sending: bool| -> Vec<String> {
        let kind = MediaKind::parse(&kind).unwrap_or(MediaKind::Audio);
        let codecs = sh.services.fetcher.rtc().map(|s| s.codecs(kind, sending));
        codec_rows(&codecs.unwrap_or_default())
    });
    def!("headerExtensions", |sh, kind: String| -> Vec<String> {
        let kind = MediaKind::parse(&kind).unwrap_or(MediaKind::Audio);
        let service = sh.services.fetcher.rtc();
        service
            .map(|s| s.header_extensions(kind))
            .unwrap_or_default()
    });
    def!("addTransceiver", |sh,
                            ctx: Ctx<'js>,
                            id: u32,
                            kind: String,
                            direction: String,
                            track: Rest<Value<'js>>|
     -> Result<Value<'js>> {
        // (More arguments than a native takes one by one: track handle and
        // id, stream ids, encodings, made by `addTrack`.)
        let [handle, track_id, streams, encoding, by_track] = &track.0[..] else {
            return Err(Exception::throw_type(&ctx, "addTransceiver"));
        };
        let track = crate::mstream::track(sh, handle.get()?);
        let init = TransceiverInit {
            direction: Direction::parse(&direction).unwrap_or_default(),
            track: track
                .map(|t| Ok::<_, rquickjs::Error>((track_id.get()?, t)))
                .transpose()?,
            streams: streams.get()?,
            encodings: encodings_of(&encoding.get::<Vec<Vec<String>>>()?),
            by_track: by_track.get()?,
        };
        let kind = MediaKind::parse(&kind).unwrap_or(MediaKind::Audio);
        let result = gone(peer!(sh, id, |p: &mut dyn Peer| p.add_transceiver(kind, init)));
        outcome(&ctx, result)
    });
    // `transceivers(id)`: `[number, kind]` each.
    def!("transceivers", |sh, id: u32| -> Vec<Vec<String>> {
        peer!(sh, id, |p: &mut dyn Peer| p.transceivers())
            .unwrap_or_default()
            .iter()
            .map(|t| vec![t.id.to_string(), t.kind.as_str().to_owned()])
            .collect()
    });
    def!("transceiver", |sh,
                         ctx: Ctx<'js>,
                         id: u32,
                         tid: u32|
     -> Result<Value<'js>> {
        let Some(t) = find(sh, id, tid) else {
            return Ok(Value::new_null(ctx));
        };
        let row = Array::new(ctx.clone())?;
        row.set(0, t.id)?;
        row.set(1, t.kind.as_str())?;
        row.set(2, Nullable(t.mid))?;
        row.set(3, t.direction.as_str())?;
        row.set(4, Nullable(t.current.map(Direction::as_str)))?;
        row.set(5, t.stopped)?;
        row.into_js(&ctx)
    });
    // `negotiated(id, tid)`: codecs, header extensions, CNAME.
    def!("negotiated", |sh,
                        ctx: Ctx<'js>,
                        id: u32,
                        tid: u32|
     -> Result<Array<'js>> {
        let out = Array::new(ctx.clone())?;
        let t = find(sh, id, tid);
        let codecs = t.as_ref().map(|t| codec_rows(&t.codecs));
        out.set(0, codecs.unwrap_or_default())?;
        let extensions: Vec<String> = t
            .iter()
            .flat_map(|t| &t.extensions)
            .flat_map(|(n, uri)| [n.to_string(), uri.clone()])
            .collect();
        out.set(1, extensions)?;
        out.set(2, t.map_or(String::new(), |t| t.cname))?;
        Ok(out)
    });
    // `receivedTrack(id, tid)`: the `mstream` handle and the track's id.
    def!("receivedTrack", |sh, id: u32, tid: u32| -> Vec<String> {
        let track = peer!(sh, id, |p: &mut dyn Peer| p.received_track(tid)).flatten();
        let Some((track, t)) = track.zip(find(sh, id, tid)) else {
            return vec!["0".to_owned(), String::new()];
        };
        let handle = crate::mstream::adopt(sh, track);
        vec![handle.to_string(), t.track_id]
    });
    def!("setTrack", |sh,
                      id: u32,
                      tid: u32,
                      handle: u32,
                      track_id: String| {
        let track = crate::mstream::track(sh, handle).map(|t| (track_id, t));
        peer!(sh, id, |p: &mut dyn Peer| p.set_track(tid, track));
    });
    def!("setStreams", |sh,
                        id: u32,
                        tid: u32,
                        streams: Vec<String>| {
        peer!(sh, id, |p: &mut dyn Peer| p.set_streams(tid, streams));
    });
    def!(
        "setDirection",
        |sh, id: u32, tid: u32, direction: String| {
            if let Some(d) = Direction::parse(&direction) {
                peer!(sh, id, |p: &mut dyn Peer| p.set_direction(tid, d));
            }
        }
    );
    def!(
        "setEncodings",
        |sh, id: u32, tid: u32, rows: Vec<Vec<String>>| {
            let encodings = encodings_of(&rows);
            peer!(sh, id, |p: &mut dyn Peer| p.set_encodings(tid, encodings));
        }
    );
    def!("setCodecs", |sh, id: u32, tid: u32, payloads: Vec<u8>| {
        peer!(sh, id, |p: &mut dyn Peer| p.set_codecs(tid, payloads));
    });
    def!("stopTransceiver", |sh, id: u32, tid: u32| {
        peer!(sh, id, |p: &mut dyn Peer| p.stop_transceiver(tid));
    });
    // `trackChanges(id)`: `[number, came, stream id …]` each.
    def!("trackChanges", |sh, id: u32| -> Vec<Vec<String>> {
        peer!(sh, id, |p: &mut dyn Peer| p.take_track_changes())
            .unwrap_or_default()
            .into_iter()
            .map(|c| {
                let came = if c.added { "1" } else { "0" };
                [c.transceiver.to_string(), came.to_owned()]
                    .into_iter()
                    .chain(c.streams)
                    .collect()
            })
            .collect()
    });
    // `sourceInfo(id, tid)`: SSRC, RTP time, age in ms, level (-1: none).
    def!("sourceInfo", |sh, id: u32, tid: u32| -> Vec<f64> {
        peer!(sh, id, |p: &mut dyn Peer| p.source_info(tid))
            .flatten()
            .map_or(Vec::new(), |s| {
                vec![
                    s.ssrc.into(),
                    s.rtp_timestamp.into(),
                    s.at.elapsed().as_secs_f64() * 1000.0,
                    s.level.map_or(-1.0, f64::from),
                ]
            })
    });
    Ok(n)
}

fn find(sh: &Shared, id: u32, tid: u32) -> Option<Transceiver> {
    let sockets = sh.sockets.borrow();
    let all = sockets.rtc.peers.get(&id)?.transceivers();
    all.into_iter().find(|t| t.id == tid)
}

/// MIME type, clock rate, channels, parameters and payload type of each.
fn codec_rows(codecs: &[CodecInfo]) -> Vec<String> {
    codecs
        .iter()
        .flat_map(|c| {
            [
                c.mime.clone(),
                c.clock.to_string(),
                c.channels.to_string(),
                c.params.clone(),
                c.payload.to_string(),
            ]
        })
        .collect()
}

/// `[rid, active, maxBitrate, maxFramerate, scaleResolutionDownBy]` each;
/// negative: not given.
fn encodings_of(rows: &[Vec<String>]) -> Vec<Encoding> {
    let one = |row: &Vec<String>| {
        let get = |i: usize| {
            let n: Option<f64> = row.get(i).and_then(|v| v.parse().ok());
            n.filter(|n| *n >= 0.0)
        };
        Encoding {
            rid: row.first().cloned().unwrap_or_default(),
            active: get(1) != Some(0.0),
            max_bitrate: get(2).map(|n| n as u32),
            max_rate: get(3).map(|n| (n as u32).max(1)),
            scale: get(4).unwrap_or(1.0).max(1.0),
        }
    };
    rows.iter().map(one).collect()
}
