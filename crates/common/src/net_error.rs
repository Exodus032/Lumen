//! Why a connection to a server failed, in the terms people know from
//! Chrome's error pages.

use std::fmt;

/// Chrome's name for a failure (`net::ERR_…`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NetCode {
    /// This computer has no way to the internet.
    InternetDisconnected,
    NameNotResolved,
    ConnectionRefused,
    ConnectionReset,
    ConnectionClosed,
    AddressUnreachable,
    ProxyConnectionFailed,
    /// The proxy does not let us through to the server.
    TunnelConnectionFailed,
    SslProtocolError,
    /// The server closed the connection without an answer.
    EmptyResponse,
    CertCommonNameInvalid,
    CertDateInvalid,
    CertAuthorityInvalid,
    CertRevoked,
    CertInvalid,
}

impl NetCode {
    pub fn as_str(self) -> &'static str {
        match self {
            NetCode::InternetDisconnected => "ERR_INTERNET_DISCONNECTED",
            NetCode::NameNotResolved => "ERR_NAME_NOT_RESOLVED",
            NetCode::ConnectionRefused => "ERR_CONNECTION_REFUSED",
            NetCode::ConnectionReset => "ERR_CONNECTION_RESET",
            NetCode::ConnectionClosed => "ERR_CONNECTION_CLOSED",
            NetCode::AddressUnreachable => "ERR_ADDRESS_UNREACHABLE",
            NetCode::ProxyConnectionFailed => "ERR_PROXY_CONNECTION_FAILED",
            NetCode::TunnelConnectionFailed => "ERR_TUNNEL_CONNECTION_FAILED",
            NetCode::SslProtocolError => "ERR_SSL_PROTOCOL_ERROR",
            NetCode::EmptyResponse => "ERR_EMPTY_RESPONSE",
            NetCode::CertCommonNameInvalid => "ERR_CERT_COMMON_NAME_INVALID",
            NetCode::CertDateInvalid => "ERR_CERT_DATE_INVALID",
            NetCode::CertAuthorityInvalid => "ERR_CERT_AUTHORITY_INVALID",
            NetCode::CertRevoked => "ERR_CERT_REVOKED",
            NetCode::CertInvalid => "ERR_CERT_INVALID",
        }
    }
}

impl fmt::Display for NetCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "net::{}", self.as_str())
    }
}

/// A certificate that does not prove who the server is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BadCertificate {
    pub host: String,
    pub port: u16,
    pub code: NetCode,
    /// SHA-256 of the certificate: an exception is for this one only.
    pub fingerprint: [u8; 32],
    /// The site demands a good one (HSTS): no exceptions.
    pub strict: bool,
}
