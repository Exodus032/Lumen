//! Networking contract: a **blocking** fetch API called from tab threads.
//!
//! Implemented by `lumen-net` (`NetFetcher`). Blocking + threads instead of an
//! async runtime is a deliberate RAM choice (no tokio runtime, no per-request
//! futures state); tab threads may use `std::thread::scope` to fetch several
//! subresources concurrently.

use crate::{Error, Result, Url};

/// Lumen's own `User-Agent`: a plain Lumen token, because a Chrome-shaped UA
/// from a non-Chrome TLS stack trips more bot checks than it passes
/// (`target/sites/TRIAGE.md`, "UA sniffing").
pub const LUMEN_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Lumen/0.1";

/// Chrome-shaped `User-Agent` for site interventions (current stable major,
/// reduced version as Chrome sends it).
pub const CHROME_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) \
     AppleWebKit/537.36 (KHTML, like Gecko) Chrome/159.0.0.0 Safari/537.36";

/// `Sec-CH-UA` matching [`CHROME_USER_AGENT`]'s major version: Chrome's
/// `GenerateBrandVersionList` seeded by the major (159: permutation
/// `159 % 6`, GREASE brand `Not/A)Brand` from `159 % 11` and `160 % 11`,
/// version `8` from `159 % 3`), as Edge 159 sends it with its own brand.
pub const CHROME_UA_BRANDS: &str =
    "\"Google Chrome\";v=\"159\", \"Not/A)Brand\";v=\"8\", \"Chromium\";v=\"159\"";

/// Whether requests and documents at `url` use the Chrome-shaped site
/// intervention (UA plus the matching client-hint/Sec-Fetch headers).
pub fn uses_chrome_ua(url: &Url) -> bool {
    url.host_str().is_some_and(is_chrome_ua_host)
}

/// [`uses_chrome_ua`] by host name; these hosts also get the Chrome-shaped
/// TLS ClientHello (a Chrome fingerprint must come with a Chrome UA).
pub fn is_chrome_ua_host(host: &str) -> bool {
    is_google_host(host)
        || is_spotify_host(host)
        || is_youtube_host(host)
        || is_bot_walled_host(host)
        || is_extra_chrome_host(host)
}

/// Whether `host` is `domain` or one of its subdomains (ASCII
/// case-insensitive, trailing dot ignored).
fn host_in_domain(host: &str, domain: &str) -> bool {
    let host = host.strip_suffix('.').unwrap_or(host);
    let host = host.as_bytes();
    host.len().checked_sub(domain.len()).is_some_and(|at| {
        host[at..].eq_ignore_ascii_case(domain.as_bytes()) && (at == 0 || host[at - 1] == b'.')
    })
}

/// `LUMEN_CHROME_UA_HOSTS=a.com,b.org` adds domains (with subdomains) to
/// the Chrome-UA hosts for experiments (fingerprint echo services, bot-wall
/// trials) without a rebuild. Read once per process.
fn is_extra_chrome_host(host: &str) -> bool {
    static EXTRA: std::sync::LazyLock<Vec<String>> = std::sync::LazyLock::new(|| {
        std::env::var("LUMEN_CHROME_UA_HOSTS")
            .map(|v| {
                v.split(',')
                    .map(|d| d.trim().trim_matches('.').to_owned())
                    .filter(|d| !d.is_empty())
                    .collect()
            })
            .unwrap_or_default()
    });
    EXTRA.iter().any(|d| host_in_domain(host, d))
}

/// The `User-Agent` for a request to (or a document at) `url`: the single
/// source of both the HTTP header and `navigator.userAgent`. Lumen's UA
/// everywhere except site interventions: Google (`google.<tld>` and its
/// subdomains, incl. `consent.google.*`) serves its legacy basic-HTML
/// homepage to anything that is not Chrome-shaped, and Spotify's server
/// picks its mobile web player for a non-Chrome UA at 1280 px.
pub fn user_agent_for(url: &Url) -> &'static str {
    if uses_chrome_ua(url) {
        CHROME_USER_AGENT
    } else {
        LUMEN_USER_AGENT
    }
}

/// `youtube.com`, `youtube-nocookie.com` (and their subdomains) or
/// `youtu.be`: YouTube serves anything that is not Chrome-shaped its legacy
/// ES5 bundles with polyfills (custom elements, Web Animations, fetch),
/// several megabytes more script that runs far slower in QuickJS than the
/// ES2021 build Chrome gets.
fn is_youtube_host(host: &str) -> bool {
    let host = host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase();
    ["youtube.com", "youtube-nocookie.com", "youtu.be"]
        .iter()
        .any(|d| host == *d || host.strip_suffix(d).is_some_and(|p| p.ends_with('.')))
}

/// Sites whose bot walls or browser checks block anything that is not
/// Chrome-shaped (UA and TLS hello), with their subdomains: microsoft.com
/// ("Your current User-Agent string appears to be from an automated
/// process"), npr.org and adobe.com (Akamai "Access Denied"),
/// washingtonpost.com and bestbuy.com (the connection stalls until it times
/// out), tumblr.com ("unsupported browser", empty dashboard), canva.com
/// ("Unsupported client" page), cnn.com (a non-Chrome client never gets
/// the regional `302` to edition.cnn.com, so readers outside the US got the
/// US page with its economy charts: two 11 MB gas-price JSON files
/// processed in script, ~2.3 s each), ebay, hm.com (and its consent banner
/// host hmgroup.com) and tesco.com (Akamai "Access Denied"), itv.com, asos.com and its asos-media.com images (the connection stalls),
/// expedia.co.uk (bot check). Not a default: Cloudflare challenges a
/// Chrome UA whose fingerprint is not quite Chrome's (chess.com, lichess.org
/// and medium.com pass the Lumen UA but challenge the Chrome one, medium
/// with the interactive checkbox).
const BOT_WALLED_DOMAINS: &[&str] = &[
    "microsoft.com",
    "npr.org",
    "washingtonpost.com",
    "adobe.com",
    "bestbuy.com",
    "tumblr.com",
    "canva.com",
    "nytimes.com",
    "cnn.com",
    "ebay.com",
    "ebay.co.uk",
    "hm.com",
    "hmgroup.com",
    "itv.com",
    "asos.com",
    "asos-media.com",
    "tesco.com",
    "expedia.co.uk",
];

fn is_bot_walled_host(host: &str) -> bool {
    BOT_WALLED_DOMAINS.iter().any(|d| host_in_domain(host, d))
}

/// `spotify.com` or `*.spotify.com` (`open.spotify.com`).
fn is_spotify_host(host: &str) -> bool {
    let host = host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase();
    host == "spotify.com" || host.ends_with(".spotify.com")
}

/// `google.<tld>` or `*.google.<tld>`, where `<tld>` is a generic `com`, a
/// two-letter country code, or `co.<cc>` / `com.<cc>` (`google.co.uk`,
/// `google.com.au`).
fn is_google_host(host: &str) -> bool {
    let host = host.strip_suffix('.').unwrap_or(host);
    let suffix = if let Some(rest) = host.strip_prefix("google.") {
        rest
    } else if let Some(at) = host.rfind(".google.") {
        &host[at + ".google.".len()..]
    } else {
        return false;
    };
    let cc = |label: &str| label.len() == 2 && label.bytes().all(|b| b.is_ascii_lowercase());
    match suffix.split_once('.') {
        None => suffix == "com" || cc(suffix),
        Some((second, top)) => matches!(second, "co" | "com") && cc(top),
    }
}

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
    /// URL of the top-level document the request is made for (subresources,
    /// script fetches); `None` for top-level navigations and requests made
    /// by no document (shell, imports). A request whose URL's registrable
    /// domain differs from this one's is third-party: with
    /// `Prefs::block_third_party_cookies` the fetcher neither sends nor
    /// stores cookies for it (phase 4, PLAN.md §10.4).
    pub top_level: Option<Url>,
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
            top_level: None,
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
            k.trim()
                .eq_ignore_ascii_case("charset")
                .then(|| v.trim().trim_matches('"'))
        })
    }

    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

/// Head of a streaming response, delivered as soon as the headers arrive.
#[derive(Clone, Debug)]
pub struct ResponseHead {
    /// Final URL after redirects.
    pub url: Url,
    pub status: u16,
    pub headers: Vec<(String, String)>,
}

/// Sink for a response body delivered as it arrives. Returning `false` from
/// [`Self::head`]/[`Self::chunk`] stops the transfer (the consumer
/// cancelled); the body is then released.
pub trait FetchStream {
    fn head(&mut self, head: ResponseHead) -> bool;
    fn chunk(&mut self, chunk: &[u8]) -> bool;
}

/// A WebSocket handshake as resolved by script (`new WebSocket`).
#[derive(Clone)]
pub struct WebSocketRequest {
    /// `ws:`/`wss:` URL (no fragment).
    pub url: Url,
    /// Requested subprotocols, in order.
    pub protocols: Vec<String>,
    /// The document's origin for the `Origin` header (`"null"` for opaque
    /// origins).
    pub origin: String,
    /// Top-level document URL (third-party cookie policy).
    pub top_level: Option<Url>,
    /// Called after an event is queued for the tab thread (the script
    /// host's waker); `None` when the consumer polls instead.
    pub waker: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
}

/// A frame script sends to the socket thread.
#[derive(Debug, PartialEq, Eq)]
pub enum WebSocketCommand {
    Text(String),
    Binary(Vec<u8>),
    Close { code: u16, reason: String },
}

/// A frame the socket thread delivers to script.
#[derive(Debug)]
pub enum WebSocketEvent {
    /// Handshake complete; `protocol` is empty when none was negotiated.
    Open {
        protocol: String,
        extensions: String,
    },
    Text(String),
    Binary(Vec<u8>),
    /// Transport or protocol failure (script fires `error` before `close`).
    Error(String),
    Close {
        code: u16,
        reason: String,
        was_clean: bool,
    },
}

/// One live WebSocket: commands in, events out (polled by the tab thread).
pub struct WebSocketConn {
    pub command: std::sync::mpsc::Sender<WebSocketCommand>,
    pub events: std::sync::mpsc::Receiver<WebSocketEvent>,
}

/// An `EventSource` connection (`text/event-stream`); it reconnects itself.
#[derive(Clone)]
pub struct EventSourceRequest {
    pub url: Url,
    pub with_credentials: bool,
    /// The document URL (CORS and mixed-content checks, cookie policy).
    pub document: Option<Url>,
    /// Called after an event is queued for the tab thread (the script
    /// host's waker); `None` when the consumer polls instead.
    pub waker: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
}

/// An event from the `EventSource` thread.
#[derive(Debug)]
pub enum EventSourceEvent {
    /// The stream opened (script fires `open`).
    Open,
    /// One dispatched event block; `event` is `"message"` unless the stream
    /// named it.
    Message {
        event: String,
        data: String,
        last_event_id: String,
    },
    /// Transport failure; the thread reconnects after its retry delay.
    Error(String),
    /// Unrecoverable failure (bad status or MIME type, blocked); no reconnect.
    Fatal(String),
}

/// One live `EventSource`; dropping (or sending on) `command` stops it.
pub struct EventSourceConn {
    pub command: std::sync::mpsc::Sender<()>,
    pub events: std::sync::mpsc::Receiver<EventSourceEvent>,
}

/// Blocking resource loader shared by all tabs (one connection pool, cookie
/// jar and bounded memory cache per process).
pub trait Fetcher: Send + Sync {
    /// Perform the request, following redirects (max 10). Must enforce a body
    /// size limit (→ [`crate::Error::TooLarge`]) and a timeout (→ [`crate::Error::Timeout`]).
    fn fetch(&self, request: &Request) -> Result<Response>;

    /// Perform the request, delivering the headers first and then the body
    /// in chunks as they arrive (the default buffers the whole response and
    /// hands it over in one chunk).
    fn fetch_stream(&self, request: &Request, out: &mut dyn FetchStream) -> Result<()> {
        let response = self.fetch(request)?;
        let head = ResponseHead {
            url: response.url,
            status: response.status,
            headers: response.headers,
        };
        if !out.head(head) {
            return Ok(());
        }
        for chunk in response.body.chunks(32 * 1024) {
            if !out.chunk(chunk) {
                break;
            }
        }
        Ok(())
    }

    /// Serve a `blob:` URL created by script (see `URL.createObjectURL`).
    /// The default serves no blob URLs.
    fn register_blob(&self, url: &Url, content_type: &str, bytes: Vec<u8>) {
        let _ = (url, content_type, bytes);
    }

    /// Forget a `blob:` URL (`URL.revokeObjectURL`).
    fn revoke_blob(&self, url: &Url) {
        let _ = url;
    }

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

    /// Open a WebSocket: the handshake and all IO run on their own thread,
    /// messages travel over the returned channels. The default has no
    /// WebSocket support.
    fn websocket(&self, request: WebSocketRequest) -> Result<WebSocketConn> {
        let _ = request;
        Err(Error::UnsupportedScheme("websocket".to_owned()))
    }

    /// Open an `EventSource` stream (`text/event-stream`), reconnecting per
    /// the EventSource rules; consumes the `Arc` into its thread so it can
    /// keep using `fetch_stream`. The default has no support.
    fn event_source(
        self: std::sync::Arc<Self>,
        request: EventSourceRequest,
    ) -> Result<EventSourceConn> {
        let _ = request;
        Err(Error::UnsupportedScheme("eventsource".to_owned()))
    }
}

/// Decode `%XX` escapes; malformed escapes are kept verbatim.
pub fn percent_decode(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if input[i] == b'%'
            && let (Some(h), Some(l)) = (
                input.get(i + 1).and_then(|c| (*c as char).to_digit(16)),
                input.get(i + 2).and_then(|c| (*c as char).to_digit(16)),
            )
        {
            out.push((h * 16 + l) as u8);
            i += 3;
            continue;
        }
        out.push(input[i]);
        i += 1;
    }
    out
}

/// MIME type for a file extension (ASCII case-insensitive), if known
/// (`file:` responses, chosen and dropped files).
pub fn mime_from_extension(ext: &str) -> Option<&'static str> {
    let ext = ext.to_ascii_lowercase();
    Some(match ext.as_str() {
        "html" | "htm" | "shtml" => "text/html",
        "xhtml" | "xht" => "application/xhtml+xml",
        "css" => "text/css",
        "js" | "mjs" | "cjs" => "text/javascript",
        "json" => "application/json",
        "xml" | "xsl" => "application/xml",
        "txt" | "text" | "log" | "md" | "rs" | "toml" | "ini" | "cfg" | "conf" => "text/plain",
        "csv" => "text/csv",
        "svg" | "svgz" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" | "jpe" | "jfif" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "bmp" => "image/bmp",
        "ico" | "cur" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "wasm" => "application/wasm",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "gz" => "application/gzip",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "ogg" => "audio/ogg",
        "wav" => "audio/wav",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_extensions() {
        assert_eq!(mime_from_extension("HTML"), Some("text/html"));
        assert_eq!(mime_from_extension("png"), Some("image/png"));
        assert_eq!(mime_from_extension("weird"), None);
    }

    fn ua(url: &str) -> &'static str {
        user_agent_for(&Url::parse(url).unwrap())
    }

    #[test]
    fn google_hosts_get_the_chrome_user_agent() {
        for url in [
            "https://www.google.com/",
            "https://google.com/search?q=x",
            "https://consent.google.com/save",
            "https://www.google.ch/",
            "https://consent.google.ch/ml?continue=x",
            "https://www.google.co.uk/",
            "https://www.google.com.au/",
            "https://WWW.Google.DE./",
        ] {
            assert_eq!(ua(url), CHROME_USER_AGENT, "{url}");
        }
    }

    /// `Sec-CH-UA` is what Chrome's `GenerateBrandVersionList` makes for the
    /// UA's major (checked against Chrome 158 and Edge 159 on the wire).
    #[test]
    fn client_hint_brands_match_the_chrome_user_agent() {
        let major: usize = CHROME_USER_AGENT
            .split("Chrome/")
            .nth(1)
            .and_then(|v| v.split('.').next())
            .and_then(|v| v.parse().ok())
            .expect("Chrome major in the UA");
        let brands = |major: usize, brand: &str| {
            const ORDERS: [[usize; 3]; 6] = [
                [0, 1, 2],
                [0, 2, 1],
                [1, 0, 2],
                [1, 2, 0],
                [2, 0, 1],
                [2, 1, 0],
            ];
            let chars = b" (:-./);=?_";
            let order = ORDERS[major % 6];
            let mut list = [const { String::new() }; 3];
            list[order[0]] = format!(
                "\"Not{}A{}Brand\";v=\"{}\"",
                chars[major % 11] as char,
                chars[(major + 1) % 11] as char,
                ["8", "99", "24"][major % 3]
            );
            list[order[1]] = format!("\"Chromium\";v=\"{major}\"");
            list[order[2]] = format!("\"{brand}\";v=\"{major}\"");
            list.join(", ")
        };
        // Captured from Chrome 158 and Edge 159.
        assert_eq!(
            brands(158, "Google Chrome"),
            "\"Chromium\";v=\"158\", \"Not.A/Brand\";v=\"24\", \"Google Chrome\";v=\"158\""
        );
        assert_eq!(
            brands(159, "Microsoft Edge"),
            "\"Microsoft Edge\";v=\"159\", \"Not/A)Brand\";v=\"8\", \"Chromium\";v=\"159\""
        );
        assert_eq!(CHROME_UA_BRANDS, brands(major, "Google Chrome"));
        let google = Url::parse("https://www.google.com/search?q=x").unwrap();
        let other = Url::parse("https://example.com/").unwrap();
        assert!(uses_chrome_ua(&google));
        assert!(!uses_chrome_ua(&other));
    }

    #[test]
    fn youtube_gets_the_chrome_user_agent() {
        for url in [
            "https://www.youtube.com/",
            "https://youtube.com/watch?v=x",
            "https://m.youtube.com/",
            "https://www.youtube-nocookie.com/embed/x",
            "https://youtu.be/x",
            "https://WWW.YouTube.com./",
        ] {
            assert_eq!(ua(url), CHROME_USER_AGENT, "{url}");
        }
        for url in ["https://notyoutube.com/", "https://youtube.com.example/"] {
            assert_eq!(ua(url), LUMEN_USER_AGENT, "{url}");
        }
    }

    #[test]
    fn bot_walled_sites_get_the_chrome_user_agent() {
        for url in [
            "https://www.microsoft.com/en-us/",
            "https://microsoft.com/",
            "https://learn.microsoft.com/",
            "https://www.npr.org/",
            "https://www.washingtonpost.com/",
            "https://www.adobe.com/",
            "https://www.bestbuy.com/",
            "https://www.tumblr.com/",
            "https://www.canva.com/",
            "https://www.nytimes.com/",
            "https://www.cnn.com/",
            "https://edition.cnn.com/",
        ] {
            assert_eq!(ua(url), CHROME_USER_AGENT, "{url}");
        }
        for url in [
            "https://notmicrosoft.com/",
            "https://microsoft.com.example/",
            "https://notnpr.org/",
        ] {
            assert_eq!(ua(url), LUMEN_USER_AGENT, "{url}");
        }
    }

    #[test]
    fn spotify_gets_the_chrome_user_agent() {
        for url in [
            "https://open.spotify.com/",
            "https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M",
            "https://www.spotify.com/uk/download/windows/",
            "https://music.spotify.com/",
            "https://OPEN.Spotify.com./",
        ] {
            assert_eq!(ua(url), CHROME_USER_AGENT, "{url}");
        }
        for url in [
            "https://notspotify.com/",
            "https://spotify.example.com/",
            "https://example.com/spotify.com",
        ] {
            assert_eq!(ua(url), LUMEN_USER_AGENT, "{url}");
        }
    }

    #[test]
    fn other_hosts_keep_the_lumen_user_agent() {
        for url in [
            "https://example.com/",
            "https://www.w3.org/",
            "https://html.duckduckgo.com/html/",
            "https://mygoogle.com/",
            "https://google.evil.com/",
            "https://www.google.com.evil.net/",
            "https://google.example/",
            "https://www.gstatic.com/",
            "https://googleapis.com/",
            "file:///C:/google.com/index.html",
            "about:blank",
        ] {
            assert_eq!(ua(url), LUMEN_USER_AGENT, "{url}");
        }
    }
}
