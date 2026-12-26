//! The single error type shared by all packages.

use std::fmt;

use crate::net_error::{BadCertificate, NetCode};

/// Shared error type. Packages map their internal errors into one of these
/// variants; the message is for humans (error pages, logs), not for matching.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// A string could not be parsed as a URL.
    InvalidUrl(String),
    /// URL scheme not supported (e.g. `ftp:`, `javascript:`).
    UnsupportedScheme(String),
    /// The server redirected the navigation to this address of another program
    /// ([`crate::external`]).
    External(String),
    /// DNS, connect, TLS or protocol failure.
    Network(String),
    /// The server could not be reached, or not safely.
    Connection(NetCode),
    /// Its certificate is not good.
    Certificate(Box<BadCertificate>),
    /// A navigation's response became a download ([`crate::net::Divert`]).
    Diverted,
    /// The operation exceeded its time budget.
    Timeout,
    /// A document's server answered with this error status and an empty body.
    Status(u16),
    /// A body or image exceeded the configured size limit (protects RAM).
    TooLarge,
    /// Content could not be decoded (bad image, bad compression, bad charset).
    Decode(String),
    /// Refused by a security policy (local file, CORS, framing); the message
    /// names the rule.
    Blocked(String),
    /// Local I/O failure (`file:` URLs, history file).
    Io(String),
    /// Work was abandoned because the navigation was stopped or superseded.
    Cancelled,
    /// A script-supplied string has invalid syntax (CSS selector, …); maps
    /// to a DOM `SyntaxError`.
    Syntax(String),
    /// Anything else.
    Other(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::InvalidUrl(s) => write!(f, "invalid URL: {s}"),
            Error::UnsupportedScheme(s) => write!(f, "unsupported URL scheme: {s}"),
            Error::External(s) => write!(f, "an address of another program: {s}"),
            Error::Network(s) => write!(f, "network error: {s}"),
            Error::Connection(code) => write!(f, "network error: {code}"),
            Error::Certificate(bad) => write!(f, "network error: {}", bad.code),
            Error::Diverted => f.write_str("saved as a file"),
            Error::Timeout => f.write_str("timed out"),
            Error::Status(code) => write!(f, "HTTP error {code}"),
            Error::TooLarge => f.write_str("resource too large"),
            Error::Decode(s) => write!(f, "decode error: {s}"),
            Error::Blocked(s) => f.write_str(s),
            Error::Io(s) => write!(f, "I/O error: {s}"),
            Error::Cancelled => f.write_str("cancelled"),
            Error::Syntax(s) => write!(f, "syntax error: {s}"),
            Error::Other(s) => f.write_str(s),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e.to_string())
    }
}

impl From<url::ParseError> for Error {
    fn from(e: url::ParseError) -> Self {
        Error::InvalidUrl(e.to_string())
    }
}

/// `Result` with the shared [`Error`].
pub type Result<T, E = Error> = std::result::Result<T, E>;
