//! Everything a peer or a server of a connection sends, damaged.

use std::net::SocketAddr;
use std::time::Instant;

use kodecs_opus::{Application, Decoder, Encoder, Mapping};
use lumen_damage::{Check, Meter, shape};
use vp8_encoder::{EncoderConfig, Picture};

use crate::candidate::{RelayProtocol, Remote};
use crate::cert::{Certificate, DEFAULT_LIFETIME, Fingerprint, PeerKey};
use crate::rtp::{self, ExtensionIds, Rtcp};
use crate::sdp::{self, Description};
use crate::servers::ServerUrl;
use crate::srtp::Srtp;
use crate::stun::{self, Attr, Class, Message};
use crate::turn::{self, Turn};
use crate::{dtls, sctp};

#[global_allocator]
static METER: Meter = Meter;

const OFFER: &str = include_str!("../tests/chrome_offer.sdp");
const TX: stun::TxId = [7; 12];

fn at(port: u16) -> SocketAddr {
    SocketAddr::from(([192, 0, 2, 1], port))
}

fn stun_message(class: Class, method: u16, fingerprint: bool) -> Vec<u8> {
    let attrs = [
        Attr::Username(b"abcd:efgh"),
        Attr::Error(401, b"Unauthorized"),
        Attr::Realm(b"a.example"),
        Attr::Nonce(b"0123456789"),
        Attr::XorMapped(at(4000)),
        Attr::XorPeer("[2001:db8::1]:9".parse().expect("an address")),
        Attr::XorRelayed(at(5000)),
        Attr::Lifetime(600),
        Attr::Channel(0x4001),
        Attr::Priority(9),
        Attr::UseCandidate,
        Attr::Controlling(8),
        Attr::Data(b"data"),
    ];
    let key = fingerprint.then_some(&b"key"[..]);
    stun::encode(class, method, &TX, &attrs, key, fingerprint)
}

/// Makes the length and the fingerprint of a message right again.
fn repair_stun(data: &mut Vec<u8>) {
    if data.len() < 20 {
        return;
    }
    data.truncate(data.len() & !3);
    let len = (data.len() - 20) as u16;
    data[2..4].copy_from_slice(&len.to_be_bytes());
    let sum = data.len() - 4;
    if data.len() >= 28 && data[sum - 4..sum] == [0x80, 0x28, 0, 4] {
        let value = shape::crc32(&data[..sum - 4]) ^ 0x5354_554e;
        data[sum..].copy_from_slice(&value.to_be_bytes());
    }
}

const STUN: shape::Shape = shape::Shape {
    fields: |data| {
        let mut out = std::iter::once(2..4).collect::<Vec<_>>();
        let mut at = 20;
        while let Some(&[a, b]) = data.get(at + 2..at + 4) {
            out.push(at + 2..at + 4);
            at += 4 + usize::from(u16::from_be_bytes([a, b])).next_multiple_of(4);
        }
        out
    },
    repair: repair_stun,
    ..shape::BYTES
};

fn read_turn(data: &[u8]) {
    let now = Instant::now();
    let config = |protocol| turn::Config {
        server: at(3478),
        protocol,
        username: "user".to_owned(),
        password: "password".to_owned(),
        url: "turn:a.example".to_owned(),
    };
    let mut relay = Turn::new(config(RelayProtocol::Udp), now);
    // An answer has to name the question.
    let tx = relay.poll_out().map(|asked| asked[8..20].to_vec());
    let mut data = data.to_vec();
    if let (Some(to), Some(tx)) = (data.get_mut(8..20), tx) {
        to.copy_from_slice(&tx);
    }
    repair_stun(&mut data);
    relay.handle(&data, now);
    relay.handle(&data, now);
    relay.send(at(9), b"x");
    let mut stream = Turn::new(config(RelayProtocol::Tcp), now);
    for piece in data.chunks(9) {
        stream.handle_stream(piece, now);
    }
    for relay in [&mut relay, &mut stream] {
        while relay.poll_out().is_some() || relay.poll_event().is_some() {}
        if let Some(at) = relay.timeout() {
            relay.on_timeout(at);
        }
    }
}

fn extensions() -> ExtensionIds {
    let description = Description::parse(OFFER).expect("the sample is good");
    ExtensionIds::new(&description.media[0].extensions)
}

fn rtp_packets() -> Vec<Vec<u8>> {
    let header = rtp::Header {
        payload_type: 96,
        marker: true,
        seq: 7,
        timestamp: 90_000,
        ssrc: 5,
        mid: "0",
        rid: None,
        audio_level: Some((true, 9)),
    };
    let mut out = vec![header.packet(&extensions(), &[&[0x90, 0x80, 0x81, 2, 1, 2, 3]])];
    // Reports, missing packets, a key frame request, an estimate, arrivals.
    let compound = [
        &[0x81, 200, 0, 12, 0, 0, 0, 1][..],
        &[9; 44],
        &[0x81, 202, 0, 2, 0, 0, 0, 1, 1, 2, b'a', b'b'],
        &[0x81, 205, 0, 3, 0, 0, 0, 1, 0, 0, 0, 2, 0, 9, 0x80, 1],
        &[0x81, 206, 0, 2, 0, 0, 0, 1, 0, 0, 0, 2],
        b"\x8F\xCE\0\x05\0\0\0\x01\0\0\0\0REMB\x01\x0A\0\0\0\0\0\x02",
        &[
            0x8F, 205, 0, 6, 0, 0, 0, 1, 0, 0, 0, 2, 0, 1, 0, 5, 0, 0, 9, 1, 0x20, 5, 1, 2, 3, 4,
            5, 0,
        ],
    ];
    out.push(compound.concat());
    // Each says in 40 bytes that 65,535 packets did not arrive.
    let mut missing = vec![0x8F, 205, 0, 9, 0, 0, 0, 1, 0, 0, 0, 2];
    missing.extend([0, 1, 0xFF, 0xFF, 0, 0, 9, 1]);
    missing.extend([0x1F, 0xFF].repeat(8));
    missing.extend([0, 7, 0, 0]);
    out.push(missing.repeat(30));
    out
}

fn read_rtp(data: &[u8]) {
    let ids = extensions();
    if let Some(packet) = rtp::Packet::parse(data, &ids) {
        rtp::parse_vp8(&packet.payload);
    }
    // As the payloads of one picture.
    let payloads: Vec<Vec<u8>> = data.chunks(40).map(<[u8]>::to_vec).collect();
    for join in [rtp::join_h264, rtp::join_vp9] {
        assert!(join(&payloads).0.len() <= 4 * data.len() + 40);
    }
    for payload in &payloads {
        let _ = (rtp::parse_vp9(payload), rtp::starts_h264(payload));
    }
    let mut again = Vec::new();
    for packet in Rtcp::parse(data) {
        packet.encode(&mut again, 1);
    }
    let mut stamped = data.to_vec();
    rtp::stamp(&mut stamped, &ids, 5, || 6);
    for profile in [1, 7] {
        let size = if profile == 7 { 28 } else { 30 };
        let keys = dtls::SrtpKeys {
            profile,
            local: vec![1; size],
            remote: vec![1; size],
        };
        if let Some(mut srtp) = Srtp::new(&keys) {
            srtp.unprotect(data);
            srtp.unprotect_rtcp(data);
        }
    }
}

/// A key frame and what follows, 48x32.
fn vp8_frames() -> Vec<Vec<u8>> {
    let mut encoder =
        vp8_encoder::Encoder::new(EncoderConfig::new(48, 32, 30, 200_000)).expect("an encoder");
    (0..4)
        .filter_map(|step| {
            let picture: Vec<u8> = (0..48 * 32 * 3 / 2)
                .map(|i| (i * (step + 3) / 5) as u8)
                .collect();
            let picture = Picture::from_i420(&picture, 48, 32).expect("a picture");
            encoder.encode(&picture, step == 0).expect("encoded")
        })
        .map(|frame| frame.data)
        .collect()
}

fn read_vp8(first: &[u8], data: &[u8]) {
    let mut decoder = vp8_decoder::Decoder::new();
    for frame in [data, first, data, data] {
        if let Ok(Some(picture)) = decoder.decode(frame) {
            let mut out = Vec::new();
            picture.write_i420(&mut out);
        }
    }
}

fn opus_packets() -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    for (application, size, bitrate) in [
        (Application::Voip, 960, 12_000),
        (Application::Audio, 960, 64_000),
        (Application::Audio, 480, 128_000),
    ] {
        let mut encoder = Encoder::new(48_000, 2, application).expect("an encoder");
        let _ = encoder.set_bitrate(bitrate);
        let pcm: Vec<f32> = (0..size * 2)
            .map(|i| (i as f32 * 0.05).sin() * 0.4)
            .collect();
        for _ in 0..2 {
            let mut packet = vec![0; 1500];
            let len = encoder.encode_float(&pcm, &mut packet).expect("encoded");
            packet.truncate(len);
            out.push(packet);
        }
    }
    out
}

fn read_opus(data: &[u8]) {
    let mapping = Mapping::family0(2).expect("stereo");
    let mut decoder = Decoder::new(48_000, &mapping).expect("a decoder");
    let mut pcm = vec![0.0f32; 5760 * 2];
    for packet in [data, &[], data] {
        if let Ok(frames) = decoder.decode_float(packet, &mut pcm) {
            assert!(frames <= 5760);
        }
    }
}

#[test]
fn the_samples_are_read() {
    let message = stun_message(Class::Success, stun::ALLOCATE, true);
    let message = Message::parse(&message).expect("a message");
    assert!(message.verify(b"key") && message.mapped().is_some());
    assert!(!sctp::sample_chunks().is_empty() && dtls::tests::datagrams().len() > 3);
    let packets = rtp_packets();
    let packet = rtp::Packet::parse(&packets[0], &extensions()).expect("a packet");
    assert!(rtp::parse_vp8(&packet.payload).is_some());
    assert_eq!(Rtcp::parse(&packets[1]).len(), 6);
    let mut decoder = vp8_decoder::Decoder::new();
    for frame in vp8_frames() {
        assert!(matches!(decoder.decode(&frame), Ok(Some(_))));
    }
    assert_eq!(opus_packets().len(), 6);
}

lumen_damage::checks! {
    sdp => Check::texts(&[OFFER])
        .words(&["a=", "m=audio 9 ", "a=rtpmap:", "a=fmtp:", "a=ssrc:", "a=group:BUNDLE", "\r\n", " ", ":", "a=mid:", "a=candidate:", "a=fingerprint:"])
        .longest(100_000)
        .memory(16)
        .quick(400)
        .run_text(|text| {
            if let Ok(description) = Description::parse(text) {
                for media in &description.media {
                    description.bundled(media);
                    ExtensionIds::new(&media.extensions);
                    for line in &media.candidates {
                        Remote::parse(line);
                    }
                }
                sdp::with_candidates(text, "0", &["candidate:1".to_owned()], true);
            }
        });
    candidates => Check::texts(&[
            "candidate:1 1 udp 2113937151 192.0.2.1 54400 typ srflx raddr 10.0.0.1 rport 9 generation 0 ufrag ab",
            "a=candidate:2 1 tcp 1518280447 a.local 9 typ host tcptype active",
            "sha-256 0A:1B:2C",
            "turns:[::1]:5349?transport=tcp",
            "stun:a.example",
        ])
        .words(&["candidate:", "typ", "udp", ":", "[", "]", "?transport=", "sha-1 ", "turn:"])
        .memory(4)
        .quick(5000)
        .run_text(|text| {
            if let Some(remote) = Remote::parse(text) {
                remote.socket_address();
            }
            Fingerprint::parse(text);
            ServerUrl::parse(text);
        });
    stun => Check::new([
            stun_message(Class::Success, stun::ALLOCATE, true),
            stun_message(Class::Request, stun::BINDING, false),
        ])
        .shape(STUN)
        .memory(4)
        .quick(5000)
        .run(|data| {
            if let Some(message) = Message::parse(data) {
                message.verify(b"key");
                let _ = (message.mapped(), message.error());
            }
        });
    turn => Check::new([
            stun_message(Class::Success, stun::ALLOCATE, false),
            stun_message(Class::Error, stun::ALLOCATE, false),
            stun_message(Class::Indication, stun::DATA, false),
            [&[0x40, 1, 0, 5][..], b"hello\0\0\0"].concat(),
        ])
        .shape(STUN)
        .memory(4)
        .quick(3000)
        .run(read_turn);
    dtls => Check::new(dtls::tests::datagrams()).memory(16).quick(200).run(dtls::tests::read);
    certificates => Check::new([Certificate::generate(DEFAULT_LIFETIME).der().to_vec()])
        .memory(4)
        .quick(5000)
        .run(|der| {
            if let Some(key) = PeerKey::from_certificate(der) {
                key.verify(0x0403, b"message", &der[..der.len().min(70)]);
            }
        });
    sctp => Check::new(sctp::sample_chunks()).memory(16).quick(1500).run(sctp::read_chunks);
    rtp => Check::new(rtp_packets()).memory(4).quick(2000).run(read_rtp);
    vp8 => Check::new(vp8_frames()).time(8000).memory(160).stack(1024).quick(1000).run({
        let first = vp8_frames().remove(0);
        move |data| read_vp8(&first, data)
    });
    opus => Check::new(opus_packets()).time(3000).memory(8).stack(1024).quick(500).run(read_opus);
}
