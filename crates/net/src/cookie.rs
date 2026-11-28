//! A cookie handed to the jar by the importer, with the attributes to
//! re-install it.
//!
//! Browsers store `(host, path, name, value, expiry, secure, http_only)`; the
//! jar wants a `Set-Cookie` line plus the origin it belongs to. A leading
//! `.` in the host means the cookie was valid for subdomains (a `Domain`
//! attribute, not host-only).

use lumen_common::Url;

/// One imported cookie.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CookieIn {
    /// Host, without the leading dot of a domain cookie.
    pub domain: String,
    /// `true` when the original cookie carried a `Domain` attribute.
    pub domain_suffixed: bool,
    pub path: String,
    pub name: String,
    pub value: String,
    /// Unix seconds; `None` = session cookie.
    pub expires: Option<u64>,
    pub secure: bool,
    pub http_only: bool,
}

impl CookieIn {
    /// The URL the cookie was set from (scheme, host, path).
    pub fn base_uri(&self) -> Option<Url> {
        let scheme = if self.secure { "https" } else { "http" };
        Url::parse(&format!("{scheme}://{}{}", self.domain, self.path)).ok()
    }

    /// `Set-Cookie` attributes re-creating the stored scope and lifetime.
    pub fn set_cookie_attributes(&self) -> Vec<String> {
        let mut out = vec![format!("; Path={}", self.path)];
        if self.domain_suffixed {
            out.push(format!("; Domain={}", self.domain));
        }
        if let Some(expires) = self.expires {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            if expires > now {
                out.push(format!("; Max-Age={}", expires - now));
            }
        }
        if self.secure {
            out.push("; Secure".to_owned());
        }
        if self.http_only {
            out.push("; HttpOnly".to_owned());
        }
        out
    }
}
