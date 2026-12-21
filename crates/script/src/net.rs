//! Network requests from script (`fetch`, XHR, module scripts): request
//! planning (URL, method, headers, credentials, CORS mode, mixed content) and
//! blocking execution with preflight and response checks/filtering, per the
//! Fetch standard subset of `PLAN.md` §8.2 "Networking from script".
//!
//! Execution is blocking: `fetch`/async XHR call [`execute`] on helper
//! threads; synchronous XHR and the module loader call it on the tab thread.

use lumen_common::Url;
use lumen_common::net::{
    CacheMode, Credentials, Destination, Fetcher, Method, Request, ResponseHead,
};

/// Fetch "mode".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Cors,
    NoCors,
    SameOrigin,
}

/// Fetch "credentials mode".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CredMode {
    Omit,
    SameOrigin,
    Include,
}

/// Response tainting as exposed to `Response.type`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RespType {
    Basic,
    Cors,
    Opaque,
}

impl RespType {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            RespType::Basic => "basic",
            RespType::Cors => "cors",
            RespType::Opaque => "opaque",
        }
    }
}

/// A request as described by script.
#[derive(Clone, Debug)]
pub(crate) struct ScriptRequest {
    pub url: String,
    pub method: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub mode: Mode,
    pub credentials: CredMode,
    pub destination: Destination,
    pub cache: CacheMode,
}

/// A checked request, ready to execute.
#[derive(Clone, Debug)]
pub(crate) struct Plan {
    pub request: Request,
    origin: String,
    cross_origin: bool,
    mode: Mode,
    /// Cross-origin request that carries credentials.
    include_credentials: bool,
    preflight: Option<Request>,
    method_name: String,
    /// Lowercased names of non-safelisted request headers.
    unsafe_headers: Vec<String>,
}

/// A finished response visible to script.
#[derive(Clone, Debug)]
pub(crate) struct ScriptResponse {
    pub url: Url,
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub kind: RespType,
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

const SAFELISTED_RESPONSE_HEADERS: &[&str] = &[
    "cache-control",
    "content-language",
    "content-length",
    "content-type",
    "expires",
    "last-modified",
    "pragma",
];

fn forbidden_header(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    FORBIDDEN_HEADERS.contains(&n.as_str()) || n.starts_with("proxy-") || n.starts_with("sec-")
}

/// CORS-safelisted request header (`Accept`, `Accept-Language`,
/// `Content-Language`, simple `Content-Type`).
fn safelisted_request_header(name: &str, value: &str) -> bool {
    if value.len() > 128 {
        return false;
    }
    match name.to_ascii_lowercase().as_str() {
        "accept" | "accept-language" | "content-language" => true,
        "content-type" => {
            let essence = value
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            matches!(
                essence.as_str(),
                "application/x-www-form-urlencoded" | "multipart/form-data" | "text/plain"
            )
        }
        _ => false,
    }
}

fn parse_method(m: &str) -> Option<(Method, String)> {
    let upper = m.to_ascii_uppercase();
    let method = match upper.as_str() {
        "GET" => Method::Get,
        "HEAD" => Method::Head,
        "POST" => Method::Post,
        "PUT" => Method::Put,
        "DELETE" => Method::Delete,
        "PATCH" => Method::Patch,
        "OPTIONS" => Method::Options,
        _ => return None,
    };
    Some((method, upper))
}

/// The document origin as sent in `Origin` (`"null"` for opaque origins).
pub(crate) fn origin_of(url: &Url) -> String {
    url.origin().ascii_serialization()
}

fn same_origin(a: &Url, b: &Url) -> bool {
    let (oa, ob) = (a.origin(), b.origin());
    oa.is_tuple() && oa == ob
}

fn potentially_trustworthy(url: &Url) -> bool {
    match url.scheme() {
        "https" | "wss" | "file" | "data" | "about" | "blob" => true,
        _ => matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")),
    }
}

/// Check and translate a script request issued by the document at
/// `doc_url` (relative URLs resolve against `base`).
pub(crate) fn plan(doc_url: &Url, base: &Url, req: ScriptRequest) -> Result<Plan, String> {
    let url = base
        .join(req.url.trim())
        .map_err(|e| format!("invalid URL '{}': {e}", req.url))?;
    if !matches!(url.scheme(), "http" | "https" | "data" | "file" | "about") {
        return Err(format!("URL scheme '{}' is not supported", url.scheme()));
    }
    if doc_url.scheme() == "https" && !potentially_trustworthy(&url) {
        return Err(format!(
            "Mixed Content: the page at '{doc_url}' was loaded over HTTPS, but requested an insecure resource '{url}'; the request has been blocked"
        ));
    }
    let (method, method_name) =
        parse_method(&req.method).ok_or_else(|| format!("unsupported method '{}'", req.method))?;
    if method == Method::Options && req.mode == Mode::NoCors {
        return Err("'OPTIONS' is not allowed in no-cors mode".to_owned());
    }
    let local_scheme = matches!(url.scheme(), "data" | "about");
    let cross_origin = !local_scheme && !same_origin(doc_url, &url);
    let origin = origin_of(doc_url);

    let mut headers: Vec<(String, String)> = Vec::new();
    let mut unsafe_headers = Vec::new();
    for (name, value) in req.headers {
        if forbidden_header(&name) {
            continue;
        }
        if !safelisted_request_header(&name, &value) {
            let lower = name.to_ascii_lowercase();
            if !unsafe_headers.contains(&lower) {
                unsafe_headers.push(lower);
            }
        }
        headers.push((name, value));
    }
    unsafe_headers.sort();
    let simple_method = matches!(method, Method::Get | Method::Head | Method::Post);

    let mut mode = req.mode;
    if cross_origin {
        match mode {
            Mode::SameOrigin => {
                return Err(format!(
                    "request to '{url}' is cross-origin but mode is 'same-origin'"
                ));
            }
            Mode::NoCors => {
                if !simple_method {
                    return Err(format!("'{method_name}' is not allowed in no-cors mode"));
                }
                headers.retain(|(n, v)| safelisted_request_header(n, v));
                unsafe_headers.clear();
            }
            Mode::Cors => {}
        }
    } else {
        mode = Mode::SameOrigin;
    }

    let include_credentials = match req.credentials {
        CredMode::Omit => false,
        CredMode::SameOrigin => !cross_origin,
        CredMode::Include => true,
    };
    if cross_origin {
        headers.push(("Origin".to_owned(), origin.clone()));
    }
    let preflight =
        (cross_origin && mode == Mode::Cors && (!simple_method || !unsafe_headers.is_empty()))
            .then(|| {
                let mut h = vec![
                    ("Origin".to_owned(), origin.clone()),
                    (
                        "Access-Control-Request-Method".to_owned(),
                        method_name.clone(),
                    ),
                ];
                if !unsafe_headers.is_empty() {
                    h.push((
                        "Access-Control-Request-Headers".to_owned(),
                        unsafe_headers.join(","),
                    ));
                }
                Request {
                    url: url.clone(),
                    method: Method::Options,
                    headers: h,
                    body: None,
                    destination: req.destination,
                    referrer: Some(doc_url.clone()),
                    cache: CacheMode::NoStore,
                    credentials: Credentials::Omit,
                    top_level: Some(doc_url.clone()),
                }
            });
    let body = if matches!(method, Method::Get | Method::Head) {
        None
    } else {
        req.body
    };
    let request = Request {
        url,
        method,
        headers,
        body,
        destination: req.destination,
        referrer: Some(doc_url.clone()),
        cache: req.cache,
        credentials: if include_credentials {
            Credentials::Include
        } else {
            Credentials::Omit
        },
        top_level: Some(doc_url.clone()),
    };
    Ok(Plan {
        request,
        origin,
        cross_origin,
        mode,
        include_credentials: include_credentials && cross_origin,
        preflight,
        method_name,
        unsafe_headers,
    })
}

/// First header with `name` (ASCII case-insensitive).
fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

/// CORS check of response headers (`Access-Control-Allow-Origin` /
/// `-Allow-Credentials`).
fn cors_allows(
    headers: &[(String, String)],
    origin: &str,
    credentials: bool,
) -> Result<(), String> {
    let Some(acao) = header(headers, "access-control-allow-origin").map(str::trim) else {
        return Err(
            "No 'Access-Control-Allow-Origin' header is present on the requested resource"
                .to_owned(),
        );
    };
    if acao == "*" && !credentials {
        return Ok(());
    }
    if acao != origin {
        return Err(if acao == "*" {
            "The value of 'Access-Control-Allow-Origin' must not be '*' when the request's credentials mode is 'include'".to_owned()
        } else {
            format!(
                "The 'Access-Control-Allow-Origin' header has a value '{acao}' that is not equal to the supplied origin"
            )
        });
    }
    if credentials
        && header(headers, "access-control-allow-credentials").map(str::trim) != Some("true")
    {
        return Err("The value of 'Access-Control-Allow-Credentials' must be 'true' when the request's credentials mode is 'include'".to_owned());
    }
    Ok(())
}

fn list_contains(list: Option<&str>, item: &str, credentials: bool) -> bool {
    list.unwrap_or("")
        .split(',')
        .map(str::trim)
        .any(|x| x.eq_ignore_ascii_case(item) || (x == "*" && !credentials))
}

/// Run `plan` to completion (preflight, request, CORS check, filtering).
/// Run the CORS preflight of `plan`, if any.
pub(crate) fn run_preflight(fetcher: &dyn Fetcher, plan: &Plan) -> Result<(), String> {
    let blocked = |why: String| {
        format!(
            "Access to '{}' from origin '{}' has been blocked by CORS policy: {why}",
            plan.request.url, plan.origin
        )
    };
    let Some(pre) = &plan.preflight else {
        return Ok(());
    };
    let resp = fetcher
        .fetch(pre)
        .map_err(|e| format!("preflight failed: {e}"))?;
    if !resp.is_success() {
        return Err(blocked(format!(
            "Response to preflight request has HTTP status {}",
            resp.status
        )));
    }
    cors_allows(&resp.headers, &plan.origin, plan.include_credentials).map_err(blocked)?;
    let simple = matches!(
        plan.request.method,
        Method::Get | Method::Head | Method::Post
    );
    if !simple
        && !list_contains(
            resp.header("access-control-allow-methods"),
            &plan.method_name,
            plan.include_credentials,
        )
    {
        return Err(blocked(format!(
            "Method {} is not allowed by Access-Control-Allow-Methods",
            plan.method_name
        )));
    }
    for h in &plan.unsafe_headers {
        if !list_contains(
            resp.header("access-control-allow-headers"),
            h,
            plan.include_credentials,
        ) {
            return Err(blocked(format!(
                "Request header field {h} is not allowed by Access-Control-Allow-Headers"
            )));
        }
    }
    Ok(())
}

/// Validate a streaming response head and derive the script-visible view
/// (tainting, header filtering, expose-headers).
pub(crate) fn check_stream_head(
    plan: &Plan,
    head: ResponseHead,
) -> Result<crate::shared::StreamHead, String> {
    let blocked = |why: String| {
        format!(
            "Access to '{}' from origin '{}' has been blocked by CORS policy: {why}",
            plan.request.url, plan.origin
        )
    };
    let redirected = head.url != plan.request.url;
    if plan.cross_origin && plan.mode == Mode::NoCors {
        return Ok(crate::shared::StreamHead {
            url: head.url,
            status: 0,
            status_text: "",
            headers: Vec::new(),
            kind: RespType::Opaque.as_str(),
            redirected: false,
        });
    }
    let kind = if plan.cross_origin {
        cors_allows(&head.headers, &plan.origin, plan.include_credentials).map_err(blocked)?;
        RespType::Cors
    } else {
        RespType::Basic
    };
    let expose = header(&head.headers, "access-control-expose-headers").map(str::to_owned);
    let headers = head
        .headers
        .into_iter()
        .filter(|(n, _)| {
            let n = n.to_ascii_lowercase();
            if n == "set-cookie" || n == "set-cookie2" {
                return false;
            }
            kind == RespType::Basic
                || SAFELISTED_RESPONSE_HEADERS.contains(&n.as_str())
                || list_contains(expose.as_deref(), &n, plan.include_credentials)
        })
        .collect();
    Ok(crate::shared::StreamHead {
        url: head.url,
        status: head.status,
        status_text: status_text(head.status),
        headers,
        kind: kind.as_str(),
        redirected,
    })
}

pub(crate) fn execute(fetcher: &dyn Fetcher, plan: &Plan) -> Result<ScriptResponse, String> {
    let blocked = |why: String| {
        format!(
            "Access to '{}' from origin '{}' has been blocked by CORS policy: {why}",
            plan.request.url, plan.origin
        )
    };
    run_preflight(fetcher, plan)?;
    let resp = fetcher.fetch(&plan.request).map_err(|e| e.to_string())?;
    let redirected = resp.url != plan.request.url;
    if plan.cross_origin && plan.mode == Mode::NoCors {
        return Ok(ScriptResponse {
            url: resp.url,
            status: 0,
            headers: Vec::new(),
            body: Vec::new(),
            kind: RespType::Opaque,
            redirected: false,
        });
    }
    let kind = if plan.cross_origin {
        cors_allows(&resp.headers, &plan.origin, plan.include_credentials).map_err(blocked)?;
        RespType::Cors
    } else {
        RespType::Basic
    };
    let expose = resp
        .header("access-control-expose-headers")
        .map(str::to_owned);
    let headers = resp
        .headers
        .into_iter()
        .filter(|(n, _)| {
            let n = n.to_ascii_lowercase();
            if n == "set-cookie" || n == "set-cookie2" {
                return false;
            }
            kind == RespType::Basic
                || SAFELISTED_RESPONSE_HEADERS.contains(&n.as_str())
                || list_contains(expose.as_deref(), &n, plan.include_credentials)
        })
        .collect();
    Ok(ScriptResponse {
        url: resp.url,
        status: resp.status,
        headers,
        body: resp.body,
        kind,
        redirected,
    })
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
    use lumen_common::net::Response;
    use std::sync::Mutex;

    struct Recorder {
        responses: Vec<(Method, Response)>,
        seen: Mutex<Vec<Request>>,
    }

    impl Fetcher for Recorder {
        fn fetch(&self, request: &Request) -> lumen_common::Result<Response> {
            self.seen.lock().unwrap().push(request.clone());
            self.responses
                .iter()
                .find(|(m, _)| *m == request.method)
                .map(|(_, r)| r.clone())
                .ok_or_else(|| lumen_common::Error::Network("no".into()))
        }
    }

    fn resp(url: &str, headers: &[(&str, &str)]) -> Response {
        Response {
            url: Url::parse(url).unwrap(),
            status: 200,
            headers: headers
                .iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect(),
            body: b"ok".to_vec(),
        }
    }

    fn req(
        url: &str,
        method: &str,
        headers: &[(&str, &str)],
        mode: Mode,
        credentials: CredMode,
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
        }
    }

    #[test]
    fn preflight_and_credentials() {
        let doc = Url::parse("https://a.test/page").unwrap();
        let p = plan(
            &doc,
            &doc,
            req(
                "https://b.test/api",
                "PUT",
                &[("X-Token", "1")],
                Mode::Cors,
                CredMode::Include,
            ),
        )
        .unwrap();
        let pre = p.preflight.as_ref().expect("non-simple → preflight");
        assert_eq!(pre.method, Method::Options);
        assert!(
            pre.headers
                .contains(&("Access-Control-Request-Headers".into(), "x-token".into()))
        );
        assert_eq!(p.request.credentials, Credentials::Include);
        let ok = Recorder {
            responses: vec![
                (
                    Method::Options,
                    resp(
                        "https://b.test/api",
                        &[
                            ("Access-Control-Allow-Origin", "https://a.test"),
                            ("Access-Control-Allow-Credentials", "true"),
                            ("Access-Control-Allow-Methods", "PUT"),
                            ("Access-Control-Allow-Headers", "X-Token"),
                        ],
                    ),
                ),
                (
                    Method::Put,
                    resp(
                        "https://b.test/api",
                        &[
                            ("Access-Control-Allow-Origin", "https://a.test"),
                            ("Access-Control-Allow-Credentials", "true"),
                            ("X-Secret", "1"),
                            ("Content-Type", "text/plain"),
                        ],
                    ),
                ),
            ],
            seen: Mutex::default(),
        };
        let r = execute(&ok, &p).unwrap();
        assert_eq!(r.kind, RespType::Cors);
        assert_eq!(
            r.headers,
            vec![("Content-Type".to_owned(), "text/plain".to_owned())]
        );

        let star = Recorder {
            responses: vec![(
                Method::Get,
                resp("https://b.test/x", &[("Access-Control-Allow-Origin", "*")]),
            )],
            seen: Mutex::default(),
        };
        let p = plan(
            &doc,
            &doc,
            req(
                "https://b.test/x",
                "GET",
                &[],
                Mode::Cors,
                CredMode::Include,
            ),
        )
        .unwrap();
        assert!(execute(&star, &p).unwrap_err().contains("must not be '*'"));
        let p = plan(
            &doc,
            &doc,
            req(
                "https://b.test/x",
                "GET",
                &[],
                Mode::Cors,
                CredMode::SameOrigin,
            ),
        )
        .unwrap();
        assert_eq!(p.request.credentials, Credentials::Omit);
        assert!(p.preflight.is_none());
        assert_eq!(execute(&star, &p).unwrap().status, 200);
        let p = plan(
            &doc,
            &doc,
            req(
                "https://b.test/x",
                "GET",
                &[],
                Mode::NoCors,
                CredMode::SameOrigin,
            ),
        )
        .unwrap();
        let opaque = execute(&star, &p).unwrap();
        assert_eq!(
            (opaque.kind, opaque.status, opaque.body.len()),
            (RespType::Opaque, 0, 0)
        );
    }

    #[test]
    fn mixed_content_and_forbidden_headers() {
        let doc = Url::parse("https://a.test/").unwrap();
        assert!(
            plan(
                &doc,
                &doc,
                req(
                    "http://a.test/x",
                    "GET",
                    &[],
                    Mode::Cors,
                    CredMode::SameOrigin
                )
            )
            .unwrap_err()
            .contains("Mixed Content")
        );
        assert!(
            plan(
                &doc,
                &doc,
                req(
                    "http://localhost/x",
                    "GET",
                    &[],
                    Mode::Cors,
                    CredMode::SameOrigin
                )
            )
            .is_ok()
        );
        let p = plan(
            &doc,
            &doc,
            req(
                "/x",
                "post",
                &[("Cookie", "a=b"), ("X-A", "1")],
                Mode::Cors,
                CredMode::SameOrigin,
            ),
        )
        .unwrap();
        assert_eq!(p.request.url.as_str(), "https://a.test/x");
        assert_eq!(p.request.method, Method::Post);
        assert_eq!(p.request.headers, vec![("X-A".to_owned(), "1".to_owned())]);
        assert_eq!(p.request.credentials, Credentials::Include);
        assert!(p.preflight.is_none(), "same-origin never preflights");
        assert!(
            plan(
                &doc,
                &doc,
                req(
                    "https://b.test/",
                    "GET",
                    &[],
                    Mode::SameOrigin,
                    CredMode::SameOrigin
                )
            )
            .is_err()
        );
        assert!(
            plan(
                &doc,
                &doc,
                req("/", "TRACE", &[], Mode::Cors, CredMode::SameOrigin)
            )
            .is_err()
        );
    }
}
