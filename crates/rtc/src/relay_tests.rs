//! A connection through a TURN server over TCP, on loopback.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use lumen_common::rtc::{
    ChannelInit, Configuration, Event, IceServer, Peer, RtcService, SdpKind, Shown, Which,
};

use crate::Rtc;
use crate::turn::tests::{FakeServer, Out};

/// Serves one client; returns the server's address.
fn serve() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        let (mut client, from) = listener.accept().unwrap();
        let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
        let relayed = udp.local_addr().unwrap();
        let server = Arc::new(Mutex::new(FakeServer::new(relayed, "user", "secret")));
        // Messages of channels are padded on streams (RFC 8656 §12.5).
        let write = |to: &mut TcpStream, mut message: Vec<u8>| {
            message.resize(message.len().next_multiple_of(4), 0);
            to.write_all(&message)
        };
        let (peers, state) = (udp.try_clone().unwrap(), Arc::clone(&server));
        let mut back = client.try_clone().unwrap();
        thread::spawn(move || {
            let mut buf = [0; 2000];
            loop {
                let Ok((n, peer)) = peers.recv_from(&mut buf) else {
                    continue;
                };
                let message = state.lock().unwrap().inbound(peer, &buf[..n]);
                if message.is_some_and(|m| write(&mut back, m).is_err()) {
                    return;
                }
            }
        });
        let mut data = Vec::new();
        let mut buf = [0; 777];
        while let Ok(n @ 1..) = client.read(&mut buf) {
            data.extend_from_slice(&buf[..n]);
            while data.len() >= 4 {
                let len = usize::from(u16::from_be_bytes([data[2], data[3]]));
                let whole = if data[0] >> 6 == 1 {
                    4 + len.next_multiple_of(4)
                } else {
                    20 + len
                };
                if data.len() < whole {
                    break;
                }
                let rest = data.split_off(whole);
                let message = std::mem::replace(&mut data, rest);
                let out = server.lock().unwrap().handle(from, &message);
                match out {
                    Out::Reply(m) => write(&mut client, m).unwrap(),
                    Out::Relay(peer, m) => {
                        let _ = udp.send_to(&m, peer);
                    }
                    Out::Nothing => {}
                }
            }
        }
    });
    address
}

#[test]
fn channels_open_through_a_tcp_relay() {
    #[allow(unsafe_code)]
    // SAFETY: no other test of this crate's unit tests reads it, and Windows
    // guards the environment itself.
    unsafe {
        std::env::set_var("LUMEN_RTC_LOOPBACK", "1")
    };
    let server = IceServer {
        url: format!("turn:{}?transport=tcp", serve()),
        username: "user".into(),
        credential: "secret".into(),
    };
    let relayed = Configuration {
        servers: vec![server],
        relay_only: true,
        ..Configuration::default()
    };
    let (tx, wake) = channel();
    let open = |config| -> Box<dyn Peer> {
        let tx = tx.clone();
        let waker = Arc::new(move || {
            let _ = tx.send(());
        });
        Rtc.open(config, None, Some(waker))
    };
    let mut peers = [open(relayed), open(Configuration::default())];
    let shown = Shown { addresses: false };
    let init = ChannelInit {
        label: "relayed".into(),
        ..ChannelInit::default()
    };
    let sender = peers[0].create_channel(init).unwrap();
    peers[0].set_local(None, "", shown).unwrap();
    let (_, offer) = peers[0].description(Which::PendingLocal).unwrap();
    peers[1].set_remote(SdpKind::Offer, &offer).unwrap();
    peers[1].set_local(None, "", shown).unwrap();
    let (_, answer) = peers[1].description(Which::CurrentLocal).unwrap();
    peers[0].set_remote(SdpKind::Answer, &answer).unwrap();
    let mut lines = Vec::new();
    for _ in 0..2000 {
        for i in 0..2 {
            while let Some(event) = peers[i].next_event() {
                match event {
                    Event::Candidate(c) => {
                        let _ = peers[1 - i].add_candidate(&c.line, Some(&c.mid), None, None);
                        if i == 0 && !c.line.is_empty() {
                            lines.push(c.line);
                        }
                    }
                    Event::ChannelOpen(id) if i == 0 => {
                        assert_eq!(id, sender);
                        peers[0].send(sender, false, vec![7; 3000]);
                    }
                    Event::ChannelMessage { data, .. } => {
                        assert_eq!(data, [7; 3000]);
                        assert!(lines.iter().all(|l| l.contains(" typ relay ")), "{lines:?}");
                        return;
                    }
                    _ => {}
                }
            }
        }
        let _ = wake.recv_timeout(Duration::from_millis(50));
    }
    panic!("no connection; candidates: {lines:?}");
}
