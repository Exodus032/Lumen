//! Content Security Policy Level 3, as Chrome implements it: parsing,
//! matching and the violations.
//!
//! A document or worker with a policy owns one [`Csp`]
//! ([`crate::dom::Document::csp`], [`crate::net::Client::csp`]); everything
//! else has `None` and pays nothing. Requests carry [`FetchCheck`]s, which the
//! fetcher asks on every hop ([`crate::fetch::Walk`]); inline script and
//! style, `eval`, base URLs and form actions are asked where they are used.
//! A check that fails queues its [`Violation`]s, report-only ones included;
//! the owner drains them ([`Csp::take`]) into console messages,
//! `securitypolicyviolation` events and reports.

use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash as _, Hasher as _};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard};

use url::Url;

use crate::dom::NodeId;
use crate::net::{CacheMode, Client, Credentials, Destination, Fetcher, Method, Request};
use crate::security::Sandbox;
use crate::sha2;

/// Violations waiting for their owner at most (a page in a loop).
const MAX_QUEUED: usize = 1024;

/// Different violations one document or worker reports.
const MAX_REPORTED: usize = 1000;

/// Remembered verdicts on `<style>` elements at most (a page that rewrites
/// one forever).
const MAX_STYLES: usize = 1024;

/// Characters of blocked source in a violation's `sample`.
const SAMPLE_CHARS: usize = 40;

/// The directives with a source list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Directive {
    BaseUri,
    ChildSrc,
    ConnectSrc,
    DefaultSrc,
    FontSrc,
    FormAction,
    FrameAncestors,
    FrameSrc,
    ImgSrc,
    ManifestSrc,
    MediaSrc,
    ObjectSrc,
    ScriptSrc,
    ScriptSrcAttr,
    ScriptSrcElem,
    StyleSrc,
    StyleSrcAttr,
    StyleSrcElem,
    WorkerSrc,
}

const NAMES: [(&str, Directive); 19] = [
    ("base-uri", Directive::BaseUri),
    ("child-src", Directive::ChildSrc),
    ("connect-src", Directive::ConnectSrc),
    ("default-src", Directive::DefaultSrc),
    ("font-src", Directive::FontSrc),
    ("form-action", Directive::FormAction),
    ("frame-ancestors", Directive::FrameAncestors),
    ("frame-src", Directive::FrameSrc),
    ("img-src", Directive::ImgSrc),
    ("manifest-src", Directive::ManifestSrc),
    ("media-src", Directive::MediaSrc),
    ("object-src", Directive::ObjectSrc),
    ("script-src", Directive::ScriptSrc),
    ("script-src-attr", Directive::ScriptSrcAttr),
    ("script-src-elem", Directive::ScriptSrcElem),
    ("style-src", Directive::StyleSrc),
    ("style-src-attr", Directive::StyleSrcAttr),
    ("style-src-elem", Directive::StyleSrcElem),
    ("worker-src", Directive::WorkerSrc),
];

/// Known directives without a source list.
const OTHERS: [&str; 6] = [
    "report-to",
    "report-uri",
    "require-trusted-types-for",
    "sandbox",
    "trusted-types",
    "upgrade-insecure-requests",
];

impl Directive {
    pub fn name(self) -> &'static str {
        NAMES
            .iter()
            .find(|(_, d)| *d == self)
            .map_or("", |(name, _)| name)
    }

    /// The directives that decide for this one, first present one first.
    fn chain(self) -> &'static [Directive] {
        use Directive::*;
        match self {
            BaseUri => &[BaseUri],
            FormAction => &[FormAction],
            FrameAncestors => &[FrameAncestors],
            ScriptSrcAttr => &[ScriptSrcAttr, ScriptSrc, DefaultSrc],
            ScriptSrcElem => &[ScriptSrcElem, ScriptSrc, DefaultSrc],
            StyleSrcAttr => &[StyleSrcAttr, StyleSrc, DefaultSrc],
            StyleSrcElem => &[StyleSrcElem, StyleSrc, DefaultSrc],
            WorkerSrc => &[WorkerSrc, ChildSrc, ScriptSrc, DefaultSrc],
            FrameSrc => &[FrameSrc, ChildSrc, DefaultSrc],
            ChildSrc => &[ChildSrc, DefaultSrc],
            ConnectSrc => &[ConnectSrc, DefaultSrc],
            DefaultSrc => &[DefaultSrc],
            FontSrc => &[FontSrc, DefaultSrc],
            ImgSrc => &[ImgSrc, DefaultSrc],
            ManifestSrc => &[ManifestSrc, DefaultSrc],
            MediaSrc => &[MediaSrc, DefaultSrc],
            ObjectSrc => &[ObjectSrc, DefaultSrc],
            ScriptSrc => &[ScriptSrc, DefaultSrc],
            StyleSrc => &[StyleSrc, DefaultSrc],
        }
    }

    /// The browser refuses a navigation, not a subresource.
    fn is_navigation(self) -> bool {
        matches!(
            self,
            Directive::FrameSrc | Directive::FormAction | Directive::FrameAncestors
        )
    }

    /// The first words of the console message about a refused URL.
    fn action(self) -> &'static str {
        use Directive::*;
        match self {
            BaseUri => "Setting the document's base URI to",
            ConnectSrc => "Connecting to",
            FontSrc => "Loading the font",
            FormAction => "Sending form data to",
            FrameSrc | FrameAncestors | ChildSrc => "Framing",
            ImgSrc => "Loading the image",
            ManifestSrc => "Loading a manifest from",
            // (Chrome's two spaces.)
            MediaSrc => "Loading media from ",
            ObjectSrc => "Loading plugin data from",
            ScriptSrc | ScriptSrcAttr | ScriptSrcElem => "Loading the script",
            StyleSrc | StyleSrcAttr | StyleSrcElem => "Loading the stylesheet",
            WorkerSrc => "Creating a worker from",
            DefaultSrc => "Fetching content from",
        }
    }
}

/// A digest named in a policy or an `integrity` attribute.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Digest {
    bits: u16,
    value: Vec<u8>,
}

impl Digest {
    /// `sha256-<base64>`, also in the URL-safe alphabet.
    pub fn parse(s: &str) -> Option<Digest> {
        let (name, value) = s.split_once('-')?;
        let bits = match name.to_ascii_lowercase().as_str() {
            "sha256" => 256,
            "sha384" => 384,
            "sha512" => 512,
            _ => return None,
        };
        Some(Digest {
            bits,
            value: sha2::base64_decode(value).filter(|v| !v.is_empty())?,
        })
    }

    /// The digest of `content`; `bits`: 256, 384 or 512.
    pub fn compute(bits: u16, content: &[u8]) -> Digest {
        let value = match bits {
            256 => sha2::sha256(content).to_vec(),
            384 => sha2::sha384(content).to_vec(),
            _ => sha2::sha512(content).to_vec(),
        };
        Digest { bits, value }
    }

    pub fn bits(&self) -> u16 {
        self.bits
    }

    pub fn base64(&self) -> String {
        sha2::base64(&self.value)
    }

    fn of(&self, content: &[u8]) -> bool {
        match self.bits {
            256 => sha2::sha256(content)[..] == self.value,
            384 => sha2::sha384(content)[..] == self.value,
            _ => sha2::sha512(content)[..] == self.value,
        }
    }
}

/// What `'self'` names: the origin a policy came from.
#[derive(Clone, Debug, Default, PartialEq)]
struct Own {
    scheme: String,
    host: String,
    /// `None`: the scheme's default.
    port: Option<u16>,
}

impl Own {
    fn of(url: &Url) -> Own {
        Own {
            scheme: url.scheme().to_owned(),
            host: url.host_str().unwrap_or("").to_owned(),
            port: url.port(),
        }
    }
}

/// A scheme or host expression.
#[derive(Clone, Debug, Default, PartialEq)]
struct Source {
    scheme: Option<String>,
    /// Empty with `any_host`: every host; both empty: scheme only.
    host: String,
    /// `*` or `*.host`.
    any_host: bool,
    port: Option<u16>,
    any_port: bool,
    path: String,
}

#[derive(Clone, Copy, PartialEq)]
enum Fit {
    No,
    Exact,
    Any,
    /// Only because `http` also covers `https`.
    Upgrade,
}

fn default_port(scheme: &str) -> Option<u16> {
    match scheme {
        "http" | "ws" => Some(80),
        "https" | "wss" => Some(443),
        "ftp" => Some(21),
        _ => None,
    }
}

fn is_http(scheme: &str) -> bool {
    matches!(scheme, "http" | "https")
}

impl Source {
    /// The expression `s` (a query or fragment does not count).
    fn parse(s: &str) -> Option<Source> {
        let mut out = Source::default();
        if let Some(scheme) = s.strip_suffix(':').filter(|s| valid_scheme(s)) {
            out.scheme = Some(scheme.to_ascii_lowercase());
            return Some(out);
        }
        let rest = match s.split_once("://") {
            Some((scheme, rest)) if valid_scheme(scheme) => {
                out.scheme = Some(scheme.to_ascii_lowercase());
                rest
            }
            Some(_) => return None,
            None => s,
        };
        let (authority, path) = match rest.find('/') {
            Some(i) => rest.split_at(i),
            None => (rest, ""),
        };
        let (host, port) = match authority.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (authority, None),
        };
        match port {
            None => {}
            Some("*") => out.any_port = true,
            Some(p) => out.port = Some(p.parse().ok().filter(|_| !p.starts_with('+'))?),
        }
        let host = if host == "*" {
            out.any_host = true;
            ""
        } else if let Some(parent) = host.strip_prefix("*.") {
            out.any_host = true;
            if parent.is_empty() {
                return None;
            }
            parent
        } else if host.is_empty() {
            return None;
        } else {
            host
        };
        let label = |l: &str| {
            !l.is_empty()
                && l.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        };
        if !host.is_empty() && !host.split('.').all(label) {
            return None;
        }
        out.host = host.to_ascii_lowercase();
        let path = path.split(['?', '#']).next().unwrap_or(path);
        out.path = percent_decoded(path);
        Some(out)
    }

    fn scheme_only(&self) -> bool {
        self.host.is_empty() && !self.any_host
    }

    fn fits_scheme(&self, own: &Own, scheme: &str) -> Fit {
        let wanted = self.scheme.as_deref().unwrap_or(&own.scheme);
        match (wanted, scheme) {
            _ if wanted == scheme => Fit::Exact,
            ("http", "https") | ("ws", "wss") => Fit::Upgrade,
            // Schemeless expressions cover the page's sockets, too.
            ("http", "ws" | "wss") | ("https", "wss") if self.scheme.is_none() => Fit::Exact,
            _ => Fit::No,
        }
    }

    fn fits_port(&self, own: &Own, url: &Url) -> Fit {
        if self.any_port {
            return Fit::Any;
        }
        let port = url.port();
        if self.port == port {
            return if port.is_none() { Fit::Any } else { Fit::Exact };
        }
        let default = default_port(url.scheme());
        // (`https://a:443` names the default port, no upgrade.)
        let http = self.scheme.as_deref().unwrap_or(&own.scheme) == "http";
        if (self.port == Some(80) || (matches!(self.port, None | Some(443)) && http))
            && (port == Some(443) || (port.is_none() && default == Some(443)))
        {
            return Fit::Upgrade;
        }
        if port.is_none() && self.port == default {
            Fit::Exact
        } else {
            Fit::No
        }
    }

    fn fits_host(&self, host: &str) -> bool {
        if !self.any_host {
            return host == self.host;
        }
        self.host.is_empty()
            || host
                .strip_suffix(self.host.as_str())
                .is_some_and(|below| below.ends_with('.'))
    }

    fn fits_path(&self, url: &Url) -> bool {
        if self.path.is_empty() || (self.path == "/" && url.path().is_empty()) {
            return true;
        }
        let path = percent_decoded(url.path());
        if self.path.ends_with('/') {
            path.starts_with(&self.path)
        } else {
            path == self.path
        }
    }

    fn matches(&self, own: &Own, url: &Url, redirected: bool) -> bool {
        let scheme = self.fits_scheme(own, url.scheme());
        if scheme == Fit::No {
            return false;
        }
        if self.scheme_only() {
            return true;
        }
        let port = self.fits_port(own, url);
        let upgrades = |f| matches!(f, Fit::Upgrade | Fit::Any);
        // (Not `http://a:80` for `http://a:443`.)
        if (scheme == Fit::Upgrade || port == Fit::Upgrade) && !(upgrades(scheme) && upgrades(port))
        {
            return false;
        }
        port != Fit::No
            && self.fits_host(url.host_str().unwrap_or(""))
            // Paths after a redirect would tell where it leads.
            && (redirected || self.fits_path(url))
    }
}

fn valid_scheme(s: &str) -> bool {
    s.starts_with(|c: char| c.is_ascii_alphabetic())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
}

fn percent_decoded(s: &str) -> String {
    if !s.contains('%') {
        return s.to_owned();
    }
    String::from_utf8_lossy(&crate::net::percent_decode(s.as_bytes())).into_owned()
}

/// Events with a handler attribute (without `on`), sorted.
const HANDLERS: [&str; 124] = [
    "abort",
    "animationcancel",
    "animationend",
    "animationiteration",
    "animationstart",
    "auxclick",
    "beforecopy",
    "beforecut",
    "beforeinput",
    "beforematch",
    "beforepaste",
    "beforeprint",
    "beforetoggle",
    "beforeunload",
    "beforexrselect",
    "blur",
    "cancel",
    "canplay",
    "canplaythrough",
    "change",
    "click",
    "close",
    "command",
    "contentvisibilityautostatechange",
    "contextlost",
    "contextmenu",
    "contextrestored",
    "copy",
    "cuechange",
    "cut",
    "dblclick",
    "drag",
    "dragend",
    "dragenter",
    "dragleave",
    "dragover",
    "dragstart",
    "drop",
    "durationchange",
    "emptied",
    "ended",
    "error",
    "focus",
    "focusin",
    "focusout",
    "formdata",
    "fullscreenchange",
    "fullscreenerror",
    "gotpointercapture",
    "hashchange",
    "input",
    "invalid",
    "keydown",
    "keypress",
    "keyup",
    "languagechange",
    "load",
    "loadeddata",
    "loadedmetadata",
    "loadstart",
    "lostpointercapture",
    "message",
    "messageerror",
    "mousedown",
    "mouseenter",
    "mouseleave",
    "mousemove",
    "mouseout",
    "mouseover",
    "mouseup",
    "mousewheel",
    "offline",
    "online",
    "pagehide",
    "pageshow",
    "paste",
    "pause",
    "play",
    "playing",
    "pointercancel",
    "pointerdown",
    "pointerenter",
    "pointerleave",
    "pointermove",
    "pointerout",
    "pointerover",
    "pointerrawupdate",
    "pointerup",
    "popstate",
    "progress",
    "ratechange",
    "rejectionhandled",
    "reset",
    "resize",
    "scroll",
    "scrollend",
    "search",
    "securitypolicyviolation",
    "seeked",
    "seeking",
    "select",
    "selectionchange",
    "selectstart",
    "slotchange",
    "stalled",
    "storage",
    "submit",
    "suspend",
    "timeupdate",
    "toggle",
    "touchcancel",
    "touchend",
    "touchmove",
    "touchstart",
    "transitioncancel",
    "transitionend",
    "transitionrun",
    "transitionstart",
    "unhandledrejection",
    "unload",
    "volumechange",
    "waiting",
    "webkitfullscreenchange",
    "wheel",
];

/// Whether the attribute `name` (lowercase) holds an event handler.
pub fn is_handler_attribute(name: &str) -> bool {
    name.strip_prefix("on")
        .is_some_and(|event| HANDLERS.binary_search(&event).is_ok())
}

/// The value of a directive with a source list.
#[derive(Clone, Debug, Default, PartialEq)]
struct SourceList {
    /// The directive as written (`script-src 'self'`).
    text: String,
    sources: Vec<Source>,
    nonces: Vec<String>,
    hashes: Vec<Digest>,
    star: bool,
    own: bool,
    unsafe_inline: bool,
    unsafe_eval: bool,
    wasm_eval: bool,
    unsafe_hashes: bool,
    strict_dynamic: bool,
    report_sample: bool,
}

impl SourceList {
    fn parse(name: &str, value: &str, notes: &mut Vec<String>) -> SourceList {
        let mut out = SourceList {
            text: format!("{name} {value}").trim_end().to_owned(),
            ..SourceList::default()
        };
        let count = value.split_ascii_whitespace().count();
        for word in value.split_ascii_whitespace() {
            let lower = word.to_ascii_lowercase();
            match lower.as_str() {
                "*" => out.star = true,
                "'none'" => {
                    if count > 1 {
                        notes.push(format!(
                            "The Content-Security-Policy directive '{name}' contains the keyword 'none' alongside with other source expressions. The keyword 'none' must be the only source expression in the directive value, otherwise it is ignored."
                        ));
                    }
                }
                "'self'" => out.own = true,
                "'unsafe-inline'" => out.unsafe_inline = true,
                "'unsafe-eval'" => out.unsafe_eval = true,
                "'wasm-unsafe-eval'" => out.wasm_eval = true,
                "'unsafe-hashes'" => out.unsafe_hashes = true,
                "'strict-dynamic'" => out.strict_dynamic = true,
                "'report-sample'" => out.report_sample = true,
                // Known elsewhere, without effect here.
                "'unsafe-allow-redirects'"
                | "'inline-speculation-rules'"
                | "'trusted-types-eval'"
                | "'report-sha256'"
                | "'report-sha384'"
                | "'report-sha512'" => {}
                _ => {
                    let quoted = word
                        .strip_prefix('\'')
                        .and_then(|w| w.strip_suffix('\''))
                        .filter(|w| !w.is_empty());
                    let nonce = quoted.filter(|w| {
                        w.get(..6).is_some_and(|p| p.eq_ignore_ascii_case("nonce-"))
                            && w.len() > 6
                            && w[6..].trim_end_matches('=').bytes().all(|b| {
                                b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'-' | b'_')
                            })
                    });
                    if let Some(nonce) = nonce {
                        out.nonces.push(nonce[6..].to_owned());
                    } else if let Some(hash) = quoted.and_then(Digest::parse) {
                        out.hashes.push(hash);
                    } else if let Some(source) =
                        quoted.is_none().then(|| Source::parse(word)).flatten()
                    {
                        out.sources.push(source);
                    } else {
                        notes.push(format!(
                            "The source list for the Content Security Policy directive '{name}' contains an invalid source: '{word}'. It will be ignored."
                        ));
                    }
                }
            }
        }
        out
    }

    fn matches(&self, own: &Own, url: &Url, redirected: bool) -> bool {
        let scheme = url.scheme();
        if self.star && (matches!(scheme, "http" | "https" | "ws" | "wss") || scheme == own.scheme)
        {
            return true;
        }
        if self.own && self.matches_own(own, url) {
            return true;
        }
        self.sources.iter().any(|s| s.matches(own, url, redirected))
    }

    fn matches_own(&self, own: &Own, url: &Url) -> bool {
        if own.host.is_empty() || url.host_str() != Some(own.host.as_str()) {
            return false;
        }
        let (scheme, port) = (url.scheme(), url.port());
        if own.scheme == scheme && own.port == port {
            return true;
        }
        (own.port == port || (own.port.is_none() && port.is_none()))
            && (matches!(scheme, "https" | "wss") || (own.scheme == "http" && scheme == "ws"))
    }

    /// `'unsafe-inline'` counts: nothing stricter is there.
    fn allows_all_inline(&self) -> bool {
        self.unsafe_inline
            && self.nonces.is_empty()
            && self.hashes.is_empty()
            && !self.strict_dynamic
    }

    fn has_nonce(&self, nonce: &str) -> bool {
        !nonce.is_empty() && self.nonces.iter().any(|n| n == nonce)
    }
}

/// Inline code or style a policy is asked about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Inline {
    /// A `<script>` without `src`; `dynamic`: not inserted by the parser.
    Script { dynamic: bool },
    /// An event handler attribute.
    Handler,
    /// A `javascript:` URL.
    Navigation,
    /// A `<style>` element.
    Style,
    /// A `style` attribute.
    StyleAttribute,
}

impl Inline {
    fn directive(self) -> Directive {
        match self {
            Inline::Script { .. } | Inline::Navigation => Directive::ScriptSrcElem,
            Inline::Handler => Directive::ScriptSrcAttr,
            Inline::Style => Directive::StyleSrcElem,
            Inline::StyleAttribute => Directive::StyleSrcAttr,
        }
    }

    fn action(self) -> &'static str {
        match self {
            Inline::Script { .. } => "Executing inline script",
            Inline::Handler => "Executing inline event handler",
            Inline::Navigation => "Running the JavaScript URL",
            Inline::Style | Inline::StyleAttribute => "Applying inline style",
        }
    }

    /// Hashes count only with `'unsafe-hashes'`, nonces never.
    fn is_attribute(self) -> bool {
        matches!(
            self,
            Inline::Handler | Inline::Navigation | Inline::StyleAttribute
        )
    }
}

/// One policy.
#[derive(Debug, Default)]
pub struct Policy {
    /// As delivered (`originalPolicy`).
    pub text: String,
    pub report_only: bool,
    /// From a `<meta>`.
    meta: bool,
    own: Own,
    lists: Vec<(Directive, SourceList)>,
    sandbox: Option<Sandbox>,
    upgrade: bool,
    report_uri: Vec<String>,
    report_to: Option<String>,
}

/// Most places of one `report-uri` that are told.
const MAX_REPORT_URIS: usize = 32;

impl Policy {
    /// `text` (no commas); `url` is where it came from, `notes` receives what
    /// the console says about it.
    fn parse(
        text: &str,
        url: &Url,
        report_only: bool,
        meta: bool,
        notes: &mut Vec<String>,
    ) -> Option<Policy> {
        let text = text.trim_matches(|c: char| c.is_ascii_whitespace());
        if text.is_empty() {
            return None;
        }
        let mut out = Policy {
            text: text.to_owned(),
            report_only,
            meta,
            own: Own::of(url),
            ..Policy::default()
        };
        let mut seen: Vec<String> = Vec::new();
        for directive in text.split(';') {
            let directive = directive.trim_matches(|c: char| c.is_ascii_whitespace());
            let (name, value) = directive
                .split_once(|c: char| c.is_ascii_whitespace())
                .unwrap_or((directive, ""));
            let (name, value) = (name.to_ascii_lowercase(), value.trim());
            if name.is_empty() {
                continue;
            }
            let list = NAMES.iter().find(|(n, _)| *n == name).map(|(_, d)| *d);
            if list.is_none() && !OTHERS.contains(&name.as_str()) {
                notes.push(format!(
                    "Unrecognized Content-Security-Policy directive '{name}'."
                ));
                continue;
            }
            if seen.contains(&name) {
                notes.push(format!(
                    "Ignoring duplicate Content-Security-Policy directive '{name}'."
                ));
                continue;
            }
            seen.push(name.clone());
            if meta && matches!(name.as_str(), "frame-ancestors" | "report-uri" | "sandbox") {
                notes.push(format!(
                    "The Content Security Policy directive '{name}' is ignored when delivered via a <meta> element."
                ));
                continue;
            }
            match name.as_str() {
                "sandbox" if report_only => notes.push(
                    "The Content Security Policy directive 'sandbox' is ignored when delivered in a report-only policy."
                        .to_owned(),
                ),
                "sandbox" => out.sandbox = Some(Sandbox::parse(value)),
                "upgrade-insecure-requests" if report_only => notes.push(
                    "The Content Security Policy directive 'upgrade-insecure-requests' is ignored when delivered in a report-only policy."
                        .to_owned(),
                ),
                "upgrade-insecure-requests" => out.upgrade = true,
                "report-uri" => {
                    // (Each gets a copy of every report, the policy in it.)
                    out.report_uri = Vec::new();
                    for uri in value.split_ascii_whitespace() {
                        if out.report_uri.len() == MAX_REPORT_URIS {
                            break;
                        }
                        if !out.report_uri.iter().any(|u| u == uri) {
                            out.report_uri.push(uri.to_owned());
                        }
                    }
                }
                "report-to" => {
                    out.report_to = value
                        .split_ascii_whitespace()
                        .next()
                        .map(str::to_owned);
                }
                name => {
                    if let Some(directive) = list {
                        out.lists
                            .push((directive, SourceList::parse(name, value, notes)));
                    }
                }
            }
        }
        Some(out)
    }

    /// The list that decides for `directive`, and which it is.
    fn list(&self, directive: Directive) -> Option<(Directive, &SourceList)> {
        directive.chain().iter().find_map(|wanted| {
            self.lists
                .iter()
                .find(|(d, _)| d == wanted)
                .map(|(d, list)| (*d, list))
        })
    }

    /// End of a console message.
    fn outcome(&self, navigation: bool) -> &'static str {
        if self.report_only {
            " The policy is report-only, so the violation has been logged but no further action has been taken."
        } else if navigation {
            " The request has been blocked."
        } else {
            " The action has been blocked."
        }
    }
}

/// `frame-ancestors` of the enforced policies in `headers`, for a response of
/// `url` in documents of the origins `ancestors`: whether one has it, or the
/// console message about the one that refuses.
pub fn check_ancestors(
    headers: &[(String, String)],
    url: &Url,
    ancestors: &[url::Origin],
) -> Result<bool, String> {
    let mut present = false;
    for policy in header_policies(headers, url, &mut Vec::new()) {
        let Some((_, list)) = policy.list(Directive::FrameAncestors) else {
            continue;
        };
        let refused = ancestors.iter().any(|origin| {
            // (Opaque ancestors match nothing.)
            Url::parse(&origin.ascii_serialization())
                .map_or(true, |a| !list.matches(&policy.own, &a, true))
        });
        if policy.report_only {
            continue;
        }
        present = true;
        if refused {
            return Err(format!(
                "Framing '{url}' violates the following Content Security Policy directive: \"{}\". The request has been blocked.",
                list.text
            ));
        }
    }
    Ok(present)
}

fn header_policies(
    headers: &[(String, String)],
    url: &Url,
    notes: &mut Vec<String>,
) -> Vec<Policy> {
    let mut out = Vec::new();
    for (name, value) in headers {
        let report_only = if name.eq_ignore_ascii_case("content-security-policy") {
            false
        } else if name.eq_ignore_ascii_case("content-security-policy-report-only") {
            true
        } else {
            continue;
        };
        out.extend(
            value
                .split(',')
                .filter_map(|p| Policy::parse(p, url, report_only, false, notes)),
        );
    }
    out
}

/// A policy that was not kept.
#[derive(Clone, Debug)]
pub struct Violation {
    pub policy: Arc<Policy>,
    /// `effectiveDirective` and `violatedDirective`.
    pub directive: &'static str,
    /// `blockedURI`: a URL without what the page may not know, or a keyword.
    pub blocked: String,
    pub sample: String,
    /// Where it happened: file, line and column (`""` and 0: unknown).
    pub source: (String, u32, u32),
    /// The element of an inline violation (else the document).
    pub element: Option<NodeId>,
    /// What the console says, if anything.
    pub message: Option<String>,
}

/// A [`Violation`] that was found elsewhere ([`Csp::trusted_types_violation`]).
#[derive(Clone, Debug)]
pub struct Found {
    pub directive: &'static str,
    pub blocked: String,
    pub sample: String,
    pub source: (String, u32, u32),
    pub element: Option<NodeId>,
    pub message: Option<String>,
}

/// A policy in force.
#[derive(Clone, Debug)]
struct Active {
    policy: Arc<Policy>,
    /// Nodes the parser made before (smaller ids) are not subject to a
    /// `<meta>` policy.
    since: usize,
}

/// The policies of one document or worker.
#[derive(Default)]
pub struct Csp {
    active: RwLock<Vec<Active>>,
    /// The script the parser is at, plus one; 0: it is done.
    /// See [`Csp::parser_at`].
    parser: AtomicUsize,
    /// Some policy came with the response (nonces are then hidden).
    from_header: bool,
    /// The response's HTTP status (0: none).
    status: u16,
    /// `Reporting-Endpoints`.
    endpoints: Vec<(String, Url)>,
    violations: Mutex<Vec<Violation>>,
    pending: AtomicBool,
    /// `<meta>` policies already added, by content.
    metas: Mutex<Vec<String>>,
    /// Verdicts on `<style>` elements by element and content: they are asked
    /// about whenever the document's sheets are listed.
    styles: Mutex<HashMap<(NodeId, u64), bool>>,
    /// Those that applied before a `<meta>` policy that is not for them.
    kept_styles: Mutex<HashSet<(NodeId, u64)>>,
    /// `<style>` elements refused since the last [`Csp::take_refused_styles`].
    refused_styles: Mutex<Vec<NodeId>>,
    /// Hashes of the reports already sent.
    reported: Mutex<HashSet<u64>>,
    /// Wakes the owner's loop.
    wake: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    notes: Mutex<Vec<String>>,
}

/// The policies of a [`Csp`] as they were written, for another process that
/// checks requests with them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CspText {
    pub policies: Vec<PolicyText>,
    pub from_header: bool,
    pub status: u16,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PolicyText {
    pub text: String,
    /// Scheme, host and port of where it came from.
    pub url: String,
    pub report_only: bool,
    pub meta: bool,
    /// Older nodes are not subject to it.
    pub since: usize,
}

/// A violation that the other process found.
#[derive(Clone, Debug, PartialEq)]
pub struct ViolationText {
    /// Which of the [`CspText::policies`].
    pub policy: usize,
    pub directive: String,
    pub blocked: String,
    pub sample: String,
    pub source: (String, u32, u32),
    pub element: Option<u32>,
    pub message: Option<String>,
}

impl Csp {
    pub fn to_text(&self) -> CspText {
        let policies = self.policies();
        let policies = policies.iter().map(|a| {
            let own = &a.policy.own;
            let port = own.port.map_or_else(String::new, |p| format!(":{p}"));
            PolicyText {
                text: a.policy.text.clone(),
                url: format!("{}://{}{port}/", own.scheme, own.host),
                report_only: a.policy.report_only,
                meta: a.policy.meta,
                since: a.since,
            }
        });
        CspText {
            policies: policies.collect(),
            from_header: self.from_header,
            status: self.status,
        }
    }

    /// `None`: some of it is no policy.
    pub fn from_text(text: &CspText) -> Option<Csp> {
        let active = text.policies.iter().map(|p| {
            // (A `file:` or `data:` document has no host.)
            let url = Url::parse(&p.url)
                .or_else(|_| Url::parse("about:blank"))
                .ok()?;
            let policy = Policy::parse(&p.text, &url, p.report_only, p.meta, &mut Vec::new())?;
            Some(Active {
                policy: Arc::new(policy),
                since: p.since,
            })
        });
        Some(Csp {
            active: RwLock::new(active.collect::<Option<_>>()?),
            from_header: text.from_header,
            status: text.status,
            ..Csp::default()
        })
    }

    /// What was violated since the last call, for the process whose policies
    /// these are.
    pub fn take_text(&self) -> Vec<ViolationText> {
        let violations = std::mem::take(&mut *lock(&self.violations));
        let policies = self.policies();
        let which = |p: &Arc<Policy>| policies.iter().position(|a| Arc::ptr_eq(&a.policy, p));
        let text = |v: Violation| {
            Some(ViolationText {
                policy: which(&v.policy)?,
                directive: v.directive.to_owned(),
                blocked: v.blocked,
                sample: v.sample,
                source: v.source,
                element: v.element.map(|e| e.index() as u32),
                message: v.message,
            })
        };
        violations.into_iter().filter_map(text).collect()
    }

    /// Violations of these policies that the other process found.
    pub fn violated(&self, found: Vec<ViolationText>) {
        for v in found {
            let policy = self.policies().get(v.policy).map(|a| a.policy.clone());
            let name = |d: &(&'static str, Directive)| (d.0 == v.directive).then_some(d.0);
            if let (Some(policy), Some(directive)) = (policy, NAMES.iter().find_map(name)) {
                self.violate(Violation {
                    policy,
                    directive,
                    blocked: v.blocked,
                    sample: v.sample,
                    source: v.source,
                    element: v.element.map(|e| NodeId::from_index(e as usize)),
                    message: v.message,
                });
            }
        }
    }
}

impl std::fmt::Debug for Csp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.texts(false)).finish()
    }
}

/// Two are the same when they are one object.
impl PartialEq for Csp {
    fn eq(&self, other: &Csp) -> bool {
        std::ptr::eq(self, other)
    }
}

impl Eq for Csp {}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What a fetch is asked about ([`crate::net::Request::checks`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchCheck {
    pub csp: Arc<Csp>,
    pub directive: Directive,
    pub nonce: String,
    /// Digests the response has to match ([`Request::integrity`]).
    pub integrity: Vec<Digest>,
    /// A script the parser inserted (`'strict-dynamic'` is not for it).
    pub parser_inserted: bool,
    /// The parser's element it is for: see [`Csp::add_meta`].
    pub node: Option<NodeId>,
    /// Where the parser was when it was asked for ([`Csp::parser_at`]).
    pub(crate) parser: usize,
    /// The script that asked for it, `""` for none.
    pub source: (String, u32, u32),
}

impl FetchCheck {
    pub fn new(csp: Arc<Csp>, directive: Directive) -> FetchCheck {
        FetchCheck {
            parser: csp.position(),
            csp,
            directive,
            nonce: String::new(),
            integrity: Vec::new(),
            parser_inserted: false,
            node: None,
            source: Default::default(),
        }
    }

    /// Where the parser was, for a copy in another process.
    pub fn parser_position(&self) -> usize {
        self.parser
    }

    /// The copy.
    pub fn at_position(self, parser: usize) -> FetchCheck {
        FetchCheck { parser, ..self }
    }

    /// Whether the request may go to `url`; `from` is where it was sent
    /// first when this is a redirect.
    pub fn allows(&self, url: &Url, from: Option<&Url>) -> bool {
        self.csp.allows_url(self, url, from)
    }
}

impl Csp {
    /// The policies in the headers of the response of `url`; `None` without
    /// any.
    pub fn of_response(headers: &[(String, String)], url: &Url, status: u16) -> Option<Csp> {
        let mut notes = Vec::new();
        let policies = header_policies(headers, url, &mut notes);
        if policies.is_empty() {
            return None;
        }
        Some(Csp {
            active: RwLock::new(
                policies
                    .into_iter()
                    .map(|p| Active {
                        policy: Arc::new(p),
                        since: 0,
                    })
                    .collect(),
            ),
            from_header: true,
            status: if is_http(url.scheme()) { status } else { 0 },
            endpoints: headers
                .iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case("reporting-endpoints"))
                .flat_map(|(_, v)| endpoints(v, url))
                .collect(),
            notes: Mutex::new(notes),
            ..Csp::default()
        })
    }

    /// For a document whose first policy comes from a `<meta>`.
    pub fn of_document(url: &Url, status: u16) -> Csp {
        Csp {
            status: if is_http(url.scheme()) { status } else { 0 },
            ..Csp::default()
        }
    }

    /// The policies a document or worker without a response of its own takes
    /// over from its creator.
    pub fn inherited(&self) -> Csp {
        Csp {
            active: RwLock::new(
                self.policies()
                    .iter()
                    .filter(|a| self.started(a))
                    .map(|a| Active {
                        policy: a.policy.clone(),
                        since: 0,
                    })
                    .collect(),
            ),
            from_header: self.from_header,
            endpoints: self.endpoints.clone(),
            ..Csp::default()
        }
    }

    /// Add the policies of `<meta http-equiv=content-security-policy>`
    /// `content` of a document at `url`. Only nodes from `since` on are
    /// subject to them.
    pub fn add_meta(&self, content: &str, url: &Url, since: NodeId) {
        lock(&self.metas).push(content.to_owned());
        let mut notes = Vec::new();
        let policies: Vec<Active> = content
            .split(',')
            .filter_map(|p| Policy::parse(p, url, false, true, &mut notes))
            .map(|p| Active {
                policy: Arc::new(p),
                since: since.index(),
            })
            .collect();
        for note in notes {
            self.note(note);
        }
        self.active
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .extend(policies);
    }

    /// The parser is at the script `node` (`None`: past the last one). The
    /// policies of the `<meta>`s after it are for the parser's own elements
    /// after them, not yet for what scripts do.
    pub fn parser_at(&self, node: Option<NodeId>) {
        let at = node.map_or(0, |n| n.index() + 1);
        self.parser.store(at, Ordering::Release);
    }

    pub fn position(&self) -> usize {
        self.parser.load(Ordering::Acquire).wrapping_sub(1)
    }

    fn started(&self, a: &Active) -> bool {
        a.since <= self.position()
    }

    /// Whether [`Self::parser_at`] with `node` puts more policies in force.
    pub fn starts_by(&self, node: Option<NodeId>) -> bool {
        let next = node.map_or(usize::MAX, NodeId::index);
        let passed = self.position()..next;
        !passed.is_empty() && self.policies().iter().any(|a| passed.contains(&a.since))
    }

    /// [`Self::add_meta`] has been called with this `content`.
    pub fn has_meta(&self, content: &str) -> bool {
        lock(&self.metas).iter().any(|m| m == content)
    }

    /// A console message about the policies themselves.
    pub fn note(&self, text: String) {
        lock(&self.notes).push(text);
        self.announce();
    }

    /// [`Self::note`] about a `<meta>` that was ignored, said once.
    pub fn note_meta(&self, content: &str, text: String) {
        let mut metas = lock(&self.metas);
        // (No policy starts like this: one that counts later still does.)
        let key = format!("ignored: {content}");
        if metas.contains(&key) {
            return;
        }
        metas.push(key);
        drop(metas);
        self.note(text);
    }

    fn policies(&self) -> RwLockReadGuard<'_, Vec<Active>> {
        self.active.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// The policies' texts.
    pub fn texts(&self, report_only: bool) -> Vec<String> {
        self.policies()
            .iter()
            .filter(|a| a.policy.report_only == report_only)
            .map(|a| a.policy.text.clone())
            .collect()
    }

    /// The restrictions of the `sandbox` directives.
    pub fn sandbox(&self) -> Sandbox {
        self.policies()
            .iter()
            .filter_map(|a| a.policy.sandbox)
            .fold(Sandbox::NONE, |all, s| all | s)
    }

    /// The policy hides nonces from selectors and `getAttribute`.
    pub fn hides_nonces(&self) -> bool {
        self.from_header
    }

    /// `upgrade-insecure-requests`: the URL to ask for instead of `url`.
    pub fn upgraded(&self, url: &Url) -> Option<Url> {
        let secure = match url.scheme() {
            "http" => "https",
            "ws" => "wss",
            _ => return None,
        };
        let loopback = match url.host() {
            Some(url::Host::Domain(d)) => d == "localhost" || d.ends_with(".localhost"),
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            None => false,
        };
        if loopback
            || !self
                .policies()
                .iter()
                .any(|a| a.policy.upgrade && self.started(a))
        {
            return None;
        }
        let mut url = url.clone();
        url.set_scheme(secure).ok()?;
        Some(url)
    }

    /// Whether `violate` finds `node` subject to the policy `a` with the
    /// parser at `parser`.
    fn subject(a: &Active, node: Option<NodeId>, parser: usize) -> bool {
        node.map_or(a.since <= parser, |n| n.index() >= a.since)
    }

    fn allows_url(&self, check: &FetchCheck, url: &Url, from: Option<&Url>) -> bool {
        let directive = check.directive;
        let mut allowed = true;
        for a in self.policies().iter() {
            let policy = &a.policy;
            if !Csp::subject(a, check.node, check.parser) {
                continue;
            }
            let Some((used, list)) = policy.list(directive) else {
                continue;
            };
            let elem = matches!(
                directive,
                Directive::ScriptSrcElem | Directive::StyleSrcElem
            );
            if elem && list.has_nonce(&check.nonce) {
                continue;
            }
            // Workers fall back to `script-src`, with `'strict-dynamic'`.
            let script = directive == Directive::ScriptSrcElem
                || (directive == Directive::WorkerSrc && used == Directive::ScriptSrc);
            if script && list.strict_dynamic && !check.parser_inserted {
                continue;
            }
            if directive == Directive::ScriptSrcElem
                && !check.integrity.is_empty()
                && check.integrity.iter().all(|h| list.hashes.contains(h))
            {
                continue;
            }
            let strict = script && list.strict_dynamic;
            if !strict && list.matches(&policy.own, url, from.is_some()) {
                continue;
            }
            allowed &= policy.report_only;
            // The browser process checks navigations: it shows less.
            let shown = match directive {
                Directive::FrameSrc => exposed_frame(url, &policy.own),
                Directive::FormAction => from.unwrap_or(url).to_string(),
                _ => url.to_string(),
            };
            let mut message = format!(
                "{} '{shown}' violates the following Content Security Policy directive: \"{}\".",
                directive.action(),
                list.text
            );
            let navigation = directive.is_navigation();
            if navigation {
                message.push_str(policy.outcome(true));
            }
            if strict {
                message.push_str(" Note that 'strict-dynamic' is present, so host-based allowlisting is disabled.");
            }
            if used != directive {
                message.push_str(&format!(
                    " Note that '{}' was not explicitly set, so '{}' is used as a fallback.",
                    directive.name(),
                    used.name()
                ));
            }
            if list.star && !strict {
                message.push_str(&format!(" Note that '*' matches only URLs with network schemes ('http', 'https', 'ws', 'wss'), or URLs whose scheme matches `self`'s scheme. The scheme '{}:' must be added explicitly.", url.scheme()));
            }
            if !navigation {
                message.push_str(policy.outcome(false));
            }
            self.violate(Violation {
                policy: policy.clone(),
                directive: directive.name(),
                blocked: match directive {
                    Directive::FrameSrc => blocked_frame(url, &policy.own),
                    _ => blocked_url(from.unwrap_or(url), directive, &policy.own),
                },
                sample: String::new(),
                // (Script's place is forgotten once the request is out.)
                source: match from {
                    Some(_) if directive == Directive::ConnectSrc => Default::default(),
                    _ => check.source.clone(),
                },
                element: None,
                message: Some(message),
            });
        }
        allowed
    }

    /// Whether the policies let inline `content` of `kind` run or apply;
    /// `node` is its element, `file` the document. `parsed`: the document's
    /// own parse asks, a `<meta>` policy is not for what came before it.
    /// (Later the same id may be another element's.)
    pub fn allows_inline(
        &self,
        kind: Inline,
        content: &str,
        nonce: &str,
        node: Option<NodeId>,
        parsed: bool,
        file: &str,
    ) -> bool {
        let mut allowed = true;
        for a in self.policies().iter() {
            let subject = node.filter(|_| parsed);
            let Some((used, list)) = self.inline_refused(a, kind, content, nonce, subject) else {
                continue;
            };
            let policy = &a.policy;
            allowed &= policy.report_only;
            let mut message = format!(
                "{} violates the following Content Security Policy directive '{}'.",
                kind.action(),
                list.text
            );
            if list.unsafe_inline {
                message.push_str(" Note that 'unsafe-inline' is ignored if either a hash or nonce value is present in the source list.");
            } else {
                let hash = match kind {
                    // (Chrome does not say it for these.)
                    Inline::Handler | Inline::Navigation => "...".to_owned(),
                    _ => sha2::base64(&sha2::sha256(content.as_bytes())),
                };
                message.push_str(&format!(" Either the 'unsafe-inline' keyword, a hash ('sha256-{hash}'), or a nonce ('nonce-...') is required to enable inline execution."));
                if kind.is_attribute() && !list.unsafe_hashes {
                    message.push_str(" Note that hashes do not apply to event handlers, style attributes and javascript: navigations unless the 'unsafe-hashes' keyword is present.");
                }
            }
            if used == Directive::DefaultSrc {
                let family = match kind {
                    Inline::Style | Inline::StyleAttribute => "style-src",
                    _ => "script-src",
                };
                message.push_str(&format!(" Note also that '{family}' was not explicitly set, so 'default-src' is used as a fallback."));
            }
            message.push_str(policy.outcome(false));
            self.violate(Violation {
                policy: policy.clone(),
                directive: kind.directive().name(),
                blocked: "inline".to_owned(),
                sample: sample(list, content),
                source: (file.to_owned(), 0, 0),
                element: node,
                message: Some(message),
            });
        }
        allowed
    }

    /// Whether the `<style>` element `node` with this text may apply;
    /// reported once. `parsed`: see [`Self::allows_inline`].
    pub fn allows_style(
        &self,
        node: NodeId,
        content: &str,
        nonce: &str,
        parsed: bool,
        file: &str,
    ) -> bool {
        let key = style_key(node, content, nonce);
        if lock(&self.kept_styles).contains(&key) {
            return true;
        }
        if let Some(&verdict) = lock(&self.styles).get(&key) {
            return verdict;
        }
        let verdict = self.allows_inline(Inline::Style, content, nonce, Some(node), parsed, file);
        if verdict && parsed && !self.would_allow_inline(Inline::Style, content, nonce) {
            // Only because it came before a `<meta>` policy.
            lock(&self.kept_styles).insert(key);
            return true;
        }
        {
            let mut styles = lock(&self.styles);
            if styles.len() >= MAX_STYLES {
                styles.clear();
            }
            styles.insert(key, verdict);
        }
        if !verdict {
            lock(&self.refused_styles).push(node);
        }
        verdict
    }

    /// The `<style>` element `node` applied before the next policy: that one
    /// is not for it while its text stays.
    pub fn keep_style(&self, node: NodeId, content: &str, nonce: &str) {
        let key = style_key(node, content, nonce);
        if lock(&self.styles).get(&key) != Some(&false) {
            lock(&self.kept_styles).insert(key);
        }
    }

    /// [`Self::allows_style`] without consequences.
    pub fn would_allow_style(&self, node: NodeId, content: &str, nonce: &str) -> bool {
        lock(&self.kept_styles).contains(&style_key(node, content, nonce))
            || self.would_allow_inline(Inline::Style, content, nonce)
    }

    /// The elements that are owed an `error` event.
    pub fn take_refused_styles(&self) -> Vec<NodeId> {
        std::mem::take(&mut *lock(&self.refused_styles))
    }

    /// [`Self::allows_inline`] without consequences.
    pub fn would_allow_inline(&self, kind: Inline, content: &str, nonce: &str) -> bool {
        self.policies().iter().all(|a| {
            a.policy.report_only || self.inline_refused(a, kind, content, nonce, None).is_none()
        })
    }

    /// Whether a document at `document` may navigate to the `javascript:`
    /// address `url`.
    pub fn allows_script_url(&self, url: &Url, document: &str) -> bool {
        let code = url.as_str().strip_prefix("javascript:").unwrap_or("");
        let code = percent_decoded(code);
        self.allows_inline(Inline::Navigation, &code, "", None, false, document)
    }

    /// The list of `a` that refuses the inline `content`.
    fn inline_refused<'a>(
        &self,
        a: &'a Active,
        kind: Inline,
        content: &str,
        nonce: &str,
        node: Option<NodeId>,
    ) -> Option<(Directive, &'a SourceList)> {
        if !Csp::subject(a, node, self.position()) {
            return None;
        }
        let (used, list) = a.policy.list(kind.directive())?;
        let hashed = || list.hashes.iter().any(|h| h.of(content.as_bytes()));
        let ok = list.allows_all_inline()
            || match kind {
                Inline::Script { dynamic } => {
                    list.has_nonce(nonce) || (dynamic && list.strict_dynamic) || hashed()
                }
                Inline::Style => {
                    // (No `'strict-dynamic'` for styles.)
                    (list.unsafe_inline && list.nonces.is_empty() && list.hashes.is_empty())
                        || list.has_nonce(nonce)
                        || hashed()
                }
                _ => list.unsafe_hashes && hashed(),
            };
        (!ok).then_some((used, list))
    }

    /// Whether some policy has a say in `eval`.
    pub fn watches_eval(&self) -> bool {
        self.policies().iter().any(|a| {
            a.policy
                .list(Directive::ScriptSrc)
                .is_some_and(|(_, l)| !l.unsafe_eval)
        })
    }

    /// `eval(text)`, `Function` or a string timer at `source`; `Err`: the
    /// message of its `EvalError`. `quiet`: the caller throws it.
    pub fn check_eval(
        &self,
        text: &str,
        source: &(String, u32, u32),
        quiet: bool,
    ) -> Result<(), String> {
        const WHY: &str = "Evaluating a string as JavaScript violates the following Content Security Policy directive because 'unsafe-eval' is not an allowed source of script: ";
        let mut result = Ok(());
        for a in self.policies().iter().filter(|a| self.started(a)) {
            let policy = &a.policy;
            let Some((_, list)) = policy
                .list(Directive::ScriptSrc)
                .filter(|(_, l)| !l.unsafe_eval)
            else {
                continue;
            };
            if !policy.report_only && result.is_ok() {
                result = Err(format!("{WHY}{}\".\n", list.text));
            }
            let message = (policy.report_only || !quiet)
                .then(|| format!("{WHY}\"{}\".\n{}", list.text, policy.outcome(false)));
            self.violate(Violation {
                policy: policy.clone(),
                directive: "script-src",
                blocked: "eval".to_owned(),
                sample: sample(list, text),
                source: source.clone(),
                element: None,
                message,
            });
        }
        result
    }

    /// Compiling WebAssembly at `source`; `Err`: the end of the
    /// `CompileError`'s message.
    pub fn check_wasm(&self, source: &(String, u32, u32)) -> Result<(), String> {
        let mut result = Ok(());
        for a in self.policies().iter().filter(|a| self.started(a)) {
            let policy = &a.policy;
            let Some((_, list)) = policy
                .list(Directive::ScriptSrc)
                .filter(|(_, l)| !l.unsafe_eval && !l.wasm_eval)
            else {
                continue;
            };
            let why = format!(
                "Compiling or instantiating WebAssembly module violates the following Content Security policy directive because 'unsafe-eval' is not an allowed source of script in the following Content Security Policy directive: \"{}\".",
                list.text
            );
            self.violate(Violation {
                policy: policy.clone(),
                directive: "script-src",
                blocked: "wasm-eval".to_owned(),
                sample: String::new(),
                source: source.clone(),
                element: None,
                message: policy
                    .report_only
                    .then(|| format!("{why}{}", policy.outcome(false))),
            });
            if !policy.report_only && result.is_ok() {
                result = Err(why);
            }
        }
        result
    }

    /// Whether `url` may be the document's base URL (no consequences).
    pub fn allows_base(&self, url: &Url) -> bool {
        self.policies().iter().all(|a| {
            a.policy.report_only
                || !self.started(a)
                || a.policy
                    .list(Directive::BaseUri)
                    .is_none_or(|(_, l)| l.matches(&a.policy.own, url, false))
        })
    }

    /// A form is submitted to a `javascript:` URL.
    pub fn allows_script_action(&self, url: &Url, file: &str) -> bool {
        let mut allowed = true;
        for a in self.policies().iter().filter(|a| self.started(a)) {
            let Some((_, list)) = a.policy.list(Directive::FormAction) else {
                continue;
            };
            allowed &= a.policy.report_only;
            self.violate(Violation {
                directive: "form-action",
                blocked: "javascript".to_owned(),
                sample: String::new(),
                source: (file.to_owned(), 0, 0),
                element: None,
                message: Some(format!(
                    "Sending form data to '{url}' violates the following Content Security Policy directive: \"{}\".{}",
                    list.text,
                    a.policy.outcome(false)
                )),
                policy: a.policy.clone(),
            });
        }
        allowed
    }

    /// Queue the Trusted Types violation `found` (`script/src/trusted.rs`
    /// decides) of the policy with the text `policy`.
    pub fn trusted_types_violation(&self, policy: &str, found: Found) {
        let policies = self.policies();
        let Some(a) = policies.iter().find(|a| a.policy.text == policy) else {
            return;
        };
        self.violate(Violation {
            policy: a.policy.clone(),
            directive: found.directive,
            blocked: found.blocked,
            sample: found.sample,
            source: found.source,
            element: found.element,
            message: found.message,
        });
    }

    fn violate(&self, violation: Violation) {
        {
            let mut queue = lock(&self.violations);
            if queue.len() < MAX_QUEUED {
                queue.push(violation);
            }
        }
        self.announce();
    }

    fn announce(&self) {
        if !self.pending.swap(true, Ordering::AcqRel)
            && let Some(wake) = lock(&self.wake).as_ref()
        {
            wake();
        }
    }

    /// Who to tell about the first violation after a [`Self::take`].
    pub fn set_waker(&self, wake: Arc<dyn Fn() + Send + Sync>) {
        *lock(&self.wake) = Some(wake);
    }

    /// Something waits for [`Self::take`].
    pub fn pending(&self) -> bool {
        self.pending.load(Ordering::Acquire)
    }

    /// The notes and violations since the last call.
    pub fn take(&self) -> (Vec<String>, Vec<Violation>) {
        if !self.pending.swap(false, Ordering::AcqRel) && lock(&self.notes).is_empty() {
            return Default::default();
        }
        (
            std::mem::take(&mut *lock(&self.notes)),
            std::mem::take(&mut *lock(&self.violations)),
        )
    }

    /// The HTTP status a violation reports.
    pub fn status(&self) -> u16 {
        self.status
    }

    /// The reports to send about `v`, which happened in the document or
    /// worker at `document`: each one once. (`document.referrer` is always
    /// empty in Lumen.)
    pub fn reports(&self, v: &Violation, document: &Url) -> Vec<Report> {
        let policy = &v.policy;
        if policy.report_uri.is_empty() && policy.report_to.is_none() {
            return Vec::new();
        }
        let disposition = v.disposition();
        let (file, line, column) = (report_url(&v.source.0), v.source.1, v.source.2);
        let document_url = report_url(document.as_str());
        let endpoint = policy
            .report_to
            .as_ref()
            .and_then(|name| self.endpoints.iter().find(|(n, _)| n == name));
        // `report-to` replaces `report-uri`.
        let (urls, kind, body) = if policy.report_to.is_some() {
            let Some((_, url)) = endpoint else {
                return Vec::new();
            };
            let mut body = Json::new();
            body.text("blockedURL", &v.blocked);
            if line > 0 {
                body.number("columnNumber", column);
            }
            body.text("disposition", disposition);
            body.text("documentURL", &document_url);
            body.text("effectiveDirective", v.directive);
            if line > 0 {
                body.number("lineNumber", line);
            }
            body.text("originalPolicy", &policy.text);
            body.text("referrer", "");
            body.text("sample", &v.sample);
            if !file.is_empty() {
                body.text("sourceFile", &file);
            }
            body.number("statusCode", u32::from(self.status));
            let mut report = Json::new();
            report.number("age", 0);
            report.raw("body", &body.done());
            report.text("type", "csp-violation");
            report.text("url", &document_url);
            report.text("user_agent", crate::net::user_agent_for(document));
            (
                vec![url.clone()],
                "application/reports+json",
                format!("[{}]", report.done()),
            )
        } else {
            let mut body = Json::new();
            body.text("document-uri", &document_url);
            body.text("referrer", "");
            body.text("violated-directive", v.directive);
            body.text("effective-directive", v.directive);
            body.text("original-policy", &policy.text);
            body.text("disposition", disposition);
            body.text("blocked-uri", &v.blocked);
            if line > 0 {
                body.number("line-number", line);
                body.number("column-number", column);
            }
            if !file.is_empty() {
                body.text("source-file", &file);
            }
            body.number("status-code", u32::from(self.status));
            body.text("script-sample", &v.sample);
            let mut report = Json::new();
            report.raw("csp-report", &body.done());
            let urls = policy
                .report_uri
                .iter()
                .filter_map(|u| document.join(u).ok())
                .filter(|u| is_http(u.scheme()))
                .collect();
            (urls, "application/csp-report", report.done())
        };
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        body.hash(&mut hasher);
        {
            let mut reported = lock(&self.reported);
            if reported.len() >= MAX_REPORTED || !reported.insert(hasher.finish()) {
                return Vec::new();
            }
        }
        urls.into_iter()
            .map(|url| Report {
                url,
                content_type: kind,
                body: body.clone(),
            })
            .collect()
    }
}

impl Violation {
    pub fn disposition(&self) -> &'static str {
        if self.policy.report_only {
            "report"
        } else {
            "enforce"
        }
    }
}

/// A violation report to POST.
#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    pub url: Url,
    pub content_type: &'static str,
    pub body: String,
}

/// Reports being sent, and those waiting behind them, at most: a page cannot
/// gather threads at a server that does not answer.
const MAX_SENDERS: usize = 2;
const MAX_WAITING: usize = 64;

#[derive(Default)]
struct Outbox {
    waiting: VecDeque<(Arc<dyn Fetcher>, Request)>,
    senders: usize,
}

static OUTBOX: Mutex<Option<Outbox>> = Mutex::new(None);

/// POST `reports` in the background; what does not fit any more is lost.
pub fn send_reports(fetcher: Arc<dyn Fetcher>, client: Client, reports: Vec<Report>) {
    let mut guard = lock(&OUTBOX);
    let outbox = guard.get_or_insert_default();
    for report in reports {
        if outbox.waiting.len() >= MAX_WAITING {
            break;
        }
        let request = report.request(&client);
        outbox.waiting.push_back((fetcher.clone(), request));
    }
    while outbox.senders < MAX_SENDERS.min(outbox.waiting.len()) {
        let sender = std::thread::Builder::new().name("lumen-csp-report".to_owned());
        if sender.spawn(send_waiting).is_err() {
            break;
        }
        outbox.senders += 1;
    }
}

fn send_waiting() {
    loop {
        let next = {
            let mut guard = lock(&OUTBOX);
            let outbox = guard.get_or_insert_default();
            let next = outbox.waiting.pop_front();
            if next.is_none() {
                outbox.senders -= 1;
            }
            next
        };
        let Some((fetcher, request)) = next else {
            return;
        };
        // (A fetcher that panics must not leave its place taken.)
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = fetcher.fetch(&request);
        }));
    }
}

impl Report {
    /// The request that sends it for the document or worker `client`.
    pub fn request(self, client: &Client) -> Request {
        let mut request = Request::from_client(self.url, Destination::Other, client);
        // (Policies do not apply to their own reports.)
        request.checks.clear();
        request.method = Method::Post;
        request.credentials = Credentials::SameOrigin;
        request.cache = CacheMode::NoStore;
        request
            .headers
            .push(("Content-Type".to_owned(), self.content_type.to_owned()));
        request.body = Some(self.body.into_bytes());
        request
    }
}

fn style_key(node: NodeId, content: &str, nonce: &str) -> (NodeId, u64) {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (content, nonce).hash(&mut hasher);
    (node, hasher.finish())
}

fn sample(list: &SourceList, text: &str) -> String {
    if list.report_sample {
        let end = text.char_indices().nth(SAMPLE_CHARS);
        text[..end.map_or(text.len(), |(i, _)| i)].trim().to_owned()
    } else {
        String::new()
    }
}

/// `blockedURI` of a refused request.
fn blocked_url(url: &Url, directive: Directive, own: &Own) -> String {
    if url.cannot_be_a_base() || matches!(url.scheme(), "file" | "blob") {
        return url.scheme().to_owned();
    }
    if directive == Directive::ObjectSrc && Own::of(url) != *own {
        return url.origin().ascii_serialization();
    }
    let mut url = url.clone();
    url.set_fragment(None);
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.into()
}

/// `blockedURI` of a refused frame: another site's address is its business.
fn blocked_frame(url: &Url, own: &Own) -> String {
    if Own::of(url) == *own {
        return blocked_url(url, Directive::FrameSrc, own);
    }
    match url.origin() {
        origin if origin.is_tuple() => origin.ascii_serialization(),
        _ => String::new(),
    }
}

/// The same in the console message.
fn exposed_frame(url: &Url, own: &Own) -> String {
    let shown = blocked_frame(url, own);
    if shown.is_empty() || Own::of(url) == *own {
        shown
    } else {
        shown + "/"
    }
}

/// A URL in a violation: no fragment, only the scheme of a local one.
pub fn report_url(url: &str) -> String {
    match Url::parse(url) {
        Ok(mut u) if is_http(u.scheme()) => {
            u.set_fragment(None);
            let _ = u.set_username("");
            let _ = u.set_password(None);
            u.into()
        }
        Ok(u) => u.scheme().to_owned(),
        Err(_) => String::new(),
    }
}

/// `Reporting-Endpoints: a="/r", b="https://r.example/"`.
fn endpoints(value: &str, base: &Url) -> Vec<(String, Url)> {
    value
        .split(',')
        .filter_map(|member| {
            let (name, url) = member.split_once('=')?;
            let url = url.trim().strip_prefix('"')?.split('"').next()?;
            Some((name.trim().to_owned(), base.join(url).ok()?))
        })
        .collect()
}

/// A JSON object under construction.
struct Json(String);

impl Json {
    fn new() -> Json {
        Json("{".to_owned())
    }

    fn raw(&mut self, key: &str, value: &str) {
        if self.0.len() > 1 {
            self.0.push(',');
        }
        self.0.push('"');
        self.0.push_str(key);
        self.0.push_str("\":");
        self.0.push_str(value);
    }

    fn number(&mut self, key: &str, value: u32) {
        self.raw(key, &value.to_string());
    }

    fn text(&mut self, key: &str, value: &str) {
        let mut quoted = String::with_capacity(value.len() + 2);
        quoted.push('"');
        for c in value.chars() {
            match c {
                '"' => quoted.push_str("\\\""),
                '\\' => quoted.push_str("\\\\"),
                '\n' => quoted.push_str("\\n"),
                '\r' => quoted.push_str("\\r"),
                '\t' => quoted.push_str("\\t"),
                '<' => quoted.push_str("\\u003C"),
                c if (c as u32) < 0x20 => quoted.push_str(&format!("\\u{:04x}", c as u32)),
                c => quoted.push(c),
            }
        }
        quoted.push('"');
        self.raw(key, &quoted);
    }

    fn done(mut self) -> String {
        self.0.push('}');
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = "https://site.test/dir/page";

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    fn csp(policy: &str) -> Csp {
        csp_at(policy, PAGE)
    }

    fn csp_at(policy: &str, page: &str) -> Csp {
        let header = vec![("Content-Security-Policy".to_owned(), policy.to_owned())];
        Csp::of_response(&header, &u(page), 200).unwrap()
    }

    /// Whether `sources` let the page at `page` connect to `url`.
    fn fits(page: &str, sources: &str, url: &str) -> bool {
        let csp = Arc::new(csp_at(&format!("connect-src {sources}"), page));
        FetchCheck::new(csp, Directive::ConnectSrc).allows(&u(url), None)
    }

    #[test]
    fn hosts_schemes_and_ports() {
        let ok = |sources, url| fits(PAGE, sources, url);
        assert!(ok("'self'", "https://site.test/x") && !ok("'self'", "https://a.site.test/"));
        assert!(!ok("'self'", "https://site.test:8443/") && !ok("'self'", "http://site.test/"));
        assert!(ok("'self'", "wss://site.test/s"));
        assert!(ok("a.test", "https://a.test/") && !ok("a.test", "http://a.test/"));
        assert!(ok("a.test", "wss://a.test/") && !ok("a.test", "ws://a.test/"));
        assert!(
            ok("http://a.test", "https://a.test/") && ok("http://a.test:80", "https://a.test/")
        );
        assert!(!ok("http://a.test:8080", "https://a.test/"));
        assert!(!ok("https://a.test:443", "http://a.test/"));
        assert!(ok("*.a.test", "https://b.a.test/") && !ok("*.a.test", "https://a.test/"));
        assert!(!ok("*.a.test", "https://xa.test/"));
        assert!(ok("a.test:*", "https://a.test:99/") && !ok("a.test", "https://a.test:99/"));
        assert!(ok("https://*:99", "https://b.test:99/") && !ok("https://*", "http://b.test/"));
        assert!(ok("https:", "https://any.test:1/") && !ok("https:", "data:,x"));
        assert!(ok("data:", "data:,x") && ok("BLOB:", "blob:https://site.test/1"));
        assert!(ok("*", "https://any.test/") && ok("*", "ws://any.test/"));
        assert!(!ok("*", "data:,x") && !ok("*", "blob:https://site.test/1"));
        assert!(!ok("'none'", "https://site.test/") && !ok("", "https://site.test/"));
        assert!(
            ok("'none' 'self'", "https://site.test/"),
            "'none' alone counts"
        );
        // An `http` page's own host also covers its secure form.
        assert!(fits("http://site.test/", "'self'", "https://site.test/"));
        assert!(fits("http://site.test/", "'self'", "ws://site.test/"));
        assert!(fits("http://site.test/", "site.test", "https://site.test/"));
        assert!(!fits("http://site.test:81/", "'self'", "http://site.test/"));
    }

    /// However many reports a page causes at a server that does not answer.
    #[test]
    fn reports_wait_in_one_bounded_queue() {
        #[derive(Default)]
        struct Stuck {
            open: Mutex<bool>,
            opened: std::sync::Condvar,
            running: AtomicUsize,
            most: AtomicUsize,
            sent: AtomicUsize,
        }
        impl Fetcher for Stuck {
            fn fetch(&self, _: &Request) -> crate::Result<crate::net::Response> {
                let now = self.running.fetch_add(1, Ordering::SeqCst) + 1;
                self.most.fetch_max(now, Ordering::SeqCst);
                let mut open = lock(&self.open);
                while !*open {
                    open = self.opened.wait(open).unwrap();
                }
                self.running.fetch_sub(1, Ordering::SeqCst);
                self.sent.fetch_add(1, Ordering::SeqCst);
                Err(crate::Error::Cancelled)
            }
        }
        let report = Report {
            url: u("https://site.test/r"),
            content_type: "application/csp-report",
            body: String::new(),
        };
        let stuck = Arc::new(Stuck::default());
        for _ in 0..500 {
            let fetcher: Arc<dyn Fetcher> = stuck.clone();
            send_reports(fetcher, Client::top(u(PAGE)), vec![report.clone()]);
        }
        *lock(&stuck.open) = true;
        stuck.opened.notify_all();
        // The senders end when nothing waits.
        while lock(&OUTBOX).as_ref().is_some_and(|o| o.senders > 0) {
            std::thread::yield_now();
        }
        let (most, sent) = (&stuck.most, &stuck.sent);
        assert!(most.load(Ordering::SeqCst) <= MAX_SENDERS);
        let sent = sent.load(Ordering::SeqCst);
        assert!(
            (MAX_WAITING..=MAX_WAITING + MAX_SENDERS).contains(&sent),
            "{sent}"
        );
    }

    /// Which of seven URLs each source allows: Chromium's answers.
    #[test]
    fn ports_named_in_a_source() {
        const URLS: [&str; 7] = [
            "http://x.test/",
            "https://x.test/",
            "http://x.test:443/",
            "https://x.test:80/",
            "https://x.test:8080/",
            "https://x.test:8443/",
            "http://x.test:8443/",
        ];
        for (source, want) in [
            ("https://x.test:443", ".s....."),
            ("http://x.test:443", ".s4...."),
            ("http://x.test:80", "hs....."),
            ("https://x.test:80", "...8..."),
            ("http://x.test", "hs....."),
            ("https://x.test", ".s....."),
            ("x.test:443", ".s4...."),
            ("x.test:80", "hs....."),
            ("http://x.test:8080", "......."),
            ("https://x.test:8443", ".....t."),
        ] {
            let csp = Arc::new(csp_at(&format!("img-src {source}"), "http://site.test/"));
            let check = FetchCheck::new(csp, Directive::ImgSrc);
            let got: String = URLS
                .iter()
                .zip("hs48pt_".chars())
                .map(|(url, c)| if check.allows(&u(url), None) { c } else { '.' })
                .collect();
            assert_eq!(got, want, "{source}");
        }
    }

    #[test]
    fn paths_do_not_count_after_a_redirect() {
        let csp = Arc::new(csp("img-src a.test/one a.test/dir/ a.test/%C3%A9"));
        let check = FetchCheck::new(csp.clone(), Directive::ImgSrc);
        let ok = |url: &str| check.allows(&u(url), None);
        assert!(ok("https://a.test/one") && ok("https://a.test/one?q"));
        assert!(!ok("https://a.test/one/") && !ok("https://a.test/One"));
        assert!(ok("https://a.test/dir/x/y") && !ok("https://a.test/dir"));
        assert!(ok("https://a.test/\u{e9}"));
        csp.take();
        let first = u("https://a.test/one");
        assert!(check.allows(&u("https://a.test/elsewhere"), Some(&first)));
        assert!(!check.allows(&u("https://b.test/secret"), Some(&first)));
        let (_, violations) = csp.take();
        assert_eq!(violations.len(), 1);
        assert_eq!(
            violations[0].blocked, "https://a.test/one",
            "not the target"
        );
    }

    #[test]
    fn fallbacks() {
        let refused = |policy: &str, directive| {
            let csp = Arc::new(csp(policy));
            !FetchCheck::new(csp, directive).allows(&u("https://x.test/"), None)
        };
        use Directive::*;
        for d in [
            ConnectSrc,
            FontSrc,
            FrameSrc,
            ImgSrc,
            ManifestSrc,
            MediaSrc,
            ObjectSrc,
            ScriptSrcElem,
            StyleSrcElem,
            WorkerSrc,
        ] {
            assert!(refused("default-src 'none'", d), "{d:?}");
            assert!(!refused("img-src *; base-uri 'none'", d), "{d:?}");
        }
        assert!(
            !refused("default-src 'none'", BaseUri) && !refused("default-src 'none'", FormAction)
        );
        assert!(refused("child-src 'none'; default-src *", FrameSrc));
        assert!(!refused("frame-src *; child-src 'none'", FrameSrc));
        assert!(refused("script-src 'none'; default-src *", WorkerSrc));
        assert!(!refused("child-src *; script-src 'none'", WorkerSrc));
        assert!(!refused(
            "script-src-elem *; script-src 'none'",
            ScriptSrcElem
        ));
        // Each policy must agree, wherever it came from.
        assert!(refused("img-src *, img-src 'none'", ImgSrc));
        assert!(
            !refused("img-src *; img-src 'none'", ImgSrc),
            "the first counts"
        );
    }

    #[test]
    fn script_elements() {
        let csp = |p| Arc::new(csp(p));
        let check = |c: &Arc<Csp>, nonce: &str, integrity: &str, parser_inserted| {
            FetchCheck {
                nonce: nonce.to_owned(),
                integrity: crate::integrity::Integrity::parse(integrity)
                    .0
                    .map_or_else(Vec::new, |i| i.digests().to_vec()),
                parser_inserted,
                ..FetchCheck::new(c.clone(), Directive::ScriptSrcElem)
            }
            .allows(&u("https://x.test/a.js"), None)
        };
        let c = csp("script-src 'nonce-abc' 'sha256-CDGLcNcZknR+fgsdwXW86Nb2ZUav8VZzYbB6I91hAyc='");
        assert!(
            check(&c, "abc", "", true) && !check(&c, "ABC", "", true) && !check(&c, "", "", true)
        );
        let known = "sha256-CDGLcNcZknR-fgsdwXW86Nb2ZUav8VZzYbB6I91hAyc=";
        assert!(
            check(&c, "", known, true),
            "URL-safe base64 is the same hash"
        );
        assert!(
            !check(&c, "", &format!("{known} sha256-AAAA"), true),
            "all must match"
        );
        let c = csp("script-src 'strict-dynamic' 'nonce-abc' https:");
        assert!(check(&c, "", "", false) && !check(&c, "", "", true) && check(&c, "abc", "", true));
    }

    #[test]
    fn inline_content() {
        let script = Inline::Script { dynamic: false };
        let ok = |policy: &str, kind, text: &str, nonce: &str| {
            csp(policy).allows_inline(kind, text, nonce, None, false, PAGE)
        };
        let hash = "'sha256-CDGLcNcZknR+fgsdwXW86Nb2ZUav8VZzYbB6I91hAyc='";
        assert!(!ok("script-src 'self'", script, "x", ""));
        assert!(ok("script-src 'unsafe-inline'", script, "x", ""));
        assert!(!ok("script-src 'unsafe-inline' 'nonce-a'", script, "x", ""));
        assert!(!ok(
            "script-src 'unsafe-inline' 'strict-dynamic'",
            script,
            "x",
            ""
        ));
        assert!(ok("script-src 'nonce-a'", script, "x", "a"));
        assert!(ok(&format!("script-src {hash}"), script, "log('hash')", ""));
        assert!(!ok(
            &format!("script-src {hash}"),
            script,
            "log('hash') ",
            ""
        ));
        assert!(ok("img-src 'none'", script, "x", ""));
        let dynamic = Inline::Script { dynamic: true };
        assert!(ok("script-src 'strict-dynamic'", dynamic, "x", ""));
        // Attributes: hashes only with 'unsafe-hashes', never nonces.
        assert!(!ok(
            &format!("script-src {hash}"),
            Inline::Handler,
            "log('hash')",
            ""
        ));
        assert!(ok(
            &format!("script-src 'unsafe-hashes' {hash}"),
            Inline::Handler,
            "log('hash')",
            ""
        ));
        assert!(!ok("style-src 'nonce-a'", Inline::StyleAttribute, "x", "a"));
        assert!(ok(
            "style-src 'unsafe-inline'; style-src-elem 'none'",
            Inline::StyleAttribute,
            "x",
            ""
        ));
        assert!(!ok("default-src 'self'", Inline::Style, "x", ""));
    }

    #[test]
    fn report_only_policies_report_and_allow() {
        let headers = vec![
            ("content-security-policy".to_owned(), "img-src *".to_owned()),
            (
                "Content-Security-Policy-Report-Only".to_owned(),
                "img-src 'self'; script-src 'report-sample'; report-uri /r?a https://r.test/ mailto:x"
                    .to_owned(),
            ),
        ];
        let csp = Arc::new(Csp::of_response(&headers, &u(PAGE), 200).unwrap());
        let check = FetchCheck::new(csp.clone(), Directive::ImgSrc);
        assert!(check.allows(&u("https://x.test/i.png"), None));
        assert!(csp.watches_eval());
        assert_eq!(csp.check_eval("1 + 1", &Default::default(), true), Ok(()));
        let (_, violations) = csp.take();
        let found: Vec<_> = violations
            .iter()
            .map(|v| {
                (
                    v.directive,
                    v.blocked.as_str(),
                    v.disposition(),
                    v.sample.as_str(),
                )
            })
            .collect();
        assert_eq!(
            found,
            [
                ("img-src", "https://x.test/i.png", "report", ""),
                ("script-src", "eval", "report", "1 + 1")
            ]
        );
        let reports = csp.reports(&violations[0], &u("https://site.test/dir/page#f"));
        assert_eq!(
            reports.iter().map(|r| r.url.as_str()).collect::<Vec<_>>(),
            ["https://site.test/r?a", "https://r.test/"]
        );
        assert_eq!(
            reports[0].body,
            r#"{"csp-report":{"document-uri":"https://site.test/dir/page","referrer":"","violated-directive":"img-src","effective-directive":"img-src","original-policy":"img-src 'self'; script-src 'report-sample'; report-uri /r?a https://r.test/ mailto:x","disposition":"report","blocked-uri":"https://x.test/i.png","status-code":200,"script-sample":""}}"#
        );
        assert!(
            csp.reports(&violations[0], &u(PAGE)).is_empty(),
            "sent once"
        );
    }

    #[test]
    fn few_places_get_reports() {
        let uris: String = (0..90).map(|i| format!(" /r{} /r0", i)).collect();
        let policy = csp(&format!("img-src 'none'; report-uri{uris}"));
        assert_eq!(
            policy.policies()[0].policy.report_uri.len(),
            MAX_REPORT_URIS
        );
    }

    #[test]
    fn report_to_replaces_report_uri() {
        let headers = vec![
            (
                "Content-Security-Policy".to_owned(),
                "img-src 'none'; report-uri /uri; report-to main".to_owned(),
            ),
            (
                "Reporting-Endpoints".to_owned(),
                "other=\"/no\", main=\"/yes\"".to_owned(),
            ),
        ];
        let csp = Arc::new(Csp::of_response(&headers, &u(PAGE), 200).unwrap());
        assert!(!FetchCheck::new(csp.clone(), Directive::ImgSrc).allows(&u(PAGE), None));
        let reports = csp.reports(&csp.take().1[0], &u(PAGE));
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].url.as_str(), "https://site.test/yes");
        assert_eq!(reports[0].content_type, "application/reports+json");
        assert!(reports[0].body.contains(r#""type":"csp-violation""#));
    }

    #[test]
    fn meta_policies_start_at_their_element() {
        let csp = Csp::of_document(&u(PAGE), 200);
        let node = NodeId::from_index;
        let script = Inline::Script { dynamic: false };
        let policy = "script-src 'none'; sandbox; report-uri /r; frame-ancestors 'none'";
        csp.add_meta(policy, &u(PAGE), node(7));
        assert!(csp.has_meta(policy) && !csp.has_meta("sandbox"));
        assert!(csp.allows_inline(script, "x", "", Some(node(6)), true, PAGE));
        assert!(!csp.allows_inline(script, "x", "", Some(node(8)), true, PAGE));
        // Once parsed, a low id may be a new element.
        assert!(!csp.allows_inline(script, "x", "", Some(node(6)), false, PAGE));
        assert_eq!(csp.sandbox(), Sandbox::NONE);
        let (notes, violations) = csp.take();
        assert_eq!((notes.len(), violations.len()), (3, 2));
        assert!(csp.reports(&violations[0], &u(PAGE)).is_empty());
        // Whoever takes them over is subject as a whole.
        assert!(
            !csp.inherited()
                .allows_inline(script, "x", "", Some(node(1)), true, PAGE)
        );
    }

    #[test]
    fn upgrades_spare_loopback_hosts() {
        let csp = csp("upgrade-insecure-requests");
        let up = |s: &str| csp.upgraded(&u(s)).map(String::from);
        assert_eq!(up("http://a.test/x").as_deref(), Some("https://a.test/x"));
        assert_eq!(
            up("http://a.test:8080/x").as_deref(),
            Some("https://a.test:8080/x")
        );
        assert_eq!(up("ws://a.test/x").as_deref(), Some("wss://a.test/x"));
        for kept in [
            "https://a.test/",
            "http://localhost:1/",
            "http://127.0.0.1/",
            "data:,x",
        ] {
            assert_eq!(up(kept), None, "{kept}");
        }
    }

    #[test]
    fn frames_expose_only_an_origin() {
        let csp = Arc::new(csp("frame-src 'none'"));
        let check = FetchCheck::new(csp.clone(), Directive::FrameSrc);
        for url in [
            "https://o.test/secret?x",
            "https://site.test/own?x",
            "data:text/html,x",
        ] {
            assert!(!check.allows(&u(url), None));
        }
        let blocked: Vec<String> = csp.take().1.into_iter().map(|v| v.blocked).collect();
        assert_eq!(blocked, ["https://o.test", "https://site.test/own?x", ""]);
    }
}
