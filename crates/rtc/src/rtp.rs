//! RTP and RTCP packets (RFC 3550, RFC 4585, RFC 5104, REMB) and the VP8
//! payload format (RFC 7741).

use crate::media::feedback::Feedback;
use crate::wire::{Reader, put16, put24, put32};

/// Media bytes per packet, so that a datagram stays within 1200 bytes.
pub(crate) const PAYLOAD: usize = 1100;

/// Header extensions negotiated by number.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ExtensionIds {
    pub mid: u8,
    pub abs_send_time: u8,
    pub audio_level: u8,
    pub transport_seq: u8,
    pub rid: u8,
    pub repaired_rid: u8,
    pub color_space: u8,
}

pub(crate) const MID: &str = "urn:ietf:params:rtp-hdrext:sdes:mid";
pub(crate) const ABS_SEND_TIME: &str = "http://www.webrtc.org/experiments/rtp-hdrext/abs-send-time";
pub(crate) const AUDIO_LEVEL: &str = "urn:ietf:params:rtp-hdrext:ssrc-audio-level";
pub(crate) const TRANSPORT_SEQ: &str =
    "http://www.ietf.org/id/draft-holmer-rmcat-transport-wide-cc-extensions-01";
pub(crate) const COLOR_SPACE: &str = "http://www.webrtc.org/experiments/rtp-hdrext/color-space";
pub(crate) const RID: &str = "urn:ietf:params:rtp-hdrext:sdes:rtp-stream-id";
pub(crate) const REPAIRED_RID: &str = "urn:ietf:params:rtp-hdrext:sdes:repaired-rtp-stream-id";

impl ExtensionIds {
    pub fn new(list: &[(u8, String)]) -> ExtensionIds {
        let id = |uri| list.iter().find(|e| e.1 == uri).map_or(0, |e| e.0);
        ExtensionIds {
            mid: id(MID),
            abs_send_time: id(ABS_SEND_TIME),
            audio_level: id(AUDIO_LEVEL),
            transport_seq: id(TRANSPORT_SEQ),
            rid: id(RID),
            repaired_rid: id(REPAIRED_RID),
            color_space: id(COLOR_SPACE),
        }
    }
}

/// A received RTP packet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Packet {
    pub payload_type: u8,
    pub marker: bool,
    pub seq: u16,
    pub timestamp: u32,
    pub ssrc: u32,
    pub mid: Option<String>,
    /// Send time in 1/2^18 s, modulo 64 s.
    pub send_time: Option<u32>,
    /// Voice activity and level (0 loudest … 127 silent).
    pub audio_level: Option<(bool, u8)>,
    /// Number among all packets of the connection.
    pub transport_seq: Option<u16>,
    /// The matrix of the picture this ends: BT.709 or BT.601.
    pub bt709: Option<bool>,
    pub payload: Vec<u8>,
}

impl Packet {
    pub fn parse(data: &[u8], ids: &ExtensionIds) -> Option<Packet> {
        let mut r = Reader::new(data);
        let first = r.u8()?;
        let second = r.u8()?;
        if first >> 6 != 2 {
            return None;
        }
        let (seq, timestamp, ssrc) = (r.u16()?, r.u32()?, r.u32()?);
        r.take(4 * usize::from(first & 15))?;
        let mut out = Packet {
            payload_type: second & 127,
            marker: second & 128 != 0,
            seq,
            timestamp,
            ssrc,
            mid: None,
            send_time: None,
            audio_level: None,
            transport_seq: None,
            bt709: None,
            payload: Vec::new(),
        };
        if first & 0x10 != 0 {
            let profile = r.u16()?;
            let words = r.u16()?;
            let mut list = Reader::new(r.take(4 * usize::from(words))?);
            while let Some(b) = list.u8() {
                if b == 0 {
                    continue; // padding
                }
                let (id, len) = match profile {
                    0xbede => {
                        if b >> 4 == 15 {
                            break;
                        }
                        (b >> 4, usize::from(b & 15) + 1)
                    }
                    0x1000..=0x100f => (b, list.u8()?.into()),
                    _ => break,
                };
                let value = list.take(len)?;
                if id == ids.mid {
                    out.mid = std::str::from_utf8(value).ok().map(str::to_owned);
                } else if id == ids.abs_send_time && len == 3 {
                    out.send_time = Reader::new(value).u24();
                } else if id == ids.transport_seq {
                    out.transport_seq = Reader::new(value).u16();
                } else if id == ids.audio_level {
                    out.audio_level = value.first().map(|v| (v & 128 != 0, v & 127));
                } else if id == ids.color_space {
                    // Primaries, transfer, matrix (ITU-T H.273), range.
                    out.bt709 = match value.get(2) {
                        Some(1) => Some(true),
                        Some(5 | 6) => Some(false),
                        _ => None,
                    };
                }
            }
        }
        let mut payload = r.rest();
        if first & 0x20 != 0 {
            let padding = usize::from(*payload.last()?);
            payload = payload.get(..payload.len().checked_sub(padding)?)?;
        }
        out.payload = payload.to_vec();
        Some(out)
    }
}

/// What an outgoing packet says before its payload.
pub(crate) struct Header<'a> {
    pub payload_type: u8,
    pub marker: bool,
    pub seq: u16,
    pub timestamp: u32,
    pub ssrc: u32,
    pub mid: &'a str,
    /// The layer, and whether this is a repair of it.
    pub rid: Option<(&'a str, bool)>,
    pub audio_level: Option<(bool, u8)>,
}

impl Header<'_> {
    pub fn packet(&self, ids: &ExtensionIds, parts: &[&[u8]]) -> Vec<u8> {
        let size: usize = parts.iter().map(|p| p.len()).sum();
        let mut out = Vec::with_capacity(size + 60);
        out.push(0x80);
        out.push(self.payload_type | u8::from(self.marker) << 7);
        put16(&mut out, self.seq);
        put32(&mut out, self.timestamp);
        put32(&mut out, self.ssrc);
        let mut ext = Vec::with_capacity(48);
        let mut push = |id: u8, value: &[u8]| {
            if (1..15).contains(&id) && (1..=16).contains(&value.len()) {
                ext.push(id << 4 | (value.len() - 1) as u8);
                ext.extend_from_slice(value);
            }
        };
        // First, where `stamp` finds them.
        push(ids.abs_send_time, &[0; 3]);
        push(ids.transport_seq, &[0; 2]);
        push(ids.mid, self.mid.as_bytes());
        match self.rid {
            Some((rid, false)) => push(ids.rid, rid.as_bytes()),
            Some((rid, true)) => push(ids.repaired_rid, rid.as_bytes()),
            None => {}
        }
        if let Some((voice, level)) = self.audio_level {
            push(ids.audio_level, &[u8::from(voice) << 7 | level]);
        }
        if !ext.is_empty() {
            ext.resize(ext.len().next_multiple_of(4), 0);
            out[0] |= 0x10;
            put16(&mut out, 0xbede);
            put16(&mut out, (ext.len() / 4) as u16);
            out.append(&mut ext);
        }
        for p in parts {
            out.extend_from_slice(p);
        }
        out
    }
}

/// Give a packet that [`Header::packet`] made with these `ids` the time it
/// leaves and, if packets are numbered, its number.
pub(crate) fn stamp(
    packet: &mut [u8],
    ids: &ExtensionIds,
    send_time: u32,
    number: impl FnOnce() -> u16,
) {
    let mut at = 16;
    if (1..15).contains(&ids.abs_send_time) {
        if let Some(to) = packet.get_mut(at + 1..at + 4) {
            to.copy_from_slice(&send_time.to_be_bytes()[1..]);
        }
        at += 4;
    }
    if (1..15).contains(&ids.transport_seq)
        && let Some(to) = packet.get_mut(at + 1..at + 3)
    {
        to.copy_from_slice(&number().to_be_bytes());
    }
}

// -------------------------------------------------------------------- RTCP

/// RTCP packets have these types where RTP has its payload type (RFC 5761).
pub(crate) fn is_rtcp(data: &[u8]) -> bool {
    data.len() >= 8 && (192..=223).contains(&data[1])
}

/// One report of a receiver about a stream.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Report {
    pub ssrc: u32,
    /// Of 256 packets.
    pub lost_share: u8,
    pub lost: u32,
    pub highest: u32,
    pub jitter: u32,
    /// Middle bits of the last sender report's time, and the delay since, in
    /// 1/65536 s.
    pub last_report: u32,
    pub delay: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Rtcp {
    Sender {
        ssrc: u32,
        ntp: u64,
        timestamp: u32,
        packets: u32,
        bytes: u32,
        reports: Vec<Report>,
    },
    Receiver {
        ssrc: u32,
        reports: Vec<Report>,
    },
    Description {
        ssrc: u32,
        cname: String,
    },
    Bye(Vec<u32>),
    /// Missing packets of a stream.
    Nack {
        media: u32,
        seqs: Vec<u16>,
    },
    /// The picture is lost: send a key frame.
    PictureLoss(u32),
    FullIntra {
        media: u32,
        number: u8,
    },
    /// Receiver estimated maximum bitrate.
    Remb {
        bitrate: u64,
        media: Vec<u32>,
    },
    /// When packets arrived (made by [`Arrivals`](crate::media::feedback)).
    Arrivals(Feedback),
}

impl Rtcp {
    /// All packets of a compound that are understood.
    pub fn parse(data: &[u8]) -> Vec<Rtcp> {
        let mut out = Vec::new();
        let mut r = Reader::new(data);
        while let Some((first, kind, words)) = (|| Some((r.u8()?, r.u8()?, r.u16()?)))() {
            let Some(mut body) = r.take(4 * usize::from(words)) else {
                break;
            };
            if first >> 6 != 2 {
                break;
            }
            if first & 0x20 != 0 {
                let padding = usize::from(body.last().copied().unwrap_or(0));
                body = &body[..body.len().saturating_sub(padding)];
            }
            out.extend(Self::parse_one(first & 31, kind, Reader::new(body)));
        }
        out
    }

    fn parse_one(count: u8, kind: u8, mut r: Reader<'_>) -> Option<Rtcp> {
        let reports = |r: &mut Reader<'_>| {
            let mut out = Vec::new();
            for _ in 0..count {
                let one = (|| {
                    Some(Report {
                        ssrc: r.u32()?,
                        lost_share: r.u8()?,
                        lost: r.u24()?,
                        highest: r.u32()?,
                        jitter: r.u32()?,
                        last_report: r.u32()?,
                        delay: r.u32()?,
                    })
                })();
                out.extend(one);
            }
            out
        };
        match (kind, count) {
            (200, _) => Some(Rtcp::Sender {
                ssrc: r.u32()?,
                ntp: r.u64()?,
                timestamp: r.u32()?,
                packets: r.u32()?,
                bytes: r.u32()?,
                reports: reports(&mut r),
            }),
            (201, _) => Some(Rtcp::Receiver {
                ssrc: r.u32()?,
                reports: reports(&mut r),
            }),
            (202, 1..) => {
                let ssrc = r.u32()?;
                while let Some(item) = r.u8().filter(|i| *i != 0) {
                    let text = r.vec8()?;
                    if item == 1 {
                        return Some(Rtcp::Description {
                            ssrc,
                            cname: String::from_utf8_lossy(text).into_owned(),
                        });
                    }
                }
                None
            }
            (203, _) => {
                let mut list = Vec::new();
                for _ in 0..count {
                    list.push(r.u32()?);
                }
                Some(Rtcp::Bye(list))
            }
            (205, 1) => {
                r.u32()?;
                let media = r.u32()?;
                let mut seqs = Vec::new();
                while let Some((first, more)) = r.u16().zip(r.u16()) {
                    if seqs.len() > 1000 {
                        break;
                    }
                    seqs.push(first);
                    seqs.extend(
                        (0..16)
                            .filter(|i| more >> i & 1 == 1)
                            .map(|i| first.wrapping_add(i + 1)),
                    );
                }
                Some(Rtcp::Nack { media, seqs })
            }
            (205, 15) => {
                r.u64()?;
                Feedback::parse(&mut r).map(Rtcp::Arrivals)
            }
            (206, 1) => {
                r.u32()?;
                Some(Rtcp::PictureLoss(r.u32()?))
            }
            (206, 4) => {
                r.u64()?;
                Some(Rtcp::FullIntra {
                    media: r.u32()?,
                    number: r.u8()?,
                })
            }
            (206, 15) => {
                r.u64()?;
                if r.array()? != *b"REMB" {
                    return None;
                }
                let n = r.u8()?;
                let value = r.u24()?;
                let bitrate = u64::from(value & 0x3ffff)
                    .checked_shl(value >> 18)
                    .unwrap_or(u64::MAX);
                let mut media = Vec::new();
                for _ in 0..n {
                    media.push(r.u32()?);
                }
                Some(Rtcp::Remb { bitrate, media })
            }
            _ => None,
        }
    }

    pub fn encode(&self, out: &mut Vec<u8>, from: u32) {
        if let Rtcp::Arrivals(_) = self {
            return;
        }
        let at = out.len();
        let mut start = |count: usize, kind: u8| {
            out.extend([0x80 | count as u8, kind, 0, 0]);
        };
        let put_reports = |out: &mut Vec<u8>, reports: &[Report]| {
            for r in reports {
                put32(out, r.ssrc);
                out.push(r.lost_share);
                put24(out, r.lost as usize & 0xff_ffff);
                for v in [r.highest, r.jitter, r.last_report, r.delay] {
                    put32(out, v);
                }
            }
        };
        match self {
            Rtcp::Sender {
                ssrc,
                ntp,
                timestamp,
                packets,
                bytes,
                reports,
            } => {
                start(reports.len(), 200);
                put32(out, *ssrc);
                out.extend(ntp.to_be_bytes());
                put32(out, *timestamp);
                put32(out, *packets);
                put32(out, *bytes);
                put_reports(out, reports);
            }
            Rtcp::Receiver { ssrc, reports } => {
                start(reports.len(), 201);
                put32(out, *ssrc);
                put_reports(out, reports);
            }
            Rtcp::Description { ssrc, cname } => {
                start(1, 202);
                put32(out, *ssrc);
                out.extend([1, cname.len() as u8]);
                out.extend_from_slice(cname.as_bytes());
                out.push(0);
                while !(out.len() - at).is_multiple_of(4) {
                    out.push(0);
                }
            }
            Rtcp::Bye(list) => {
                start(list.len(), 203);
                list.iter().for_each(|s| put32(out, *s));
            }
            Rtcp::Nack { media, seqs } => {
                start(1, 205);
                put32(out, from);
                put32(out, *media);
                let mut i = 0;
                while let Some(first) = seqs.get(i) {
                    let mut more = 0u16;
                    i += 1;
                    while let Some(d) = seqs.get(i).map(|s| s.wrapping_sub(*first))
                        && (1..=16).contains(&d)
                    {
                        more |= 1 << (d - 1);
                        i += 1;
                    }
                    put16(out, *first);
                    put16(out, more);
                }
            }
            Rtcp::PictureLoss(media) => {
                start(1, 206);
                put32(out, from);
                put32(out, *media);
            }
            Rtcp::FullIntra { media, number } => {
                start(4, 206);
                put32(out, from);
                put32(out, 0);
                put32(out, *media);
                out.extend([*number, 0, 0, 0]);
            }
            Rtcp::Remb { bitrate, media } => {
                start(15, 206);
                put32(out, from);
                put32(out, 0);
                out.extend_from_slice(b"REMB");
                out.push(media.len() as u8);
                let exp = (64 - bitrate.leading_zeros()).saturating_sub(18);
                put24(out, (exp << 18) as usize | (bitrate >> exp) as usize);
                media.iter().for_each(|s| put32(out, *s));
            }
            Rtcp::Arrivals(_) => {}
        }
        let words = ((out.len() - at) / 4 - 1) as u16;
        out[at + 2..at + 4].copy_from_slice(&words.to_be_bytes());
    }
}

// --------------------------------------------------------------------- VP8

/// The descriptor in front of a VP8 payload.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Vp8Descriptor {
    /// First packet of a frame.
    pub start: bool,
    pub picture: Option<u16>,
    /// Temporal layer and whether it only needs the base layer.
    pub layer: Option<(u8, bool)>,
}

/// Split the payload into descriptor and frame data.
pub(crate) fn parse_vp8(payload: &[u8]) -> Option<(Vp8Descriptor, &[u8])> {
    let mut r = Reader::new(payload);
    let first = r.u8()?;
    let mut out = Vp8Descriptor {
        start: first & 0x10 != 0 && first & 7 == 0,
        ..Vp8Descriptor::default()
    };
    if first & 0x80 != 0 {
        let has = r.u8()?;
        if has & 0x80 != 0 {
            let b = r.u8()?;
            out.picture = Some(if b & 0x80 != 0 {
                u16::from(b & 0x7f) << 8 | u16::from(r.u8()?)
            } else {
                b.into()
            });
        }
        if has & 0x40 != 0 {
            r.u8()?;
        }
        if has & 0x30 != 0 {
            let b = r.u8()?;
            if has & 0x20 != 0 {
                out.layer = Some((b >> 6, b & 0x20 != 0));
            }
        }
    }
    let data = r.rest();
    (!data.is_empty()).then_some((out, data))
}

/// The payloads of one encoded frame.
pub(crate) fn packetize_vp8(frame: &[u8], picture: u16) -> Vec<Vec<u8>> {
    // Pieces of about the same size, not full ones and a tiny rest.
    let count = frame.len().div_ceil(PAYLOAD).max(1);
    let size = frame.len().div_ceil(count).max(1);
    frame
        .chunks(size)
        .enumerate()
        .map(|(i, part)| {
            let mut p = Vec::with_capacity(part.len() + 4);
            p.push(0x80 | if i == 0 { 0x10 } else { 0 });
            p.push(0x80);
            put16(&mut p, picture | 0x8000);
            p.extend_from_slice(part);
            p
        })
        .collect()
}

// ------------------------------------------------------------------- H.264

/// Whether an H.264 payload can be the first of a frame: anything but the
/// rest of a split unit (RFC 6184 §5.8).
pub(crate) fn starts_h264(payload: &[u8]) -> bool {
    match payload {
        [a, b, ..] if a & 31 == 28 => b & 0x80 != 0,
        _ => !payload.is_empty(),
    }
}

/// The payloads of one encoded frame (Annex B), in packetization mode 1.
pub(crate) fn packetize_h264(frame: &[u8]) -> Vec<Vec<u8>> {
    let mut out: Vec<Vec<u8>> = Vec::new();
    // Small units that may share a packet.
    let mut few: Vec<&[u8]> = Vec::new();
    let mut size = 1;
    let flush = |few: &mut Vec<&[u8]>, out: &mut Vec<Vec<u8>>| {
        match &few[..] {
            [] => {}
            [one] => out.push(one.to_vec()),
            all => {
                let importance = all.iter().map(|n| n[0] & 0x60).max().unwrap_or(0);
                let mut p = vec![importance | 24];
                for nal in all {
                    put16(&mut p, nal.len() as u16);
                    p.extend_from_slice(nal);
                }
                out.push(p);
            }
        }
        few.clear();
    };
    for nal in lumen_media::call::nals(frame) {
        // (Delimiters say nothing here.)
        if nal[0] & 31 == 9 {
            continue;
        }
        if !few.is_empty() && size + 2 + nal.len() > PAYLOAD {
            flush(&mut few, &mut out);
            size = 1;
        }
        if nal.len() <= PAYLOAD {
            few.push(nal);
            size += 2 + nal.len();
            continue;
        }
        let (head, rest) = (nal[0], &nal[1..]);
        let part = rest.len().div_ceil(rest.len().div_ceil(PAYLOAD));
        let count = rest.len().div_ceil(part);
        for (i, piece) in rest.chunks(part).enumerate() {
            let mut p = Vec::with_capacity(piece.len() + 2);
            p.push(head & 0xe0 | 28);
            let (start, end) = (i == 0, i + 1 == count);
            p.push(head & 31 | u8::from(start) << 7 | u8::from(end) << 6);
            p.extend_from_slice(piece);
            out.push(p);
        }
    }
    flush(&mut few, &mut out);
    out
}

/// The frame in `payloads`: units behind their lengths, and whether a decoder
/// can start with it.
pub(crate) fn join_h264(payloads: &[Vec<u8>]) -> (Vec<u8>, bool) {
    let mut out = Vec::with_capacity(payloads.iter().map(|p| p.len() + 4).sum());
    let mut key = false;
    let mut unit = |out: &mut Vec<u8>, nal: &[u8]| {
        if let Some(b) = nal.first() {
            key |= matches!(b & 31, 5 | 7);
            out.extend_from_slice(&(nal.len() as u32).to_be_bytes());
            out.extend_from_slice(nal);
        }
    };
    // Where the split unit began.
    let mut open: Option<Vec<u8>> = None;
    for p in payloads {
        match p.first().map(|b| b & 31) {
            Some(1..=23) => unit(&mut out, p),
            Some(24) => {
                let mut rest = &p[1..];
                while let Some((len, more)) = rest.split_first_chunk::<2>() {
                    let len = usize::from(u16::from_be_bytes(*len));
                    let Some(nal) = more.get(..len) else { break };
                    unit(&mut out, nal);
                    rest = &more[len..];
                }
            }
            Some(28) if p.len() > 2 => {
                if p[1] & 0x80 != 0 {
                    open = Some(vec![p[0] & 0xe0 | p[1] & 31]);
                }
                if let Some(nal) = &mut open {
                    nal.extend_from_slice(&p[2..]);
                }
                if p[1] & 0x40 != 0
                    && let Some(nal) = open.take()
                {
                    unit(&mut out, &nal);
                }
            }
            _ => {}
        }
    }
    (out, key)
}

// --------------------------------------------------------------------- VP9

/// The descriptor in front of a VP9 payload (RFC 9628 §4.2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Vp9Descriptor {
    /// It begins and ends a frame of its spatial layer.
    pub begins: bool,
    pub ends: bool,
    /// Its frame refers to earlier pictures.
    pub delta: bool,
    pub spatial: u8,
}

impl Vp9Descriptor {
    /// The first packet of a picture.
    pub fn start(&self) -> bool {
        self.begins && self.spatial == 0
    }
}

pub(crate) fn parse_vp9(payload: &[u8]) -> Option<(Vp9Descriptor, &[u8])> {
    let mut r = Reader::new(payload);
    let first = r.u8()?;
    let has = |bit: u8| first & bit != 0;
    let mut out = Vp9Descriptor {
        begins: has(0x08),
        ends: has(0x04),
        delta: has(0x40),
        spatial: 0,
    };
    let flexible = has(0x10);
    if has(0x80) && r.u8()? & 0x80 != 0 {
        r.u8()?;
    }
    if has(0x20) {
        out.spatial = r.u8()? >> 1 & 7;
        if !flexible {
            r.u8()?;
        }
    }
    if flexible && has(0x40) {
        for _ in 0..3 {
            if r.u8()? & 1 == 0 {
                break;
            }
        }
    }
    if has(0x02) {
        let shape = r.u8()?;
        if shape & 0x10 != 0 {
            for _ in 0..4 * (usize::from(shape >> 5) + 1) {
                r.u8()?;
            }
        }
        if shape & 0x08 != 0 {
            for _ in 0..r.u8()? {
                for _ in 0..r.u8()? >> 2 & 3 {
                    r.u8()?;
                }
            }
        }
    }
    let data = r.rest();
    (!data.is_empty()).then_some((out, data))
}

/// The picture in `payloads`: the frames of its spatial layers as one
/// superframe (VP9 bitstream, annex B), and whether it is a key frame.
pub(crate) fn join_vp9(payloads: &[Vec<u8>]) -> (Vec<u8>, bool) {
    let mut out = Vec::with_capacity(payloads.iter().map(Vec::len).sum::<usize>() + 36);
    let mut sizes: Vec<u32> = Vec::new();
    let (mut key, mut from) = (false, 0);
    for (i, p) in payloads.iter().enumerate() {
        let Some((d, data)) = parse_vp9(p) else {
            continue;
        };
        if i == 0 {
            key = !d.delta;
        }
        out.extend_from_slice(data);
        if d.ends {
            sizes.push((out.len() - from) as u32);
            from = out.len();
        }
    }
    if (2..=8).contains(&sizes.len()) && from == out.len() {
        let marker = 0b1101_1000 | (sizes.len() - 1) as u8;
        out.push(marker);
        for size in sizes {
            out.extend_from_slice(&size.to_le_bytes());
        }
        out.push(marker);
    }
    (out, key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn h264_frames_split_and_join() {
        let unit = |kind: u8, len: usize| {
            let mut nal = vec![kind];
            nal.extend((1..len).map(|i| (i % 255) as u8 + 1));
            nal
        };
        let units = [
            unit(0x67, 20),
            unit(0x68, 5),
            unit(0x65, 5000),
            unit(0x41, 900),
        ];
        let mut frame = Vec::new();
        for (i, nal) in units.iter().enumerate() {
            frame.extend_from_slice(if i == 0 { &[0, 0, 0, 1] } else { &[0, 0, 1] });
            frame.extend_from_slice(nal);
        }
        let packets = packetize_h264(&frame);
        assert!(packets.iter().all(|p| p.len() <= PAYLOAD + 2));
        assert_eq!(packets[0][0], 0x60 | 24, "the parameter sets share one");
        assert_eq!(packets.len(), 1 + 5 + 1);
        let starts: Vec<bool> = packets.iter().map(|p| starts_h264(p)).collect();
        assert_eq!(starts, [true, true, false, false, false, false, true]);
        let (joined, key) = join_h264(&packets);
        let mut wanted = Vec::new();
        for nal in &units {
            wanted.extend_from_slice(&(nal.len() as u32).to_be_bytes());
            wanted.extend_from_slice(nal);
        }
        assert!(key && joined == wanted);
        assert!(!join_h264(&packets[6..]).1);
        assert!(join_h264(&packets[2..5]).0.is_empty(), "no start, no unit");
    }

    #[test]
    fn vp9_descriptors_and_layers() {
        // Picture id, layers (spatial 1), flexible with two references.
        let p = [0b1111_1000, 0x81, 2, 0b0000_0010, 0b11, 0b10, 7, 8];
        let (d, data) = parse_vp9(&p).unwrap();
        assert_eq!(
            (d.begins, d.ends, d.delta, d.spatial),
            (true, false, true, 1)
        );
        assert_eq!((data, d.start()), (&[7, 8][..], false));
        // Not flexible, with a structure: two sizes, one group entry.
        let mut p = vec![0b0010_1110, 0, 9, 0b0011_1000];
        p.extend([1, 0, 1, 0, 2, 0, 2, 0]);
        p.extend([1, 0b0000_0100, 5, 42]);
        let (d, data) = parse_vp9(&p).unwrap();
        assert_eq!((d.start(), d.ends, data), (true, true, &[42][..]));
        let layer = |spatial: u8, byte| vec![0b0010_1100, spatial << 1, 0, byte, byte];
        let (picture, key) = join_vp9(&[layer(0, 1), layer(1, 2)]);
        let marker = 0b1101_1001;
        assert_eq!(
            picture,
            [1, 1, 2, 2, marker, 2, 0, 0, 0, 2, 0, 0, 0, marker]
        );
        assert!(key);
        assert_eq!(join_vp9(&[layer(0, 1)]).0, [1, 1]);
    }

    fn random(seed: &mut u32) -> u8 {
        *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (*seed >> 24) as u8
    }

    #[test]
    fn packets_round_trip_with_their_extensions() {
        let ids = ExtensionIds {
            mid: 4,
            abs_send_time: 2,
            audio_level: 1,
            transport_seq: 3,
            ..ExtensionIds::default()
        };
        let h = Header {
            payload_type: 111,
            marker: true,
            seq: 65_535,
            timestamp: 7,
            ssrc: 99,
            mid: "video1",
            rid: None,
            audio_level: Some((true, 30)),
        };
        let mut raw = h.packet(&ids, &[b"abc", b"def"]);
        stamp(&mut raw, &ids, 0x01_02_03, || 0x04_05);
        let p = Packet::parse(&raw, &ids).unwrap();
        assert_eq!(
            p,
            Packet {
                payload_type: 111,
                marker: true,
                seq: 65_535,
                timestamp: 7,
                ssrc: 99,
                mid: Some("video1".into()),
                send_time: Some(0x01_02_03),
                audio_level: Some((true, 30)),
                transport_seq: Some(0x04_05),
                bt709: None,
                payload: b"abcdef".to_vec(),
            }
        );
        // Two-byte extensions and padding.
        let raw = [
            &[0xb0, 96, 0, 1, 0, 0, 0, 0, 0, 0, 0, 1][..],
            &[0x10, 0, 0, 2, 4, 1, b'x', 0, 2, 3, 0, 0][..],
            &[1, 7, 8, 9, 0, 0, 0, 4],
        ]
        .concat();
        let p = Packet::parse(&raw, &ids);
        assert_eq!(p, None, "an extension that runs over its block");
        let mut raw = raw;
        raw[21] = 1;
        let p = Packet::parse(&raw, &ids).unwrap();
        assert_eq!(
            (p.mid.as_deref(), &p.payload[..]),
            (Some("x"), &[1, 7, 8, 9][..])
        );
    }

    #[test]
    fn rtcp_round_trips() {
        let report = Report {
            ssrc: 5,
            lost_share: 3,
            lost: 70_000,
            highest: 1 << 20,
            jitter: 9,
            last_report: 10,
            delay: 11,
        };
        let all = [
            Rtcp::Sender {
                ssrc: 1,
                ntp: 1 << 40,
                timestamp: 2,
                packets: 3,
                bytes: 4,
                reports: vec![report],
            },
            Rtcp::Receiver {
                ssrc: 1,
                reports: vec![report, report],
            },
            Rtcp::Description {
                ssrc: 1,
                cname: "abcde".into(),
            },
            Rtcp::Nack {
                media: 6,
                seqs: vec![65_530, 65_535, 3, 40],
            },
            Rtcp::PictureLoss(6),
            Rtcp::FullIntra {
                media: 6,
                number: 2,
            },
            Rtcp::Remb {
                bitrate: 2_500_096,
                media: vec![6, 7],
            },
            Rtcp::Bye(vec![1]),
        ];
        let mut raw = Vec::new();
        for p in &all {
            p.encode(&mut raw, 1);
        }
        assert_eq!(Rtcp::parse(&raw), all);
    }

    #[test]
    fn vp8_frames_split_and_join() {
        let frame: Vec<u8> = (0..5000u32).map(|i| i as u8).collect();
        let packets = packetize_vp8(&frame, 300);
        assert!(packets.len() == 5 && packets.iter().all(|p| p.len() <= PAYLOAD + 4));
        let mut joined = Vec::new();
        for (i, p) in packets.iter().enumerate() {
            let (d, data) = parse_vp8(p).unwrap();
            assert_eq!((d.start, d.picture), (i == 0, Some(300)));
            joined.extend_from_slice(data);
        }
        assert_eq!(joined, frame);
        // Every optional field present.
        let (d, data) = parse_vp8(&[0x90, 0xf0, 0x81, 2, 9, 0x60, 1, 2]).unwrap();
        assert_eq!(
            (d.picture, d.layer, data),
            (Some(258), Some((1, true)), &[1, 2][..])
        );
    }

    #[test]
    fn a_packet_tells_the_matrix_of_its_picture() {
        let ids = ExtensionIds {
            color_space: 8,
            ..ExtensionIds::default()
        };
        for (matrix, bt709) in [(1, Some(true)), (6, Some(false)), (2, None)] {
            let raw = [
                &[0x90, 96, 0, 1, 0, 0, 0, 0, 0, 0, 0, 1, 0xbe, 0xde, 0, 2][..],
                &[0x83, 1, 1, matrix, 0x10, 0, 0, 0, 7],
            ]
            .concat();
            let p = Packet::parse(&raw, &ids).unwrap();
            assert_eq!((p.bt709, &p.payload[..]), (bt709, &[7][..]));
        }
    }

    #[test]
    fn random_bytes_never_panic() {
        let mut seed = 1;
        let ids = ExtensionIds {
            mid: 1,
            abs_send_time: 2,
            audio_level: 3,
            ..ExtensionIds::default()
        };
        for n in 0..30_000usize {
            let mut b: Vec<u8> = (0..n % 90).map(|_| random(&mut seed)).collect();
            let _ = parse_vp8(&b);
            let _ = parse_vp9(&b);
            let _ = (starts_h264(&b), join_h264(&[b.clone(), b.clone()]));
            let _ = join_vp9(&[b.clone(), b.clone()]);
            if let [first, second, high, ..] = &mut b[..] {
                *first = *first & 0x3f | 0x80;
                if n % 2 == 0 {
                    *second = 200 + *second % 8;
                    *high = 0;
                }
            }
            let _ = Packet::parse(&b, &ids);
            for p in Rtcp::parse(&b) {
                p.encode(&mut Vec::new(), 1);
            }
        }
    }
}
