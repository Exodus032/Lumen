//! The self-signed certificate of a connection and what is needed of the
//! peer's: its fingerprint and public key. WebRTC trusts no authority; the
//! certificate is right when its hash is the one in the signalled SDP.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ring::digest;
use ring::rand::SystemRandom;
use ring::signature::{
    self, ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair, UnparsedPublicKey,
};

use crate::wire::{Reader, random_array};

/// `ecdsa-with-SHA256` as an AlgorithmIdentifier.
const ECDSA_SHA256: &[u8] = &[
    0x30, 0x0a, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02,
];
/// `id-ecPublicKey` on `prime256v1`.
const EC_P256: &[u8] = &[
    0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a, 0x86, 0x48,
    0xce, 0x3d, 0x03, 0x01, 0x07,
];
const OID_EC: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
const OID_P256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
const OID_P384: &[u8] = &[0x2b, 0x81, 0x04, 0x00, 0x22];
const OID_RSA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01];

/// Chrome's default validity.
pub const DEFAULT_LIFETIME: Duration = Duration::from_secs(30 * 24 * 3600);
/// Chrome's longest validity (`generateCertificate({ expires })`).
pub const MAX_LIFETIME: Duration = Duration::from_secs(365 * 24 * 3600);

/// A key pair and the certificate signed with it.
pub struct Certificate {
    pub(crate) key: EcdsaKeyPair,
    pub(crate) der: Vec<u8>,
    /// Milliseconds since the Unix epoch.
    pub(crate) expires_ms: u64,
    #[cfg(test)]
    pub(crate) pkcs8: Vec<u8>,
}

impl std::fmt::Debug for Certificate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Certificate")
    }
}

fn der(tag: u8, parts: &[&[u8]]) -> Vec<u8> {
    let len: usize = parts.iter().map(|p| p.len()).sum();
    let mut out = vec![tag];
    match len {
        0..128 => out.push(len as u8),
        128..256 => out.extend([0x81, len as u8]),
        _ => out.extend([0x82, (len >> 8) as u8, len as u8]),
    }
    out.extend(parts.iter().copied().flatten());
    out
}

/// A `Time`: UTCTime until 2049, GeneralizedTime afterwards.
fn der_time(at: SystemTime) -> Vec<u8> {
    let secs = at.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let (days, rest) = (secs / 86_400, secs % 86_400);
    // Civil date from days since 1970 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    let tail = format!(
        "{month:02}{day:02}{:02}{:02}{:02}Z",
        rest / 3600,
        rest / 60 % 60,
        rest % 60
    );
    if year < 2050 {
        der(0x17, &[format!("{:02}{tail}", year % 100).as_bytes()])
    } else {
        der(0x18, &[format!("{year:04}{tail}").as_bytes()])
    }
}

impl Certificate {
    /// A fresh ECDSA P-256 key and certificate (`CN=WebRTC`, like Chrome's).
    pub fn generate(lifetime: Duration) -> Certificate {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng)
            .expect("key generation fails only without system randomness");
        let key = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng)
            .expect("ring reads the key it wrote");
        let now = SystemTime::now();
        let expires = now + lifetime.min(MAX_LIFETIME);

        let mut serial: [u8; 9] = random_array();
        serial[0] = 0;
        serial[1] |= 0x80; // shortest form of a positive number
        // CN=WebRTC as UTF8String.
        let cn = der(0x0c, &[b"WebRTC"]);
        let name = der(
            0x30,
            &[&der(
                0x31,
                &[&der(0x30, &[&[0x06, 0x03, 0x55, 0x04, 0x03], &cn])],
            )],
        );
        let validity = der(
            0x30,
            &[
                // A day back for peers whose clock is behind.
                &der_time(now - Duration::from_secs(86_400)),
                &der_time(expires),
            ],
        );
        let spki = der(
            0x30,
            &[EC_P256, &der(0x03, &[&[0], key.public_key().as_ref()])],
        );
        let tbs = der(
            0x30,
            &[
                &[0xa0, 0x03, 0x02, 0x01, 0x02], // v3
                &der(0x02, &[&serial]),
                ECDSA_SHA256,
                &name,
                &validity,
                &name,
                &spki,
            ],
        );
        let sig = key
            .sign(&rng, &tbs)
            .expect("signing fails only without system randomness");
        let der = der(
            0x30,
            &[&tbs, ECDSA_SHA256, &der(0x03, &[&[0], sig.as_ref()])],
        );
        Certificate {
            key,
            der,
            expires_ms: expires
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64,
            #[cfg(test)]
            pkcs8: pkcs8.as_ref().to_vec(),
        }
    }

    pub fn expires_ms(&self) -> u64 {
        self.expires_ms
    }

    pub fn der(&self) -> &[u8] {
        &self.der
    }

    /// The SHA-256 fingerprint as in SDP (`AB:CD:…`).
    pub fn fingerprint(&self) -> String {
        hex(digest::digest(&digest::SHA256, &self.der).as_ref())
    }

    pub(crate) fn sign(&self, data: &[u8]) -> Vec<u8> {
        self.key
            .sign(&SystemRandom::new(), data)
            .expect("signing fails only without system randomness")
            .as_ref()
            .to_vec()
    }
}

/// `AB:CD:…`
pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 3);
    for b in bytes {
        if !out.is_empty() {
            out.push(':');
        }
        let _ = write!(out, "{b:02X}");
    }
    out
}

/// A certificate hash from an `a=fingerprint` line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fingerprint {
    pub algorithm: String,
    pub value: Vec<u8>,
}

fn hash_algorithm(name: &str) -> Option<&'static digest::Algorithm> {
    match name {
        "sha-1" => Some(&digest::SHA1_FOR_LEGACY_USE_ONLY),
        "sha-256" => Some(&digest::SHA256),
        "sha-384" => Some(&digest::SHA384),
        "sha-512" => Some(&digest::SHA512),
        _ => None,
    }
}

impl Fingerprint {
    /// `sha-256 AB:CD:…`; `None` unless the hash is known and complete.
    pub fn parse(text: &str) -> Option<Fingerprint> {
        let (algorithm, value) = text.trim().split_once(' ')?;
        let algorithm = algorithm.to_ascii_lowercase();
        let value = value
            .trim()
            .split(':')
            .map(|h| (h.len() == 2).then(|| u8::from_str_radix(h, 16).ok())?)
            .collect::<Option<Vec<u8>>>()?;
        (value.len() == hash_algorithm(&algorithm)?.output_len())
            .then_some(Fingerprint { algorithm, value })
    }

    fn matches(&self, der: &[u8]) -> bool {
        hash_algorithm(&self.algorithm)
            .is_some_and(|a| digest::digest(a, der).as_ref() == self.value)
    }
}

/// The certificate is one the description promised: it must match with the
/// strongest hash given (RFC 8122 §5).
pub(crate) fn certificate_matches(der: &[u8], fingerprints: &[Fingerprint]) -> bool {
    let Some(strongest) = fingerprints.iter().map(|f| f.value.len()).max() else {
        return false;
    };
    fingerprints
        .iter()
        .any(|f| f.value.len() == strongest && f.matches(der))
}

/// The peer's public key.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PeerKey {
    P256(Vec<u8>),
    P384(Vec<u8>),
    /// DER `RSAPublicKey`.
    Rsa(Vec<u8>),
}

/// One DER element: tag and contents.
fn element<'a>(r: &mut Reader<'a>) -> Option<(u8, &'a [u8])> {
    let tag = r.u8()?;
    let len = match r.u8()? {
        n @ 0..=127 => usize::from(n),
        0x81 => r.u8()?.into(),
        0x82 => r.u16()?.into(),
        0x83 => r.u24()? as usize,
        _ => return None,
    };
    Some((tag, r.take(len)?))
}

fn expect<'a>(r: &mut Reader<'a>, tag: u8) -> Option<&'a [u8]> {
    let (t, body) = element(r)?;
    (t == tag).then_some(body)
}

impl PeerKey {
    /// The subject public key of an X.509 certificate.
    pub fn from_certificate(der: &[u8]) -> Option<PeerKey> {
        let mut cert = Reader::new(expect(&mut Reader::new(der), 0x30)?);
        let mut tbs = Reader::new(expect(&mut cert, 0x30)?);
        let mut peek = tbs;
        if element(&mut peek)?.0 == 0xa0 {
            tbs = peek; // version
        }
        expect(&mut tbs, 0x02)?; // serial
        for _ in 0..4 {
            expect(&mut tbs, 0x30)?; // signature, issuer, validity, subject
        }
        let mut spki = Reader::new(expect(&mut tbs, 0x30)?);
        let mut algorithm = Reader::new(expect(&mut spki, 0x30)?);
        let (unused, key) = expect(&mut spki, 0x03)?.split_first()?;
        if *unused != 0 {
            return None;
        }
        let key = key.to_vec();
        match expect(&mut algorithm, 0x06)? {
            OID_RSA => Some(PeerKey::Rsa(key)),
            OID_EC => match expect(&mut algorithm, 0x06)? {
                OID_P256 => Some(PeerKey::P256(key)),
                OID_P384 => Some(PeerKey::P384(key)),
                _ => None,
            },
            _ => None,
        }
    }

    /// Check a TLS 1.2 signature made with SignatureScheme `scheme`.
    pub fn verify(&self, scheme: u16, message: &[u8], sig: &[u8]) -> bool {
        let (algorithm, key): (&'static dyn signature::VerificationAlgorithm, _) =
            match (self, scheme) {
                (PeerKey::P256(k), 0x0403) => (&signature::ECDSA_P256_SHA256_ASN1, k),
                (PeerKey::P256(k), 0x0503) => (&signature::ECDSA_P256_SHA384_ASN1, k),
                (PeerKey::P384(k), 0x0403) => (&signature::ECDSA_P384_SHA256_ASN1, k),
                (PeerKey::P384(k), 0x0503) => (&signature::ECDSA_P384_SHA384_ASN1, k),
                (PeerKey::Rsa(k), 0x0401) => (&signature::RSA_PKCS1_2048_8192_SHA256, k),
                (PeerKey::Rsa(k), 0x0501) => (&signature::RSA_PKCS1_2048_8192_SHA384, k),
                (PeerKey::Rsa(k), 0x0601) => (&signature::RSA_PKCS1_2048_8192_SHA512, k),
                (PeerKey::Rsa(k), 0x0804) => (&signature::RSA_PSS_2048_8192_SHA256, k),
                _ => return false,
            };
        UnparsedPublicKey::new(algorithm, key)
            .verify(message, sig)
            .is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn certificates_parse_and_match_their_fingerprint() {
        let cert = Certificate::generate(DEFAULT_LIFETIME);
        let key = PeerKey::from_certificate(cert.der()).unwrap();
        assert!(key.verify(0x0403, b"hello", &cert.sign(b"hello")));
        assert!(!key.verify(0x0403, b"other", &cert.sign(b"hello")));
        let good = Fingerprint::parse(&format!("sha-256 {}", cert.fingerprint())).unwrap();
        assert!(certificate_matches(cert.der(), std::slice::from_ref(&good)));
        // A weaker matching hash must not excuse a wrong strong one.
        let weak = Fingerprint {
            algorithm: "sha-1".into(),
            value: digest::digest(&digest::SHA1_FOR_LEGACY_USE_ONLY, cert.der())
                .as_ref()
                .to_vec(),
        };
        let mut wrong = good;
        wrong.value[0] ^= 1;
        assert!(certificate_matches(cert.der(), std::slice::from_ref(&weak)));
        assert!(!certificate_matches(cert.der(), &[weak, wrong]));
        assert!(!certificate_matches(cert.der(), &[]));
        for cut in 0..cert.der().len() {
            assert!(PeerKey::from_certificate(&cert.der()[..cut]).is_none());
        }
    }

    #[test]
    fn dates_are_civil() {
        let at = |s| der_time(UNIX_EPOCH + Duration::from_secs(s));
        assert_eq!(&at(951_782_400)[2..], b"000229000000Z");
        assert_eq!(&at(1_797_986_078)[2..], b"261223003438Z");
        assert_eq!(&at(2_524_608_000)[2..], b"20500101000000Z");
    }

    #[test]
    fn fingerprints_need_a_known_complete_hash() {
        assert!(Fingerprint::parse("sha-256 AA:BB").is_none());
        assert!(Fingerprint::parse("md2 AA").is_none());
        assert!(Fingerprint::parse(&format!("SHA-1 {}", ["0a"; 20].join(":"))).is_some());
    }
}
