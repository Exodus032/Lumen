//! What a site's process may have. Everything here is decided from what the
//! browser knows; what the process says about itself is compared with it.

use lumen_common::net::{Client, Initiator, Request, ResponseHead, Source, Tainting};
use lumen_common::{Origin, Url, site};

/// The site a process is for: scheme and registrable domain.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Site {
    /// Web addresses of `scheme://…domain`.
    Web(String),
    /// Files of this computer the user opened.
    Files,
}

impl Site {
    /// `None`: nobody's (opaque origins), or no page of the web.
    pub fn of(url: &Url) -> Option<Site> {
        match url.scheme() {
            "http" | "https" => {
                let host = url.host_str()?;
                let domain = site::registrable_domain(host).unwrap_or(host);
                Some(Site::Web(format!("{}://{domain}", url.scheme())))
            }
            "file" => Some(Site::Files),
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
    let place = site.has(&client.url) || Site::of(&client.url).is_none();
    who && place && tops(&client.top_level)
}

/// Make `request` one the process may make, or refuse it.
pub fn admit(site: &Site, request: &mut Request, tops: impl Fn(&Url) -> bool) -> bool {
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
    // Documents are the browser's to fetch: it decides which process gets
    // them.
    if request.destination.is_navigation() {
        return false;
    }
    match &request.top_level {
        Some(top) if tops(top) => {}
        // Nobody's request (no cookies of a first party).
        _ => {
            request.top_level = Some(Url::parse("about:blank").expect("valid URL"));
            request.cross_site_ancestor = true;
        }
    }
    // (Said by the engine, but only the user's own choice counts.)
    request.sandboxed = false;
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
    use lumen_common::net::Destination;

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
        assert_eq!(site("data:text/html,x"), None);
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
        page.destination = Destination::Document;
        assert!(!admit(&own, &mut page, tops));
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
