//! WebRTC for Lumen: SDP and JSEP, ICE with STUN and TURN, DTLS 1.2, SCTP
//! data channels, and Opus, VP8, H.264 and (received) VP9 over SRTP.
//!
//! The protocol modules (`stun`, `turn`, `ice`, `dtls`, `sctp`) do no IO:
//! packets and the time go in, packets and events come out, so tests run
//! them over simulated networks. [`agent`] drives them on one thread per
//! connection, which starts with the first applied description; [`session`]
//! keeps the signaling state on the tab thread behind
//! [`lumen_common::rtc::Peer`].
//!
//! Every parser reads through [`wire::Reader`] and bounds what it keeps.
#![deny(unsafe_code)]

mod agent;
mod candidate;
mod cert;
#[cfg(test)]
mod damaged;
mod dtls;
mod hash;
mod ice;
mod mdns;
mod media;
mod net;
#[cfg(test)]
mod relay_tests;
mod rtp;
mod sctp;
mod sdp;
mod servers;
mod session;
mod srtp;
mod stun;
#[cfg(windows)]
mod sys;
mod transceiver;
mod turn;
mod wire;

use std::io;
use std::net::TcpStream;
use std::sync::Arc;
use std::time::Duration;

use lumen_common::rtc::{self, Configuration, Peer};

/// A connection to a server, perhaps inside TLS to a proxy.
#[derive(Debug)]
pub struct Connection {
    pub socket: TcpStream,
    pub tls: Option<rustls::ClientConnection>,
}

/// Connects to a host and port through a proxy.
pub type Tunnel = Arc<dyn Fn(&str, u16) -> io::Result<Connection> + Send + Sync>;

/// The engine behind `RTCPeerConnection`; costs nothing until used.
#[derive(Clone)]
pub struct Rtc {
    net: Arc<dyn rtc::Net>,
}

impl Default for Rtc {
    fn default() -> Rtc {
        Rtc::over(Arc::new(net::Own::default()))
    }
}

impl Rtc {
    /// Connections that send nothing past the proxy behind `tunnel`: only
    /// TURN over TCP and TLS works then, and there are no other candidates.
    pub fn through(tunnel: Tunnel) -> Rtc {
        Rtc::over(Arc::new(net::Own {
            tunnel: Some(tunnel),
        }))
    }

    /// Connections for a process without a network of its own.
    pub fn over(net: Arc<dyn rtc::Net>) -> Rtc {
        Rtc { net }
    }
}

impl rtc::Certificate for cert::Certificate {
    fn expires_ms(&self) -> u64 {
        self.expires_ms()
    }

    fn fingerprint(&self) -> String {
        self.fingerprint()
    }

    fn as_any(self: Arc<Self>) -> Arc<dyn std::any::Any + Send + Sync> {
        self
    }
}

impl rtc::RtcService for Rtc {
    fn open(
        &self,
        configuration: Configuration,
        certificate: Option<Arc<dyn rtc::Certificate>>,
        waker: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Box<dyn Peer> {
        let cert = certificate.and_then(|c| c.as_any().downcast().ok());
        Box::new(session::Session::new(
            configuration,
            cert,
            waker,
            Arc::clone(&self.net),
        ))
    }

    fn codecs(&self, kind: rtc::MediaKind, sending: bool) -> Vec<rtc::CodecInfo> {
        transceiver::capabilities(kind, sending)
    }

    fn header_extensions(&self, kind: rtc::MediaKind) -> Vec<String> {
        transceiver::header_extensions(kind)
    }

    fn generate_certificate(&self, lifetime: Duration) -> Arc<dyn rtc::Certificate> {
        Arc::new(cert::Certificate::generate(lifetime))
    }

    fn net(&self) -> Option<Arc<dyn rtc::Net>> {
        Some(Arc::clone(&self.net))
    }
}
