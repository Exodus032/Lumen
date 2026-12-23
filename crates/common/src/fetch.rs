//! The security rules of one fetch, without IO: which URLs an initiator may
//! load, and what every hop of a redirect chain may send and reveal
//! (Fetch standard §4.1 main fetch, §4.4 HTTP-redirect fetch, §4.8 CORS
//! preflight, §4.9 CORS check; RFC 6265bis `SameSite`). The fetcher drives a
//! [`Walk`] hop by hop; test fetchers share it.

use crate::net::{Credentials, Destination, Initiator, Method, Mode, Redirect, Request, Tainting};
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
}

impl<'a> Walk<'a> {
    /// The first hop, refused when the initiator may not load the URL.
    pub fn new(request: &'a Request) -> Result<Walk<'a>> {
        let mut walk = Walk {
            request,
            url: request.url.clone(),
            method: request.method,
            body: request.body.as_deref(),
            tainting: Tainting::Basic,
            site: FetchSite::None,
            crossed_origin: false,
            origin_tainted: false,
            redirects: 0,
        };
        request.check_policies()?;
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
    pub fn check_response(&self, headers: &Headers) -> Result<()> {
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
        // §10.5: web content must not reach `about:`/`file:` (or any other
        // local scheme) through a server redirect.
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
    match name.to_ascii_lowercase().as_str() {
        "accept" | "accept-language" | "content-language" => true,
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
    headers
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::Client;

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
