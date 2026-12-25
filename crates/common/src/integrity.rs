//! Subresource Integrity (W3C SRI): what an `integrity` attribute asks of a
//! response, with Chromium's console messages.

use crate::Url;
use crate::csp::Digest;
use crate::net::{Destination, Tainting};

/// Bytes of notes on one attribute, about.
const MAX_NOTES: usize = 1 << 16;

/// A parsed `integrity` attribute that names something to check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Integrity {
    digests: Vec<Digest>,
    /// It names a signing key (`ed25519-…`). Lumen checks no signatures, so
    /// nothing passes.
    signed: bool,
}

impl Integrity {
    /// The metadata in `attr` and what is wrong with it. `None`: nothing in
    /// it is known, the response is not checked.
    pub fn parse(attr: &str) -> (Option<Integrity>, Vec<String>) {
        let mut found = Integrity {
            digests: Vec::new(),
            signed: false,
        };
        let mut notes = Vec::new();
        // Every note names the whole attribute: a long one gets few.
        let mut room = MAX_NOTES;
        let mut note = |text: std::fmt::Arguments<'_>| {
            if room > 0 {
                let text = text.to_string();
                room = room.saturating_sub(text.len());
                notes.push(text);
            }
        };
        for token in attr.split_ascii_whitespace() {
            let mut parts = token.split('?');
            let expression = parts.next().unwrap_or("");
            let (name, value) = expression.split_once('-').unwrap_or((expression, ""));
            if !matches!(name, "sha256" | "sha384" | "sha512" | "ed25519") {
                note(format_args!(
                    "Error parsing 'integrity' attribute ('{attr}'). The specified hash algorithm must be one of 'sha256', 'sha384', 'sha512', or 'ed25519'."
                ));
                continue;
            }
            let digest = Digest::parse(expression);
            if digest.is_none() && (name != "ed25519" || value.is_empty()) {
                note(format_args!(
                    "Error parsing 'integrity' attribute ('{attr}'). The digest must be a valid, base64-encoded value."
                ));
                continue;
            }
            for option in parts {
                note(format_args!(
                    "Ignoring unrecognized 'integrity' attribute option '{option}'."
                ));
            }
            match digest {
                Some(digest) => found.digests.push(digest),
                None => found.signed = true,
            }
        }
        let some = found.signed || !found.digests.is_empty();
        (some.then_some(found), notes)
    }

    /// Every digest it names (a content security policy may know them).
    pub fn digests(&self) -> &[Digest] {
        &self.digests
    }

    /// Whether the response to the request for `url` may be used; `Err` is
    /// for the console.
    pub fn check(
        &self,
        url: &Url,
        destination: Destination,
        tainting: Tainting,
        body: &[u8],
    ) -> Result<(), String> {
        if tainting.is_opaque() {
            // (Whether it matches would tell about another origin's file.)
            let why = if destination == Destination::Other {
                "but the response is not eligible for integrity validation."
            } else {
                "but the resource requires the request to be CORS enabled to check the integrity, and it is not. The resource has been blocked because the integrity cannot be enforced."
            };
            return Err(format!(
                "Subresource Integrity: The resource '{url}' has an integrity attribute, {why}"
            ));
        }
        if self.signed {
            return Err(format!(
                "Subresource Integrity: The resource '{url}' must be signed with a key of its 'integrity' attribute, which is not supported. The resource has been blocked."
            ));
        }
        // Only the strongest algorithm counts.
        let bits = self.digests.iter().map(Digest::bits).max().unwrap_or(256);
        let computed = Digest::compute(bits, body);
        if self.digests.contains(&computed) {
            return Ok(());
        }
        Err(format!(
            "Failed to find a valid digest in the 'integrity' attribute for resource '{url}' with computed SHA-{bits} integrity '{}'. The resource has been blocked.",
            computed.base64()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BODY: &[u8] = b"alert(1)";

    fn token(bits: u16, body: &[u8]) -> String {
        format!("sha{bits}-{}", Digest::compute(bits, body).base64())
    }

    /// Whether `BODY` may run for this attribute.
    fn runs(attr: &str, tainting: Tainting) -> bool {
        let url = Url::parse("https://a.test/x.js").unwrap();
        Integrity::parse(attr)
            .0
            .is_none_or(|i| i.check(&url, Destination::Script, tainting, BODY).is_ok())
    }

    #[test]
    fn the_strongest_algorithm_decides() {
        let good = |bits| token(bits, BODY);
        let bad = |bits| token(bits, b"else");
        for (attr, want) in [
            (good(256), true),
            (bad(256), false),
            (format!("{} {}", good(256), bad(512)), false),
            (format!("{} {}", bad(256), good(384)), true),
            (format!("{}\n{}", bad(512), good(512)), true),
            (format!("{}?ct=x", good(256)), true),
            (format!("{}?ct=x", bad(256)), false),
            (good(384).replace('+', "-").replace('/', "_"), true),
            // Nothing known: nothing to check.
            (String::new(), true),
            ("md5-abcd".to_owned(), true),
            ("sha256-!!!".to_owned(), true),
            (bad(256).replace("sha", "SHA"), true),
            (format!("md5-abcd {}", bad(256)), false),
            // A digest of the wrong length matches nothing.
            ("sha256-abcd".to_owned(), false),
            ("ed25519-abcd".to_owned(), false),
        ] {
            assert_eq!(runs(&attr, Tainting::Basic), want, "{attr}");
        }
    }

    #[test]
    fn opaque_responses_fail_whatever_they_hold() {
        let good = token(256, BODY);
        assert!(runs(&good, Tainting::Cors));
        assert!(!runs(&good, Tainting::Opaque));
        assert!(runs("md5-abcd", Tainting::Opaque));
    }
}
