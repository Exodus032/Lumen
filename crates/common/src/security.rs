//! What a document may do because of who it is: its origin, the sandbox of
//! its frame and its permissions policy. The page sets [`DocSecurity`] on
//! every document it loads; script, storage and network checks ask
//! [`Document::origin`](crate::dom::Document::origin) instead of deriving
//! an origin from the document's URL.

use std::sync::Arc;

use url::{Origin, Url};

use crate::csp::{Csp, Directive};
use crate::permissions::PermissionName;

/// Who a loaded document is ([`crate::dom::Document::security`]).
#[derive(Clone, Debug)]
pub struct DocSecurity {
    /// Tuple, or opaque with an identity: clones of one opaque origin are
    /// equal, two documents' own opaque origins never are.
    pub origin: Origin,
    pub sandbox: Sandbox,
    pub policy: PermissionsPolicy,
    /// `crossOriginIsolated`: it may share memory with its workers.
    pub isolated: bool,
    /// The origins of the documents around it, its parent's first
    /// (`location.ancestorOrigins`).
    pub ancestors: Vec<Origin>,
    /// As [`Source::secure`](crate::net::Source::secure).
    pub secure: bool,
}

impl DocSecurity {
    /// Of an ordinary top-level document at `url`.
    pub fn of_url(url: &Url) -> DocSecurity {
        let origin = url.origin();
        DocSecurity {
            policy: PermissionsPolicy::top_level(&origin, None),
            sandbox: Sandbox::NONE,
            origin,
            isolated: false,
            ancestors: Vec::new(),
            secure: url.scheme() == "https",
        }
    }
}

/// Parse a serialized origin; anything that is not a tuple origin
/// (`"null"`) becomes a fresh opaque one, equal to nothing else.
pub fn parse_origin(s: &str) -> Origin {
    Url::parse(s).map_or_else(|_| Origin::new_opaque(), |u| u.origin())
}

/// The restrictions of a sandboxed frame (`<iframe sandbox>`): a set bit is
/// a missing `allow-*` token. A frame adds its element's restrictions to
/// its parent document's; windows it opens keep them unless
/// `allow-popups-to-escape-sandbox`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Sandbox(u16);

impl Sandbox {
    /// Not sandboxed.
    pub const NONE: Sandbox = Sandbox(0);
    /// No `allow-same-origin`: opaque origin.
    pub const ORIGIN: Sandbox = Sandbox(1);
    /// No `allow-scripts`.
    pub const SCRIPTS: Sandbox = Sandbox(1 << 1);
    /// No `allow-forms`.
    pub const FORMS: Sandbox = Sandbox(1 << 2);
    /// No `allow-popups`.
    pub const POPUPS: Sandbox = Sandbox(1 << 3);
    /// No `allow-popups-to-escape-sandbox`: windows opened from the frame
    /// are sandboxed like it.
    pub const POPUPS_INHERIT: Sandbox = Sandbox(1 << 4);
    /// No `allow-downloads`.
    pub const DOWNLOADS: Sandbox = Sandbox(1 << 5);
    /// No `allow-top-navigation`.
    pub const TOP_NAVIGATION: Sandbox = Sandbox(1 << 6);
    /// Neither `allow-top-navigation-by-user-activation` nor the former.
    pub const TOP_NAVIGATION_BY_USER: Sandbox = Sandbox(1 << 7);
    /// No `allow-modals`.
    pub const MODALS: Sandbox = Sandbox(1 << 8);
    /// None of `allow-popups`, `allow-top-navigation` and
    /// `allow-top-navigation-to-custom-protocols`: it opens no other program
    /// ([`crate::external`]).
    pub const PROGRAMS: Sandbox = Sandbox(1 << 10);
    /// No `allow-pointer-lock`.
    pub const POINTER_LOCK: Sandbox = Sandbox(1 << 9);

    /// The restrictions of a `sandbox` attribute value.
    pub fn parse(attr: &str) -> Sandbox {
        let mut bits = 0b111_1111_1111;
        for token in attr.split_ascii_whitespace() {
            let allowed = match token.to_ascii_lowercase().as_str() {
                "allow-same-origin" => Sandbox::ORIGIN,
                "allow-scripts" => Sandbox::SCRIPTS,
                "allow-forms" => Sandbox::FORMS,
                "allow-popups" => Sandbox::POPUPS | Sandbox::PROGRAMS,
                "allow-popups-to-escape-sandbox" => Sandbox::POPUPS_INHERIT,
                "allow-downloads" => Sandbox::DOWNLOADS,
                "allow-top-navigation" => {
                    Sandbox::TOP_NAVIGATION | Sandbox::TOP_NAVIGATION_BY_USER | Sandbox::PROGRAMS
                }
                "allow-top-navigation-to-custom-protocols" => Sandbox::PROGRAMS,
                "allow-top-navigation-by-user-activation" => Sandbox::TOP_NAVIGATION_BY_USER,
                "allow-modals" => Sandbox::MODALS,
                "allow-pointer-lock" => Sandbox::POINTER_LOCK,
                _ => Sandbox::NONE,
            };
            bits &= !allowed.0;
        }
        Sandbox(bits)
    }

    /// The restrictions of a window opened from a document with these.
    pub fn of_opened(self) -> Sandbox {
        if self.contains(Sandbox::POPUPS_INHERIT) {
            self
        } else {
            Sandbox::NONE
        }
    }

    /// For storage: [`Self::from_bits`] reads it.
    pub fn bits(self) -> u16 {
        self.0
    }

    pub fn from_bits(bits: u16) -> Sandbox {
        Sandbox(bits & Sandbox::parse("").0)
    }

    /// Whether every restriction of `other` is set.
    pub fn contains(self, other: Sandbox) -> bool {
        self.0 & other.0 == other.0
    }
}

/// Console message of a download refused for [`Sandbox::DOWNLOADS`].
pub const DOWNLOAD_SANDBOXED: &str = "Download is disallowed. The frame initiating or instantiating the download is sandboxed, but the flag ‘allow-downloads’ is not set. See https://www.chromestatus.com/feature/5706745674465280 for more details.";

impl std::ops::BitOr for Sandbox {
    type Output = Sandbox;

    fn bitor(self, other: Sandbox) -> Sandbox {
        Sandbox(self.0 | other.0)
    }
}

/// The policy-controlled features Lumen has. Chrome's default allowlist is
/// `self` for all but [`UNLOAD`] and those for [`EVERYONE`]: a frame gets one
/// when its parent document has it and the frame is same-origin with the
/// parent or the `allow` attribute names its origin.
const FEATURES: [&str; 16] = [
    "geolocation",
    "camera",
    "microphone",
    "clipboard-read",
    "speaker-selection",
    "display-capture",
    "encrypted-media",
    "fullscreen",
    "picture-in-picture",
    UNLOAD,
    "autoplay",
    "clipboard-write",
    "gamepad",
    "midi",
    "storage-access",
    "sync-xhr",
];

/// Features whose default allowlist is everyone.
const EVERYONE: [&str; 4] = [
    "picture-in-picture",
    "gamepad",
    "storage-access",
    "sync-xhr",
];

/// `unload` events, which Chrome is taking away: the default allowlist is
/// empty, only the `Permissions-Policy` header (and `allow`, in a frame) gives
/// them back.
pub const UNLOAD: &str = "unload";

/// An origin list of the `allow` attribute or the `Permissions-Policy`
/// header.
#[derive(Clone, Debug, Default)]
pub struct Allowlist {
    pub any: bool,
    pub origins: Vec<Origin>,
}

impl Allowlist {
    fn matches(&self, origin: &Origin) -> bool {
        self.any || self.origins.contains(origin)
    }
}

/// A document's permissions policy: which features it has, and whom it may
/// pass them on to.
#[derive(Clone, Debug)]
pub struct PermissionsPolicy {
    /// One flag per [`FEATURES`] entry.
    enabled: [bool; FEATURES.len()],
    /// The response header's lists; `None` = not named there.
    declared: [Option<Allowlist>; FEATURES.len()],
    /// The top-level document's origin: a frame's requests are made, and
    /// granted, in its name.
    top: Origin,
}

impl PermissionsPolicy {
    /// The policy of a top-level document of `origin` whose
    /// `Permissions-Policy` response header is `header`.
    pub fn top_level(origin: &Origin, header: Option<&str>) -> PermissionsPolicy {
        let enabled = [true; FEATURES.len()];
        let mut policy = PermissionsPolicy::declare(enabled, origin, origin.clone(), header);
        for (i, name) in FEATURES.iter().enumerate() {
            policy.enabled[i] &= *name != UNLOAD || policy.declared[i].is_some();
        }
        policy
    }

    /// Apply the document's own response header to what it inherited.
    fn declare(
        mut enabled: [bool; FEATURES.len()],
        origin: &Origin,
        top: Origin,
        header: Option<&str>,
    ) -> PermissionsPolicy {
        let declared = header.map_or_else(Default::default, |h| parse_header(h, origin));
        for (on, list) in enabled.iter_mut().zip(&declared) {
            *on &= list.as_ref().is_none_or(|l| l.matches(origin));
        }
        PermissionsPolicy {
            enabled,
            declared,
            top,
        }
    }

    /// All of it, feature by feature, for another process.
    pub fn parts(&self) -> (Vec<bool>, Vec<Option<Allowlist>>, Origin) {
        (
            self.enabled.to_vec(),
            self.declared.to_vec(),
            self.top.clone(),
        )
    }

    /// From [`Self::parts`]; `None`: not as many features as there are.
    pub fn from_parts(
        enabled: Vec<bool>,
        declared: Vec<Option<Allowlist>>,
        top: Origin,
    ) -> Option<PermissionsPolicy> {
        Some(PermissionsPolicy {
            enabled: enabled.try_into().ok()?,
            declared: declared.try_into().ok()?,
            top,
        })
    }

    /// The top-level document's origin.
    pub fn top(&self) -> &Origin {
        &self.top
    }

    /// Whether the document has the policy-controlled feature `name`
    /// (`None`: not controlled by the policy).
    pub fn allows(&self, name: PermissionName) -> Option<bool> {
        self.allows_feature(name.as_str())
    }

    /// Every feature with whom the document of `origin` may use it for (`*`:
    /// everyone; nobody without it), as `document.featurePolicy` tells.
    pub fn allowlists(&self, origin: &Origin) -> Vec<(&'static str, Vec<String>)> {
        let all = FEATURES.iter().zip(self.enabled).zip(&self.declared);
        all.map(|((&name, enabled), declared)| {
            let list = match declared {
                _ if !enabled => Vec::new(),
                Some(list) if !list.any => list
                    .origins
                    .iter()
                    .map(|o| o.ascii_serialization())
                    .collect(),
                None if !EVERYONE.contains(&name) => vec![origin.ascii_serialization()],
                _ => vec!["*".to_owned()],
            };
            (name, list)
        })
        .collect()
    }

    /// The same for a feature that is no permission.
    pub fn allows_feature(&self, name: &str) -> Option<bool> {
        Some(self.enabled[feature(name)?])
    }
}

/// What a frame's documents inherit from the document and `<iframe>` they
/// are in.
#[derive(Clone, Debug)]
pub struct FrameContainer {
    /// The parent document.
    pub parent: DocSecurity,
    /// The frame's sandbox: the element's with the parent document's.
    pub sandbox: Sandbox,
    /// The `allow` attribute.
    pub allow: Option<String>,
    /// The parent document's content security policies, for the frame's
    /// documents without a response of their own.
    pub csp: Option<Arc<Csp>>,
    /// Which of their directives decides what the frame may show:
    /// `frame-src`, `object-src` for `<object>` and `<embed>`.
    pub directive: Directive,
    /// The origin of the URL the element names (`'src'` in `allow`); the
    /// parent's for `about:blank` and `srcdoc`.
    pub src: Origin,
}

impl FrameContainer {
    /// The policy of a document of `origin` loaded from `url` in the frame,
    /// with the response's `Permissions-Policy` header.
    pub fn policy(&self, origin: &Origin, url: &Url, header: Option<&str>) -> PermissionsPolicy {
        let parent = &self.parent;
        let allow = self
            .allow
            .as_deref()
            .map_or_else(Default::default, |a| self.parse_allow(a, origin, url));
        let enabled = std::array::from_fn(|i| {
            parent.policy.enabled[i]
                && parent.policy.declared[i]
                    .as_ref()
                    .is_none_or(|l| l.matches(origin))
                && match &allow[i] {
                    Some(list) => list.matches(origin),
                    None => {
                        EVERYONE.contains(&FEATURES[i])
                            || FEATURES[i] != UNLOAD && *origin == parent.origin
                    }
                }
        });
        PermissionsPolicy::declare(enabled, origin, parent.policy.top.clone(), header)
    }

    /// [`PermissionsPolicy::allowlists`] of the frame, as far as its element
    /// tells.
    pub fn allowlists(&self, url: &Url) -> Vec<(&'static str, Vec<String>)> {
        let allow = self.allow.as_deref();
        let allow = allow.map_or_else(Default::default, |a| self.parse_allow(a, &self.src, url));
        let mut lists = self.policy(&self.src, url, None).allowlists(&self.src);
        for ((_, list), allow) in lists.iter_mut().zip(allow) {
            if allow.is_some() && !list.is_empty() {
                *list = vec![self.src.ascii_serialization()];
            }
        }
        lists
    }

    /// The `allow` attribute's lists (`camera; geolocation 'self' https://b`).
    fn parse_allow(
        &self,
        allow: &str,
        origin: &Origin,
        url: &Url,
    ) -> [Option<Allowlist>; FEATURES.len()] {
        let mut out: [Option<Allowlist>; FEATURES.len()] = Default::default();
        for directive in allow.split([';', ',']) {
            let mut tokens = directive.split_ascii_whitespace();
            let Some(i) = tokens.next().and_then(feature) else {
                continue;
            };
            let mut list = Allowlist::default();
            let mut listed = false;
            // A sandboxed document is what `'src'` names, although its
            // origin is opaque.
            let src = if !origin.is_tuple() && url.origin() == self.src {
                origin
            } else {
                &self.src
            };
            for token in tokens {
                listed = true;
                match token {
                    "*" => list.any = true,
                    "'self'" => list.origins.push(self.parent.origin.clone()),
                    "'src'" => list.origins.push(src.clone()),
                    "'none'" => {}
                    other => list.origins.push(parse_origin(other)),
                }
            }
            if !listed {
                list.origins.push(src.clone());
            }
            out[i].get_or_insert(list);
        }
        out
    }
}

fn feature(name: &str) -> Option<usize> {
    FEATURES.iter().position(|&f| f == name)
}

/// A `Permissions-Policy` header of a document of `origin`:
/// `geolocation=(self "https://b.example"), camera=(), microphone=*`.
fn parse_header(header: &str, origin: &Origin) -> [Option<Allowlist>; FEATURES.len()] {
    let mut out: [Option<Allowlist>; FEATURES.len()] = Default::default();
    for member in header.split(',') {
        let Some((name, value)) = member.split_once('=') else {
            continue;
        };
        let Some(i) = feature(name.trim()) else {
            continue;
        };
        let value = value.trim();
        let inner = match value.strip_prefix('(') {
            Some(rest) => rest.split(')').next().unwrap_or(""),
            // A single item; its parameters do not matter.
            None => value.split(';').next().unwrap_or(""),
        };
        let mut list = Allowlist::default();
        for token in inner.split_ascii_whitespace() {
            match token {
                "*" => list.any = true,
                "self" => list.origins.push(origin.clone()),
                quoted => list.origins.push(parse_origin(quoted.trim_matches('"'))),
            }
        }
        // (The last member of a dictionary wins.)
        out[i] = Some(list);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sandbox_tokens() {
        let all = Sandbox::parse("");
        assert!(all.contains(Sandbox::ORIGIN | Sandbox::SCRIPTS | Sandbox::FORMS));
        let s = Sandbox::parse(" Allow-Scripts allow-same-origin\nunknown ");
        assert!(!s.contains(Sandbox::SCRIPTS) && !s.contains(Sandbox::ORIGIN));
        assert!(s.contains(Sandbox::POPUPS | Sandbox::POPUPS_INHERIT));
        let top = Sandbox::TOP_NAVIGATION | Sandbox::TOP_NAVIGATION_BY_USER;
        assert!(s.contains(top | Sandbox::MODALS));
        assert!(!Sandbox::parse("allow-top-navigation").contains(Sandbox::TOP_NAVIGATION_BY_USER));
        let by_user = Sandbox::parse("allow-top-navigation-by-user-activation");
        assert!(by_user.contains(Sandbox::TOP_NAVIGATION) && !by_user.contains(top));
        assert_eq!(Sandbox::from_bits(all.bits()), all);
        // A nested frame cannot give itself what its parent lacks.
        assert!((s | all).contains(Sandbox::ORIGIN));
    }

    /// Chromium 159: `unload` fires only where a header, and in a frame also
    /// `allow`, asks for it.
    #[test]
    fn unload_is_off_unless_asked_for() {
        let url = Url::parse("https://a.test/").unwrap();
        let origin = url.origin();
        let top = |header| DocSecurity {
            origin: origin.clone(),
            sandbox: Sandbox::NONE,
            policy: PermissionsPolicy::top_level(&origin, header),
            isolated: false,
            ancestors: Vec::new(),
            secure: false,
        };
        let has = |p: &PermissionsPolicy| p.allows_feature(UNLOAD).unwrap();
        assert!(!has(&top(None).policy) && !has(&top(Some("unload=()")).policy));
        assert!(has(&top(Some("unload=(self)")).policy));
        let framed = |header, allow: Option<&str>| {
            let container = FrameContainer {
                parent: top(header),
                sandbox: Sandbox::NONE,
                allow: allow.map(str::to_owned),
                csp: None,
                directive: Directive::FrameSrc,
                src: origin.clone(),
            };
            has(&container.policy(&origin, &url, Some("unload=*")))
        };
        assert!(framed(Some("unload=*"), Some("unload *")));
        assert!(!framed(Some("unload=*"), None) && !framed(None, Some("unload *")));
        assert_eq!(top(None).policy.allows_feature("camera"), Some(true));
    }

    #[test]
    fn opaque_origins_have_an_identity() {
        let a = parse_origin("null");
        assert_eq!(a, a.clone());
        assert_ne!(a, parse_origin("null"));
        assert_eq!(
            parse_origin("https://a.test"),
            parse_origin("https://A.test:443/x")
        );
    }
}
