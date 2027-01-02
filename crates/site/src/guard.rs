//! What a site's process may have. Everything here is decided from what the
//! browser knows; what the process says about itself is compared with it.

use lumen_common::autofill::AutofillEvent;
use lumen_common::msg::EngineEvent;
use lumen_common::net::{
    Client, Destination, Initiator, Mode, ReferrerPolicy, Request, Response, ResponseHead, Source,
    Tainting, is_internal_page,
};
use lumen_common::permissions::NotificationAction;
use lumen_common::{Origin, Url, site};

/// The site a process is for: scheme and registrable domain.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Site {
    /// Web addresses of `scheme://…domain`.
    Web(String),
    /// Files of this computer the user opened.
    Files,
    /// Documents without a site: `data:` addresses.
    Nobody,
}

impl Site {
    /// `None`: a page of the browser itself, or one that has whatever site
    /// made it (`about:blank`).
    pub fn of(url: &Url) -> Option<Site> {
        match url.scheme() {
            "http" | "https" => {
                let host = url.host_str()?;
                let domain = site::registrable_domain(host).unwrap_or(host);
                Some(Site::Web(format!("{}://{domain}", url.scheme())))
            }
            "file" => Some(Site::Files),
            "data" => Some(Site::Nobody),
            _ => None,
        }
    }

    pub fn has(&self, url: &Url) -> bool {
        // (A page's blobs have its origin in their address.)
        match url.scheme() {
            "blob" => Url::parse(url.path()).is_ok_and(|inner| self.has(&inner)),
            _ => Site::of(url).as_ref() == Some(self),
        }
    }

    pub fn has_origin(&self, origin: &Origin) -> bool {
        Url::parse(&origin.ascii_serialization()).is_ok_and(|url| self.has(&url))
    }
}

/// Said to the console of whoever asked for something it may not have.
pub const REFUSED: &str = "Refused: the page's process is not for this site.";

/// A document or worker that `site`'s process speaks for. `tops`: whether the
/// process has documents under this top-level address.
pub fn client_is(site: &Site, client: &Client, tops: impl Fn(&Url) -> bool) -> bool {
    let who = match &client.initiator {
        Initiator::Origin(source) => !source.origin.is_tuple() || site.has_origin(source),
        Initiator::LocalFile => *site == Site::Files,
        Initiator::Browser => false,
    };
    // (`about:blank` and `data:` documents have addresses of nobody.)
    let place = site.has(&client.url) || matches!(Site::of(&client.url), None | Some(Site::Nobody));
    who && place && tops(&client.top_level)
}

/// Whether an origin that the process names is one of its own.
pub(crate) fn speaks_for(site: &Site, origin: &str) -> bool {
    origin == "null" || Url::parse(origin).is_ok_and(|url| site.has(&url))
}

pub(crate) fn initiates(site: &Site, initiator: &Initiator) -> bool {
    match initiator {
        Initiator::Origin(source) => !source.origin.is_tuple() || site.has_origin(source),
        Initiator::LocalFile => *site == Site::Files,
        Initiator::Browser => false,
    }
}

/// `initiator` for a process of `site`, which shows the document at `to` it
/// led to: of another site's address no more than the document learns.
pub fn introduced(initiator: &Initiator, to: &Url, site: &Site) -> Initiator {
    let Initiator::Origin(source) = initiator else {
        return initiator.clone();
    };
    if site.has_origin(source) {
        return initiator.clone();
    }
    let told = |from: &(Url, ReferrerPolicy)| from.1.referrer(&from.0, to);
    let told = source.referrer.as_deref().and_then(told);
    let told = told.and_then(|from| Url::parse(&from).ok());
    Initiator::Origin(Source {
        origin: source.origin.clone(),
        csp: None,
        form: None,
        referrer: told.map(|from| (from, ReferrerPolicy::UnsafeUrl).into()),
        sandbox: source.sandbox,
        gesture: source.gesture,
        secure: source.secure,
    })
}

/// Whether an event may come from `site`'s process. What it says about whose
/// document it is has to be true, and what only the browser's own pages ask
/// for does not come from there at all.
pub fn may_say(site: &Site, event: &EngineEvent) -> bool {
    let shows = |url: &Url| site.has(url) || matches!(url.scheme(), "about" | "data" | "blob");
    match event {
        // (The buttons of the browser's own warnings.)
        EngineEvent::AllowCertificate { .. } | EngineEvent::BackToSafety => false,
        // (Said by the browser about the process.)
        EngineEvent::PageLost => false,
        // (The developer tools' page is the browser's own.)
        EngineEvent::Tools(_) => false,
        EngineEvent::NavigationCommitted { url } | EngineEvent::HistoryUpdate { url, .. } => {
            let inner = url.as_str().strip_prefix("view-source:");
            let inner = inner.and_then(|inner| Url::parse(inner).ok());
            shows(inner.as_ref().unwrap_or(url)) && !is_internal_page(url)
        }
        EngineEvent::DocumentOrigin(origin) => !origin.is_tuple() || site.has_origin(origin),
        EngineEvent::OpenUrl { initiator, .. }
        | EngineEvent::External { initiator, .. }
        | EngineEvent::OpenSandboxed { initiator, .. } => initiates(site, initiator),
        EngineEvent::ContextMenu(request) => initiates(site, &request.initiator),
        // (In whose name a frame asks, only its tab knows: `Tenant::speaks_as`.)
        EngineEvent::PermissionPrompt(_) => true,
        EngineEvent::Notification(NotificationAction::Show(request)) => {
            speaks_for(site, &request.origin)
        }
        EngineEvent::Autofill(event) => match event {
            AutofillEvent::Query(query) => speaks_for(site, &query.origin),
            AutofillEvent::Submitted(form) => speaks_for(site, &form.origin),
            AutofillEvent::ScriptLogin { origin, .. } | AutofillEvent::LoginForm { origin } => {
                speaks_for(site, origin)
            }
            AutofillEvent::Hide => true,
        },
        EngineEvent::Download(file) => {
            let client = file.client.as_ref();
            client.is_none_or(|client| initiates(site, &client.initiator))
        }
        _ => true,
    }
}

/// Make `request` one the process may make, or refuse it.
pub fn admit(site: &Site, request: &mut Request, tops: impl Fn(&Url) -> bool) -> bool {
    // Documents are the browser's to fetch: it decides which process gets
    // them. Nor does a page ask for anything else as one: nobody checks what
    // comes of it.
    let navigates = request.destination.is_navigation() || request.mode == Mode::Navigate;
    !navigates && may_ask(site, request, tops)
}

/// As [`admit`], for the document of a frame: the browser fetches it, and the
/// process gets it if it is one of its site ([`keeps_frame`]).
pub fn admit_frame(site: &Site, request: &mut Request, tops: impl Fn(&Url) -> bool) -> bool {
    request.destination == Destination::Frame && may_ask(site, request, tops)
}

/// Whether the document of a frame that came from `last` stays in the process
/// that asked for it.
pub fn keeps_frame(site: &Site, last: &Url) -> bool {
    site.has(last) || !matches!(last.scheme(), "http" | "https" | "file")
}

/// What the document of a frame is instead if nothing in it needs the process
/// of its site: there is none, it is empty, or it is a picture, which every
/// page may show. (Adverts count their visits that way, with dozens of them.)
/// Where it came from in the end stays untold: it has nobody's origin, at the
/// address `asked`.
pub fn stand_in(asked: &Url, document: &Response) -> Option<Response> {
    let refuses = |name| document.header(name).is_some();
    let mime = document.mime_type().unwrap_or_default();
    let (status, mime, body) = if matches!(document.status, 204 | 205) {
        (document.status, None, Vec::new())
    } else if refuses("refresh") || refuses("x-frame-options") || refuses("content-disposition") {
        return None;
    } else if document.body.trim_ascii().is_empty() {
        (200, Some("text/html".to_owned()), Vec::new())
    } else {
        // (As `<img>` it would come, too, unless it says for whom it is.)
        let shown = mime.starts_with("image/") && !mime.ends_with("xml");
        let public = (document.header("cross-origin-resource-policy"))
            .is_none_or(|policy| policy.trim() == "cross-origin");
        let free = !refuses("content-security-policy") && public;
        (shown && free).then(|| (200, Some(mime), document.body.clone()))?
    };
    let mut headers = vec![("Content-Security-Policy".to_owned(), "sandbox".to_owned())];
    headers.extend(mime.map(|mime| ("Content-Type".to_owned(), mime)));
    Some(Response {
        url: asked.clone(),
        status,
        headers,
        body,
        tainting: Tainting::Basic,
    })
}

fn may_ask(site: &Site, request: &mut Request, tops: impl Fn(&Url) -> bool) -> bool {
    match &request.initiator {
        Initiator::Origin(source) => {
            if source.origin.is_tuple() && !site.has_origin(source) {
                return false;
            }
        }
        Initiator::LocalFile if *site == Site::Files => {}
        Initiator::LocalFile => return false,
        // Only the browser itself is the browser: here that is a page without
        // a name.
        Initiator::Browser => {
            request.initiator = Initiator::Origin(Source::from(Origin::new_opaque()));
        }
    }
    match request.url.scheme() {
        "http" | "https" => {}
        "file" if *site == Site::Files => {}
        _ => return false,
    }
    match &request.top_level {
        Some(top) if tops(top) => {}
        // Nobody's request (no cookies of a first party).
        _ => {
            request.top_level = Some(Url::parse("about:blank").expect("valid URL"));
            request.cross_site_ancestor = true;
        }
    }
    true
}

/// How a body begins, past spaces and comments.
fn begins(mut body: &[u8]) -> &[u8] {
    body = body.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(body);
    loop {
        body = body.trim_ascii_start();
        let Some(comment) = body.strip_prefix(b"<!--") else {
            return body;
        };
        match comment.windows(3).position(|w| w == b"-->") {
            Some(end) => body = &comment[end + 3..],
            None => return body,
        }
    }
}

/// A response of another origin that its page may use but not read, whose body
/// is no picture, script, style sheet, font, sound or film: a page, or data.
/// The process does not get it (Chromium's "opaque response blocking").
pub fn hides(head: &ResponseHead, start: &[u8]) -> bool {
    if !matches!(head.tainting, Tainting::Opaque) {
        return false;
    }
    let Some(mime) = head.mime_type() else {
        return false;
    };
    let mime = mime.to_ascii_lowercase();
    let json = mime == "application/json" || mime == "text/json" || mime.ends_with("+json");
    let xml = (mime == "application/xml" || mime == "text/xml" || mime.ends_with("+xml"))
        && mime != "image/svg+xml";
    let html = mime == "text/html";
    if !(json || xml || html || mime == "text/plain") {
        return false;
    }
    let nosniff = head
        .header("x-content-type-options")
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("nosniff"));
    // (Part of a file: what it begins with is not here.)
    if nosniff || (head.status == 206 && mime != "text/plain") {
        return true;
    }
    let start = begins(start);
    let is = |tag: &[u8]| {
        start
            .get(..tag.len())
            .is_some_and(|s| s.eq_ignore_ascii_case(tag))
    };
    // (Many scripts are sent as HTML or JSON; they begin otherwise.)
    if json || mime == "text/plain" {
        let rest = start.strip_prefix(b"{").map(<[u8]>::trim_ascii_start);
        let object = rest.is_some_and(|rest| rest.starts_with(b"\""))
            && rest.is_some_and(|rest| {
                let end = rest[1..].iter().position(|b| *b == b'"');
                end.is_some_and(|end| rest[end + 2..].trim_ascii_start().starts_with(b":"))
            });
        if object || is(b")]}'") || is(b"for(;;)") {
            return true;
        }
    }
    let tags: [&[u8]; 9] = [
        b"<!doctype html",
        b"<html",
        b"<head",
        b"<body",
        b"<script",
        b"<iframe",
        b"<title",
        b"<table",
        b"<div",
    ];
    (html || mime == "text/plain") && tags.iter().any(|t| is(t))
        || (xml || mime == "text/plain") && is(b"<?xml")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn sites_are_scheme_and_domain() {
        let site = |s| Site::of(&url(s));
        assert_eq!(
            site("https://www.a.co.uk/x"),
            site("https://b.a.co.uk:8443/")
        );
        assert_ne!(site("https://a.test/"), site("http://a.test/"));
        assert_ne!(site("https://a.github.io/"), site("https://b.github.io/"));
        assert_eq!(site("data:text/html,x"), Some(Site::Nobody));
        assert_eq!(site("about:settings"), None);
        assert!(
            site("https://a.test")
                .unwrap()
                .has(&url("blob:https://x.a.test/1-2"))
        );
        assert!(
            !site("https://a.test")
                .unwrap()
                .has(&url("blob:https://b.test/1-2"))
        );
    }

    #[test]
    fn a_process_asks_only_for_its_own_site() {
        let own = Site::of(&url("https://a.test/")).unwrap();
        let tops = |u: &Url| own.has(u);
        let from = |page: &str| {
            let client = Client::top(url(page));
            Request::from_client(url("https://b.test/x"), Destination::Image, &client)
        };
        let mut good = from("https://www.a.test/");
        assert!(admit(&own, &mut good, tops));
        assert_eq!(good.top_level, Some(url("https://www.a.test/")));
        // In the name of another site, as the browser, for a local file, a
        // document: never.
        assert!(!admit(&own, &mut from("https://b.test/"), tops));
        let mut browser = from("https://a.test/");
        browser.initiator = Initiator::Browser;
        assert!(admit(&own, &mut browser, tops));
        assert_ne!(browser.initiator, Initiator::Browser);
        let mut file = from("https://a.test/");
        file.url = url("file:///C:/secret.txt");
        assert!(!admit(&own, &mut file, tops));
        let mut page = from("https://a.test/");
        page.mode = Mode::Navigate;
        assert!(
            !admit(&own, &mut page, tops),
            "what comes would be readable"
        );
        page.destination = Destination::Document;
        assert!(!admit(&own, &mut page, tops));
        assert!(!admit_frame(&own, &mut page, tops));
        page.destination = Destination::Frame;
        assert!(!admit(&own, &mut page, tops));
        assert!(admit_frame(&own, &mut page, tops));
        // … of which it gets only those of its own site.
        assert!(keeps_frame(&own, &url("https://x.a.test/f")));
        assert!(!keeps_frame(&own, &url("https://b.test/f")));
        // A first party it is not under: a stranger's request.
        let mut lied = from("https://a.test/");
        lied.top_level = Some(url("https://bank.test/"));
        assert!(admit(&own, &mut lied, tops));
        assert_eq!(lied.top_level, Some(url("about:blank")));
        assert!(!client_is(&own, &Client::top(url("https://b.test/")), tops));
        assert!(client_is(
            &own,
            &Client::top(url("https://m.a.test/")),
            tops
        ));
    }

    #[test]
    fn frames_with_nothing_in_them_need_no_process() {
        let (asked, secret) = (url("https://b.test/sync"), url("https://c.test/?token=1"));
        let of = |status, headers: &[(&str, &str)], body: &[u8]| {
            let headers = headers.iter().map(|(k, v)| (k.to_string(), v.to_string()));
            let document = Response {
                url: secret.clone(),
                status,
                headers: headers.collect(),
                body: body.to_vec(),
                tainting: Tainting::Basic,
            };
            stand_in(&asked, &document)
        };
        let html = ("Content-Type", "text/html");
        let gif = ("Content-Type", "image/gif");
        let empty = of(200, &[html, ("Set-Cookie", "a=b")], b" \n").unwrap();
        assert_eq!((empty.url, empty.status), (asked.clone(), 200));
        assert!(empty.body.is_empty() && empty.headers.len() == 2);
        assert_eq!(of(204, &[], b"").unwrap().status, 204);
        let picture = of(200, &[gif], b"GIF89a").unwrap();
        assert_eq!(picture.body, b"GIF89a");
        assert_eq!(picture.header("content-security-policy"), Some("sandbox"));
        // Anything else has its own.
        assert!(of(200, &[html], b"<p>").is_none());
        assert!(of(200, &[html, ("Refresh", "0;url=/x")], b"").is_none());
        assert!(of(200, &[("Content-Type", "image/svg+xml")], b"<svg>").is_none());
        assert!(of(200, &[gif, ("X-Frame-Options", "DENY")], b"GIF89a").is_none());
        let own = ("Cross-Origin-Resource-Policy", "same-site");
        assert!(of(200, &[gif, own], b"GIF89a").is_none());
    }

    #[test]
    fn a_process_speaks_only_for_its_own_site() {
        let own = Site::of(&url("https://a.test/")).unwrap();
        let says = |event: EngineEvent| may_say(&own, &event);
        let committed = |s: &str| EngineEvent::NavigationCommitted { url: url(s) };
        assert!(says(committed("https://www.a.test/x")));
        assert!(says(committed("view-source:https://a.test/x")));
        assert!(says(committed("about:blank")));
        for other in [
            "https://bank.test/",
            "view-source:https://bank.test/",
            "http://a.test/",
            "about:settings",
            "file:///C:/x",
        ] {
            assert!(!says(committed(other)), "{other}");
        }
        assert!(!says(EngineEvent::BackToSafety));
        let login = |origin: &str| {
            let origin = origin.to_owned();
            EngineEvent::Autofill(AutofillEvent::LoginForm { origin })
        };
        assert!(says(login("https://login.a.test")));
        assert!(!says(login("https://bank.test")));
        let open = |initiator| EngineEvent::OpenUrl {
            url: url("https://c.test/"),
            disposition: Default::default(),
            post: None,
            initiator,
        };
        assert!(says(open(Initiator::of(&url("https://a.test/")))));
        assert!(!says(open(Initiator::of(&url("https://bank.test/")))));
        assert!(!says(open(Initiator::Browser)));
    }

    #[test]
    fn pages_and_data_of_others_stay_out() {
        let head = |mime: &str, nosniff: bool, tainting| {
            let mut headers = vec![("Content-Type".to_owned(), mime.to_owned())];
            if nosniff {
                headers.push(("X-Content-Type-Options".into(), "nosniff".into()));
            }
            ResponseHead {
                url: url("https://b.test/x"),
                status: 200,
                headers,
                tainting,
            }
        };
        let opaque =
            |mime, body: &str| hides(&head(mime, false, Tainting::Opaque), body.as_bytes());
        assert!(opaque(
            "text/html; charset=utf-8",
            " <!-- x --> <!DOCTYPE HTML><p>mail"
        ));
        assert!(opaque("application/json", "{\"token\": 1}"));
        assert!(opaque("text/xml", "<?xml version='1.0'?>"));
        // Scripts under a wrong name, JSONP, pictures.
        assert!(!opaque("text/html", "var a = 1;"));
        assert!(!opaque("application/json", "callback({\"a\": 1})"));
        assert!(!opaque("image/svg+xml", "<?xml version='1.0'?><svg/>"));
        assert!(!opaque("image/png", "<html>"));
        assert!(hides(&head("text/html", true, Tainting::Opaque), b"var a"));
        // What the page may read it gets.
        assert!(!hides(&head("text/html", true, Tainting::Cors), b"<html>"));
        assert!(!hides(
            &head("application/json", true, Tainting::Basic),
            b"{\"a\":1}"
        ));
    }
}
