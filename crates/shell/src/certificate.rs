//! What a site's certificate says (`about:certificate?host=…`, from the site
//! information): whose it is, who vouches for it, how long, for which names,
//! and its fingerprints, for each certificate up to the one Lumen trusts.

use std::fmt::Write as _;

use lumen_common::sha2::sha256;

use crate::internal::{esc, pct_encode};

pub const CERTIFICATE_URL: &str = "about:certificate";

/// Names of a site shown at most.
const MAX_NAMES: usize = 200;

/// Reads one DER value after the other.
#[derive(Clone, Copy)]
struct Der<'a>(&'a [u8]);

impl<'a> Der<'a> {
    /// The next value: its tag and content.
    fn next(&mut self) -> Option<(u8, &'a [u8])> {
        let (&tag, rest) = self.0.split_first()?;
        let (&first, rest) = rest.split_first()?;
        let (len, rest) = if first < 0x80 {
            (usize::from(first), rest)
        } else {
            let n = usize::from(first & 0x7f);
            if n == 0 || n > 4 || rest.len() < n {
                return None;
            }
            let len = rest[..n].iter().fold(0, |a, &b| a << 8 | usize::from(b));
            (len, &rest[n..])
        };
        if rest.len() < len {
            return None;
        }
        let (content, rest) = rest.split_at(len);
        self.0 = rest;
        Some((tag, content))
    }

    fn of(&mut self, tag: u8) -> Option<Der<'a>> {
        self.next().filter(|v| v.0 == tag).map(|v| Der(v.1))
    }

    fn peek(&self) -> Option<u8> {
        self.0.first().copied()
    }
}

const SEQUENCE: u8 = 0x30;
const SET: u8 = 0x31;
const OID: u8 = 0x06;

#[derive(Debug, Default, PartialEq)]
pub struct Certificate {
    /// What a name says, in its order: ("Common name", "example.com").
    pub subject: Vec<(&'static str, String)>,
    pub issuer: Vec<(&'static str, String)>,
    pub serial: String,
    pub from: String,
    pub until: String,
    pub names: Vec<String>,
    pub key: String,
    pub signature: &'static str,
}

fn name(mut der: Der<'_>) -> Option<Vec<(&'static str, String)>> {
    let mut out = Vec::new();
    while let Some(mut set) = der.of(SET) {
        while let Some(mut pair) = set.of(SEQUENCE) {
            let kind = pair.of(OID)?.0;
            let (tag, value) = pair.next()?;
            let label = match kind {
                [0x55, 4, 3] => "Common name",
                [0x55, 4, 6] => "Country",
                [0x55, 4, 7] => "Locality",
                [0x55, 4, 8] => "State",
                [0x55, 4, 10] => "Organization",
                [0x55, 4, 11] => "Organizational unit",
                _ => continue,
            };
            let value = match tag {
                // BMPString; T61String is read as Latin-1.
                0x1e => {
                    let units: Vec<u16> = value
                        .chunks_exact(2)
                        .map(|c| u16::from_be_bytes([c[0], c[1]]))
                        .collect();
                    String::from_utf16_lossy(&units)
                }
                0x14 => value.iter().map(|&b| char::from(b)).collect(),
                _ => String::from_utf8_lossy(value).into_owned(),
            };
            out.push((label, value));
        }
    }
    Some(out)
}

/// `UTCTime`/`GeneralizedTime` as `2026-03-01 12:30:00 UTC`.
fn time((tag, value): (u8, &[u8])) -> Option<String> {
    let s = std::str::from_utf8(value).ok()?.strip_suffix('Z')?;
    if !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (year, rest) = match (tag, s.len()) {
        (0x17, 12) => {
            let yy = &s[..2];
            let century = if yy < "50" { "20" } else { "19" };
            (format!("{century}{yy}"), &s[2..])
        }
        (0x18, 14) => (s[..4].to_owned(), &s[4..]),
        _ => return None,
    };
    let p = |i: usize| &rest[i..i + 2];
    Some(format!(
        "{year}-{}-{} {}:{}:{} UTC",
        p(0),
        p(2),
        p(4),
        p(6),
        p(8)
    ))
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 3);
    for (i, b) in bytes.iter().enumerate() {
        let _ = write!(out, "{}{b:02X}", if i > 0 { ":" } else { "" });
    }
    out
}

/// `SubjectPublicKeyInfo` in words.
fn key(mut info: Der<'_>) -> Option<String> {
    let mut algorithm = info.of(SEQUENCE)?;
    let bits = info.of(0x03)?.0.get(1..)?;
    Some(match algorithm.of(OID)?.0 {
        // rsaEncryption
        [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 1, 1, 1] => {
            let modulus = Der(bits).of(SEQUENCE)?.of(0x02)?.0;
            let zeros = modulus.iter().take_while(|&&b| b == 0).count();
            format!("RSA, {} bits", (modulus.len() - zeros) * 8)
        }
        // id-ecPublicKey
        [0x2a, 0x86, 0x48, 0xce, 0x3d, 2, 1] => match algorithm.of(OID)?.0 {
            [0x2a, 0x86, 0x48, 0xce, 0x3d, 3, 1, 7] => "Elliptic curve P-256".to_owned(),
            [0x2b, 0x81, 4, 0, 0x22] => "Elliptic curve P-384".to_owned(),
            [0x2b, 0x81, 4, 0, 0x23] => "Elliptic curve P-521".to_owned(),
            _ => "Elliptic curve".to_owned(),
        },
        [0x2b, 0x65, 0x70] => "Ed25519".to_owned(),
        _ => "Unknown".to_owned(),
    })
}

fn signature(oid: &[u8]) -> &'static str {
    match oid {
        [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 1, 1, 5] => "SHA-1 with RSA",
        [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 1, 1, 10] => "RSA-PSS",
        [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 1, 1, 11] => "SHA-256 with RSA",
        [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 1, 1, 12] => "SHA-384 with RSA",
        [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 1, 1, 13] => "SHA-512 with RSA",
        [0x2a, 0x86, 0x48, 0xce, 0x3d, 4, 3, 2] => "ECDSA with SHA-256",
        [0x2a, 0x86, 0x48, 0xce, 0x3d, 4, 3, 3] => "ECDSA with SHA-384",
        [0x2a, 0x86, 0x48, 0xce, 0x3d, 4, 3, 4] => "ECDSA with SHA-512",
        [0x2b, 0x65, 0x70] => "Ed25519",
        _ => "Unknown",
    }
}

/// The DNS names and addresses of a `SubjectAltName` value.
fn alt_names(value: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    let Some(mut names) = Der(value).of(SEQUENCE) else {
        return out;
    };
    while let Some((tag, value)) = names.next() {
        match (tag, value.len()) {
            (0x82, _) => out.push(String::from_utf8_lossy(value).into_owned()),
            (0x87, 4) => {
                let ip: [u8; 4] = value.try_into().expect("four bytes");
                out.push(std::net::Ipv4Addr::from(ip).to_string());
            }
            (0x87, 16) => {
                let ip: [u8; 16] = value.try_into().expect("sixteen bytes");
                out.push(std::net::Ipv6Addr::from(ip).to_string());
            }
            _ => {}
        }
    }
    out
}

impl Certificate {
    /// Read an X.509 certificate.
    pub fn read(der: &[u8]) -> Option<Certificate> {
        let mut whole = Der(der).of(SEQUENCE)?;
        let mut tbs = whole.of(SEQUENCE)?;
        let signed = whole.of(SEQUENCE)?.of(OID)?.0;
        if tbs.peek() == Some(0xa0) {
            tbs.next()?;
        }
        let serial = tbs.of(0x02)?.0;
        tbs.of(SEQUENCE)?;
        let issuer = name(tbs.of(SEQUENCE)?)?;
        let mut validity = tbs.of(SEQUENCE)?;
        let from = time(validity.next()?)?;
        let until = time(validity.next()?)?;
        let subject = name(tbs.of(SEQUENCE)?)?;
        let key = key(tbs.of(SEQUENCE)?)?;
        let mut names = Vec::new();
        while let Some((tag, value)) = tbs.next() {
            let Some(mut extensions) = (tag == 0xa3).then(|| Der(value).of(SEQUENCE)).flatten()
            else {
                continue;
            };
            while let Some(mut extension) = extensions.of(SEQUENCE) {
                let kind = extension.of(OID)?.0;
                if extension.peek() == Some(0x01) {
                    extension.next()?;
                }
                if kind == [0x55, 0x1d, 0x11] {
                    names = alt_names(extension.of(0x04)?.0);
                }
            }
        }
        Some(Certificate {
            subject,
            issuer,
            serial: hex(serial),
            from,
            until,
            names,
            key,
            signature: signature(signed),
        })
    }

    /// What people call the one described by `name`.
    fn short<'a>(name: &'a [(&'static str, String)]) -> &'a str {
        ["Common name", "Organization", "Organizational unit"]
            .iter()
            .find_map(|want| name.iter().find(|(l, _)| l == want))
            .map_or("Unnamed", |(_, v)| v)
    }
}

/// The address of the page about `host`'s certificate.
pub fn page_url(host: &str) -> String {
    format!("{CERTIFICATE_URL}?host={}", pct_encode(host))
}

/// The page about the certificates `host` showed (its own first).
pub fn body(host: &str, shown: Option<&lumen_net::ShownCertificate>) -> String {
    let mut html = format!("<h1>Certificate of {}</h1>", esc(host));
    let Some(shown) = shown else {
        html.push_str("<p class=\"muted\">Lumen has not connected to this site yet.</p>");
        return html;
    };
    if let Some(problem) = shown.problem {
        let _ = write!(
            html,
            "<p>This certificate does not prove that the site is {}. ({})</p>",
            esc(host),
            problem.as_str()
        );
    }
    for (i, der) in shown.chain.iter().enumerate() {
        let Some(cert) = Certificate::read(der) else {
            continue;
        };
        let _ = write!(
            html,
            "<section><h2>{}</h2><table>",
            esc(Certificate::short(&cert.subject))
        );
        let mut row = |label: &str, value: &str| {
            if !value.is_empty() {
                let _ = write!(
                    html,
                    "<tr><td class=\"muted\">{label}</td>\
                     <td style=\"overflow-wrap:anywhere\">{value}</td></tr>"
                );
            }
        };
        let lines = |name: &[(&'static str, String)]| {
            let lines: Vec<String> = name
                .iter()
                .map(|(label, value)| {
                    format!("{} <span class=\"muted small\">{label}</span>", esc(value))
                })
                .collect();
            lines.join("<br>")
        };
        row("Issued to", &lines(&cert.subject));
        row("Issued by", &lines(&cert.issuer));
        row("Valid from", &cert.from);
        row("Valid until", &cert.until);
        if i == 0 {
            let more = cert.names.len().saturating_sub(MAX_NAMES);
            let shown: Vec<String> = cert.names.iter().take(MAX_NAMES).map(|n| esc(n)).collect();
            let mut names = shown.join("<br>");
            if more > 0 {
                let _ = write!(names, "<br>and {more} more");
            }
            row("Names", &names);
        }
        row("Public key", &cert.key);
        row("Signature", cert.signature);
        row("Serial number", &cert.serial);
        row("SHA-256 fingerprint", &hex(&sha256(der)));
        html.push_str("</table></section>");
    }
    html
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEAF: &[u8] = include_bytes!("../../net/src/testdata/h2-leaf.der");

    #[test]
    fn a_certificate_is_read_and_a_damaged_one_does_no_harm() {
        let cert = Certificate::read(LEAF).expect("a certificate");
        assert!(!cert.names.is_empty() && cert.until > cert.from, "{cert:?}");
        assert_eq!(hex(&[0, 0xab]), "00:AB");
        for i in 0..LEAF.len() {
            let _ = Certificate::read(&LEAF[..i]);
            let mut damaged = LEAF.to_vec();
            damaged[i] ^= 0xff;
            let _ = Certificate::read(&damaged);
        }
    }
}
