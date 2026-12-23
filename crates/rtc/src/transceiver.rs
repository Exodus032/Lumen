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
const EXTENSIONS: [(u8, &str, bool); 4] = [
    (1, rtp::AUDIO_LEVEL, false),
    (2, rtp::ABS_SEND_TIME, true),
    (3, rtp::TRANSPORT_SEQ, true),
    (4, rtp::MID, true),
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
        ],
    }
}

pub(crate) fn capabilities(kind: MediaKind) -> Vec<CodecInfo> {
    local_codecs(kind).iter().map(|c| info(c, kind)).collect()
}

pub(crate) fn header_extensions(kind: MediaKind) -> Vec<String> {
    extensions(kind).into_iter().map(|e| e.1).collect()
}

fn extensions(kind: MediaKind) -> Vec<(u8, String)> {
    EXTENSIONS
        .iter()
        .filter(|e| e.2 || kind == MediaKind::Audio)
        .map(|e| (e.0, e.1.to_owned()))
        .collect()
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
    } else {
        None
    }
}

fn same(a: &Codec, b: &Codec) -> bool {
    a.name.eq_ignore_ascii_case(&b.name)
        && a.clock == b.clock
        && a.channels.max(1) == b.channels.max(1)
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
    pub encoding: Encoding,
    preferences: Vec<u8>,
    ssrc: u32,
    rtx: u32,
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
            encoding: init.encoding,
            preferences: Vec::new(),
            ssrc: u32::from_be_bytes(random_array()).max(1),
            rtx: u32::from_be_bytes(random_array()).max(1),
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

    fn fill(&self, m: &mut Media, cname: &str) {
        m.kind = self.kind.as_str().to_owned();
        m.formats = m.codecs.iter().map(|c| c.payload.to_string()).collect();
        m.rtcp_mux = true;
        if m.direction.sends() {
            m.msids = self.msids();
            let ssrc = |id| Ssrc {
                id,
                cname: cname.to_owned(),
            };
            m.ssrcs = vec![ssrc(self.ssrc)];
            if m.codecs.iter().any(|c| c.is("rtx")) {
                m.fid = vec![(self.ssrc, self.rtx)];
                m.ssrcs.push(ssrc(self.rtx));
            }
        }
    }

    /// The section of an offer. `taken`: payload types of the group, which
    /// must mean the same codec everywhere.
    pub fn offer(&self, m: &mut Media, cname: &str, taken: &mut Vec<Codec>) {
        let mut numbers: Vec<(u8, u8)> = Vec::new();
        for c in self.codecs() {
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
            extensions(self.kind)
        } else {
            self.negotiated.extensions.clone()
        };
        m.direction = self.direction;
        self.fill(m, cname);
    }

    /// The section of an answer to `theirs`.
    pub fn answer(&self, m: &mut Media, theirs: &Media, cname: &str) {
        m.codecs = common(&theirs.codecs, &self.codecs());
        m.extensions = shared_extensions(theirs, self.kind);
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
            extensions: shared_extensions(theirs, self.kind),
            remote_ssrcs: theirs.ssrcs.iter().map(|s| s.id).collect(),
            remote_fid: theirs.fid.clone(),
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
        let first = n.codecs.iter().find_map(|c| Some((c.payload, coder(c)?)));
        let send = first
            .filter(|_| current.sends())
            .map(|(payload, codec)| SendConfig {
                ssrc: self.ssrc,
                rtx: repair(payload).map(|p| (self.rtx, p)),
                payload,
                codec,
                track: self.sender_track.clone(),
                active: self.encoding.active,
                max_bitrate: self.encoding.max_bitrate,
                max_rate: self.encoding.max_rate,
                scale: self.encoding.scale,
            });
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

fn shared_extensions(theirs: &Media, kind: MediaKind) -> Vec<(u8, String)> {
    let ours = extensions(kind);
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
    fn common_codecs_keep_the_peers_numbers_and_repair_formats() {
        let theirs = [
            codec(100, "VP9", 90_000, 0, "", &[]),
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
