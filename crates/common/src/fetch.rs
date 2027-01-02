//! The security rules of one fetch, without IO: which URLs an initiator may
//! load, and what every hop of a redirect chain may send and reveal
//! (Fetch standard §4.1 main fetch, §4.4 HTTP-redirect fetch, §4.8 CORS
//! preflight, §4.9 CORS check; RFC 6265bis `SameSite`). The fetcher drives a
//! [`Walk`] hop by hop; test fetchers share it.

use std::borrow::Cow;

use url::Host;

use crate::net::{
    Credentials, Destination, Initiator, Method, Mode, Redirect, Request, Tainting,
    on_this_computer,
};
use crate::{Error, Result, Url, site};

/// Maximum number of redirects followed before failing.
pub const MAX_REDIRECTS: u32 = 10;

type Headers = [(String, String)];

/// First header with `name` (ASCII case-insensitive).
fn header<'a>(headers: &'a Headers, name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

/// Whether `initiator` may load `url` at all. Local files are for the user
/// and other local files, never from another machine (`file://host/…` would
/// open an SMB connection and answer its login challenge); the browser's own
/// pages and `view-source:` are for the browser.
pub fn check_local(initiator: &Initiator, url: &Url, destination: Destination) -> Result<()> {
    let allowed = match url.scheme() {
        "file" => url.host().is_none() && !matches!(initiator, Initiator::Origin(_)),
        "about" => {
            matches!(url.path(), "blank" | "srcdoc") || matches!(initiator, Initiator::Browser)
        }
        "view-source" => matches!(initiator, Initiator::Browser),
        // Only the user opens a tab at a `data:` URL (it hides who wrote
        // the page).
        "data" => destination != Destination::Document || matches!(initiator, Initiator::Browser),
        // The URL's origin is the page that made it; opaque origins have
        // only its random part.
        "blob" => match initiator {
            Initiator::Origin(origin) => {
                let owner = url.origin();
                *origin == owner || !(owner.is_tuple() || origin.is_tuple())
            }
            Initiator::Browser | Initiator::LocalFile => true,
        },
        _ => true,
    };
    if allowed {
        Ok(())
    } else {
        Err(Error::Blocked(format!(
            "Not allowed to load local resource: {url}"
        )))
    }
}

/// "Bad ports" (Fetch standard §2.9): services of other protocols, which
/// could take the text of a request for their own. Sorted.
const BAD_PORTS: [u16; 83] = [
    0, 1, 7, 9, 11, 13, 15, 17, 19, 20, 21, 22, 23, 25, 37, 42, 43, 53, 69, 77, 79, 87, 95, 101,
    102, 103, 104, 109, 110, 111, 113, 115, 117, 119, 123, 135, 137, 139, 143, 161, 179, 389, 427,
    465, 512, 513, 514, 515, 526, 530, 531, 532, 540, 548, 554, 556, 563, 587, 601, 636, 989, 990,
    993, 995, 1719, 1720, 1723, 2049, 3659, 4045, 4190, 5060, 5061, 6000, 6566, 6665, 6666, 6667,
    6668, 6669, 6679, 6697, 10080,
];

/// Whether no HTTP or WebSocket connection may go to `port`.
pub fn is_bad_port(port: u16) -> bool {
    BAD_PORTS.binary_search(&port).is_ok()
}

/// Refuses `http(s)` and `ws(s)` URLs with a [bad port](is_bad_port).
pub fn check_port(url: &Url) -> Result<()> {
    match url.port() {
        Some(port)
            if is_bad_port(port) && matches!(url.scheme(), "http" | "https" | "ws" | "wss") =>
        {
            Err(Error::Blocked(format!(
                "Not allowed to use restricted network port: {url}"
            )))
        }
        _ => Ok(()),
    }
}

/// Whether whoever is on the network reads and changes what comes from `url`.
fn is_insecure(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "ws") && !on_this_computer(url)
}

/// The `https` page that a request of `initiator` is for, if it is for one:
/// the page in the tab, or a document in it. One without an origin of its own
/// (sandboxed, `data:`) is as its address, `own`, says.
fn secure_page<'a>(
    initiator: &Initiator,
    top_level: Option<&'a Url>,
    own: Option<&'a Url>,
) -> Option<Cow<'a, str>> {
    let https = |url: &&Url| url.scheme() == "https";
    if let Some(page) = own.filter(https).or(top_level.filter(https)) {
        let theirs = matches!(initiator, Initiator::Origin(source) if !source.is_tuple());
        // (A referrer is what script says; the origin is not.)
        if theirs || initiator.same_origin(page) || top_level.is_some_and(|t| https(&t)) {
            return Some(page.as_str().into());
        }
    }
    // (One that came so, in a page that did not.)
    match initiator {
        Initiator::Origin(source) if source.is_tuple() && initiator.is_secure() => {
            Some(source.ascii_serialization().into())
        }
        _ if initiator.is_secure() => Some(own.map_or("about:srcdoc", Url::as_str).into()),
        _ => None,
    }
}

/// How every message about mixed content begins.
pub const MIXED_CONTENT: &str = "Mixed Content: ";

/// Mixed content: an `https` page lets nobody on the network choose what it
/// runs, looks like or learns. Requests of its documents for `http`, at every
/// hop of a redirect, are refused, as are frames with such documents; what is
/// only shown or heard is asked for over `https` instead ([`secured`]).
/// Exempt are this computer, navigations of the tab and downloads.
pub(crate) fn check_mixed(request: &Request, url: &Url) -> Result<()> {
    let Some(page) = mixed(request, url).filter(|_| !is_shown(request)) else {
        return Ok(());
    };
    let what = match request.destination {
        Destination::Script => "script",
        Destination::Style => "stylesheet",
        Destination::Font => "font",
        Destination::Track => "text track",
        Destination::Frame => "frame",
        _ => "resource",
    };
    Err(Error::Blocked(format!(
        "{MIXED_CONTENT}The page at '{page}' was loaded over HTTPS, but requested an insecure {what} '{url}'. This request has been blocked; the content must be served over HTTPS."
    )))
}

/// The page at which `url` is mixed content, for `request`.
fn mixed<'a>(request: &'a Request, url: &Url) -> Option<Cow<'a, str>> {
    let leaves = request.destination == Destination::Document
        || request.mode == Mode::Navigate && request.destination != Destination::Frame;
    if leaves || !is_insecure(url) {
        return None;
    }
    secure_page(
        &request.initiator,
        request.top_level.as_ref(),
        request.referrer.as_ref(),
    )
}

/// Pictures, sound and films.
fn is_shown(request: &Request) -> bool {
    request.destination == Destination::Image || request.passive
}

/// What to ask for instead of `url`, as Chromium does: a picture or a film of
/// an `https` page over `https`. If that fails, it is missing: there is no
/// second try without. Servers without a name have no certificate; theirs
/// come as they are, and the address bar says so ([`is_mixed`]).
pub fn secured(request: &Request, url: &Url) -> Option<Url> {
    if !is_shown(request) || !matches!(url.host(), Some(Host::Domain(_))) {
        return None;
    }
    mixed(request, url)?;
    let mut url = url.clone();
    url.set_scheme("https").ok()?;
    Some(url)
}

/// Whether the response that came from `url` is mixed content all the same.
pub fn is_mixed(request: &Request, url: &Url) -> bool {
    mixed(request, url).is_some()
}

/// The line for the console if `request` went to another address because its
/// own is mixed content.
pub fn upgrade_note(request: &Request) -> Option<String> {
    secured(request, &request.url)?;
    let page = mixed(request, &request.url)?;
    Some(format!(
        "{MIXED_CONTENT}The page at '{page}' was loaded over HTTPS, but requested an insecure element '{}'. This request was automatically upgraded to HTTPS, For more information see https://blog.chromium.org/2019/10/no-more-mixed-messages-about-https.html",
        request.url
    ))
}

/// [`check_mixed`] for a WebSocket of `client`.
pub fn check_socket(client: &crate::net::Client, url: &Url) -> Result<()> {
    let page = secure_page(
        &client.initiator,
        Some(&client.top_level),
        Some(&client.url),
    );
    match page.filter(|_| is_insecure(url)) {
        None => Ok(()),
        Some(page) => Err(Error::Blocked(format!(
            "{MIXED_CONTENT}The page at '{page}' was loaded over HTTPS, but attempted to connect to the insecure WebSocket endpoint '{url}'. This request has been blocked; this endpoint must be available over WSS."
        ))),
    }
}

/// How "same-site" a request is (RFC 6265bis §5.2), least first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum SiteContext {
    /// Only `SameSite=None` cookies.
    CrossSite,
    /// A cross-site top-level navigation with an unsafe method (a form
    /// POST): also cookies without a `SameSite` attribute in their first
    /// two minutes (Chrome's "Lax+POST" exception).
    LaxUnsafe,
    /// A cross-site top-level navigation: also `Lax` cookies.
    Lax,
    /// Every cookie.
    Strict,
}

/// The [`SiteContext`] of a request to `url` by `initiator`. `top_level`:
/// the top-level document's URL unless it is a top-level navigation.
fn site_context(
    initiator: &Initiator,
    top_level: Option<&Url>,
    cross_site_ancestor: bool,
    url: &Url,
    method: Method,
) -> SiteContext {
    if top_level
        .is_some_and(|top| cross_site_ancestor || !site::same_site(&top.origin(), &url.origin()))
    {
        return SiteContext::CrossSite;
    }
    let same_site = match initiator {
        Initiator::Browser => true,
        Initiator::LocalFile => false,
        Initiator::Origin(origin) => site::same_site(origin, &url.origin()),
    };
    match (same_site, method) {
        (true, _) => SiteContext::Strict,
        // Only top-level navigations get more.
        _ if top_level.is_some() => SiteContext::CrossSite,
        (false, Method::Get | Method::Head | Method::Options) => SiteContext::Lax,
        (false, _) => SiteContext::LaxUnsafe,
    }
}

impl crate::net::Client {
    /// The [`SiteContext`] of this document's own GET requests to `url`
    /// (`document.cookie`, WebSocket handshakes).
    pub fn site_context(&self, url: &Url) -> SiteContext {
        site_context(
            &self.initiator,
            Some(&self.top_level),
            self.cross_site_ancestor,
            url,
            Method::Get,
        )
    }
}

/// `Sec-Fetch-Site`, ordered: a chain keeps its most distant value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum FetchSite {
    None,
    SameOrigin,
    SameSite,
    CrossSite,
}

impl FetchSite {
    pub fn as_str(self) -> &'static str {
        match self {
            FetchSite::None => "none",
            FetchSite::SameOrigin => "same-origin",
            FetchSite::SameSite => "same-site",
            FetchSite::CrossSite => "cross-site",
        }
    }
}

/// One request on its way through redirects: the current hop's URL, method
/// and body, and what the hops so far allow it.
#[derive(Debug)]
pub struct Walk<'a> {
    request: &'a Request,
    pub url: Url,
    pub method: Method,
    pub body: Option<&'a [u8]>,
    /// Of the response of the current hop.
    pub tainting: Tainting,
    pub site: FetchSite,
    /// A hop went to another origin than the one before: `Authorization`
    /// was for the first.
    pub crossed_origin: bool,
    /// A hop of another origin sent the request on across origins ("redirect-
    /// tainted origin"): the initiator's origin is no longer vouched for.
    origin_tainted: bool,
    redirects: u32,
    /// Fetch "timing allow check": every response so far was the
    /// initiator's own or named its origin in `Timing-Allow-Origin`.
    pub timing_allowed: bool,
}

impl<'a> Walk<'a> {
    /// The first hop, refused when the initiator may not load the URL.
    pub fn new(request: &'a Request) -> Result<Walk<'a>> {
        let mut walk = Walk {
            request,
            url: secured(request, &request.url).unwrap_or_else(|| request.url.clone()),
            method: request.method,
            body: request.body.as_deref(),
            tainting: Tainting::Basic,
            site: FetchSite::None,
            crossed_origin: false,
            origin_tainted: false,
            redirects: 0,
            timing_allowed: true,
        };
        request.check_hop(&walk.url, None)?;
        walk.enter()?;
        Ok(walk)
    }

    /// The rules for going to `self.url` (main fetch): tainting and the
    /// mode's restrictions.
    fn enter(&mut self) -> Result<()> {
        let Request {
            initiator,
            mode,
            destination,
            ..
        } = self.request;
        check_local(initiator, &self.url, *destination)?;
        check_port(&self.url)?;
        check_mixed(self.request, &self.url)?;
        if let Initiator::Origin(origin) = initiator {
            let target = self.url.origin();
            self.site = self.site.max(if *origin == target {
                FetchSite::SameOrigin
            } else if site::same_site(origin, &target) {
                FetchSite::SameSite
            } else {
                FetchSite::CrossSite
            });
        } else if matches!(initiator, Initiator::LocalFile) {
            self.site = FetchSite::CrossSite;
        }
        let own = *mode == Mode::Navigate
            || matches!(initiator, Initiator::Browser)
            || matches!(self.url.scheme(), "data" | "blob" | "about")
            || initiator.same_origin(&self.url);
        if own && self.tainting == Tainting::Basic {
            return Ok(());
        }
        match mode {
            Mode::Navigate => {}
            Mode::SameOrigin => {
                return Err(Error::Blocked(format!(
                    "request to '{}' is cross-origin but mode is 'same-origin'",
                    self.url
                )));
            }
            Mode::NoCors => self.tainting = Tainting::Opaque,
            Mode::Cors => {
                // Local fonts of a local page load (Chrome).
                if !matches!(self.url.scheme(), "http" | "https")
                    && *destination != Destination::Font
                {
                    return Err(self.blocked(
                        "Cross origin requests are only supported for protocol schemes: data, http, https",
                    ));
                }
                self.tainting = Tainting::Cors;
            }
        }
        Ok(())
    }

    fn blocked(&self, why: &str) -> Error {
        let from = if self.redirects > 0 {
            format!(" (redirected from '{}')", self.request.url)
        } else {
            String::new()
        };
        Error::Blocked(format!(
            "Access to '{}'{from} from origin '{}' has been blocked by CORS policy: {why}",
            self.url,
            self.request.initiator.serialized()
        ))
    }

    /// Whether this hop may carry and store cookies (before `SameSite` and
    /// third-party blocking).
    pub fn with_credentials(&self) -> bool {
        match self.request.credentials {
            Credentials::Include => true,
            Credentials::SameOrigin => self.tainting == Tainting::Basic,
            Credentials::Omit => false,
        }
    }

    /// Which `SameSite` cookies this hop carries.
    pub fn site_context(&self) -> SiteContext {
        site_context(
            &self.request.initiator,
            self.request
                .top_level
                .as_ref()
                .filter(|_| self.request.destination != Destination::Document),
            self.request.cross_site_ancestor,
            &self.url,
            self.method,
        )
    }

    /// The origin as this hop sends it.
    fn serialized_origin(&self) -> String {
        if self.origin_tainted {
            "null".to_owned()
        } else {
            self.request.initiator.serialized()
        }
    }

    /// The `Origin` header of this hop: on CORS requests that left the
    /// origin, and on every method other than GET and HEAD.
    pub fn origin_header(&self) -> Option<String> {
        if matches!(self.request.initiator, Initiator::Browser) {
            return None;
        }
        // Chrome sends it with fonts and module scripts of the own origin,
        // too.
        let always = self.request.mode == Mode::Cors
            && matches!(
                self.request.destination,
                Destination::Font | Destination::Script
            );
        if self.tainting == Tainting::Cors || always {
            return Some(self.serialized_origin());
        }
        if matches!(self.method, Method::Get | Method::Head) {
            return None;
        }
        // Referrer policy `strict-origin-when-cross-origin`.
        let downgrade = matches!(&self.request.initiator,
            Initiator::Origin(source) if matches!(&source.origin, url::Origin::Tuple(scheme, ..) if scheme == "https"))
            && self.url.scheme() != "https";
        Some(if downgrade {
            "null".to_owned()
        } else {
            self.serialized_origin()
        })
    }

    /// The names (lowercase, sorted) of the headers a preflight must ask
    /// for; `None` when this hop needs no preflight.
    pub fn preflight(&self) -> Option<Vec<String>> {
        if self.tainting != Tainting::Cors || !self.request.unsafe_request {
            return None;
        }
        let mut names: Vec<String> = self
            .request
            .headers
            .iter()
            .filter(|(name, value)| !safelisted_request_header(name, value))
            .map(|(name, _)| name.to_ascii_lowercase())
            .filter(|name| self.carries(name))
            .collect();
        names.sort_unstable();
        names.dedup();
        let simple = matches!(self.method, Method::Get | Method::Head | Method::Post);
        (!simple || !names.is_empty()).then_some(names)
    }

    /// Whether this hop still sends the request header `name` (lowercase):
    /// a redirect that drops the body drops the headers describing it, one
    /// to another origin drops `authorization`.
    pub fn carries(&self, name: &str) -> bool {
        !(self.body.is_none() && self.request.body.is_some() && name.starts_with("content-")
            || self.crossed_origin && name == "authorization")
    }

    /// The answer to the preflight for `names` ([`Self::preflight`]).
    pub fn check_preflight(&self, names: &[String], status: u16, headers: &Headers) -> Result<()> {
        self.check_cors(headers).map_err(|why| {
            self.blocked(&format!(
                "Response to preflight request doesn't pass access control check: {why}"
            ))
        })?;
        if !(200..300).contains(&status) {
            return Err(self.blocked(&format!(
                "Response to preflight request has HTTP status {status}"
            )));
        }
        let credentials = self.with_credentials();
        let simple = matches!(self.method, Method::Get | Method::Head | Method::Post);
        let method = method_name(self.method);
        if !simple && !list_contains(headers, "access-control-allow-methods", method, credentials) {
            return Err(self.blocked(&format!(
                "Method {method} is not allowed by Access-Control-Allow-Methods"
            )));
        }
        for name in names {
            // (`*` covers `authorization`, against the standard, as in Chrome.)
            if !list_contains(headers, "access-control-allow-headers", name, credentials) {
                return Err(self.blocked(&format!(
                    "Request header field {name} is not allowed by Access-Control-Allow-Headers"
                )));
            }
        }
        Ok(())
    }

    /// The response of this hop, redirects included, against the CORS
    /// check when it needs one.
    pub fn check_response(&mut self, headers: &Headers) -> Result<()> {
        if self.tainting != Tainting::Basic {
            let origin = self.serialized_origin();
            self.timing_allowed &= headers
                .iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case("timing-allow-origin"))
                .flat_map(|(_, v)| v.split(','))
                .map(str::trim)
                .any(|o| o == "*" || o == origin);
        }
        if self.tainting != Tainting::Cors || self.url.scheme() == "file" {
            return Ok(());
        }
        self.check_cors(headers).map_err(|why| self.blocked(&why))
    }

    fn check_cors(&self, headers: &Headers) -> Result<(), String> {
        let credentials = self.with_credentials();
        let origin = self.serialized_origin();
        let mut allowed = headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("access-control-allow-origin"))
            .map(|(_, v)| v.trim());
        let Some(acao) = allowed.next() else {
            return Err(
                "No 'Access-Control-Allow-Origin' header is present on the requested resource."
                    .to_owned(),
            );
        };
        if allowed.next().is_some() {
            return Err(
                "The 'Access-Control-Allow-Origin' header contains multiple values, but only one is allowed.".to_owned(),
            );
        }
        if acao == "*" && !credentials {
            return Ok(());
        }
        if acao != origin {
            return Err(if acao == "*" {
                "The value of the 'Access-Control-Allow-Origin' header in the response must not be the wildcard '*' when the request's credentials mode is 'include'.".to_owned()
            } else {
                format!(
                    "The 'Access-Control-Allow-Origin' header has a value '{acao}' that is not equal to the supplied origin."
                )
            });
        }
        if credentials
            && header(headers, "access-control-allow-credentials").map(str::trim) != Some("true")
        {
            return Err("The value of the 'Access-Control-Allow-Credentials' header in the response must be 'true' when the request's credentials mode is 'include'.".to_owned());
        }
        Ok(())
    }

    /// Follow a response with `status` and `Location`: `false` when it is
    /// the final one. The next hop's rules apply from here on.
    pub fn redirect(&mut self, status: u16, location: Option<&str>) -> Result<bool> {
        let Some(location) = location.filter(|_| matches!(status, 301 | 302 | 303 | 307 | 308))
        else {
            return Ok(false);
        };
        match self.request.redirect {
            Redirect::Follow => {}
            Redirect::Manual => {
                self.tainting = Tainting::OpaqueRedirect;
                return Ok(false);
            }
            Redirect::Error => {
                return Err(Error::Network(format!("'{}' redirects", self.url)));
            }
        }
        if self.redirects == MAX_REDIRECTS {
            return Err(Error::Network(format!(
                "too many redirects (max {MAX_REDIRECTS})"
            )));
        }
        self.redirects += 1;
        let mut next = self.url.join(location)?;
        for check in &self.request.checks {
            if let Some(secure) = check.csp.upgraded(&next) {
                next = secure;
            }
        }
        if let Some(secure) = secured(self.request, &next) {
            next = secure;
        }
        // §10.5: web content must not reach `about:`/`file:` (or any other
        // local scheme) through a server redirect.
        if self.request.destination.is_navigation() && crate::external::is_external(&next) {
            self.request.check_hop(&next, Some(&self.request.url))?;
            return Err(Error::External(next.into()));
        }
        if !matches!(next.scheme(), "http" | "https") {
            return Err(Error::Network(format!(
                "redirect to a {}: URL refused",
                next.scheme()
            )));
        }
        if self.request.mode == Mode::Cors
            && (!next.username().is_empty() || next.password().is_some())
            && (self.tainting == Tainting::Cors || !self.request.initiator.same_origin(&next))
        {
            return Err(self.blocked("Redirect location contains a username and password."));
        }
        if next.fragment().is_none() {
            next.set_fragment(self.url.fragment());
        }
        // Fetch §4.4 HTTP-redirect fetch, step 12.
        if (status == 303 && self.method != Method::Head)
            || (matches!(status, 301 | 302) && self.method == Method::Post)
        {
            self.method = Method::Get;
            self.body = None;
        }
        if next.origin() != self.url.origin() {
            self.crossed_origin = true;
            self.origin_tainted |= !self.request.initiator.same_origin(&self.url);
        }
        self.request.check_hop(&next, Some(&self.request.url))?;
        self.url = next;
        self.enter()?;
        Ok(true)
    }
}

pub fn method_name(method: Method) -> &'static str {
    match method {
        Method::Get => "GET",
        Method::Head => "HEAD",
        Method::Post => "POST",
        Method::Put => "PUT",
        Method::Delete => "DELETE",
        Method::Patch => "PATCH",
        Method::Options => "OPTIONS",
        Method::Other(name) => name,
    }
}

/// Whether the comma-separated `list` header names `item`, or `*` for a
/// request without credentials.
fn list_contains(headers: &Headers, list: &str, item: &str, credentials: bool) -> bool {
    headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case(list))
        .flat_map(|(_, v)| v.split(','))
        .map(str::trim)
        .any(|x| x.eq_ignore_ascii_case(item) || (x == "*" && !credentials))
}

/// CORS-safelisted request header (`Accept`, `Accept-Language`,
/// `Content-Language`, simple `Content-Type` and `Range`).
pub fn safelisted_request_header(name: &str, value: &str) -> bool {
    if value.len() > 128 {
        return false;
    }
    // "CORS-unsafe request-header bytes".
    let safe = || {
        !value
            .bytes()
            .any(|b| (b < 0x20 && b != b'\t') || b == 0x7f || b"\"():<>?@[\\]{}".contains(&b))
    };
    match name.to_ascii_lowercase().as_str() {
        "accept" => safe(),
        "accept-language" | "content-language" => value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" *,-.;=".contains(&b)),
        "content-type" if !safe() => false,
        "content-type" => {
            let essence = value.split(';').next().unwrap_or("").trim();
            [
                "application/x-www-form-urlencoded",
                "multipart/form-data",
                "text/plain",
            ]
            .iter()
            .any(|simple| essence.eq_ignore_ascii_case(simple))
        }
        "range" => value.strip_prefix("bytes=").is_some_and(|range| {
            range.split_once('-').is_some_and(|(from, to)| {
                !from.is_empty() && from.bytes().chain(to.bytes()).all(|b| b.is_ascii_digit())
            })
        }),
        _ => false,
    }
}

const SAFELISTED_RESPONSE_HEADERS: &[&str] = &[
    "cache-control",
    "content-language",
    "content-length",
    "content-type",
    "expires",
    "last-modified",
    "pragma",
];

/// The headers of a response with `tainting` that script may see.
pub fn visible_headers(
    headers: Vec<(String, String)>,
    tainting: Tainting,
    credentials: Credentials,
) -> Vec<(String, String)> {
    if tainting.is_opaque() {
        return Vec::new();
    }
    let shown: Vec<bool> = headers
        .iter()
        .map(|(name, _)| {
            let is = |other: &&str| name.eq_ignore_ascii_case(other);
            if ["set-cookie", "set-cookie2"].iter().any(is) {
                return false;
            }
            tainting == Tainting::Basic
                || SAFELISTED_RESPONSE_HEADERS.iter().any(is)
                || list_contains(
                    &headers,
                    "access-control-expose-headers",
                    name,
                    credentials == Credentials::Include,
                )
        })
        .collect();
    let mut shown = shown.into_iter();
    let mut headers = headers;
    headers.retain(|_| shown.next().unwrap_or(false));
    // (Script sees the bytes of a value, each as a character.)
    for (_, value) in headers.iter_mut().filter(|(_, v)| !v.is_ascii()) {
        *value = value.bytes().map(char::from).collect();
    }
    headers
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Origin;
    use crate::net::{Client, Source};

    const A: &str = "https://a.test/page";

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    fn by(page: &str, target: &str, destination: Destination) -> Request {
        Request::from_client(url(target), destination, &Client::top(url(page)))
    }

    fn cors(target: &str, credentials: Credentials) -> Request {
        Request {
            mode: Mode::Cors,
            credentials,
            unsafe_request: true,
            ..by(A, target, Destination::Other)
        }
    }

    fn headers(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    /// Follow a 302 to `to`.
    fn hop(walk: &mut Walk<'_>, to: &str) {
        assert!(walk.redirect(302, Some(to)).unwrap());
    }

    /// What becomes of a request for `target`: where it goes, or how the
    /// console's line goes on.
    fn goes(request: &Request) -> String {
        match Walk::new(request) {
            Ok(walk) => walk.url.to_string(),
            Err(Error::Blocked(why)) => {
                let why = why.strip_prefix(MIXED_CONTENT).expect("mixed content");
                let (_, why) = why.split_once("requested an ").unwrap();
                why.split_once(". This request has been blocked")
                    .unwrap()
                    .0
                    .to_owned()
            }
            Err(e) => panic!("{e}"),
        }
    }

    #[test]
    fn secure_pages_take_nothing_from_the_network_in_between() {
        use Destination::{Document, Font, Frame, Image, Other, Script, Style, Track};
        let refused = |what: &str| format!("insecure {what} 'http://b.test/x'");
        for (destination, what) in [
            (Script, "script"),
            (Style, "stylesheet"),
            (Font, "font"),
            (Track, "text track"),
            (Other, "resource"),
            (Frame, "frame"),
        ] {
            assert_eq!(goes(&by(A, "http://b.test/x", destination)), refused(what));
            // Its own host as well; other ports; not this computer.
            assert!(goes(&by(A, "http://a.test:8080/x", destination)).starts_with("insecure"));
            assert!(goes(&by(A, "http://127.0.0.1.b.test/", destination)).starts_with("insecure"));
            for here in [
                "http://localhost:3000/",
                "http://a.localhost/",
                "http://127.0.0.1/",
                "http://127.9.9.9:81/",
                "http://[::1]/",
                "https://b.test/",
            ] {
                assert_eq!(goes(&by(A, here, destination)), here);
            }
            // Nobody vouched for a page over `http`.
            let plain = by("http://a.test/", "http://b.test/x", destination);
            assert_eq!(goes(&plain), "http://b.test/x");
        }
        // Pictures and films, also on the way; to servers without a name.
        let film = Request {
            passive: true,
            ..by(A, "http://b.test:8080/x", Other)
        };
        assert_eq!(goes(&film), "https://b.test:8080/x");
        let picture = by(A, "http://b.test/x", Image);
        assert_eq!(goes(&picture), "https://b.test/x");
        assert!(
            upgrade_note(&picture)
                .unwrap()
                .contains("'http://b.test/x'")
        );
        let mut walk = Walk::new(&picture).unwrap();
        hop(&mut walk, "http://c.test/y");
        assert_eq!(walk.url.as_str(), "https://c.test/y");
        assert!(!is_mixed(&picture, &walk.url));
        let camera = by(A, "http://10.0.0.5/x", Image);
        assert_eq!(goes(&camera), "http://10.0.0.5/x");
        assert!(is_mixed(&camera, &camera.url) && upgrade_note(&camera).is_none());
        assert!(!is_mixed(
            &by("http://a.test/", "http://b.test/", Image),
            &url("http://b.test/")
        ));

        // Every hop of a redirect.
        for destination in [Script, Style, Other, Frame] {
            let request = Request {
                mode: if destination == Frame {
                    Mode::Navigate
                } else {
                    Mode::NoCors
                },
                ..by(A, "https://b.test/r", destination)
            };
            let mut walk = Walk::new(&request).unwrap();
            let away = walk.redirect(302, Some("http://b.test/x"));
            assert!(matches!(away, Err(Error::Blocked(why)) if why.starts_with(MIXED_CONTENT)));
        }
        // The user goes where he likes, and saves what he likes.
        assert_eq!(goes(&by(A, "http://b.test/x", Document)), "http://b.test/x");
        let download = Request {
            mode: Mode::Navigate,
            passive: true,
            ..by(A, "http://b.test/x", Other)
        };
        assert_eq!(goes(&download), "http://b.test/x");
    }

    #[test]
    fn documents_in_secure_pages_are_as_strict() {
        let script = |initiator: Source, own: &str, top: &str| {
            let mut client = Client::top(url(own));
            client.initiator = Initiator::Origin(initiator);
            client.top_level = url(top);
            let request =
                Request::from_client(url("http://b.test/x"), Destination::Script, &client);
            let socket = check_socket(&client, &url("ws://b.test/x")).is_ok();
            let here = check_socket(&client, &url("ws://localhost:1/x")).is_ok();
            assert!(here && Walk::new(&request).is_ok() == socket);
            socket
        };
        let (https, http) = ("https://a.test/", "http://a.test/");
        let of = |page: &str| Source::from(url(page).origin());
        let none = || Source::from(Origin::new_opaque());
        // Without an origin (sandboxed, `data:`), in a page over `https` or
        // from an address over it.
        assert!(!script(none(), https, https));
        assert!(!script(none(), "data:text/html,x", https));
        assert!(!script(none(), https, http));
        assert!(script(none(), http, http));
        // … or from a document over it, whatever its address.
        let inner = |secure| {
            let source = Source {
                secure,
                ..Origin::new_opaque().into()
            };
            script(source, "about:srcdoc", http)
        };
        assert!(!inner(true) && inner(false));
        // `about:blank`, `blob:` workers: by their origin.
        assert!(!script(of(https), "about:blank", http));
        assert!(!script(of(https), "blob:https://a.test/1", http));
        assert!(script(of(http), http, http));
        // A referrer says nothing of who asks.
        assert!(script(of(http), https, http));
    }

    /// Every hop is still checked; the target is neither visited nor shown.
    #[test]
    fn redirects_stop_or_fail_on_request() {
        let to = Some("https://c.test/secret");
        let mut request = cors("https://b.test/r", Credentials::SameOrigin);
        request.redirect = Redirect::Manual;
        let mut walk = Walk::new(&request).unwrap();
        assert!(walk.check_response(&[]).is_err());
        assert!(!walk.redirect(200, None).unwrap());
        assert_eq!(walk.tainting, Tainting::Cors);
        assert!(!walk.redirect(302, to).unwrap());
        assert_eq!(walk.tainting, Tainting::OpaqueRedirect);
        assert_eq!(walk.url.as_str(), "https://b.test/r");
        let location = vec![("location".to_owned(), "https://c.test/secret".to_owned())];
        assert!(visible_headers(location, walk.tainting, Credentials::SameOrigin).is_empty());

        request.redirect = Redirect::Error;
        assert!(Walk::new(&request).unwrap().redirect(302, to).is_err());
    }

    #[test]
    fn a_redirect_out_of_the_origin_drops_credentials_and_needs_cors() {
        let request = cors("https://a.test/r", Credentials::SameOrigin);
        let mut walk = Walk::new(&request).unwrap();
        assert!(walk.with_credentials() && walk.origin_header().is_none());
        assert!(walk.check_response(&[]).is_ok());
        hop(&mut walk, "https://b.test/x");
        assert!(!walk.with_credentials());
        assert_eq!(walk.origin_header().as_deref(), Some("https://a.test"));
        assert!(walk.check_response(&[]).is_err());
        assert!(
            walk.check_response(&headers(&[("Access-Control-Allow-Origin", "*")]))
                .is_ok()
        );
        // Back home: still tainted, and the origin is no longer vouched for.
        hop(&mut walk, "https://a.test/back");
        assert_eq!(walk.tainting, Tainting::Cors);
        assert!(!walk.with_credentials());
        assert_eq!(walk.origin_header().as_deref(), Some("null"));
        assert!(
            walk.check_response(&headers(&[(
                "Access-Control-Allow-Origin",
                "https://a.test"
            )]))
            .is_err()
        );
    }

    #[test]
    fn no_cors_chains_stay_opaque_and_same_origin_mode_fails() {
        let request = by(A, "https://a.test/i", Destination::Image);
        let mut walk = Walk::new(&request).unwrap();
        assert_eq!(walk.tainting, Tainting::Basic);
        hop(&mut walk, "https://b.test/i");
        hop(&mut walk, "https://a.test/i2");
        assert_eq!(walk.tainting, Tainting::Opaque);
        assert!(walk.with_credentials());

        let request = Request {
            mode: Mode::SameOrigin,
            ..by(A, "https://a.test/w.js", Destination::Script)
        };
        let mut walk = Walk::new(&request).unwrap();
        assert!(walk.redirect(302, Some("https://b.test/w.js")).is_err());
    }

    #[test]
    fn preflights_follow_the_chain() {
        let mut request = cors("https://a.test/r", Credentials::Include);
        request.headers = headers(&[("X-Token", "1"), ("Accept", "a/b"), ("Authorization", "x")]);
        let mut walk = Walk::new(&request).unwrap();
        assert!(walk.preflight().is_none(), "same origin");
        assert!(walk.redirect(307, Some("https://b.test/x")).unwrap());
        let names = walk.preflight().unwrap();
        assert_eq!(names, ["x-token"], "authorization was for a.test");
        let ok = [
            ("Access-Control-Allow-Origin", "https://a.test"),
            ("Access-Control-Allow-Credentials", "true"),
        ];
        assert!(walk.check_preflight(&names, 200, &headers(&ok)).is_err());
        let mut list = headers(&ok);
        list.extend(headers(&[("Access-Control-Allow-Headers", "*")]));
        assert!(
            walk.check_preflight(&names, 200, &list).is_err(),
            "no wildcard with credentials"
        );
        list.extend(headers(&[("access-control-allow-headers", "X-Token")]));
        assert!(walk.check_preflight(&names, 200, &list).is_ok());
        assert!(walk.check_preflight(&names, 302, &list).is_err());
    }

    /// The first request, every redirect and every local network host.
    #[test]
    fn bad_ports_are_refused_on_every_hop() {
        assert!(BAD_PORTS.is_sorted());
        for port in [0, 25, 6667, 10080] {
            let target = format!("http://192.168.0.1:{port}/");
            let request = by(A, &target, Destination::Image);
            assert!(matches!(Walk::new(&request), Err(Error::Blocked(_))));
            let request = by(A, "https://b.test/r", Destination::Image);
            let mut walk = Walk::new(&request).unwrap();
            assert!(walk.redirect(302, Some(&target)).is_err());
        }
        let ok = |s: &str| check_port(&url(s)).is_ok();
        assert!(ok("http://a.test/") && ok("https://a.test:8443/") && ok("ws://a.test:80/"));
        assert!(!ok("ws://a.test:25/") && !ok("wss://a.test:6000/"));
    }

    #[test]
    fn unsafe_bytes_need_a_preflight() {
        let safe = safelisted_request_header;
        assert!(safe("Accept", "text/html, */*;q=0.8"));
        assert!(safe("Content-Type", "text/plain;charset=UTF-8"));
        assert!(safe("Accept-Language", "en-US,en;q=0.9"));
        for value in ["x\r\nCookie: a=b", "a\"b", "a:b", "{}", "\x7f"] {
            assert!(!safe("Accept", value), "{value:?}");
            assert!(!safe("Accept-Language", value), "{value:?}");
            assert!(!safe("Content-Type", &format!("text/plain;{value}")));
        }
    }

    #[test]
    fn post_origin_header() {
        let mut request = by(A, "https://b.test/login", Destination::Document);
        assert_eq!(Walk::new(&request).unwrap().origin_header(), None);
        request.method = Method::Post;
        let mut walk = Walk::new(&request).unwrap();
        assert_eq!(walk.origin_header().as_deref(), Some("https://a.test"));
        assert!(walk.redirect(307, Some("https://c.test/login")).unwrap());
        assert_eq!(walk.origin_header().as_deref(), Some("null"));
    }

    #[test]
    fn local_urls_are_for_local_pages_and_the_user() {
        let web = Initiator::of(&url(A));
        let file = Initiator::of(&url("file:///C:/a.html"));
        let user = Initiator::Browser;
        let check = |who: &Initiator, to: &str, destination| {
            check_local(who, &url(to), destination).is_ok()
        };
        for destination in [
            Destination::Document,
            Destination::Frame,
            Destination::Image,
        ] {
            assert!(!check(&web, "file:///C:/x.png", destination));
            assert!(check(&file, "file:///C:/x.png", destination));
            assert!(check(&user, "file:///C:/x.png", destination));
            for who in [&web, &file, &user] {
                assert!(!check(who, "file://server/share/x.png", destination));
            }
            assert!(!check(&web, "about:settings", destination));
            assert!(!check(&web, "view-source:file:///C:/", destination));
            assert!(check(&web, "about:blank", destination));
        }
        assert!(!check(&web, "data:text/html,x", Destination::Document));
        assert!(check(&web, "data:text/html,x", Destination::Frame));
        assert!(!check(&web, "blob:https://b.test/1", Destination::Frame));
        assert!(check(&web, "blob:https://a.test/1", Destination::Frame));
        // A frame of unknown origin (sandboxed, `data:`) is web content.
        let unknown = Request::get(url("file:///C:/x"), Destination::Image);
        assert!(Walk::new(&unknown).is_err());
    }

    #[test]
    fn site_contexts() {
        let context = |request: &Request| Walk::new(request).unwrap().site_context();
        // Top-level navigations: typed, same site, link, form.
        let typed = Request::from_browser(url(A), Destination::Document);
        assert_eq!(context(&typed), SiteContext::Strict);
        let nav = |page| by(page, "https://www.a.test/", Destination::Document);
        assert_eq!(context(&nav(A)), SiteContext::Strict);
        assert_eq!(context(&nav("http://a.test/")), SiteContext::Lax);
        let mut post = nav("https://evil.test/");
        assert_eq!(context(&post), SiteContext::Lax);
        post.method = Method::Post;
        assert_eq!(context(&post), SiteContext::LaxUnsafe);
        // Subresources and frames.
        let image = by("https://evil.test/", A, Destination::Image);
        assert_eq!(context(&image), SiteContext::CrossSite);
        // From a cross-site frame back to the top-level site.
        let back = Request {
            top_level: Some(url(A)),
            ..by("https://evil.test/", A, Destination::Image)
        };
        assert_eq!(context(&back), SiteContext::CrossSite);
        let frame = by("https://evil.test/", A, Destination::Frame);
        assert_eq!(context(&frame), SiteContext::CrossSite);
        assert_eq!(context(&by(A, A, Destination::Image)), SiteContext::Strict);
        // a.test in evil.test in a.test.
        let nested = Request {
            cross_site_ancestor: true,
            ..by(A, A, Destination::Image)
        };
        assert_eq!(context(&nested), SiteContext::CrossSite);
    }

    #[test]
    fn script_sees_safelisted_and_exposed_headers() {
        let all = headers(&[
            ("Content-Type", "a/b"),
            ("X-A", "1"),
            ("X-B", "2"),
            ("Set-Cookie", "c=d"),
            ("Access-Control-Expose-Headers", "x-a"),
        ]);
        let names = |tainting| {
            visible_headers(all.clone(), tainting, Credentials::SameOrigin)
                .into_iter()
                .map(|(k, _)| k)
                .collect::<Vec<_>>()
        };
        assert_eq!(names(Tainting::Cors), ["Content-Type", "X-A"]);
        assert_eq!(names(Tainting::Basic).len(), 4);
        assert!(names(Tainting::Opaque).is_empty());
    }
}
