//! Which server certificates are accepted: those the web's authorities vouch
//! for, and the ones the user went on with in spite of the warning (until
//! the browser closes). Remembers what each host showed, for the site
//! information.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use lumen_common::net_error::{BadCertificate, NetCode};
use lumen_common::sha2::sha256;
use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{CertificateError, DigitallySignedStruct, RootCertStore, SignatureScheme};

/// Hosts whose certificates are remembered.
const MAX_SEEN: usize = 64;

/// What a host showed: its certificate first, then those that vouch for it.
#[derive(Clone, Debug)]
pub struct Shown {
    pub host: String,
    pub chain: Arc<[Vec<u8>]>,
    /// What is wrong with it (the user went on).
    pub problem: Option<NetCode>,
}

#[derive(Debug, Default)]
struct State {
    /// Newest last.
    seen: Vec<Shown>,
    allowed: HashSet<(String, [u8; 32])>,
}

#[derive(Debug)]
pub(crate) struct Verifier {
    webpki: Arc<WebPkiServerVerifier>,
    state: Mutex<State>,
}

pub(crate) fn code_of(error: &CertificateError) -> NetCode {
    match error {
        CertificateError::Expired
        | CertificateError::ExpiredContext { .. }
        | CertificateError::NotValidYet
        | CertificateError::NotValidYetContext { .. } => NetCode::CertDateInvalid,
        CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. } => {
            NetCode::CertCommonNameInvalid
        }
        CertificateError::UnknownIssuer => NetCode::CertAuthorityInvalid,
        CertificateError::Revoked => NetCode::CertRevoked,
        // (An authority's certificate used as a server's, as many made by
        // hand are: nobody vouches for it either.)
        CertificateError::Other(_) => NetCode::CertAuthorityInvalid,
        _ => NetCode::CertInvalid,
    }
}

impl Verifier {
    pub fn new(roots: Arc<RootCertStore>) -> Verifier {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        Verifier {
            webpki: WebPkiServerVerifier::builder_with_provider(roots, provider)
                .build()
                .expect("there are root certificates"),
            state: Mutex::default(),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Accept the certificate with this fingerprint from `host`.
    pub fn allow(&self, host: &str, fingerprint: [u8; 32]) {
        self.state().allowed.insert((host.to_owned(), fingerprint));
    }

    /// Ask again about every certificate.
    pub fn forget(&self) {
        *self.state() = State::default();
    }

    pub fn shown(&self, host: &str) -> Option<Shown> {
        self.state().seen.iter().find(|s| s.host == host).cloned()
    }

    /// The certificate `host` was refused for.
    pub fn refused(&self, host: &str, port: u16) -> Option<BadCertificate> {
        let shown = self.shown(host)?;
        Some(BadCertificate {
            host: host.to_owned(),
            port,
            code: shown.problem?,
            fingerprint: sha256(shown.chain.first()?),
            strict: false,
        })
    }
}

impl ServerCertVerifier for Verifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let result = self.webpki.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        );
        let problem = match &result {
            Ok(_) => None,
            Err(rustls::Error::InvalidCertificate(e)) => Some(code_of(e)),
            Err(_) => Some(NetCode::CertInvalid),
        };
        let host = server_name.to_str().into_owned();
        let mut state = self.state();
        state.seen.retain(|s| s.host != host);
        if state.seen.len() >= MAX_SEEN {
            state.seen.remove(0);
        }
        let allowed =
            problem.is_some() && state.allowed.contains(&(host.clone(), sha256(end_entity)));
        state.seen.push(Shown {
            host,
            chain: std::iter::once(end_entity)
                .chain(intermediates)
                .map(|c| c.to_vec())
                .collect(),
            problem,
        });
        if allowed {
            return Ok(ServerCertVerified::assertion());
        }
        result
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.webpki.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.webpki.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.webpki.supported_verify_schemes()
    }
}
