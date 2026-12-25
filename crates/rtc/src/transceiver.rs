//! Transceivers: what a connection sends and receives per media section,
//! and the codecs both sides share.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use lumen_common::rtc::{
    CodecInfo, Direction, Encoding, MediaKind, SourceInfo, Transceiver as Info, TransceiverInit,
};
use lumen_common::tracks::{Track, TrackKind, TrackSource};

use crate::media::voice::AudioCodec;
use crate::media::{Codec as Coder, MediaConfig, ReceiveConfig, SendConfig};
use crate::rtp::{self, ExtensionIds};
use crate::sdp::{Codec, Media, Ssrc};
use crate::wire::random_array;

/// Header extensions this side understands, with Chrome's numbers.
const EXTENSIONS: [(u8, &str, Option<MediaKind>); 5] = [
    (1, rtp::AUDIO_LEVEL, Some(MediaKind::Audio)),
    (2, rtp::ABS_SEND_TIME, None),
    (3, rtp::TRANSPORT_SEQ, None),
    (4, rtp::MID, None),
    (8, rtp::COLOR_SPACE, Some(MediaKind::Video)),
];

fn codec(
    payload: u8,
    name: &str,
    clock: u32,
    channels: u8,
    params: &str,
    feedback: &[&str],
) -> Codec {
    Codec {
        payload,
        name: name.to_owned(),
        clock,
        channels,
        params: params.to_owned(),
        feedback: feedback.iter().map(|f| (*f).to_owned()).collect(),
    }
}

/// The codecs of this side with Chrome's payload types.
fn local_codecs(kind: MediaKind) -> Vec<Codec> {
    match kind {
        MediaKind::Audio => vec![
            codec(111, "opus", 48_000, 2, "minptime=10", &["transport-cc"]),
            codec(0, "PCMU", 8_000, 0, "", &[]),
            codec(8, "PCMA", 8_000, 0, "", &[]),
        ],
        MediaKind::Video => vec![
            codec(
                96,
                "VP8",
                90_000,
                0,
                "",
                &["goog-remb", "transport-cc", "ccm fir", "nack", "nack pli"],
            ),
            codec(97, "rtx", 90_000, 0, "apt=96", &[]),
        ]
        .into_iter()
        .chain(system_codecs())
        .collect(),
    }
}

/// Codecs Windows has: H.264, where this side sends only with packetization
/// mode 1 (the encoder does not split its frames into packets), and VP9,
/// which it only decodes.
fn system_codecs() -> Vec<Codec> {
    let feedback = ["goog-remb", "transport-cc", "ccm fir", "nack", "nack pli"];
    let mut out = Vec::new();
    let mut add = |payload, rtx, name, params: &str| {
        out.push(codec(payload, name, 90_000, 0, params, &feedback));
        let apt = format!("apt={payload}");
        out.push(codec(rtx, "rtx", 90_000, 0, &apt, &[]));
    };
    let h264 = |mode: u8, profile: &str| {
        format!("level-asymmetry-allowed=1;packetization-mode={mode};profile-level-id={profile}")
    };
    if system::h264() {
        for (payload, rtx, mode, profile) in [
            (102, 103, 1, "42001f"),
            (104, 107, 0, "42001f"),
            (108, 109, 1, "42e01f"),
            (114, 115, 0, "42e01f"),
            (116, 117, 1, "4d001f"),
            (39, 40, 0, "4d001f"),
        ] {
            add(payload, rtx, "H264", &h264(mode, profile));
        }
    }
    if system::vp9() {
        add(98, 99, "VP9", "profile-id=0");
    }
    if system::h264() {
        add(118, 119, "H264", &h264(1, "64001f"));
    }
    out
}

/// What the system can do.
#[cfg(windows)]
mod system {
    pub fn h264() -> bool {
        lumen_media::call::h264_available()
    }

    pub fn vp9() -> bool {
        lumen_media::call::vp9_available()
    }
}

#[cfg(not(windows))]
mod system {
    pub fn h264() -> bool {
        false
    }

    pub fn vp9() -> bool {
        false
    }
}

/// The codecs this side can send among `all`, each with its repair format.
fn sendable(all: Vec<Codec>) -> Vec<Codec> {
    let ok = |c: &Codec| coder(c).is_some_and(|k| sends(c, k));
    let payloads: Vec<String> = all
        .iter()
        .filter(|c| ok(c))
        .map(|c| c.payload.to_string())
        .collect();
    let repairs = |c: &Codec| {
        c.is("rtx")
            && c.param("apt")
                .is_some_and(|a| payloads.iter().any(|p| p == a))
    };
    all.iter()
        .filter(|c| ok(c) || repairs(c))
        .cloned()
        .collect()
}

fn sends(c: &Codec, coder: Coder) -> bool {
    match coder {
        Coder::Vp9 => false,
        Coder::H264(_) => c.param("packetization-mode") == Some("1"),
        Coder::Audio(_) | Coder::Vp8 => true,
    }
}

pub(crate) fn capabilities(kind: MediaKind, sending: bool) -> Vec<CodecInfo> {
    let mut all = local_codecs(kind);
    if sending {
        all = sendable(all);
    }
    all.iter().map(|c| info(c, kind)).collect()
}

pub(crate) fn header_extensions(kind: MediaKind) -> Vec<String> {
    extensions(kind).into_iter().map(|e| e.1).collect()
}

fn extensions(kind: MediaKind) -> Vec<(u8, String)> {
    EXTENSIONS
        .iter()
        .filter(|e| e.2.is_none_or(|only| only == kind))
        .map(|e| (e.0, e.1.to_owned()))
        .collect()
}

/// The names of layers in packets, which only simulcast needs.
fn layer_extensions() -> [(u8, String); 2] {
    [
        (10, rtp::RID.to_owned()),
        (11, rtp::REPAIRED_RID.to_owned()),
    ]
}

fn info(c: &Codec, kind: MediaKind) -> CodecInfo {
    CodecInfo {
        mime: format!("{}/{}", kind.as_str(), c.name),
        payload: c.payload,
        clock: c.clock,
        channels: c.channels,
        // (`apt` is about payload types, which capabilities do not have.)
        params: if c.is("rtx") {
            String::new()
        } else {
            c.params.clone()
        },
    }
}

fn coder(c: &Codec) -> Option<Coder> {
    if c.is("opus") {
        Some(Coder::Audio(AudioCodec::Opus))
    } else if c.is("PCMU") {
        Some(Coder::Audio(AudioCodec::Pcmu))
    } else if c.is("PCMA") {
        Some(Coder::Audio(AudioCodec::Pcma))
    } else if c.is("VP8") {
        Some(Coder::Vp8)
    } else if c.is("H264") {
        Some(Coder::H264(h264_profile(c)?.idc()))
    } else if c.is("VP9") && c.param("profile-id").unwrap_or("0") == "0" {
        Some(Coder::Vp9)
    } else {
        None
    }
}

/// The profile in `profile-level-id` (RFC 6184 §8.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum H264Profile {
    ConstrainedBaseline,
    Baseline,
    Main,
    ConstrainedHigh,
    High,
}

impl H264Profile {
    /// What the encoder calls it.
    fn idc(self) -> u8 {
        match self {
            H264Profile::ConstrainedBaseline | H264Profile::Baseline => 66,
            H264Profile::Main => 77,
            H264Profile::ConstrainedHigh | H264Profile::High => 100,
        }
    }
}

/// `profile-level-id` as numbers: profile, constraints, level.
fn h264_id(c: &Codec) -> Option<[u8; 3]> {
    let id = u32::from_str_radix(c.param("profile-level-id").unwrap_or("420010"), 16).ok()?;
    let [0, profile, constraints, level] = id.to_be_bytes() else {
        return None;
    };
    Some([profile, constraints, level])
}

fn h264_profile(c: &Codec) -> Option<H264Profile> {
    let [profile, constraints, _] = h264_id(c)?;
    Some(match (profile, constraints) {
        (0x42, c) if c & 0x40 != 0 => H264Profile::ConstrainedBaseline,
        (0x42, _) => H264Profile::Baseline,
        (0x4d, c) if c & 0x80 != 0 => H264Profile::ConstrainedBaseline,
        (0x4d, _) => H264Profile::Main,
        (0x64, 0x0c) => H264Profile::ConstrainedHigh,
        (0x64, _) => H264Profile::High,
        _ => return None,
    })
}

fn same(a: &Codec, b: &Codec) -> bool {
    let alike = |name: &str, otherwise: &str| {
        a.param(name).unwrap_or(otherwise) == b.param(name).unwrap_or(otherwise)
    };
    a.name.eq_ignore_ascii_case(&b.name)
        && a.clock == b.clock
        && a.channels.max(1) == b.channels.max(1)
        && (!a.is("VP9") || alike("profile-id", "0"))
        && (!a.is("H264")
            || alike("packetization-mode", "0")
                && h264_profile(a).is_some()
                && h264_profile(a) == h264_profile(b))
}

/// `own` as agreed on with a peer that says `theirs`: unless both sides may
/// differ, the lower level counts.
fn h264_level(own: &mut Codec, theirs: &Codec) {
    let free = |c: &Codec| c.param("level-asymmetry-allowed") == Some("1");
    let (Some(ours), Some(other)) = (h264_id(own), h264_id(theirs)) else {
        return;
    };
    if free(own) && free(theirs) || ours[2] <= other[2] {
        return;
    }
    let id = |v: [u8; 3]| format!("{:02x}{:02x}{:02x}", v[0], v[1], v[2]);
    let lower = [ours[0], ours[1], other[2]];
    own.params = own.params.replace(&id(ours), &id(lower));
}

/// The peer's codecs that this side has too, under the peer's numbers and in
/// its order.
fn common(theirs: &[Codec], ours: &[Codec]) -> Vec<Codec> {
    let mut out: Vec<Codec> = Vec::new();
    for c in theirs {
        let Some(own) = ours.iter().find(|o| same(o, c)) else {
            continue;
        };
        let mut both = Codec {
            payload: c.payload,
            feedback: own
                .feedback
                .iter()
                .filter(|f| c.feedback.contains(f))
                .cloned()
                .collect(),
            ..own.clone()
        };
        if both.is("H264") {
            h264_level(&mut both, c);
        }
        if both.is("rtx") {
            let of = c.param("apt").and_then(|a| a.parse::<u8>().ok());
            let repeats = theirs
                .iter()
                .any(|t| Some(t.payload) == of && ours.iter().any(|o| !o.is("rtx") && same(o, t)));
            if !repeats {
                continue;
            }
            both.params = format!("apt={}", of.unwrap_or(0));
        } else if out.iter().any(|o| same(o, &both)) {
            continue; // the same codec again with other parameters
        }
        out.push(both);
    }
    // A repair format alone is no codec.
    if out.iter().all(|c| c.is("rtx")) {
        out.clear();
    }
    out
}

/// A section with media this side can take part in.
pub(crate) fn acceptable(m: &Media) -> bool {
    kind_of(m).is_some_and(|kind| {
        m.protocol.ends_with("RTP/SAVPF")
            && m.rtcp_mux
            && !common(&m.codecs, &local_codecs(kind)).is_empty()
    })
}

pub(crate) fn kind_of(m: &Media) -> Option<MediaKind> {
    MediaKind::parse(&m.kind)
}

fn random_ssrc() -> u32 {
    u32::from_be_bytes(random_array()).max(1)
}

fn uuid() -> String {
    let h = u128::from_be_bytes(random_array());
    format!(
        "{:08x}-{:04x}-4{:03x}-{:04x}-{:012x}",
        h >> 96,
        h >> 80 & 0xffff,
        h >> 64 & 0xfff,
        h >> 48 & 0x3fff | 0x8000,
        h & 0xffff_ffff_ffff
    )
}

/// What the last applied descriptions agreed on.
#[derive(Clone, Default)]
struct Negotiated {
    codecs: Vec<Codec>,
    extensions: Vec<(u8, String)>,
    remote_ssrcs: Vec<u32>,
    remote_fid: Vec<(u32, u32)>,
    /// Layers the peer takes.
    layers: Vec<String>,
}

#[derive(Clone)]
pub(crate) struct Transceiver {
    pub id: u32,
    pub kind: MediaKind,
    pub mid: Option<String>,
    /// The mid the last created offer gave it.
    pub proposed: Option<String>,
    pub direction: Direction,
    pub current: Option<Direction>,
    /// `stop()` was called; the next negotiation makes it final.
    pub stopping: bool,
    /// Made by `addTrack`: an offered section may use it.
    pub by_track: bool,
    /// Made by the page (else by the peer's offer).
    pub local: bool,
    pub sender_track: Option<Arc<Track>>,
    pub sender_id: String,
    pub streams: Vec<String>,
    /// At least one; several are layers of the same picture.
    pub encodings: Vec<Encoding>,
    preferences: Vec<u8>,
    /// SSRCs of each encoding and of its repetitions.
    ssrcs: Vec<(u32, u32)>,
    source: Arc<TrackSource>,
    pub track: Arc<Track>,
    pub track_id: String,
    info: Arc<Mutex<Option<SourceInfo>>>,
    negotiated: Negotiated,
    /// The page was told of the received track.
    pub announced: bool,
    pub remote_streams: Vec<String>,
}

impl Transceiver {
    pub fn new(id: u32, kind: MediaKind, init: TransceiverInit, local: bool) -> Transceiver {
        let source = TrackSource::new(
            match kind {
                MediaKind::Audio => TrackKind::Audio,
                MediaKind::Video => TrackKind::Video,
            },
            || {},
        );
        source.set_muted(true);
        let (sender_id, sender_track) = match init.track {
            Some((id, track)) => (id, Some(track)),
            None => (uuid(), None),
        };
        Transceiver {
            id,
            kind,
            mid: None,
            proposed: None,
            direction: init.direction,
            current: None,
            stopping: false,
            by_track: init.by_track,
            local,
            sender_track,
            sender_id,
            streams: init.streams,
            ssrcs: (0..init.encodings.len().max(1))
                .map(|_| (random_ssrc(), random_ssrc()))
                .collect(),
            encodings: if init.encodings.is_empty() {
                vec![Encoding::default()]
            } else {
                init.encodings
            },
            preferences: Vec::new(),
            track: Track::new(&source),
            source,
            track_id: uuid(),
            info: Arc::default(),
            negotiated: Negotiated::default(),
            announced: false,
            remote_streams: Vec::new(),
        }
    }

    pub fn info(&self, cname: &str) -> Info {
        Info {
            id: self.id,
            kind: self.kind,
            mid: self.mid.clone(),
            direction: self.direction,
            current: self.current,
            stopped: self.stopping,
            track_id: self.track_id.clone(),
            codecs: self
                .negotiated
                .codecs
                .iter()
                .map(|c| CodecInfo {
                    params: c.params.clone(),
                    ..info(c, self.kind)
                })
                .collect(),
            extensions: self.negotiated.extensions.clone(),
            cname: cname.to_owned(),
        }
    }

    /// Go back to what `old` had agreed on.
    pub fn negotiate_like(&mut self, old: &Transceiver) {
        self.negotiated = old.negotiated.clone();
    }

    pub fn source_info(&self) -> Option<SourceInfo> {
        self.info.lock().ok()?.clone()
    }

    /// Order (and choice) of the codecs of [`capabilities`], by payload type.
    pub fn prefer(&mut self, payloads: Vec<u8>) {
        self.preferences = payloads;
    }

    /// Nothing is received any more.
    pub fn mute(&self) {
        self.source.set_muted(true);
    }

    pub fn end(&mut self) {
        self.sender_track = None;
        self.source.end();
    }

    fn codecs(&self) -> Vec<Codec> {
        let all = local_codecs(self.kind);
        if self.preferences.is_empty() {
            return all;
        }
        self.preferences
            .iter()
            .filter_map(|p| all.iter().find(|c| c.payload == *p).cloned())
            .collect()
    }

    fn msids(&self) -> Vec<(String, String)> {
        if self.streams.is_empty() {
            return vec![("-".to_owned(), self.sender_id.clone())];
        }
        self.streams
            .iter()
            .map(|s| (s.clone(), self.sender_id.clone()))
            .collect()
    }

    /// Several layers of the picture are sent.
    fn layered(&self) -> bool {
        self.encodings.len() > 1
    }

    fn fill(&self, m: &mut Media, cname: &str) {
        m.kind = self.kind.as_str().to_owned();
        m.formats = m.codecs.iter().map(|c| c.payload.to_string()).collect();
        m.rtcp_mux = true;
        if m.direction.sends() {
            m.msids = self.msids();
            if self.layered() {
                // (Layers go by their names, not by numbers.)
                m.rids = self.encodings.iter().map(|e| e.rid.clone()).collect();
                return;
            }
            let ssrc = |id| Ssrc {
                id,
                cname: cname.to_owned(),
            };
            let (own, repair) = self.ssrcs[0];
            m.ssrcs = vec![ssrc(own)];
            if m.codecs.iter().any(|c| c.is("rtx")) {
                m.fid = vec![(own, repair)];
                m.ssrcs.push(ssrc(repair));
            }
        }
    }

    /// The section of an offer. `taken`: payload types of the group, which
    /// must mean the same codec everywhere.
    pub fn offer(&self, m: &mut Media, cname: &str, taken: &mut Vec<Codec>) {
        let mut numbers: Vec<(u8, u8)> = Vec::new();
        let mut codecs = self.codecs();
        if self.direction == Direction::SendOnly {
            codecs = sendable(codecs);
        }
        for c in codecs {
            let mut c = c;
            let own = c.payload;
            if c.is("rtx") {
                let apt = c.param("apt").and_then(|a| a.parse::<u8>().ok());
                let Some((_, of)) = numbers.iter().find(|n| Some(n.0) == apt) else {
                    continue;
                };
                c.params = format!("apt={of}");
            }
            let known = |list: &[Codec]| {
                list.iter()
                    .find(|t| same(t, &c) && (!c.is("rtx") || t.params == c.params))
                    .map(|t| t.payload)
            };
            c.payload = known(&self.negotiated.codecs)
                .or_else(|| known(taken))
                .unwrap_or_else(|| {
                    let used: HashSet<u8> = taken.iter().map(|t| t.payload).collect();
                    std::iter::once(own)
                        .chain((96..=127).rev())
                        .find(|p| !used.contains(p))
                        .unwrap_or(own)
                });
            if !taken.iter().any(|t| t.payload == c.payload) {
                taken.push(c.clone());
            }
            numbers.push((own, c.payload));
            m.codecs.push(c);
        }
        m.extensions = if self.negotiated.extensions.is_empty() {
            let mut all = extensions(self.kind);
            if self.layered() {
                all.extend(layer_extensions());
            }
            all
        } else {
            self.negotiated.extensions.clone()
        };
        m.direction = self.direction;
        self.fill(m, cname);
    }

    /// The section of an answer to `theirs`.
    pub fn answer(&self, m: &mut Media, theirs: &Media, cname: &str) {
        m.codecs = common(&theirs.codecs, &self.codecs());
        m.extensions = shared_extensions(theirs, self.kind, self.layered());
        let theirs = theirs.direction.reversed();
        m.direction = Direction::new(
            self.direction.sends() && theirs.sends(),
            self.direction.receives() && theirs.receives(),
        );
        self.fill(m, cname);
    }

    /// Nothing in common: the section must be rejected.
    pub fn can_answer(&self, theirs: &Media) -> bool {
        !self.stopping && !common(&theirs.codecs, &self.codecs()).is_empty()
    }

    /// Take over the peer's section.
    pub fn adopt(&mut self, theirs: &Media) {
        self.negotiated = Negotiated {
            codecs: common(&theirs.codecs, &self.codecs()),
            extensions: shared_extensions(theirs, self.kind, self.layered()),
            remote_ssrcs: theirs.ssrcs.iter().map(|s| s.id).collect(),
            remote_fid: theirs.fid.clone(),
            layers: theirs.takes.clone(),
        };
        // An answer may leave the extensions out that were offered.
        self.negotiated
            .remote_ssrcs
            .retain(|s| theirs.fid.iter().all(|f| f.1 != *s));
    }

    /// What the media thread needs to know.
    pub fn config(&self, cname: &str) -> Option<MediaConfig> {
        let (mid, current) = (self.mid.clone()?, self.current.filter(|_| !self.stopping)?);
        let n = &self.negotiated;
        let repair = |of: u8| {
            n.codecs
                .iter()
                .find(|c| c.is("rtx") && c.param("apt") == Some(&of.to_string()))
                .map(|c| c.payload)
        };
        // (The peer's favourite that this side can make.)
        let first = n.codecs.iter().find_map(|c| {
            let coder = coder(c).filter(|k| sends(c, *k))?;
            Some((c.payload, coder))
        });
        let taken = |e: &&Encoding| n.layers.contains(&e.rid);
        // A peer that knows nothing of layers gets one.
        let layered = self.layered() && self.encodings.iter().any(|e| taken(&e));
        let send = first
            .filter(|_| current.sends())
            .map(|(payload, codec)| {
                self.encodings
                    .iter()
                    .zip(&self.ssrcs)
                    .filter(|(e, _)| !layered || taken(e))
                    .take(if layered { usize::MAX } else { 1 })
                    .map(|(e, &(ssrc, again))| SendConfig {
                        ssrc,
                        rtx: repair(payload).map(|p| (again, p)),
                        rid: layered.then(|| e.rid.clone()),
                        payload,
                        codec,
                        track: self.sender_track.clone(),
                        active: e.active,
                        max_bitrate: e.max_bitrate,
                        max_rate: e.max_rate,
                        scale: e.scale,
                    })
                    .collect()
            })
            .unwrap_or_default();
        let receive = current.receives().then(|| ReceiveConfig {
            payloads: n
                .codecs
                .iter()
                .filter_map(|c| Some((c.payload, coder(c)?)))
                .collect(),
            rtx: n
                .codecs
                .iter()
                .filter_map(|c| Some((repair(c.payload)?, c.payload)))
                .collect(),
            ssrcs: n.remote_ssrcs.clone(),
            fid: n.remote_fid.clone(),
            source: Arc::clone(&self.source),
            track_id: self.track_id.clone(),
            info: Arc::clone(&self.info),
        });
        let mut ids = ExtensionIds::new(&n.extensions);
        if !n
            .codecs
            .iter()
            .any(|c| c.feedback.iter().any(|f| f == "transport-cc"))
        {
            // Numbers nobody would report on.
            ids.transport_seq = 0;
        }
        Some(MediaConfig {
            transceiver: self.id,
            mid,
            kind: self.kind,
            ids,
            cname: cname.to_owned(),
            send,
            receive,
        })
    }

    /// Would an offer say something else than `ours` and `theirs`, the
    /// section as last negotiated (W3C §4.7.3)?
    pub fn differs(&self, ours: &Media, theirs: Option<&Media>, offered: bool) -> bool {
        if self.direction.sends() {
            let said: HashSet<&str> = ours.msids.iter().map(|m| m.0.as_str()).collect();
            let want: HashSet<&str> = if self.streams.is_empty() {
                HashSet::from(["-"])
            } else {
                self.streams.iter().map(String::as_str).collect()
            };
            if ours.direction.sends() && said != want {
                return true;
            }
        }
        let their = theirs.map_or(Direction::Inactive, |t| t.direction.reversed());
        if offered {
            ours.direction != self.direction && their != self.direction
        } else {
            let both = Direction::new(
                self.direction.sends() && their.sends(),
                self.direction.receives() && their.receives(),
            );
            ours.direction != both
        }
    }
}

fn shared_extensions(theirs: &Media, kind: MediaKind, layered: bool) -> Vec<(u8, String)> {
    let mut ours = extensions(kind);
    if layered {
        ours.extend(layer_extensions());
    }
    theirs
        .extensions
        .iter()
        .filter(|t| (1..15).contains(&t.0) && ours.iter().any(|o| o.1 == t.1))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn h264_matches_by_profile_and_packetization() {
        let h264 = |params: &str| codec(100, "H264", 90_000, 0, params, &[]);
        let ours = [
            h264("level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f"),
            h264("level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=4d001f"),
        ];
        let agreed = |params: &str| common(&[h264(params)], &ours).pop().map(|c| c.params);
        assert_eq!(
            agreed("packetization-mode=1; level-asymmetry-allowed=1; profile-level-id=42e034"),
            Some(ours[0].params.clone())
        );
        // Constrained baseline by another name, at a lower level for both.
        assert_eq!(
            agreed("packetization-mode=1;profile-level-id=42C015").as_deref(),
            Some("level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e015")
        );
        for other in [
            "profile-level-id=42e01f",
            "packetization-mode=1;profile-level-id=64001f",
            "packetization-mode=1;profile-level-id=nonsense",
            "packetization-mode=1",
        ] {
            assert_eq!(agreed(other), None, "{other}");
        }
    }

    #[test]
    fn what_is_only_received_is_not_offered_for_sending() {
        let all = vec![
            codec(98, "VP9", 90_000, 0, "profile-id=0", &[]),
            codec(99, "rtx", 90_000, 0, "apt=98", &[]),
            codec(
                104,
                "H264",
                90_000,
                0,
                "packetization-mode=0;profile-level-id=42e01f",
                &[],
            ),
            codec(107, "rtx", 90_000, 0, "apt=104", &[]),
            codec(
                108,
                "H264",
                90_000,
                0,
                "packetization-mode=1;profile-level-id=42e01f",
                &[],
            ),
            codec(109, "rtx", 90_000, 0, "apt=108", &[]),
        ];
        let left: Vec<u8> = sendable(all).iter().map(|c| c.payload).collect();
        assert_eq!(left, [108, 109]);
    }

    #[test]
    fn common_codecs_keep_the_peers_numbers_and_repair_formats() {
        let theirs = [
            codec(100, "H265", 90_000, 0, "", &[]),
            codec(101, "rtx", 90_000, 0, "apt=100", &[]),
            codec(120, "vp8", 90_000, 0, "", &["nack", "transport-cc"]),
            codec(121, "rtx", 90_000, 0, "apt=120", &[]),
        ];
        let got = common(&theirs, &local_codecs(MediaKind::Video));
        assert_eq!(
            got,
            [
                codec(120, "VP8", 90_000, 0, "", &["transport-cc", "nack"]),
                codec(121, "rtx", 90_000, 0, "apt=120", &[]),
            ]
        );
        assert!(common(&theirs[..2], &local_codecs(MediaKind::Video)).is_empty());
        assert!(
            common(
                &[codec(1, "opus", 48_000, 1, "", &[])],
                &local_codecs(MediaKind::Audio)
            )
            .is_empty()
        );
    }
}
