//! Session descriptions (RFC 8866 with the attributes of RFC 9429): parsed
//! with bounds, written in Chrome's order and wording.

use std::fmt::Write;

use lumen_common::rtc::Direction;

use crate::cert::Fingerprint;

/// Largest description read, and media sections in one.
const MAX_TEXT: usize = 1 << 20;
const MAX_MEDIA: usize = 256;
/// Attributes of one kind kept per section.
const MAX_LIST: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Setup {
    ActPass,
    Active,
    Passive,
}

impl Setup {
    fn as_str(self) -> &'static str {
        match self {
            Setup::ActPass => "actpass",
            Setup::Active => "active",
            Setup::Passive => "passive",
        }
    }
}

/// An `a=rtpmap` with its `a=fmtp` and `a=rtcp-fb` lines.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Codec {
    pub payload: u8,
    pub name: String,
    pub clock: u32,
    /// 0: not given.
    pub channels: u8,
    pub params: String,
    pub feedback: Vec<String>,
}

impl Codec {
    pub fn is(&self, name: &str) -> bool {
        self.name.eq_ignore_ascii_case(name)
    }

    /// The value of a `key=value` format parameter.
    pub fn param(&self, key: &str) -> Option<&str> {
        self.params.split(';').find_map(|p| {
            let (k, v) = p.split_once('=')?;
            k.trim().eq_ignore_ascii_case(key).then(|| v.trim())
        })
    }
}

/// What a section says about its transport.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Transport {
    pub ufrag: String,
    pub pwd: String,
    pub fingerprints: Vec<Fingerprint>,
    pub setup: Option<Setup>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Ssrc {
    pub id: u32,
    pub cname: String,
}

#[derive(Clone, Debug)]
pub(crate) struct Media {
    /// `audio`, `video` or `application`.
    pub kind: String,
    /// 0: rejected.
    pub port: u16,
    pub protocol: String,
    pub formats: Vec<String>,
    pub mid: String,
    pub transport: Transport,
    pub direction: Direction,
    pub rtcp_mux: bool,
    pub candidates: Vec<String>,
    pub candidates_done: bool,
    pub sctp_port: Option<u16>,
    /// 65536 unless stated (RFC 8841 §6.1); 0: no limit.
    pub max_message: u64,
    pub codecs: Vec<Codec>,
    pub extensions: Vec<(u8, String)>,
    /// Stream ids (`-`: none) and the track id.
    pub msids: Vec<(String, String)>,
    pub ssrcs: Vec<Ssrc>,
    /// `FID` pairs: a stream and its retransmissions.
    pub fid: Vec<(u32, u32)>,
    /// Send streams named by `a=rid`.
    pub rids: Vec<String>,
    /// Layers the section's author wants to get (`a=simulcast:recv`).
    pub takes: Vec<String>,
}

impl Default for Media {
    fn default() -> Media {
        Media {
            kind: String::new(),
            port: 9,
            protocol: String::new(),
            formats: Vec::new(),
            mid: String::new(),
            transport: Transport::default(),
            direction: Direction::SendRecv,
            rtcp_mux: false,
            candidates: Vec::new(),
            candidates_done: false,
            sctp_port: None,
            max_message: 65_536,
            codecs: Vec::new(),
            extensions: Vec::new(),
            msids: Vec::new(),
            ssrcs: Vec::new(),
            fid: Vec::new(),
            rids: Vec::new(),
            takes: Vec::new(),
        }
    }
}

impl Media {
    pub fn is_data(&self) -> bool {
        self.kind == "application"
            && self.protocol.ends_with("DTLS/SCTP")
            && self
                .formats
                .first()
                .is_some_and(|f| f == "webrtc-datachannel")
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Description {
    pub ice_lite: bool,
    /// Mids of the first BUNDLE group.
    pub bundle: Vec<String>,
    pub media: Vec<Media>,
}

fn setup(value: &str) -> Option<Setup> {
    Some(match value {
        "actpass" => Setup::ActPass,
        "active" => Setup::Active,
        "passive" => Setup::Passive,
        _ => return None,
    })
}

fn push<T>(list: &mut Vec<T>, item: T) {
    if list.len() < MAX_LIST {
        list.push(item);
    }
}

impl Description {
    /// `Err`: the offending line and the reason, as in Chrome's messages.
    pub fn parse(text: &str) -> Result<Description, String> {
        let fail = |line: &str, why: &str| {
            let line: String = line.chars().take(200).collect();
            Err(format!("Failed to parse SessionDescription. {line} {why}"))
        };
        if text.len() > MAX_TEXT {
            return fail("", "The description is too long.");
        }
        let mut lines = text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l));
        for prefix in ["v=", "o=", "s="] {
            match lines.next() {
                Some(l) if l.starts_with(prefix) => {}
                other => {
                    return fail(other.unwrap_or(""), &format!("Expect line: {prefix}"));
                }
            }
        }
        let mut out = Description::default();
        let mut session = Transport::default();
        let mut session_direction = None;
        // Codecs of the formats without an `a=rtpmap`.
        let mut directions: Vec<Option<Direction>> = Vec::new();
        for line in lines {
            if line.is_empty() {
                continue;
            }
            let Some((kind, value)) = line.split_once('=').filter(|(k, _)| k.len() == 1) else {
                return fail(line, "Invalid SDP line.");
            };
            if kind == "m" {
                let mut words = value.split(' ');
                let (Some(kind), Some(port), Some(protocol)) =
                    (words.next(), words.next(), words.next())
                else {
                    return fail(line, "Expects at least 4 fields.");
                };
                let port = port.split('/').next().and_then(|p| p.parse().ok());
                let Some(port) = port else {
                    return fail(line, "The port number is invalid");
                };
                if out.media.len() == MAX_MEDIA {
                    return fail(line, "Too many media sections.");
                }
                let formats: Vec<String> = words
                    .take(MAX_LIST)
                    .filter(|w| !w.is_empty())
                    .map(str::to_owned)
                    .collect();
                let mut media = Media {
                    kind: kind.to_owned(),
                    port,
                    protocol: protocol.to_owned(),
                    ..Media::default()
                };
                if matches!(kind, "audio" | "video") {
                    for f in &formats {
                        let Ok(payload) = f.parse::<u8>().map_err(|_| ()) else {
                            return fail(line, "Invalid value: ");
                        };
                        if payload > 127 {
                            return fail(line, "Invalid value: ");
                        }
                        let (name, clock) = match payload {
                            0 => ("PCMU", 8000),
                            8 => ("PCMA", 8000),
                            9 => ("G722", 8000),
                            13 => ("CN", 8000),
                            _ => ("", 0),
                        };
                        media.codecs.push(Codec {
                            payload,
                            name: name.to_owned(),
                            clock,
                            ..Codec::default()
                        });
                    }
                }
                media.formats = formats;
                out.media.push(media);
                directions.push(None);
                continue;
            }
            if kind != "a" {
                continue; // times, connection and bandwidth lines say nothing here
            }
            let (name, value) = value.split_once(':').unwrap_or((value, ""));
            let direction = match name {
                "sendrecv" => Some(Direction::SendRecv),
                "sendonly" => Some(Direction::SendOnly),
                "recvonly" => Some(Direction::RecvOnly),
                "inactive" => Some(Direction::Inactive),
                _ => None,
            };
            let Some(media) = out.media.last_mut() else {
                match name {
                    "ice-lite" => out.ice_lite = true,
                    "group" => {
                        let mut words = value.split(' ');
                        if words.next() == Some("BUNDLE") && out.bundle.is_empty() {
                            out.bundle = words.take(MAX_MEDIA).map(str::to_owned).collect();
                        }
                    }
                    _ if direction.is_some() => session_direction = direction,
                    _ => {
                        if let Err(why) = transport_line(&mut session, name, value) {
                            return fail(line, why);
                        }
                    }
                }
                continue;
            };
            if direction.is_some() {
                if let Some(d) = directions.last_mut() {
                    *d = direction;
                }
                continue;
            }
            if let Err(why) = media_line(media, name, value) {
                return fail(line, why);
            }
        }
        for (i, (media, direction)) in out.media.iter_mut().zip(directions).enumerate() {
            media.direction = direction
                .or(session_direction)
                .unwrap_or(Direction::SendRecv);
            if media.mid.is_empty() {
                media.mid = i.to_string();
            }
            let t = &mut media.transport;
            if t.ufrag.is_empty() {
                t.ufrag.clone_from(&session.ufrag);
                t.pwd.clone_from(&session.pwd);
            }
            if t.fingerprints.is_empty() {
                t.fingerprints.clone_from(&session.fingerprints);
            }
            t.setup = t.setup.or(session.setup);
            media.codecs.retain(|c| !c.name.is_empty());
        }
        let mut mids: Vec<&str> = out.media.iter().map(|m| m.mid.as_str()).collect();
        mids.sort_unstable();
        if mids.windows(2).any(|w| w[0] == w[1]) {
            return fail("", "Duplicate a=mid value.");
        }
        Ok(out)
    }

    /// Sections of the first BUNDLE group.
    pub fn bundled(&self, media: &Media) -> bool {
        self.bundle.contains(&media.mid)
    }
}

fn transport_line(t: &mut Transport, name: &str, value: &str) -> Result<(), &'static str> {
    let ice = |v: &str, min: usize| {
        (min..=256).contains(&v.len())
            && v.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'-' | b'_' | b'='))
    };
    match name {
        "ice-ufrag" if ice(value, 4) => value.clone_into(&mut t.ufrag),
        "ice-ufrag" => return Err("Invalid ICE parameters: ufrag"),
        "ice-pwd" if ice(value, 22) => value.clone_into(&mut t.pwd),
        "ice-pwd" => return Err("Invalid ICE parameters: pwd"),
        "fingerprint" => match Fingerprint::parse(value) {
            Some(f) => push(&mut t.fingerprints, f),
            // A hash we do not know may stand beside one we do.
            None if value.contains(' ') && !value.to_ascii_lowercase().starts_with("sha-") => {}
            None => return Err("Failed to create fingerprint from the digest."),
        },
        "setup" => match setup(value) {
            Some(s) => t.setup = Some(s),
            None => return Err("Invalid value: setup"),
        },
        _ => {}
    }
    Ok(())
}

fn media_line(media: &mut Media, name: &str, value: &str) -> Result<(), &'static str> {
    let payload_line = |value: &str| {
        let (payload, rest) = value.split_once(' ')?;
        Some((payload.to_owned(), rest.to_owned()))
    };
    match name {
        "mid" => {
            if value.is_empty() || value.len() > 256 {
                return Err("Invalid mid.");
            }
            value.clone_into(&mut media.mid);
        }
        "rtcp-mux" => media.rtcp_mux = true,
        "candidate" => push(&mut media.candidates, format!("candidate:{value}")),
        "end-of-candidates" => media.candidates_done = true,
        "sctp-port" => {
            media.sctp_port = Some(value.parse().map_err(|_| "Invalid value: sctp-port")?);
        }
        "max-message-size" => {
            media.max_message = value
                .parse()
                .map_err(|_| "Invalid SCTP max message size.")?;
        }
        "rtpmap" => {
            let (payload, rest) = payload_line(value).ok_or("Expects at least 2 fields.")?;
            let payload: u8 = payload.parse().map_err(|_| "Invalid value: ")?;
            let mut parts = rest.trim().split('/');
            let (name, clock) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
            let clock = clock.parse().map_err(|_| "Invalid value: ")?;
            let channels = parts.next().and_then(|c| c.parse().ok()).unwrap_or(0);
            if let Some(c) = media.codecs.iter_mut().find(|c| c.payload == payload) {
                name.clone_into(&mut c.name);
                c.clock = clock;
                c.channels = channels;
            }
        }
        "fmtp" => {
            let (payload, rest) = payload_line(value).ok_or("Expects at least 2 fields.")?;
            if let Some(c) = media
                .codecs
                .iter_mut()
                .find(|c| c.payload.to_string() == payload)
            {
                c.params = rest;
            }
        }
        "rtcp-fb" => {
            let (payload, rest) = payload_line(value).ok_or("Expects at least 2 fields.")?;
            for c in &mut media.codecs {
                if payload == "*" || c.payload.to_string() == payload {
                    push(&mut c.feedback, rest.clone());
                }
            }
        }
        "extmap" => {
            let (id, uri) = value.split_once(' ').ok_or("Expects at least 2 fields.")?;
            let id = id.split('/').next().unwrap_or("");
            let id: u8 = id.parse().map_err(|_| "Invalid value: ")?;
            let uri = uri.split(' ').next().unwrap_or("");
            push(&mut media.extensions, (id, uri.to_owned()));
        }
        "msid" => {
            let (stream, track) = value.split_once(' ').unwrap_or((value, ""));
            push(&mut media.msids, (stream.to_owned(), track.to_owned()));
        }
        "ssrc" => {
            let (id, rest) = value.split_once(' ').ok_or("Expects at least 2 fields.")?;
            let id: u32 = id.parse().map_err(|_| "Invalid value: ")?;
            let at = media.ssrcs.iter().position(|s| s.id == id).or_else(|| {
                (media.ssrcs.len() < MAX_LIST).then(|| {
                    media.ssrcs.push(Ssrc {
                        id,
                        cname: String::new(),
                    });
                    media.ssrcs.len() - 1
                })
            });
            let Some(ssrc) = at.map(|at| &mut media.ssrcs[at]) else {
                return Ok(());
            };
            if let Some(cname) = rest.strip_prefix("cname:") {
                cname.clone_into(&mut ssrc.cname);
            } else if let Some(msid) = rest.strip_prefix("msid:")
                && media.msids.is_empty()
            {
                // Plan B peers name the track only here.
                let (stream, track) = msid.split_once(' ').unwrap_or((msid, ""));
                media.msids.push((stream.to_owned(), track.to_owned()));
            }
        }
        "ssrc-group" => {
            let mut words = value.split(' ');
            if words.next() == Some("FID")
                && let (Some(a), Some(b)) = (words.next(), words.next())
                && let (Ok(a), Ok(b)) = (a.parse(), b.parse())
            {
                push(&mut media.fid, (a, b));
            }
        }
        "rid" => {
            let mut words = value.split(' ');
            if let (Some(id), Some("send")) = (words.next(), words.next()) {
                push(&mut media.rids, id.to_owned());
            }
        }
        "simulcast" => {
            // `send a;b recv c;~d,e`: of alternatives the first, paused or not.
            let mut words = value.split(' ');
            while let (Some(way), Some(list)) = (words.next(), words.next()) {
                if way == "recv" {
                    for id in list.split(';').filter_map(|l| l.split(',').next()) {
                        push(&mut media.takes, id.trim_start_matches('~').to_owned());
                    }
                }
            }
        }
        _ => transport_line(&mut media.transport, name, value)?,
    }
    Ok(())
}

/// Writes a description of this side.
pub(crate) struct Writer {
    out: String,
}

macro_rules! line {
    ($w:expr, $($t:tt)*) => {{
        let _ = write!($w.out, $($t)*);
        $w.out.push_str("\r\n");
    }};
}

impl Writer {
    pub fn new(session: u64, version: u64, bundle: &[&str], streams: &[&str]) -> Writer {
        let mut w = Writer {
            out: String::with_capacity(2048),
        };
        line!(w, "v=0");
        line!(w, "o=- {session} {version} IN IP4 127.0.0.1");
        line!(w, "s=-");
        line!(w, "t=0 0");
        if !bundle.is_empty() {
            line!(w, "a=group:BUNDLE {}", bundle.join(" "));
        }
        line!(w, "a=extmap-allow-mixed");
        w.out.push_str("a=msid-semantic: WMS");
        for s in streams {
            w.out.push(' ');
            w.out.push_str(s);
        }
        w.out.push_str("\r\n");
        w
    }

    /// A section of this side; candidates follow later ([`with_candidates`]).
    pub fn media(&mut self, m: &Media) {
        line!(
            self,
            "m={} {} {} {}",
            m.kind,
            m.port,
            m.protocol,
            m.formats.join(" ")
        );
        line!(self, "c=IN IP4 0.0.0.0");
        let rtp = !m.is_data() && m.kind != "application";
        if m.port == 0 && !rtp {
            line!(self, "a=mid:{}", m.mid);
            return;
        }
        if rtp {
            line!(self, "a=rtcp:9 IN IP4 0.0.0.0");
        }
        let t = &m.transport;
        if !t.ufrag.is_empty() {
            line!(self, "a=ice-ufrag:{}", t.ufrag);
            line!(self, "a=ice-pwd:{}", t.pwd);
            line!(self, "a=ice-options:trickle");
        }
        for f in &t.fingerprints {
            line!(
                self,
                "a=fingerprint:{} {}",
                f.algorithm,
                crate::cert::hex(&f.value)
            );
        }
        if let Some(s) = t.setup {
            line!(self, "a=setup:{}", s.as_str());
        }
        line!(self, "a=mid:{}", m.mid);
        if !rtp {
            line!(self, "a=sctp-port:{}", m.sctp_port.unwrap_or(5000));
            line!(self, "a=max-message-size:{}", m.max_message);
            return;
        }
        for (id, uri) in &m.extensions {
            line!(self, "a=extmap:{id} {uri}");
        }
        line!(self, "a={}", m.direction.as_str());
        for (stream, track) in &m.msids {
            line!(self, "a=msid:{stream} {track}");
        }
        if m.rtcp_mux {
            line!(self, "a=rtcp-mux");
        }
        line!(self, "a=rtcp-rsize");
        for c in &m.codecs {
            let _ = write!(self.out, "a=rtpmap:{} {}/{}", c.payload, c.name, c.clock);
            if c.channels > 1 {
                let _ = write!(self.out, "/{}", c.channels);
            }
            self.out.push_str("\r\n");
            for f in &c.feedback {
                line!(self, "a=rtcp-fb:{} {f}", c.payload);
            }
            if !c.params.is_empty() {
                line!(self, "a=fmtp:{} {}", c.payload, c.params);
            }
        }
        for rid in &m.rids {
            line!(self, "a=rid:{rid} send");
        }
        if !m.rids.is_empty() {
            line!(self, "a=simulcast:send {}", m.rids.join(";"));
        }
        for (a, b) in &m.fid {
            line!(self, "a=ssrc-group:FID {a} {b}");
        }
        for s in &m.ssrcs {
            line!(self, "a=ssrc:{} cname:{}", s.id, s.cname);
            for (stream, track) in &m.msids {
                line!(self, "a=ssrc:{} msid:{stream} {track}", s.id);
            }
        }
    }

    pub fn finish(self) -> String {
        self.out
    }
}

/// `sdp` with the candidates gathered so far in the section named `mid`,
/// where Chrome puts them: before the ICE credentials.
pub(crate) fn with_candidates(sdp: &str, mid: &str, lines: &[String], done: bool) -> String {
    if lines.is_empty() && !done {
        return sdp.to_owned();
    }
    let mut out = String::with_capacity(sdp.len() + lines.len() * 120);
    let sections: Vec<usize> = std::iter::once(0)
        .chain(sdp.match_indices("\r\nm=").map(|(i, _)| i + 2))
        .chain([sdp.len()])
        .collect();
    let wanted = format!("\r\na=mid:{mid}\r\n");
    for w in sections.windows(2) {
        let section = &sdp[w[0]..w[1]];
        let at = section
            .find("\r\na=ice-ufrag:")
            .filter(|_| section.starts_with("m=") && section.contains(&wanted));
        let Some(at) = at else {
            out.push_str(section);
            continue;
        };
        out.push_str(&section[..at + 2]);
        for l in lines {
            let _ = write!(out, "a={l}\r\n");
        }
        if done {
            out.push_str("a=end-of-candidates\r\n");
        }
        out.push_str(&section[at + 2..]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) const CHROME_DATA: &str = "v=0\r\no=- 2135450513364604705 2 IN IP4 127.0.0.1\r\n\
        s=-\r\nt=0 0\r\na=group:BUNDLE 0\r\na=extmap-allow-mixed\r\na=msid-semantic: WMS\r\n\
        m=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\nc=IN IP4 0.0.0.0\r\n\
        a=ice-ufrag:6lt2\r\na=ice-pwd:sSJfeUb2Cc0mH8zdfjKE1DHS\r\na=ice-options:trickle\r\n\
        a=fingerprint:sha-256 C4:E6:0E:58:8D:21:AC:FF:B5:BB:CF:4C:CD:D9:6D:40:9B:5B:89:EE:E4:D1:\
        BA:E3:17:D0:FF:4F:B2:3A:24:ED\r\na=setup:actpass\r\na=mid:0\r\na=sctp-port:5000\r\n\
        a=max-message-size:262144\r\n";

    #[test]
    fn chrome_data_offer_is_reproduced_byte_for_byte() {
        let d = Description::parse(CHROME_DATA).unwrap();
        assert_eq!(d.bundle, ["0"]);
        assert!(d.media[0].is_data() && d.bundled(&d.media[0]));
        assert_eq!(d.media[0].transport.setup, Some(Setup::ActPass));
        let mut w = Writer::new(2_135_450_513_364_604_705, 2, &["0"], &[]);
        w.media(&d.media[0]);
        assert_eq!(w.finish(), CHROME_DATA);
        let with = with_candidates(CHROME_DATA, "0", &["candidate:1 x".into()], false);
        assert!(with.contains("c=IN IP4 0.0.0.0\r\na=candidate:1 x\r\na=ice-ufrag:6lt2\r\n"));
        assert_eq!(
            with_candidates(CHROME_DATA, "1", &["x".into()], false),
            CHROME_DATA
        );
    }

    #[test]
    fn media_sections_and_session_defaults() {
        let d = Description::parse(
            "v=0\no=- 1 1 IN IP4 0.0.0.0\ns=-\nt=0 0\na=ice-lite\na=sendonly\n\
             a=ice-ufrag:abcd\na=ice-pwd:0123456789012345678901\n\
             m=audio 9 UDP/TLS/RTP/SAVPF 111 0\na=mid:a\na=rtcp-mux\n\
             a=rtpmap:111 opus/48000/2\na=fmtp:111 minptime=10; useinbandfec=1\n\
             a=rtcp-fb:* nack\na=extmap:3/recvonly urn:x\na=ssrc:5 cname:c\na=ssrc:5 msid:s t\n\
             m=video 0 UDP/TLS/RTP/SAVPF 96\na=recvonly\na=ssrc-group:FID 1 2\n",
        )
        .unwrap();
        assert!(d.ice_lite);
        let [a, v] = &d.media[..] else { panic!() };
        assert_eq!(
            (a.direction, v.direction),
            (Direction::SendOnly, Direction::RecvOnly)
        );
        assert_eq!(
            (a.transport.ufrag.as_str(), a.mid.as_str(), v.mid.as_str()),
            ("abcd", "a", "1")
        );
        assert_eq!(a.codecs[0].param("useinbandfec"), Some("1"));
        assert_eq!(
            (a.codecs[0].channels, a.codecs[1].name.as_str()),
            (2, "PCMU")
        );
        assert_eq!(a.codecs[1].feedback, ["nack"]);
        assert_eq!(a.msids, [("s".to_owned(), "t".to_owned())]);
        assert_eq!(a.extensions, [(3, "urn:x".to_owned())]);
        assert_eq!((v.port, &v.fid[..], v.codecs.len()), (0, &[(1, 2)][..], 0));
    }

    #[test]
    fn broken_descriptions_are_refused_without_panics() {
        let parse = |s: &str| Description::parse(s).map(|_| ());
        assert_eq!(
            parse("hello").unwrap_err(),
            "Failed to parse SessionDescription. hello Expect line: v="
        );
        let head = "v=0\r\no=- 1 1 IN IP4 0.0.0.0\r\ns=-\r\n";
        for bad in [
            "a=ice-ufrag:x\r\n",
            "m=audio\r\n",
            "m=audio 99999 x 0\r\n",
            "m=audio 9 x zero\r\n",
            "m=audio 9 x 0\r\na=setup:maybe\r\n",
            "m=audio 9 x 0\r\na=mid:a\r\nm=audio 9 x 0\r\na=mid:a\r\n",
            "nonsense\r\n",
        ] {
            assert!(parse(&format!("{head}{bad}")).is_err(), "{bad}");
        }
        let mut x = 1u32;
        for _ in 0..3000 {
            let mut b = CHROME_DATA.as_bytes().to_vec();
            for _ in 0..4 {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let at = x as usize % b.len();
                match x >> 30 {
                    0 => b.truncate(at + 8),
                    1 => drop(b.remove(at)),
                    2 => b.insert(at, (x >> 20) as u8 & 127),
                    _ => b[at] = (x >> 20) as u8 & 127,
                }
            }
            let _ = Description::parse(&String::from_utf8_lossy(&b));
        }
    }
}
