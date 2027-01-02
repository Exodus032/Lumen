//! Networking contract: a **blocking** fetch API called from tab threads.
//!
//! Implemented by `lumen-net` (`NetFetcher`). Blocking + threads instead of an
//! async runtime is a deliberate RAM choice (no tokio runtime, no per-request
//! futures state); tab threads may use `std::thread::scope` to fetch several
//! subresources concurrently.

use std::sync::Arc;
use std::sync::mpsc::SyncSender;
use std::time::Instant;

use crate::blocking::Hidden;
use crate::csp::{Csp, Directive, FetchCheck};
use crate::integrity::Integrity;
use crate::security::Sandbox;
use crate::{Error, Origin, Result, Url};

/// Lumen's own `User-Agent`. It names no other browser (a Chrome-shaped one
/// from a non-Chrome TLS stack trips more bot checks than it passes), but has
/// the engine tokens every browser carries: without them Discourse forums
/// serve their page for crawlers.
pub const LUMEN_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) \
     AppleWebKit/537.36 (KHTML, like Gecko) Lumen/0.1";

/// Lumen's name for YouTube, whose server checks whether a browser is what it
/// says it is: this one passed.
pub const PLAIN_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Lumen/0.1";

/// YouTube's hosts and those its player asks.
const YOUTUBE_DOMAINS: &[&str] = &[
    "youtube.com",
    "youtube-nocookie.com",
    "youtu.be",
    "ytimg.com",
    "googlevideo.com",
    "ggpht.com",
    "googleapis.com",
    "gstatic.com",
];

fn is_youtube(url: &Url) -> bool {
    if url.scheme() == "blob" {
        return Url::parse(url.path()).is_ok_and(|made_by| is_youtube(&made_by));
    }
    url.host_str()
        .is_some_and(|host| YOUTUBE_DOMAINS.iter().any(|d| host_in_domain(host, d)))
}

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

/// Whether requests and documents at `url` (a `blob:` one's maker) use the
/// Chrome-shaped site intervention (UA plus the matching client-hint/Sec-Fetch
/// headers).
pub fn uses_chrome_ua(url: &Url) -> bool {
    if url.scheme() == "blob" {
        return Url::parse(url.path()).is_ok_and(|made_by| uses_chrome_ua(&made_by));
    }
    url.host_str().is_some_and(is_chrome_ua_host)
}

/// [`uses_chrome_ua`] by host name; these hosts also get the Chrome-shaped
/// TLS ClientHello (a Chrome fingerprint must come with a Chrome UA).
pub fn is_chrome_ua_host(host: &str) -> bool {
    is_google_host(host)
        || is_spotify_host(host)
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

/// Chrome's `Accept` for navigations (documents and frames).
const CHROME_DOCUMENT_ACCEPT: &str = "text/html,application/xhtml+xml,application/xml;q=0.9,\
     image/jxl,image/avif,image/webp,image/apng,*/*;q=0.8,application/signed-exchange;v=b3;q=0.7";

/// `Accept` header value per destination: Chrome's values, except Lumen's
/// own (shorter) document list for non-Chrome-UA hosts and no JPEG XL in
/// image requests (Lumen cannot decode it, and CDNs negotiate on it).
pub fn accept_for(destination: Destination, url: &Url) -> &'static str {
    match destination {
        Destination::Document | Destination::Frame if uses_chrome_ua(url) => CHROME_DOCUMENT_ACCEPT,
        Destination::Document | Destination::Frame => {
            "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,*/*;q=0.8"
        }
        Destination::Style => "text/css,*/*;q=0.1",
        Destination::Image => "image/avif,image/webp,image/apng,image/svg+xml,image/*,*/*;q=0.8",
        Destination::Script | Destination::Font | Destination::Track | Destination::Other => "*/*",
    }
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
    } else if is_youtube(url) {
        PLAIN_USER_AGENT
    } else {
        LUMEN_USER_AGENT
    }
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
/// expedia.co.uk (bot check), instagram.com, facebook.com and netflix.com (a
/// plainer page), bing.com (no feed), bilibili.com (whoever
/// names WebKit but none of its browsers is told to get a newer one) and
/// fonts.googleapis.com (whole uncompressed TrueType files, one for each
/// weight and ten times as large, instead of WOFF2 subsets and variable fonts:
/// on every page with its fonts). Not
/// duckduckgo.com: html.duckduckgo.com, the default search, answers the Chrome
/// name without results. Not a default: Cloudflare challenges a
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
    "bing.com",
    "bilibili.com",
    "instagram.com",
    "facebook.com",
    "netflix.com",
    "fonts.googleapis.com",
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

/// Whether `url` is on this computer: `localhost`, the names below it (never
/// looked up elsewhere, RFC 6761) and the loopback addresses. Pages there are
/// as trustworthy as over `https:`.
pub fn on_this_computer(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(d)) => {
            let name = d.strip_suffix('.').unwrap_or(d);
            name == "localhost" || name.ends_with(".localhost")
        }
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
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
    /// CORS preflights (sent by the fetcher) and `fetch()`/XHR.
    Options,
    /// Any other, from [`Method::named`] (`PROPFIND`, `QUERY`).
    Other(&'static str),
}

impl Method {
    /// The method called `name`, exactly; `None` for one there cannot be, or
    /// for yet another one when scripts have made up too many.
    pub fn named(name: &str) -> Option<Method> {
        static MADE_UP: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());
        Some(match name {
            "GET" => Method::Get,
            "HEAD" => Method::Head,
            "POST" => Method::Post,
            "PUT" => Method::Put,
            "DELETE" => Method::Delete,
            "PATCH" => Method::Patch,
            "OPTIONS" => Method::Options,
            _ => {
                let token = |b: u8| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b);
                let mut known = MADE_UP
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(same) = known.iter().find(|m| **m == name) {
                    return Some(Method::Other(same));
                }
                if known.len() >= 64 || !(1..=64).contains(&name.len()) || !name.bytes().all(token)
                {
                    return None;
                }
                let kept: &'static str = Box::leak(name.into());
                known.push(kept);
                Method::Other(kept)
            }
        })
    }
}

/// What the response will be used for (affects `Accept` header, size limits
/// and cache policy inside the fetcher).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Destination {
    /// A top-level navigation.
    #[default]
    Document,
    /// A navigation of a child frame.
    Frame,
    Style,
    Image,
    Script,
    Font,
    /// The file of a `<track>`.
    Track,
    Other,
}

impl Destination {
    /// The response becomes a document.
    pub fn is_navigation(self) -> bool {
        matches!(self, Destination::Document | Destination::Frame)
    }

    /// The directive for its requests; callers that know better
    /// (workers, media) [amend](Request::amend_checks) it.
    fn directive(self) -> Directive {
        match self {
            Destination::Document | Destination::Frame => Directive::FrameSrc,
            Destination::Style => Directive::StyleSrcElem,
            Destination::Image => Directive::ImgSrc,
            Destination::Script => Directive::ScriptSrcElem,
            Destination::Font => Directive::FontSrc,
            Destination::Track => Directive::MediaSrc,
            Destination::Other => Directive::ConnectSrc,
        }
    }
}

/// Cache behaviour for one request.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CacheMode {
    /// Use the cached response while it is fresh, then ask the server whether
    /// it changed.
    #[default]
    Default,
    /// Use the cached response however old it is (going back in history).
    Stored,
    /// The same, and fail without one.
    OnlyStored,
    /// Ask the server whether the cached response changed (a reload).
    Validate,
    /// Bypass the cache for the lookup but store the fresh response.
    Reload,
    /// Neither read nor write the cache.
    NoStore,
}

/// Fetch "credentials mode": when a hop of a request carries cookies and
/// stores those its response sets (`SameSite` and third-party blocking then
/// decide per cookie and hop).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Credentials {
    /// Every hop: navigations, no-CORS subresources,
    /// `credentials: 'include'`, `crossorigin="use-credentials"`.
    #[default]
    Include,
    /// Until the request leaves the initiator's origin: `fetch()`'s default,
    /// `crossorigin="anonymous"`, fonts and module scripts.
    SameOrigin,
    /// No hop.
    Omit,
}

/// The `SameSite` attribute of a cookie.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SameSite {
    /// Absent or unknown: `Lax`, relaxed for new cookies.
    #[default]
    Unspecified,
    None,
    Lax,
    Strict,
}

/// Fetch "request mode".
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Mode {
    /// Documents and frames.
    Navigate,
    /// Fails as soon as a hop leaves the initiator's origin.
    SameOrigin,
    /// Classic subresources: any origin, the response is opaque
    /// ([`Tainting::Opaque`]) once a hop is cross-origin.
    NoCors,
    /// Cross-origin hops need `Access-Control-Allow-Origin` (and a preflight
    /// for an [`Request::unsafe_request`]); without it the request fails.
    Cors,
}

/// How much of its address a document tells others (`Referrer-Policy`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReferrerPolicy {
    NoReferrer,
    NoReferrerWhenDowngrade,
    SameOrigin,
    Origin,
    StrictOrigin,
    OriginWhenCrossOrigin,
    #[default]
    StrictOriginWhenCrossOrigin,
    UnsafeUrl,
}

impl ReferrerPolicy {
    const ALL: [(&str, ReferrerPolicy); 8] = [
        ("no-referrer", ReferrerPolicy::NoReferrer),
        (
            "no-referrer-when-downgrade",
            ReferrerPolicy::NoReferrerWhenDowngrade,
        ),
        ("same-origin", ReferrerPolicy::SameOrigin),
        ("origin", ReferrerPolicy::Origin),
        ("strict-origin", ReferrerPolicy::StrictOrigin),
        (
            "origin-when-cross-origin",
            ReferrerPolicy::OriginWhenCrossOrigin,
        ),
        (
            "strict-origin-when-cross-origin",
            ReferrerPolicy::StrictOriginWhenCrossOrigin,
        ),
        ("unsafe-url", ReferrerPolicy::UnsafeUrl),
    ];

    /// One policy (`referrerpolicy="…"`).
    pub fn parse(text: &str) -> Option<ReferrerPolicy> {
        let text = text.trim();
        let found = Self::ALL
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(text));
        found.map(|&(_, policy)| policy)
    }

    pub fn name(self) -> &'static str {
        let found = Self::ALL.iter().find(|(_, policy)| *policy == self);
        found.map_or("", |(name, _)| name)
    }

    /// The last known policy of a `Referrer-Policy` header.
    pub fn of_header(value: &str) -> Option<ReferrerPolicy> {
        value.split(',').rev().find_map(Self::parse)
    }

    /// `<meta name="referrer" content="…">`, which has older names too.
    pub fn of_meta(content: &str) -> Option<ReferrerPolicy> {
        match content.trim().to_ascii_lowercase().as_str() {
            "never" => Some(ReferrerPolicy::NoReferrer),
            "default" => Some(ReferrerPolicy::default()),
            "always" => Some(ReferrerPolicy::UnsafeUrl),
            "origin-when-crossorigin" => Some(ReferrerPolicy::OriginWhenCrossOrigin),
            content => Self::of_header(content),
        }
    }

    /// What a request from the document at `from` to `to` says about it
    /// (`Referer`, `document.referrer`).
    pub fn referrer(self, from: &Url, to: &Url) -> Option<String> {
        if !matches!(from.scheme(), "http" | "https") {
            return None;
        }
        // (`about:` documents are as secure as their creator.)
        let downgrade = from.scheme() == "https" && to.scheme() == "http";
        let same = from.origin() == to.origin();
        let whole = match self {
            ReferrerPolicy::NoReferrer => return None,
            ReferrerPolicy::SameOrigin if !same => return None,
            ReferrerPolicy::NoReferrerWhenDowngrade
            | ReferrerPolicy::StrictOrigin
            | ReferrerPolicy::StrictOriginWhenCrossOrigin
                if downgrade =>
            {
                return None;
            }
            ReferrerPolicy::Origin | ReferrerPolicy::StrictOrigin => false,
            ReferrerPolicy::OriginWhenCrossOrigin | ReferrerPolicy::StrictOriginWhenCrossOrigin => {
                same || to.scheme() == "about"
            }
            ReferrerPolicy::SameOrigin
            | ReferrerPolicy::NoReferrerWhenDowngrade
            | ReferrerPolicy::UnsafeUrl => true,
        };
        if !whole {
            return Some(format!("{}/", from.origin().ascii_serialization()));
        }
        let mut url = from.clone();
        url.set_fragment(None);
        // Infallible for http(s) URLs, which always have a host.
        let _ = url.set_username("");
        let _ = url.set_password(None);
        Some(url.into())
    }
}

/// Who caused a request or navigation: a document's or worker's origin, or
/// the browser itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Initiator {
    /// The user or the browser: typed URLs, bookmarks, history, reload, the
    /// browser's own pages.
    Browser,
    /// A `file:` document the user opened. Its origin is opaque, but it may
    /// load other local files.
    LocalFile,
    /// Web content of this origin (opaque: sandboxed frames, `data:`).
    Origin(Source),
}

/// Web content as an [`Initiator`]: its origin (all that comparisons look
/// at) and what a navigation takes along from the document.
#[derive(Clone, Debug)]
pub struct Source {
    pub origin: Origin,
    /// The document's policies, for a document it opens that has no
    /// response of its own (`about:blank`, `blob:`, `data:`).
    pub csp: Option<Arc<Csp>>,
    /// The navigation submits a form of the document at this URL:
    /// `form-action` applies on every hop.
    pub form: Option<Arc<str>>,
    /// The document's address and how much of it the target learns.
    pub referrer: Option<Arc<(Url, ReferrerPolicy)>>,
    /// The document's restrictions (a download needs `allow-downloads` where
    /// it was asked for, too).
    pub sandbox: Sandbox,
    /// The user had just acted on the document: it may ask to open another
    /// program.
    pub gesture: bool,
    /// It came over `https`, or is one without a response of its own from a
    /// document that did: an opaque origin does not tell.
    pub secure: bool,
}

impl From<Origin> for Source {
    fn from(origin: Origin) -> Source {
        Source {
            origin,
            csp: None,
            form: None,
            referrer: None,
            sandbox: Sandbox::NONE,
            gesture: false,
            secure: false,
        }
    }
}

impl std::ops::Deref for Source {
    type Target = Origin;

    fn deref(&self) -> &Origin {
        &self.origin
    }
}

impl PartialEq for Source {
    fn eq(&self, other: &Source) -> bool {
        self.origin == other.origin
    }
}

impl Eq for Source {}

impl PartialEq<Origin> for Source {
    fn eq(&self, other: &Origin) -> bool {
        self.origin == *other
    }
}

impl Initiator {
    /// The initiator a document at `url` is (its own origin, not one it
    /// inherited or lost to a sandbox).
    pub fn of(url: &Url) -> Initiator {
        if is_internal_page(url) {
            return Initiator::Browser;
        }
        match url.scheme() {
            "file" => Initiator::LocalFile,
            _ => Initiator::Origin(Source {
                referrer: Some(Arc::new((url.clone(), ReferrerPolicy::default()))),
                ..url.origin().into()
            }),
        }
    }

    /// Whether it is a document that came over `https` ([`Source::secure`]).
    pub fn is_secure(&self) -> bool {
        matches!(self, Initiator::Origin(source) if source.secure
            || matches!(&source.origin, Origin::Tuple(scheme, ..) if scheme == "https"))
    }

    /// Whether `url` has this initiator's origin.
    pub fn same_origin(&self, url: &Url) -> bool {
        matches!(self, Initiator::Origin(origin) if origin.is_tuple() && *origin == url.origin())
    }

    /// The policies of the document it is (see [`Source::csp`]).
    pub fn csp(&self) -> Option<&Arc<Csp>> {
        match self {
            Initiator::Origin(source) => source.csp.as_ref(),
            Initiator::Browser | Initiator::LocalFile => None,
        }
    }

    /// [`Source::referrer`].
    pub fn referrer(&self) -> Option<&(Url, ReferrerPolicy)> {
        match self {
            Initiator::Origin(source) => source.referrer.as_deref(),
            Initiator::Browser | Initiator::LocalFile => None,
        }
    }

    /// This one navigation has a policy of its own (`rel=noreferrer`,
    /// `referrerpolicy`).
    pub fn refer_with(&mut self, own: ReferrerPolicy) {
        if let Initiator::Origin(source) = self
            && let Some(referrer) = &mut source.referrer
        {
            Arc::make_mut(referrer).1 = own;
        }
    }

    /// The `Origin` header value.
    pub fn serialized(&self) -> String {
        match self {
            Initiator::Origin(origin) => origin.ascii_serialization(),
            Initiator::Browser | Initiator::LocalFile => "null".to_owned(),
        }
    }
}

/// The browser's own pages (any query). They run no script, but for the
/// developer tools in the tab the shell made for them.
pub fn is_internal_page(url: &Url) -> bool {
    url.scheme() == "about"
        && matches!(
            url.path(),
            "settings"
                | "bookmarks"
                | "newtab"
                | "history"
                | "downloads"
                | "credits"
                | "devtools"
                | "certificate"
        )
}

/// The document or worker requests are made for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Client {
    /// Its URL (`Referer`).
    pub url: Url,
    pub initiator: Initiator,
    /// URL of the top-level document (its own unless it is a frame).
    pub top_level: Url,
    /// Some ancestor frame is cross-site to the top-level document: no
    /// request from here is a first-party one, even back to the top-level
    /// site.
    pub cross_site_ancestor: bool,
    /// Its content security policies.
    pub csp: Option<Arc<Csp>>,
    /// Where the parser was ([`Csp::position`]) when it asked for what is
    /// requested only now.
    pub parser: Option<usize>,
    pub referrer_policy: ReferrerPolicy,
}

impl Client {
    /// It is at `url`, and tells others so much of that.
    pub fn set_referrer(&mut self, url: Url, policy: ReferrerPolicy) {
        if let Initiator::Origin(source) = &mut self.initiator {
            source.referrer = Some(Arc::new((url.clone(), policy)));
        }
        self.url = url;
        self.referrer_policy = policy;
    }

    /// Its policies are `csp`: for its requests, and for the documents it
    /// opens.
    pub fn set_policies(&mut self, csp: Option<Arc<Csp>>) {
        if let Initiator::Origin(source) = &mut self.initiator {
            source.csp.clone_from(&csp);
        }
        self.csp = csp;
    }

    /// A top-level document at `url`.
    pub fn top(url: Url) -> Client {
        Client {
            initiator: Initiator::of(&url),
            top_level: url.clone(),
            url,
            cross_site_ancestor: false,
            csp: None,
            parser: None,
            referrer_policy: ReferrerPolicy::default(),
        }
    }
}

/// A request. Supported schemes (by `lumen-net`): `http`, `https`, `data`,
/// `file`, `about` (`about:blank`, `about:newtab`). Others → [`crate::Error::UnsupportedScheme`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub url: Url,
    pub method: Method,
    /// Extra headers; the fetcher adds `User-Agent`, `Accept`, `Accept-Encoding`,
    /// `Origin`, cookies.
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub destination: Destination,
    pub referrer: Option<Url>,
    pub referrer_policy: ReferrerPolicy,
    pub cache: CacheMode,
    /// Decides, hop by hop, which origins the request may visit and what
    /// its response reveals ([`Response::tainting`]).
    pub mode: Mode,
    pub credentials: Credentials,
    /// Who made the request. [`Request::get`] sets an unknown opaque
    /// origin, the least trusted choice.
    pub initiator: Initiator,
    /// Method and headers were chosen by script (`fetch()`, XHR): those
    /// that are not CORS-safelisted need a preflight.
    pub unsafe_request: bool,
    pub redirect: Redirect,
    /// URL of the top-level document the request is made for (subresources,
    /// script fetches, frames); `None` for top-level navigations and
    /// requests made by no document (shell, imports). A request to another
    /// site than this one is third-party: `SameSite` cookies are left out,
    /// and with `Prefs::block_third_party_cookies` the fetcher neither
    /// sends nor stores any cookie for it (phase 4, PLAN.md §10.4).
    pub top_level: Option<Url>,
    /// [`Client::cross_site_ancestor`].
    pub cross_site_ancestor: bool,
    /// No service worker handles it: a navigation whose document will be
    /// sandboxed into an opaque origin, or the browser's own (site icons).
    pub sandboxed: bool,
    /// The policies every hop must pass.
    pub checks: Vec<FetchCheck>,
    /// What the response has to match: whoever uses it asks
    /// [`Request::verify`].
    pub integrity: Option<Arc<Integrity>>,
    /// The request outlives the document (`sendBeacon`, `keepalive`).
    pub keepalive: bool,
    /// The body is taken as it arrives (a download, a film): it may be of any
    /// size, and is never cached.
    pub unbounded: bool,
    /// What comes is only shown, played or saved (a film, a download), as
    /// every picture is: no script gets it to run.
    pub passive: bool,
    /// Takes the bodies no document shows.
    pub divert: Option<Divert>,
    /// The developer tools follow it.
    pub watch: Option<Watch>,
}

/// Hears of every hop of a request, from the thread that fetches.
pub trait RequestWatch: Send + Sync {
    /// It goes out with these headers, all there are.
    fn sent(&self, url: &Url, method: Method, headers: &[(String, String)]);
    /// The answer's head came by `protocol` (redirects, too).
    fn answered(&self, status: u16, headers: &[(String, String)], protocol: &'static str);
    /// Nothing goes out: the cache has the answer.
    fn cached(&self);
    /// What asked for it (`Fetch`, `XHR`) and where script did (`address:line`).
    fn origin(&self) -> Option<(&'static str, &str)> {
        None
    }
}

/// Of a request script makes while the developer tools look: who asked. They
/// put their own watch in its place.
pub struct AskedBy {
    pub kind: &'static str,
    pub place: String,
}

impl RequestWatch for AskedBy {
    fn sent(&self, _: &Url, _: Method, _: &[(String, String)]) {}
    fn answered(&self, _: u16, _: &[(String, String)], _: &'static str) {}
    fn cached(&self) {}
    fn origin(&self) -> Option<(&'static str, &str)> {
        Some((self.kind, &self.place))
    }
}

#[derive(Clone)]
pub struct Watch(pub Arc<dyn RequestWatch>);

impl PartialEq for Watch {
    fn eq(&self, other: &Watch) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for Watch {}

impl std::fmt::Debug for Watch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Watch")
    }
}

/// A part of a body, or why the rest does not come.
pub type BodyPart = Result<Vec<u8>>;

/// Whoever navigates may take the body of a response that becomes a file: told
/// the head, it returns where the parts go ([`Fetcher::fetch`] then fails with
/// [`crate::Error::Diverted`] at once). The end of the channel is the end of
/// the body.
#[derive(Clone)]
pub struct Divert(pub Arc<DivertFn>);

/// Where the body of a response goes, if not to who asked.
pub type DivertFn = dyn Fn(&ResponseHead) -> Option<SyncSender<BodyPart>> + Send + Sync;

impl PartialEq for Divert {
    fn eq(&self, other: &Divert) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for Divert {}

impl std::fmt::Debug for Divert {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Divert")
    }
}

impl Request {
    /// A plain GET with default cache mode and no extra headers, made by an
    /// unknown origin. Navigations have mode `Navigate`, fonts `Cors` with
    /// same-origin credentials, everything else `NoCors`.
    pub fn get(url: Url, destination: Destination) -> Request {
        let (mode, credentials) = match destination {
            Destination::Document | Destination::Frame => (Mode::Navigate, Credentials::Include),
            Destination::Font => (Mode::Cors, Credentials::SameOrigin),
            _ => (Mode::NoCors, Credentials::Include),
        };
        Request {
            url,
            method: Method::Get,
            headers: Vec::new(),
            body: None,
            destination,
            referrer: None,
            referrer_policy: ReferrerPolicy::default(),
            cache: CacheMode::Default,
            mode,
            credentials,
            initiator: Initiator::Origin(Origin::new_opaque().into()),
            unsafe_request: false,
            redirect: Redirect::Follow,
            top_level: None,
            cross_site_ancestor: false,
            sandboxed: false,
            checks: Vec::new(),
            integrity: None,
            keepalive: false,
            unbounded: false,
            passive: false,
            divert: None,
            watch: None,
        }
    }

    /// [`Request::get`] made by `client`, subject to its policies.
    pub fn from_client(url: Url, destination: Destination, client: &Client) -> Request {
        let checks = client
            .csp
            .iter()
            .map(|csp| FetchCheck {
                source: (client.url.to_string(), 0, 0),
                parser: client.parser.unwrap_or_else(|| csp.position()),
                ..FetchCheck::new(csp.clone(), destination.directive())
            })
            .collect();
        let url = client
            .csp
            .as_ref()
            .and_then(|csp| csp.upgraded(&url))
            .unwrap_or(url);
        Request {
            checks,
            referrer: Some(client.url.clone()),
            referrer_policy: client.referrer_policy,
            initiator: client.initiator.clone(),
            top_level: Some(client.top_level.clone()),
            cross_site_ancestor: client.cross_site_ancestor,
            ..Request::get(url, destination)
        }
    }

    /// The response must match `integrity`, and policies that know its
    /// digests let the request pass.
    pub fn set_integrity(&mut self, integrity: Arc<Integrity>) {
        for check in &mut self.checks {
            check.integrity = integrity.digests().to_vec();
        }
        self.integrity = Some(integrity);
    }

    /// Whether `response` is what [`Self::integrity`] asks for; the error is
    /// for the console.
    pub fn verify(&self, response: &Response) -> std::result::Result<(), String> {
        match &self.integrity {
            None => Ok(()),
            Some(integrity) => integrity.check(
                &self.url,
                self.destination,
                response.tainting,
                &response.body,
            ),
        }
    }

    /// Change what the policies are asked about.
    pub fn amend_checks(&mut self, change: impl Fn(&mut FetchCheck)) {
        self.checks.iter_mut().for_each(change);
    }

    /// Ask the policies about the request's URL, and whether it is mixed
    /// content, for whoever answers it without a [`crate::fetch::Walk`].
    pub fn check_policies(&self) -> Result<()> {
        crate::fetch::check_mixed(self, &self.url)?;
        self.check_hop(&self.url, None)
    }

    /// Ask the policies about going to `url`, redirected from `from`.
    pub(crate) fn check_hop(&self, url: &Url, from: Option<&Url>) -> Result<()> {
        let mut allowed = true;
        for check in &self.checks {
            allowed &= check.allows(url, from);
        }
        if allowed {
            Ok(())
        } else {
            Err(Error::Blocked(POLICY_REFUSAL.to_owned()))
        }
    }

    /// [`Request::get`] made by the browser itself.
    pub fn from_browser(url: Url, destination: Destination) -> Request {
        Request {
            initiator: Initiator::Browser,
            ..Request::get(url, destination)
        }
    }
}

/// Message of a request a content security policy refused. (The policies tell
/// the page and the console why: whoever logs failures leaves it out.)
pub const POLICY_REFUSAL: &str =
    "Refused to connect because it violates the document's Content Security Policy.";

/// Whether the console has heard why a request failed that failed with `why`
/// (from the policies, or from the engine's fetcher).
pub fn is_told(why: &str) -> bool {
    why == POLICY_REFUSAL || why.starts_with(crate::fetch::MIXED_CONTENT)
}

/// Fetch "response tainting": what the initiator may learn from a response.
/// It never improves along a redirect chain (own origin → other → own stays
/// `Cors` or `Opaque`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Tainting {
    /// Every hop had the initiator's origin (or it is a navigation, or
    /// `data:`): everything is readable.
    #[default]
    Basic,
    /// A cross-origin hop, each one allowed by CORS: the body and the
    /// exposed headers are readable.
    Cors,
    /// A cross-origin hop without CORS: usable (images, scripts), but
    /// nothing may be read back.
    Opaque,
    /// The redirect a [`Redirect::Manual`] request stopped at: script learns
    /// that there was one, not where it leads.
    OpaqueRedirect,
}

impl Tainting {
    /// Status, headers and body are not for script.
    pub fn is_opaque(self) -> bool {
        matches!(self, Tainting::Opaque | Tainting::OpaqueRedirect)
    }
}

/// What a request does at a redirect (`fetch()`'s `redirect` option).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Redirect {
    #[default]
    Follow,
    /// Stop there ([`Tainting::OpaqueRedirect`]).
    Manual,
    /// Fail.
    Error,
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
    /// What the request's initiator may read of it.
    pub tainting: Tainting,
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
    /// What the request's initiator may read of it.
    pub tainting: Tainting,
}

impl ResponseHead {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.trim())
    }

    /// The type without its parameters, in lower case.
    pub fn mime_type(&self) -> Option<String> {
        let essence = self.header("content-type")?.split(';').next()?.trim();
        (!essence.is_empty()).then(|| essence.to_ascii_lowercase())
    }

    fn encoded(&self) -> bool {
        self.header("content-encoding")
            .is_some_and(|e| !e.is_empty() && !e.eq_ignore_ascii_case("identity"))
    }

    /// How long the body is. (It arrives decoded: the length of an encoded
    /// one says nothing.)
    pub fn length(&self) -> Option<u64> {
        if self.encoded() {
            return None;
        }
        self.header("content-length")?.parse().ok()
    }

    /// What tells this version of the body from others, for asking for the
    /// rest of it later (`If-Range`).
    pub fn validator(&self) -> Option<String> {
        if self.encoded() {
            return None;
        }
        self.header("etag")
            .filter(|tag| !tag.starts_with("W/"))
            .or_else(|| self.header("last-modified"))
            .map(str::to_owned)
    }
}

/// How the last response from a URL came (`PerformanceResourceTiming`).
#[derive(Clone, Debug, PartialEq)]
pub struct FetchTiming {
    /// ALPN name: `http/1.1`, `h2` or `h3`.
    pub protocol: &'static str,
    /// When the final request was sent and its response headers came.
    pub request: Instant,
    pub response: Instant,
    pub redirects: u16,
    pub status: u16,
    /// Header values, as received.
    pub content_type: Option<String>,
    pub server_timing: Option<String>,
    /// The request's initiator may see all of this ([`crate::fetch::Walk::timing_allowed`]).
    pub allowed: bool,
    /// `Content-Length` of a coded body.
    pub encoded: Option<u64>,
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
    /// The document or worker that opened it (`Origin`, mixed content,
    /// cookies).
    pub client: Client,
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
    pub events: crate::queue::Receiver<WebSocketEvent>,
}

/// An `EventSource` connection (`text/event-stream`); it reconnects itself.
#[derive(Clone)]
pub struct EventSourceRequest {
    pub url: Url,
    pub with_credentials: bool,
    /// The document or worker that opened it (CORS and mixed-content
    /// checks, cookies).
    pub client: Client,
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
    pub events: crate::queue::Receiver<EventSourceEvent>,
}

/// Blocking resource loader shared by all tabs (one connection pool, cookie
/// jar and bounded memory cache per process).
pub trait Fetcher: Send + Sync {
    /// Perform the request, following redirects (max 10). Must enforce a body
    /// size limit (→ [`crate::Error::TooLarge`]) and a timeout (→ [`crate::Error::Timeout`]).
    fn fetch(&self, request: &Request) -> Result<Response>;

    /// Whose requests these are without the developer tools' watching.
    fn plain(&self) -> Option<Arc<dyn Fetcher>> {
        None
    }

    /// How the last response from `url` (the one requested, before
    /// redirects) came, if it came from the network lately.
    fn timing(&self, request: &Request) -> Option<FetchTiming> {
        let _ = request;
        None
    }

    /// Perform the request, delivering the headers first and then the body
    /// in chunks as they arrive (the default buffers the whole response and
    /// hands it over in one chunk).
    fn fetch_stream(&self, request: &Request, out: &mut dyn FetchStream) -> Result<()> {
        let response = self.fetch(request)?;
        let head = ResponseHead {
            url: response.url,
            status: response.status,
            headers: response.headers,
            tainting: response.tainting,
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

    /// The `document.cookie` string for the document `client`: `name=value`
    /// pairs of the non-`HttpOnly` cookies a same-origin request from it
    /// would carry, joined by `"; "`. The default has no cookie jar.
    fn document_cookies(&self, client: &Client) -> String {
        let _ = client;
        String::new()
    }

    /// Store one cookie written by script (`document.cookie = "a=b; Path=/"`)
    /// as if received in a `Set-Cookie` header from the URL of the document
    /// `client`; `HttpOnly` is refused. The default ignores it.
    fn set_document_cookie(&self, client: &Client, cookie: &str) {
        let _ = (client, cookie);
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

    /// What the blocker hides in the document at `page` in the tab of `top`;
    /// `None`: nothing is blocked there. The default has no blocker.
    fn hidden(&self, page: &Url, top: &Url) -> Option<Hidden> {
        let _ = (page, top);
        None
    }

    /// Style rules of [`crate::blocking::Everywhere`] for elements with one
    /// of `names` there.
    fn hidden_by_name(&self, page: &Url, top: &Url, names: &[u32]) -> String {
        let _ = (page, top, names);
        String::new()
    }

    /// WebRTC connections. The default has none (`RTCPeerConnection` then
    /// cannot be constructed).
    fn rtc(&self) -> Option<&dyn crate::rtc::RtcService> {
        None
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

    /// YouTube's servers check whether a browser is what it says it is: as
    /// "Chrome" Lumen gets the first minute of a video and no subtitles.
    #[test]
    fn youtube_gets_the_plain_user_agent() {
        for url in [
            "https://www.youtube.com/watch?v=x",
            "https://m.youtube.com/",
            "https://www.youtube-nocookie.com/embed/x",
            "blob:https://www.youtube.com/0b7a",
            "https://rr1---sn-x.googlevideo.com/videoplayback",
        ] {
            assert_eq!(
                user_agent_for(&Url::parse(url).unwrap()),
                PLAIN_USER_AGENT,
                "{url}"
            );
        }
        let maker = Url::parse("blob:https://www.google.com/0b7a").unwrap();
        assert_eq!(user_agent_for(&maker), CHROME_USER_AGENT);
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
            "https://www.bing.com/",
            "https://www.instagram.com/",
            "https://www.facebook.com/",
            "https://www.netflix.com/",
            "https://www.bilibili.com/",
            "https://fonts.googleapis.com/css2?family=Roboto",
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
    fn referrers_follow_the_policy() {
        let url = |u: &str| Url::parse(u).unwrap();
        let from = url("https://user:pw@a.com/p?q#frag");
        let whole = "https://a.com/p?q";
        let origin = "https://a.com/";
        // To the same origin, another one, and one without TLS.
        for (name, expected) in [
            ("no-referrer", ["", "", ""]),
            ("no-referrer-when-downgrade", [whole, whole, ""]),
            ("same-origin", [whole, "", ""]),
            ("origin", [origin, origin, origin]),
            ("strict-origin", [origin, origin, ""]),
            ("origin-when-cross-origin", [whole, origin, origin]),
            ("strict-origin-when-cross-origin", [whole, origin, ""]),
            ("unsafe-url", [whole, whole, whole]),
        ] {
            let policy = ReferrerPolicy::parse(name).unwrap();
            let to = ["https://a.com/x", "https://b.com/x", "http://a.com/x"];
            let said = to.map(|to| policy.referrer(&from, &url(to)).unwrap_or_default());
            assert_eq!(said, expected, "{name}");
        }
        let default = ReferrerPolicy::default();
        assert_eq!(default.referrer(&url("about:blank"), &from), None);
        assert_eq!(
            ReferrerPolicy::of_header("origin, nonsense"),
            Some(ReferrerPolicy::Origin)
        );
        assert_eq!(ReferrerPolicy::of_header(""), None);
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
            "file:///C:/google.com/index.html",
            "about:blank",
        ] {
            assert_eq!(ua(url), LUMEN_USER_AGENT, "{url}");
        }
    }
}
