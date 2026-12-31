//! Network requests from script (`fetch`, XHR, module scripts): request
//! planning (URL, method, headers, mixed content) and blocking execution with
//! response filtering, per the Fetch standard subset of `PLAN.md` §8.2
//! "Networking from script". Origins, credentials, CORS checks and preflights
//! are the fetcher's (`lumen_common::fetch`).
//!
//! Execution is blocking: `fetch`/async XHR call [`execute`] on helper
//! threads; synchronous XHR and the module loader call it on the tab thread.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use lumen_common::farewell::Hold;
use lumen_common::fetch::{method_name, safelisted_request_header, visible_headers};
use lumen_common::integrity::Integrity;
use lumen_common::net::{
    AskedBy, CacheMode, Client, Credentials, Destination, Fetcher, Initiator, Method, Mode,
    Redirect, Request, ResponseHead, Tainting, Watch,
};
use lumen_common::{Origin, Url};

/// A request as described by script.
#[derive(Clone, Debug)]
pub(crate) struct ScriptRequest {
    pub url: String,
    pub method: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub mode: Mode,
    pub credentials: Credentials,
    pub destination: Destination,
    pub cache: CacheMode,
    pub redirect: Redirect,
    /// `integrity` metadata.
    pub integrity: String,
    /// The request's own referrer policy.
    pub referrer_policy: Option<lumen_common::net::ReferrerPolicy>,
    /// The referrer it names instead of the page (empty: none).
    pub referrer: Option<String>,
    /// It outlives the document.
    pub keepalive: bool,
    /// For the developer tools: `Fetch` or `XHR` and where that was called.
    pub by: Option<String>,
}

/// Bytes the bodies of a document's `keepalive` requests may have together.
pub(crate) const KEEPALIVE_QUOTA: usize = 64 << 10;

/// A `keepalive` request under way: the browser waits for it as it quits, and
/// its body counts towards the document's [`KEEPALIVE_QUOTA`].
pub(crate) struct Kept {
    bytes: usize,
    all: Arc<AtomicUsize>,
    _hold: Hold,
}

impl Kept {
    /// `None`: the quota is used up.
    pub fn new(request: &Request, all: &Arc<AtomicUsize>) -> Option<Kept> {
        let bytes = request.body.as_ref().map_or(0, Vec::len);
        all.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
            Some(used + bytes).filter(|&used| used <= KEEPALIVE_QUOTA)
        })
        .ok()?;
        Some(Kept {
            bytes,
            all: Arc::clone(all),
            _hold: Hold::new(),
        })
    }
}

impl Drop for Kept {
    fn drop(&mut self) {
        self.all.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

/// A finished response visible to script.
#[derive(Clone, Debug)]
pub(crate) struct ScriptResponse {
    pub url: Url,
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub kind: Tainting,
    pub redirected: bool,
}

const FORBIDDEN_HEADERS: &[&str] = &[
    "accept-charset",
    "accept-encoding",
    "access-control-request-headers",
    "access-control-request-method",
    "connection",
    "content-length",
    "cookie",
    "cookie2",
    "date",
    "dnt",
    "expect",
    "host",
    "keep-alive",
    "origin",
    "referer",
    "set-cookie",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "via",
];

fn forbidden_header(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    FORBIDDEN_HEADERS.contains(&n.as_str()) || n.starts_with("proxy-") || n.starts_with("sec-")
}

/// `Response.type`.
pub(crate) fn type_name(tainting: Tainting) -> &'static str {
    match tainting {
        Tainting::Basic => "basic",
        Tainting::Cors => "cors",
        Tainting::Opaque => "opaque",
        Tainting::OpaqueRedirect => "opaqueredirect",
    }
}

fn potentially_trustworthy(url: &Url) -> bool {
    match url.scheme() {
        "https" | "wss" | "file" | "data" | "about" | "blob" => true,
        _ => lumen_common::net::on_this_computer(url),
    }
}

/// Check and translate a script request issued by `client` (relative URLs
/// resolve against `base`). The fetcher enforces its mode, credentials and
/// preflight on every hop.
pub(crate) fn plan(client: &Client, base: &Url, req: ScriptRequest) -> Result<Request, String> {
    let url = base
        .join(req.url.trim())
        .map_err(|e| format!("invalid URL '{}': {e}", req.url))?;
    let url = client
        .csp
        .as_ref()
        .and_then(|csp| csp.upgraded(&url))
        .unwrap_or(url);
    if !matches!(url.scheme(), "http" | "https" | "data" | "file" | "about") {
        return Err(format!("URL scheme '{}' is not supported", url.scheme()));
    }
    // (A `blob:` worker has no scheme of its own to go by.)
    let secure = client.url.scheme() == "https"
        || matches!(&client.initiator, Initiator::Origin(source)
            if matches!(&source.origin, Origin::Tuple(scheme, ..) if scheme == "https"));
    if secure && !potentially_trustworthy(&url) {
        return Err(format!(
            "Mixed Content: the page at '{}' was loaded over HTTPS, but requested an insecure resource '{url}'; the request has been blocked",
            client.url
        ));
    }
    let forbidden = |m: &&str| m.eq_ignore_ascii_case(&req.method);
    let method = match ["CONNECT", "TRACE", "TRACK"].iter().find(|m| forbidden(m)) {
        Some(_) => None,
        None => Method::named(&req.method),
    }
    .ok_or_else(|| format!("unsupported method '{}'", req.method))?;
    let no_cors = req.mode == Mode::NoCors;
    if no_cors && !matches!(method, Method::Get | Method::Head | Method::Post) {
        return Err(format!(
            "'{}' is not allowed in no-cors mode",
            method_name(method)
        ));
    }
    let mut request = Request::from_client(url, req.destination, client);
    request.method = method;
    request.headers = req.headers;
    request.headers.retain(|(name, value)| {
        !forbidden_header(name) && (!no_cors || safelisted_request_header(name, value))
    });
    request.body = req
        .body
        .filter(|_| !matches!(method, Method::Get | Method::Head));
    request.mode = req.mode;
    request.credentials = req.credentials;
    request.cache = req.cache;
    request.unsafe_request = true;
    request.redirect = req.redirect;
    request.keepalive = req.keepalive;
    if let Some(policy) = req.referrer_policy {
        request.referrer_policy = policy;
    }
    match req.referrer.as_deref() {
        Some("") => request.referrer = None,
        Some(other) => {
            // (Another page of its origin.)
            let own = Url::parse(other).ok();
            let same = |u: &Url| u.origin() == client.url.origin();
            request.referrer = own.filter(same).or(request.referrer);
        }
        None => {}
    }
    if let (Some(integrity), _) = Integrity::parse(&req.integrity) {
        request.set_integrity(integrity.into());
    }
    request.watch = req.by.as_deref().map(|by| {
        let (kind, place) = by.split_once(' ').unwrap_or((by, ""));
        Watch(Arc::new(AskedBy {
            kind: if kind == "XHR" { "XHR" } else { "Fetch" },
            place: place.to_owned(),
        }))
    });
    Ok(request)
}

/// A `blob:` URL registered by another realm of `client`'s origin (a
/// worker's, for its page).
pub(crate) fn fetch_blob(
    fetcher: &dyn Fetcher,
    client: &Client,
    href: &str,
) -> Option<ScriptResponse> {
    let url = Url::parse(href).ok().filter(|u| u.scheme() == "blob")?;
    let response = fetcher
        .fetch(&Request::from_client(url, Destination::Other, client))
        .ok()?;
    Some(ScriptResponse {
        url: response.url,
        status: response.status,
        headers: response
            .headers
            .into_iter()
            .map(|(k, v)| (k.to_ascii_lowercase(), v))
            .collect(),
        body: response.body,
        kind: response.tainting,
        redirected: false,
    })
}

/// The view script gets of a response head: nothing of an opaque one.
pub(crate) fn stream_head(request: &Request, head: ResponseHead) -> crate::shared::StreamHead {
    let opaque = head.tainting.is_opaque();
    let status = if opaque { 0 } else { head.status };
    crate::shared::StreamHead {
        redirected: !opaque && head.url != request.url,
        url: head.url,
        status,
        status_text: status_text(status),
        headers: visible_headers(head.headers, head.tainting, request.credentials),
        kind: head.tainting,
    }
}

/// Run `request` to completion and filter the response for script.
pub(crate) fn execute(fetcher: &dyn Fetcher, request: &Request) -> Result<ScriptResponse, String> {
    let resp = guarded(|| fetcher.fetch(request))?.map_err(|e| e.to_string())?;
    request
        .verify(&resp)
        .map_err(|why| match request.destination {
            Destination::Other => format!(
                "{why}\nFetch API cannot load {}. SRI's integrity checks failed.",
                request.url
            ),
            _ => why,
        })?;
    let opaque = resp.tainting.is_opaque();
    Ok(ScriptResponse {
        redirected: !opaque && resp.url != request.url,
        url: resp.url,
        status: if opaque { 0 } else { resp.status },
        headers: visible_headers(resp.headers, resp.tainting, request.credentials),
        body: if opaque { Vec::new() } else { resp.body },
        kind: resp.tainting,
    })
}

/// Run `work`; a panic in it is an error, so that whoever waits for the
/// result hears of it.
pub(crate) fn guarded<T>(work: impl FnOnce() -> T) -> Result<T, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
        .map_err(|_| "the request failed unexpectedly".to_owned())
}

/// Reason phrase for `statusText`.
pub(crate) fn status_text(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        206 => "Partial Content",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        410 => "Gone",
        412 => "Precondition Failed",
        413 => "Payload Too Large",
        415 => "Unsupported Media Type",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_common::fakes::MapFetcher;
    use lumen_common::net::Response;

    fn req(
        url: &str,
        method: &str,
        headers: &[(&str, &str)],
        mode: Mode,
        credentials: Credentials,
    ) -> ScriptRequest {
        ScriptRequest {
            url: url.into(),
            method: method.into(),
            headers: headers
                .iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect(),
            body: None,
            mode,
            credentials,
            destination: Destination::Other,
            cache: CacheMode::Default,
            redirect: Redirect::Follow,
            integrity: String::new(),
            referrer_policy: None,
            referrer: None,
            keepalive: false,
            by: None,
        }
    }

    fn plan_at(doc: &str, req: ScriptRequest) -> Result<Request, String> {
        let client = Client::top(Url::parse(doc).unwrap());
        plan(&client, &client.url, req)
    }

    fn fetcher(url: &str, headers: &[(&str, &str)]) -> MapFetcher {
        MapFetcher::new().with_response(
            url,
            Response {
                url: Url::parse(url).unwrap(),
                status: 200,
                headers: headers
                    .iter()
                    .map(|(a, b)| (a.to_string(), b.to_string()))
                    .collect(),
                body: b"ok".to_vec(),
                tainting: Tainting::Basic,
            },
        )
    }

    #[test]
    fn responses_are_filtered_by_tainting() {
        let there = "https://b.test/x";
        let get = |mode, credentials| {
            plan_at("https://a.test/", req(there, "GET", &[], mode, credentials)).unwrap()
        };
        let star = fetcher(
            there,
            &[
                ("Access-Control-Allow-Origin", "*"),
                ("X-Secret", "1"),
                ("Content-Type", "text/plain"),
            ],
        );
        let r = execute(&star, &get(Mode::Cors, Credentials::SameOrigin)).unwrap();
        assert_eq!((r.kind, r.status), (Tainting::Cors, 200));
        let names: Vec<&str> = r.headers.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(names, ["Content-Type"]);
        assert!(
            execute(&star, &get(Mode::Cors, Credentials::Include))
                .unwrap_err()
                .contains("must not be the wildcard '*'")
        );
        assert!(execute(&star, &get(Mode::SameOrigin, Credentials::SameOrigin)).is_err());
        let r = execute(&star, &get(Mode::NoCors, Credentials::SameOrigin)).unwrap();
        assert_eq!(
            (r.kind, r.status, r.headers.len(), r.body.len()),
            (Tainting::Opaque, 0, 0, 0)
        );
    }

    #[test]
    fn mixed_content_and_forbidden_headers() {
        let at = |url, method, headers: &[(&str, &str)], mode| {
            plan_at(
                "https://a.test/",
                req(url, method, headers, mode, Credentials::SameOrigin),
            )
        };
        assert!(
            at("http://a.test/x", "GET", &[], Mode::Cors)
                .unwrap_err()
                .contains("Mixed Content")
        );
        assert!(at("http://localhost/x", "GET", &[], Mode::Cors).is_ok());
        let request = at("/x", "POST", &[("Cookie", "a=b"), ("X-A", "1")], Mode::Cors).unwrap();
        assert_eq!(request.url.as_str(), "https://a.test/x");
        assert_eq!(request.method, Method::Post);
        assert_eq!(request.headers, [("X-A".to_owned(), "1".to_owned())]);
        assert!(at("/", "TRACE", &[], Mode::Cors).is_err());
        // No-CORS requests are limited everywhere: a redirect may take them
        // to another origin.
        assert!(at("/", "PUT", &[], Mode::NoCors).is_err());
        let request = at(
            "/x",
            "POST",
            &[("X-A", "1"), ("Accept", "a/b")],
            Mode::NoCors,
        )
        .unwrap();
        assert_eq!(request.headers, [("Accept".to_owned(), "a/b".to_owned())]);
    }
}
