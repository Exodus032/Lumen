//! Two connections of this crate talk to each other over real sockets on
//! loopback, driven only through the contract script uses.

use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Once};
use std::time::Duration;

use lumen_common::rtc::{
    ChannelInit, Configuration, Event, Peer, RtcService, SdpKind, Shown, Which,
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
                peer: Rtc.open(Configuration::default(), None, Some(waker)),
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
