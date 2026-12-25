//! Two connections of this crate talk to each other over real sockets on
//! loopback, driven only through the contract script uses.

use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Once};
use std::time::Duration;

use lumen_common::rtc::{
    ChannelInit, Configuration, Direction, Encoding, Event, MediaKind, Peer, RtcService, SdpKind,
    Shown, StatValue, TransceiverInit, Which,
};
use lumen_common::tracks::{
    AudioBlock, PixelFormat, Sample, Track, TrackKind, TrackReader, TrackSource, VideoFrame, now_us,
};
use lumen_rtc::Rtc;

const SHOWN: Shown = Shown { addresses: false };

struct Side {
    peer: Box<dyn Peer>,
    log: Vec<Event>,
}

struct Pair {
    sides: [Side; 2],
    wake: Receiver<()>,
    /// Pass candidates on as they come.
    trickle: bool,
}

fn loopback() {
    static ONCE: Once = Once::new();
    // SAFETY: runs before any connection (and its threads) exists.
    ONCE.call_once(|| unsafe { std::env::set_var("LUMEN_RTC_LOOPBACK", "1") });
}

impl Pair {
    fn new() -> Pair {
        loopback();
        let (tx, wake) = channel();
        let side = || {
            let tx = tx.clone();
            let waker: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
                let _ = tx.send(());
            });
            Side {
                peer: Rtc::default().open(Configuration::default(), None, Some(waker)),
                log: Vec::new(),
            }
        };
        Pair {
            sides: [side(), side()],
            wake,
            trickle: true,
        }
    }

    fn negotiate(&mut self, from: usize) {
        let [a, b] = &mut self.sides;
        let (o, n) = if from == 0 { (a, b) } else { (b, a) };
        let offer = o.peer.create_offer(false).unwrap();
        o.peer
            .set_local(Some(SdpKind::Offer), &offer, SHOWN)
            .unwrap();
        n.peer.set_remote(SdpKind::Offer, &offer).unwrap();
        n.peer.set_local(None, "", SHOWN).unwrap();
        let (kind, answer) = n.peer.description(Which::CurrentLocal).unwrap();
        o.peer.set_remote(kind, &answer).unwrap();
    }

    /// Run until `done` says so; the test harness's own limit ends a hang.
    fn until(&mut self, mut done: impl FnMut(&[Side; 2]) -> bool) {
        for _ in 0..2000 {
            for i in 0..2 {
                while let Some(e) = self.sides[i].peer.next_event() {
                    if let Event::Candidate(c) = &e
                        && self.trickle
                    {
                        let line = c.line.clone();
                        let _ =
                            self.sides[1 - i]
                                .peer
                                .add_candidate(&line, Some(&c.mid), None, None);
                    }
                    self.sides[i].log.push(e);
                }
            }
            if done(&self.sides) {
                return;
            }
            let _ = self.wake.recv_timeout(Duration::from_millis(50));
        }
        panic!("{:#?}\n{:#?}", self.sides[0].log, self.sides[1].log);
    }
}

fn init(label: &str) -> ChannelInit {
    ChannelInit {
        label: label.into(),
        ..ChannelInit::default()
    }
}

impl Side {
    fn has(&self, want: &Event) -> bool {
        self.log.contains(want)
    }

    fn incoming(&self, label: &str) -> Option<u32> {
        self.log.iter().find_map(|e| match e {
            Event::ChannelIncoming(id, _, i) if i.label == label => Some(*id),
            _ => None,
        })
    }

    fn messages(&self, id: u32) -> Vec<(bool, Vec<u8>)> {
        self.log
            .iter()
            .filter_map(|e| match e {
                Event::ChannelMessage {
                    channel,
                    text,
                    data,
                } if *channel == id => Some((*text, data.clone())),
                _ => None,
            })
            .collect()
    }
}

#[test]
fn channels_carry_messages_both_ways_and_close() {
    let mut p = Pair::new();
    let a = p.sides[0].peer.create_channel(init("chat")).unwrap();
    assert!(p.sides[0].peer.needs_negotiation());
    p.negotiate(0);
    assert!(!p.sides[0].peer.needs_negotiation());
    p.until(|s| s[0].has(&Event::ChannelOpen(a)) && s[1].incoming("chat").is_some());
    let b = p.sides[1].incoming("chat").unwrap();
    assert_eq!(
        p.sides[0].peer.channel_stream(a),
        p.sides[1].peer.channel_stream(b)
    );
    let big: Vec<u8> = (0..250_000u32).map(|i| (i / 3) as u8).collect();
    p.sides[0].peer.send(a, true, "héllo".into());
    p.sides[0].peer.send(a, true, Vec::new());
    p.sides[0].peer.send(a, false, big.clone());
    p.sides[1].peer.send(b, false, vec![]);
    p.sides[1].peer.send(b, true, b"back".to_vec());
    p.until(|s| s[1].messages(b).len() == 3 && s[0].messages(a).len() == 2);
    assert_eq!(
        p.sides[1].messages(b),
        [(true, "héllo".into()), (true, vec![]), (false, big)]
    );
    assert_eq!(
        p.sides[0].messages(a),
        [(false, vec![]), (true, b"back".to_vec())]
    );
    p.until(|s| {
        let sent: usize = s[0]
            .log
            .iter()
            .map(|e| {
                if let Event::ChannelSent(_, n) = e {
                    *n
                } else {
                    0
                }
            })
            .sum();
        sent == 250_006
    });
    p.sides[0].peer.request_stats(7);
    p.until(|s| s[0].log.iter().any(|e| matches!(e, Event::Stats(7, _))));
    p.sides[0].peer.close_channel(a);
    p.until(|s| {
        s[0].has(&Event::ChannelClosed(a, None)) && s[1].has(&Event::ChannelClosed(b, None))
    });
    assert!(p.sides[1].has(&Event::ChannelClosing(b)));
    // A later channel needs no negotiation and may come from either side.
    let c = p.sides[1].peer.create_channel(init("second")).unwrap();
    p.until(|s| s[1].has(&Event::ChannelOpen(c)) && s[0].incoming("second").is_some());
    // Closing one side ends the other's channels with an error.
    p.sides[0].peer.close();
    p.until(|s| {
        s[1].log
            .iter()
            .any(|e| matches!(e, Event::ChannelClosed(id, Some(_)) if *id == c))
    });
    assert!(p.sides[1].has(&Event::Dtls("closed", Vec::new())));
}

#[test]
fn candidates_never_show_local_addresses_without_permission() {
    let mut p = Pair::new();
    p.sides[0].peer.create_channel(init("x")).unwrap();
    p.negotiate(0);
    p.until(|s| {
        s[0].has(&Event::Gathering("complete")) && s[0].has(&Event::Connection("connected"))
    });
    p.sides[0].peer.request_stats(1);
    p.until(|s| s[0].log.iter().any(|e| matches!(e, Event::Stats(..))));
    let (_, local) = p.sides[0].peer.description(Which::CurrentLocal).unwrap();
    assert!(local.contains(".local "), "{local}");
    let seen = format!(
        "{:?}{:?}",
        p.sides[0].log,
        local.replace("127.0.0.1\r\ns=-", "")
    );
    assert!(!seen.contains("127.0.0.1"), "{seen}");
}

#[test]
fn negotiated_channels_need_no_opening_and_unreliable_ones_say_so() {
    let mut p = Pair::new();
    let both = ChannelInit {
        negotiated: Some(5),
        ..init("n")
    };
    let a = p.sides[0].peer.create_channel(both.clone()).unwrap();
    let b = p.sides[1].peer.create_channel(both).unwrap();
    let loose = ChannelInit {
        unordered: true,
        max_retransmits: Some(2),
        protocol: "p".into(),
        ..init("loose")
    };
    p.sides[0].peer.create_channel(loose.clone()).unwrap();
    p.negotiate(0);
    p.until(|s| s[0].has(&Event::ChannelOpen(a)) && s[1].has(&Event::ChannelOpen(b)));
    p.sides[1].peer.send(b, true, b"hi".to_vec());
    p.until(|s| !s[0].messages(a).is_empty() && s[1].incoming("loose").is_some());
    let got = p.sides[1].log.iter().find_map(|e| match e {
        Event::ChannelIncoming(_, _, i) => Some(i.clone()),
        _ => None,
    });
    assert_eq!(got, Some(loose));
    assert_eq!(p.sides[1].incoming("n"), None);
}

#[test]
fn colliding_offers_are_settled_by_rollback() {
    let mut p = Pair::new();
    let a = p.sides[0].peer.create_channel(init("a")).unwrap();
    let b = p.sides[1].peer.create_channel(init("b")).unwrap();
    // Both offer at once; side 0 is polite and takes the other's offer.
    p.trickle = false;
    for s in &mut p.sides {
        s.peer.set_local(None, "", SHOWN).unwrap();
        assert_eq!(s.peer.signaling(), "have-local-offer");
    }
    let (_, offer) = p.sides[1].peer.description(Which::PendingLocal).unwrap();
    p.sides[0].peer.set_remote(SdpKind::Offer, &offer).unwrap();
    assert_eq!(p.sides[0].peer.signaling(), "have-remote-offer");
    assert!(p.sides[0].peer.description(Which::PendingLocal).is_none());
    p.sides[0].peer.set_local(None, "", SHOWN).unwrap();
    // The candidates of the withdrawn offer are not the peer's business.
    p.trickle = true;
    p.until(|s| s[0].log.iter().any(|e| matches!(e, Event::Candidate(_))));
    let (kind, answer) = p.sides[0].peer.description(Which::CurrentLocal).unwrap();
    p.sides[1].peer.set_remote(kind, &answer).unwrap();
    p.until(|s| {
        s[0].has(&Event::ChannelOpen(a))
            && s[1].has(&Event::ChannelOpen(b))
            && s[0].incoming("b").is_some()
            && s[1].incoming("a").is_some()
    });
}

#[test]
fn an_ice_restart_keeps_the_channels() {
    let mut p = Pair::new();
    let a = p.sides[0].peer.create_channel(init("a")).unwrap();
    p.negotiate(0);
    p.until(|s| s[0].has(&Event::ChannelOpen(a)) && s[1].incoming("a").is_some());
    let before = p.sides[0].peer.description(Which::CurrentLocal).unwrap().1;
    p.sides[0].peer.restart_ice();
    assert!(p.sides[0].peer.needs_negotiation());
    for s in &mut p.sides {
        s.log.clear();
    }
    p.negotiate(0);
    assert!(!p.sides[0].peer.needs_negotiation());
    let ufrag = |s: &str| {
        s.lines()
            .find(|l| l.starts_with("a=ice-ufrag"))
            .unwrap()
            .to_owned()
    };
    let after = p.sides[0].peer.description(Which::CurrentLocal).unwrap().1;
    assert_ne!(ufrag(&before), ufrag(&after));
    p.until(|s| s.iter().all(|s| s.has(&Event::Gathering("complete"))));
    p.sides[0].peer.send(a, true, b"still here".to_vec());
    p.until(|s| {
        s[1].log
            .iter()
            .any(|e| matches!(e, Event::ChannelMessage { .. }))
    });
    assert!(
        !p.sides[0]
            .log
            .iter()
            .any(|e| matches!(e, Event::Ice("disconnected" | "failed")))
    );
}

#[test]
fn wrong_descriptions_and_states_are_refused() {
    let mut p = Pair::new();
    p.sides[0].peer.create_channel(init("a")).unwrap();
    let offer = p.sides[0].peer.create_offer(false).unwrap();
    let [a, b] = &mut p.sides;
    let name = |r: lumen_common::rtc::Result<()>| r.unwrap_err().name;
    assert_eq!(
        name(b.peer.set_remote(SdpKind::Answer, &offer)),
        "InvalidStateError"
    );
    assert_eq!(
        name(b.peer.set_remote(SdpKind::Offer, "junk")),
        "OperationError"
    );
    let bare: String = offer
        .lines()
        .filter(|l| !l.contains("fingerprint"))
        .map(|l| format!("{l}\r\n"))
        .collect();
    assert_eq!(
        name(b.peer.set_remote(SdpKind::Offer, &bare)),
        "InvalidAccessError"
    );
    assert_eq!(
        b.peer.create_answer().unwrap_err().name,
        "InvalidStateError"
    );
    let other = offer.replace("a=ice-pwd:", "a=ice-pwd:x");
    assert_eq!(
        name(a.peer.set_local(Some(SdpKind::Offer), &other, SHOWN)),
        "InvalidModificationError"
    );
    assert_eq!(
        name(a.peer.add_candidate("candidate:x", None, Some(0), None)),
        "InvalidStateError"
    );
    b.peer.set_remote(SdpKind::Offer, &offer).unwrap();
    assert_eq!(
        name(b.peer.add_candidate("candidate:x", None, Some(0), None)),
        "OperationError"
    );
    assert_eq!(
        name(b.peer.add_candidate("", Some("9"), None, None)),
        "OperationError"
    );
    a.peer.close();
    assert_eq!(
        a.peer.create_offer(false).unwrap_err().name,
        "InvalidStateError"
    );
}

#[test]
fn a_changed_fingerprint_never_connects() {
    let mut p = Pair::new();
    let a = p.sides[0].peer.create_channel(init("a")).unwrap();
    let offer = p.sides[0].peer.create_offer(false).unwrap();
    p.sides[0]
        .peer
        .set_local(Some(SdpKind::Offer), &offer, SHOWN)
        .unwrap();
    // Someone on the signalling path replaced the certificate's hash.
    let at = offer.find("sha-256 ").unwrap() + 8;
    let digit = if &offer[at..=at] == "0" { "1" } else { "0" };
    let forged = format!("{}{digit}{}", &offer[..at], &offer[at + 1..]);
    let [x, y] = &mut p.sides;
    y.peer.set_remote(SdpKind::Offer, &forged).unwrap();
    y.peer.set_local(None, "", SHOWN).unwrap();
    let (kind, answer) = y.peer.description(Which::CurrentLocal).unwrap();
    x.peer.set_remote(kind, &answer).unwrap();
    p.until(|s| s.iter().all(|s| s.has(&Event::Connection("failed"))));
    assert!(!p.sides[0].has(&Event::ChannelOpen(a)));
}

/// A camera and microphone that do not exist: a grey picture of brightness
/// `luma` and a tone, on a thread until the tracks are gone.
fn fake_tracks(luma: u8) -> (Arc<Track>, Arc<Track>) {
    let video = TrackSource::new(TrackKind::Video, || {});
    let audio = TrackSource::new(TrackKind::Audio, || {});
    let tracks = (Track::new(&video), Track::new(&audio));
    let live = (Arc::downgrade(&tracks.0), Arc::downgrade(&tracks.1));
    std::thread::spawn(move || {
        let start = now_us();
        let mut n = 0i64;
        while live.0.strong_count() + live.1.strong_count() > 0 {
            let at = start + n * 10_000;
            let samples = (0..480)
                .map(|i| ((n * 480 + i) as f32 * 0.06).sin() * 0.5)
                .collect();
            audio.push_audio(Arc::new(AudioBlock {
                channels: 1,
                timestamp_us: at,
                samples,
            }));
            if n % 4 == 0 {
                let mut f = VideoFrame::black(320, 240, PixelFormat::I420, at);
                f.data[..320 * 240].fill(luma);
                video.push_video(Arc::new(f));
            }
            n += 1;
            let wait = start + n * 10_000 - now_us();
            std::thread::sleep(Duration::from_micros(wait.max(0) as u64));
        }
    });
    tracks
}

fn luma(reader: &TrackReader) -> Option<u8> {
    match reader.latest() {
        Some(Sample::Video(f)) => Some(f.data[f.data.len() / 3]),
        _ => None,
    }
}

fn loud(reader: &TrackReader) -> bool {
    std::iter::from_fn(|| reader.try_next()).any(|s| match s {
        Sample::Audio(b) => b.samples.iter().any(|s| s.abs() > 0.3),
        Sample::Video(_) => false,
    })
}

#[test]
fn pictures_and_sound_travel_both_ways() {
    let mut p = Pair::new();
    let (video, audio) = fake_tracks(180);
    let add = |p: &mut Pair, side: usize, kind, track: &Arc<Track>| {
        let init = TransceiverInit {
            track: Some(("own-id".into(), Arc::clone(track))),
            streams: vec!["stream".into()],
            by_track: true,
            ..TransceiverInit::default()
        };
        p.sides[side].peer.add_transceiver(kind, init).unwrap()
    };
    let a_video = add(&mut p, 0, MediaKind::Video, &video);
    add(&mut p, 0, MediaKind::Audio, &audio);
    let (back, _back_audio) = fake_tracks(80);
    let b_video = add(&mut p, 1, MediaKind::Video, &back);
    assert!(p.sides[0].peer.needs_negotiation());
    p.negotiate(0);
    assert!(!p.sides[0].peer.needs_negotiation());
    // The answerer's own video took the offered section; the sound got a new
    // transceiver that only receives.
    let b = p.sides[1].peer.transceivers();
    assert_eq!(b.len(), 2);
    let of = |kind| b.iter().find(|t| t.kind == kind).unwrap().clone();
    assert_eq!(of(MediaKind::Video).id, b_video);
    assert_eq!(of(MediaKind::Video).current, Some(Direction::SendRecv));
    assert_eq!(of(MediaKind::Audio).current, Some(Direction::RecvOnly));
    let changes = p.sides[1].peer.take_track_changes();
    assert_eq!(changes.len(), 2);
    assert!(changes.iter().all(|c| c.added && c.streams == ["stream"]));
    let offer = p.sides[0].peer.description(Which::CurrentLocal).unwrap().1;
    assert!(offer.contains("a=msid:stream own-id\r\n"), "{offer}");

    let reader = |p: &Pair, side: usize, id: u32| {
        let track = p.sides[side].peer.received_track(id).unwrap();
        assert!(track.live());
        track.reader(100, None)
    };
    let at_b = reader(&p, 1, b_video);
    let sound = reader(&p, 1, of(MediaKind::Audio).id);
    let at_a = reader(&p, 0, a_video);
    assert!(at_b.track().muted());
    p.until(|_| luma(&at_b).is_some_and(|l| l.abs_diff(180) < 6));
    p.until(|_| luma(&at_a).is_some_and(|l| l.abs_diff(80) < 6));
    p.until(|_| loud(&sound));
    assert!(!at_b.track().muted());
    p.sides[1].peer.request_stats(5);
    p.until(|s| s[1].log.iter().any(|e| matches!(e, Event::Stats(5, _))));
    let decoded = p.sides[1].log.iter().any(|e| match e {
        Event::Stats(5, all) => all.iter().any(|s| {
            s.kind == "inbound-rtp"
                && s.values
                    .iter()
                    .any(|v| v.0 == "framesDecoded" && v.1 != StatValue::Number(0.0))
        }),
        _ => false,
    });
    assert!(decoded, "{:?}", p.sides[1].log);

    // The states are passed in the order pages expect.
    let states: Vec<&str> = p.sides[0]
        .log
        .iter()
        .filter_map(|e| match e {
            Event::Ice(s) => Some(*s),
            Event::Connection(s) => Some(*s),
            _ => None,
        })
        .collect();
    assert_eq!(states[..3], ["checking", "connecting", "connected"]);

    // Another camera without a new negotiation.
    let (other, _other_audio) = fake_tracks(40);
    p.sides[0]
        .peer
        .set_track(a_video, Some(("x".into(), other)));
    p.until(|_| luma(&at_b).is_some_and(|l| l.abs_diff(40) < 6));

    // One side stops sending: the other's track goes.
    p.sides[0].peer.set_direction(a_video, Direction::RecvOnly);
    assert!(p.sides[0].peer.needs_negotiation());
    p.negotiate(0);
    let changes = p.sides[1].peer.take_track_changes();
    assert_eq!((changes.len(), changes[0].added), (1, false));
    assert!(at_b.track().muted() && at_b.track().live());

    // A stopped transceiver ends the tracks of both and frees its section.
    p.sides[1].peer.stop_transceiver(b_video);
    assert!(p.sides[1].peer.needs_negotiation());
    p.negotiate(1);
    assert!(!at_b.track().live() && !at_a.track().live());
    assert_eq!(p.sides[0].peer.transceivers().len(), 1);
    p.sides[0]
        .peer
        .add_transceiver(MediaKind::Video, TransceiverInit::default())
        .unwrap();
    p.negotiate(0);
    let answer = p.sides[1].peer.description(Which::CurrentLocal).unwrap().1;
    assert_eq!(answer.matches("m=").count(), 2, "{answer}");
}

/// H.264 both ways, chosen by one side's preference; what is only received
/// (VP9) is offered but never sent.
#[test]
fn h264_travels_when_it_is_preferred() {
    let service = Rtc::default();
    let sent = service.codecs(MediaKind::Video, true);
    let of = |list: &[lumen_common::rtc::CodecInfo], what: &str| {
        list.iter().filter(|c| c.mime == what).count()
    };
    assert_eq!(of(&sent, "video/VP9"), 0);
    if of(&sent, "video/H264") == 0 {
        eprintln!("no H.264 here");
        return;
    }
    let received = service.codecs(MediaKind::Video, false);
    assert!(of(&received, "video/H264") > of(&sent, "video/H264"));
    let mut p = Pair::new();
    let (video, _sound) = fake_tracks(170);
    let (back, _back) = fake_tracks(60);
    let mut ids = Vec::new();
    for (side, track) in [(0, &video), (1, &back)] {
        let init = TransceiverInit {
            track: Some(("t".into(), Arc::clone(track))),
            by_track: true,
            ..TransceiverInit::default()
        };
        let peer = &mut p.sides[side].peer;
        ids.push(peer.add_transceiver(MediaKind::Video, init).unwrap());
    }
    // VP9 first where the system has it: the peer cannot send that either.
    p.sides[0].peer.set_codecs(ids[0], vec![98, 99, 108, 109]);
    p.negotiate(0);
    let codecs = &p.sides[0].peer.transceivers()[0].codecs;
    assert_eq!(of(codecs, "video/VP8"), 0, "{codecs:?}");
    let readers: Vec<TrackReader> = (0..2)
        .map(|i| {
            let track = p.sides[i].peer.received_track(ids[i]).unwrap();
            track.reader(100, None)
        })
        .collect();
    p.until(|_| luma(&readers[1]).is_some_and(|l| l.abs_diff(170) < 8));
    p.until(|_| luma(&readers[0]).is_some_and(|l| l.abs_diff(60) < 8));
}

/// Layers are offered by name; a peer that takes one of them, or none by
/// name, gets that one.
#[test]
fn layers_are_offered_by_name_and_go_to_who_wants_them() {
    let layer = |rid: &str, scale| Encoding {
        rid: rid.into(),
        scale,
        ..Encoding::default()
    };
    let (video, _sound) = fake_tracks(150);
    let init = TransceiverInit {
        track: Some(("t".into(), video)),
        encodings: vec![layer("l", 4.0), layer("h", 1.0)],
        ..TransceiverInit::default()
    };
    for (takes, wanted) in [("", 80), ("a=rid:h recv\r\na=simulcast:recv h\r\n", 320)] {
        let mut p = Pair::new();
        let id = p.sides[0]
            .peer
            .add_transceiver(MediaKind::Video, init.clone())
            .unwrap();
        p.sides[0].peer.set_local(None, "", SHOWN).unwrap();
        let (_, offer) = p.sides[0].peer.description(Which::PendingLocal).unwrap();
        assert!(
            offer.contains("a=rid:l send\r\na=rid:h send\r\na=simulcast:send l;h\r\n"),
            "{offer}"
        );
        assert!(offer.contains("sdes:rtp-stream-id") && !offer.contains("a=ssrc:"));
        p.sides[1].peer.set_remote(SdpKind::Offer, &offer).unwrap();
        p.sides[1].peer.set_local(None, "", SHOWN).unwrap();
        let (_, mut answer) = p.sides[1].peer.description(Which::CurrentLocal).unwrap();
        answer.push_str(takes);
        p.sides[0]
            .peer
            .set_remote(SdpKind::Answer, &answer)
            .unwrap();
        let other = p.sides[1].peer.transceivers()[0].id;
        let track = p.sides[1].peer.received_track(other).unwrap();
        let reader = track.reader(100, None);
        let mut width = 0;
        p.until(|_| {
            if let Some(Sample::Video(f)) = reader.latest() {
                width = f.width;
            }
            width > 0
        });
        assert_eq!(width, wanted, "transceiver {id}");
    }
}

#[test]
fn an_offer_from_chrome_gets_a_matching_answer() {
    loopback();
    let chrome = include_str!("chrome_offer.sdp").replace('\n', "\r\n");
    let mut peer = Rtc::default().open(Configuration::default(), None, None);
    peer.set_remote(SdpKind::Offer, &chrome).unwrap();
    peer.set_local(None, "", SHOWN).unwrap();
    let (_, answer) = peer.description(Which::CurrentLocal).unwrap();
    let has = |l: &str| answer.lines().any(|a| a == l);
    assert!(has("m=audio 9 UDP/TLS/RTP/SAVPF 111 0 8"), "{answer}");
    // (Which codecs follow depends on what this Windows has.)
    let video = answer.lines().find(|l| l.starts_with("m=video"));
    assert!(video.is_some_and(|l| l.starts_with("m=video 9 UDP/TLS/RTP/SAVPF 96 97")));
    if has("a=rtpmap:108 H264/90000") {
        assert!(has(
            "a=fmtp:108 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f"
        ));
        assert!(has("a=fmtp:109 apt=108") && has("a=rtcp-fb:108 nack pli"));
    }
    assert!(!answer.contains("AV1") && !answer.contains("H265"));
    assert!(has("a=group:BUNDLE 0 1") && has("a=setup:active") && has("a=rtpmap:96 VP8/90000"));
    assert!(has("a=rtcp-fb:96 nack pli") && has("a=rtcp-fb:96 transport-cc"));
    assert_eq!(answer.lines().filter(|l| *l == "a=recvonly").count(), 2);
}
