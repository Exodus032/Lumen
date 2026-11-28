//! Networking contract: a **blocking** fetch API called from tab threads.
//!
//! Implemented by `lumen-net` (`NetFetcher`). Blocking + threads instead of an
//! async runtime is a deliberate RAM choice (no tokio runtime, no per-request
//! futures state); tab threads may use `std::thread::scope` to fetch several
//! subresources concurrently.

use crate::{Result, Url};

/// HTTP method.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Method {
    #[default]
    Get,
    Head,
    Post,
    /// `fetch()`/XHR only.
    Put,
    /// `fetch()`/XHR only.
    Delete,
    /// `fetch()`/XHR only.
    Patch,
    /// CORS preflight (sent by `lumen-script`).
    Options,
}

/// What the response will be used for (affects `Accept` header, size limits
/// and cache policy inside the fetcher).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Destination {
    #[default]
    Document,
    Style,
    Image,
    Script,
    Font,
    Other,
}

/// Cache behaviour for one request.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CacheMode {
    /// Use the in-memory cache when the entry is fresh.
    #[default]
    Default,
    /// Bypass the cache for the lookup but store the fresh response (user reload).
    Reload,
    /// Neither read nor write the cache.
    NoStore,
}

/// Whether the fetcher attaches cookies to the request and stores
/// `Set-Cookie` from the response (Fetch "credentials mode").
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Credentials {
    /// Navigation, subresources, same-origin script requests.
    #[default]
    Include,
    /// Cross-origin script requests without `credentials: 'include'` /
    /// `withCredentials` (CORS safety: no ambient authority).
    Omit,
}

/// A request. Supported schemes (by `lumen-net`): `http`, `https`, `data`,
/// `file`, `about` (`about:blank`, `about:newtab`). Others → [`crate::Error::UnsupportedScheme`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub url: Url,
    pub method: Method,
    /// Extra headers; the fetcher adds `User-Agent`, `Accept`, `Accept-Encoding`, cookies.
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub destination: Destination,
    pub referrer: Option<Url>,
    pub cache: CacheMode,
    pub credentials: Credentials,
}

impl Request {
    /// A plain GET with default cache mode and no extra headers.
    pub fn get(url: Url, destination: Destination) -> Request {
        Request {
            url,
            method: Method::Get,
            headers: Vec::new(),
            body: None,
            destination,
            referrer: None,
            cache: CacheMode::Default,
            credentials: Credentials::Include,
        }
    }
}

/// A complete (fully buffered, already decompressed) response.
///
/// Non-2xx HTTP statuses are **not** errors: they come back as `Ok(Response)`
/// so the page can render the server's error body. Only transport-level
/// failures are `Err`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Response {
    /// Final URL after redirects (documents commit this URL).
    pub url: Url,
    /// HTTP status; synthetic responses (`data:`, `file:`, `about:`) use 200.
    pub status: u16,
    /// Header names as received; lookups via [`Response::header`] are case-insensitive.
    pub headers: Vec<(String, String)>,
    /// Decompressed body (`Content-Encoding` already removed).
    pub body: Vec<u8>,
}

impl Response {
    /// First header with this name, ASCII case-insensitive.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// Raw `Content-Type` header value.
    pub fn content_type(&self) -> Option<&str> {
        self.header("content-type")
    }

    /// MIME essence, lowercased, without parameters (e.g. `"text/html"`).
    pub fn mime_type(&self) -> Option<String> {
        let ct = self.content_type()?;
        let essence = ct.split(';').next()?.trim();
        (!essence.is_empty()).then(|| essence.to_ascii_lowercase())
    }

    /// The `charset` parameter of `Content-Type`, if any (unquoted, as given).
    pub fn charset(&self) -> Option<&str> {
        let ct = self.content_type()?;
        ct.split(';').skip(1).find_map(|param| {
            let (k, v) = param.split_once('=')?;
            k.trim().eq_ignore_ascii_case("charset").then(|| v.trim().trim_matches('"'))
        })
    }

    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

/// Blocking resource loader shared by all tabs (one connection pool, cookie
/// jar and bounded memory cache per process).
pub trait Fetcher: Send + Sync {
    /// Perform the request, following redirects (max 10). Must enforce a body
    /// size limit (→ [`crate::Error::TooLarge`]) and a timeout (→ [`crate::Error::Timeout`]).
    fn fetch(&self, request: &Request) -> Result<Response>;

    /// The `document.cookie` string for `url`: `name=value` pairs of the
    /// non-`HttpOnly` cookies that would be sent to it, joined by `"; "`.
    /// The default has no cookie jar.
    fn document_cookies(&self, url: &Url) -> String {
        let _ = url;
        String::new()
    }

    /// Store one cookie written by script (`document.cookie = "a=b; Path=/"`)
    /// as if received in a `Set-Cookie` header from `url`; `HttpOnly` is
    /// refused. The default ignores it.
    fn set_document_cookie(&self, url: &Url, cookie: &str) {
        let _ = (url, cookie);
    }
}
