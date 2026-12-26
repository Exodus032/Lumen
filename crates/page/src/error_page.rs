//! What a tab shows instead of a page it could not load: why, in words, what
//! may help, and Chrome's name for it. A server that cannot prove who it is
//! gets a warning the user may go on from.

use lumen_common::dom::{Attribute, Document, ElementData, Namespace, NodeData, NodeId};
use lumen_common::net_error::{BadCertificate, NetCode};
use lumen_common::{Error, Url};

use crate::docs::{add, skeleton};
use crate::viewer::Viewer;

const STYLE: &str = "\
:root{color-scheme:light dark}\
body{margin:0;font:15px/1.6 system-ui,sans-serif;color:light-dark(#5f6368,#9aa0a6);\
background:light-dark(#fff,#202124)}\
main{max-width:560px;margin:0 auto;padding:88px 24px 48px;overflow-wrap:break-word}\
svg{display:block;width:48px;height:48px;margin:0 0 24px;color:light-dark(#80868b,#9aa0a6)}\
svg.bad{color:light-dark(#c5221f,#f28b82)}\
h1{margin:0 0 12px;font-size:24px;line-height:1.3;font-weight:500;color:light-dark(#202124,#e8eaed)}\
p{margin:0 0 12px}b{font-weight:500;color:light-dark(#202124,#e8eaed)}\
ul{margin:0 0 12px;padding-left:24px}\
.code{margin:20px 0 0;font-size:12px}\
.row{display:flex;gap:12px;margin:32px 0 0}\
a.act,button{box-sizing:border-box;padding:8px 16px;font:500 14px/20px system-ui,sans-serif;\
border:1px solid transparent;border-radius:4px;text-decoration:none;cursor:pointer}\
.main{background:light-dark(#1a73e8,#8ab4f8);color:light-dark(#fff,#202124)}\
.quiet{background:none;border-color:light-dark(#dadce0,#5f6368);color:light-dark(#1a73e8,#8ab4f8)}\
a.act:focus-visible,button:focus-visible{outline:2px solid light-dark(#1a73e8,#8ab4f8);outline-offset:2px}\
details{margin:20px 0 0}summary{cursor:pointer;color:light-dark(#1a73e8,#8ab4f8)}\
details p{margin:12px 0 0}\
.go{padding:0;border:0;background:none;color:inherit;font:inherit;text-decoration:underline}";

/// A sheet with a folded corner and a flat mouth.
const SHEET: (&str, &str) = (
    "M12 5h16l9 9v29H12zM28 5v9h9M20 24v2M29 24v2M20 34h9",
    "10.75 0 48 48",
);
/// A triangle with a stroke and a dot.
const WARNING: (&str, &str) = ("M24 7L44 41H4zM24 20v10M24 35v1", "2.5 0 48 48");

struct Text {
    heading: String,
    /// `*…*` is strong.
    body: Vec<String>,
    /// Under "Try:".
    hints: &'static [&'static str],
    code: String,
}

const REACH: &str = "This site can\u{2019}t be reached";
const WORKING: &str = "This page isn\u{2019}t working";
const CONNECTION: &[&str] = &[
    "Checking the connection",
    "Checking the proxy, firewall and DNS settings",
];

fn text(url: &Url, error: &Error) -> Text {
    let host = url.host_str().filter(|h| !h.is_empty());
    let host = host.unwrap_or(url.as_str());
    let make = |heading: &str, body: String, hints, code: &str| Text {
        heading: heading.to_owned(),
        body: vec![body],
        hints,
        code: code.to_owned(),
    };
    match error {
        Error::Connection(code) => {
            let name = code.as_str();
            match code {
                NetCode::InternetDisconnected => make(
                    "No internet",
                    "This computer is not connected to the internet.".to_owned(),
                    &[
                        "Checking the network cables, modem and router",
                        "Reconnecting to Wi-Fi",
                    ],
                    name,
                ),
                NetCode::NameNotResolved => make(
                    REACH,
                    format!("Check if there is a typo in *{host}*."),
                    CONNECTION,
                    name,
                ),
                NetCode::ConnectionRefused => make(
                    REACH,
                    format!("*{host}* refused to connect."),
                    CONNECTION,
                    name,
                ),
                NetCode::AddressUnreachable => make(
                    REACH,
                    format!("*{host}* is currently unreachable."),
                    CONNECTION,
                    name,
                ),
                NetCode::ConnectionReset => make(
                    REACH,
                    "The connection was reset.".to_owned(),
                    CONNECTION,
                    name,
                ),
                NetCode::ConnectionClosed => make(
                    REACH,
                    format!("*{host}* unexpectedly closed the connection."),
                    CONNECTION,
                    name,
                ),
                NetCode::EmptyResponse => make(
                    WORKING,
                    format!("*{host}* didn\u{2019}t send any data."),
                    &[],
                    name,
                ),
                NetCode::TunnelConnectionFailed => make(
                    REACH,
                    format!("The proxy server does not connect to *{host}*."),
                    CONNECTION,
                    name,
                ),
                NetCode::ProxyConnectionFailed => make(
                    "No internet",
                    "There is something wrong with the proxy server, or the address is \
                     incorrect."
                        .to_owned(),
                    &["Checking the proxy address"],
                    name,
                ),
                _ => make(
                    "This site can\u{2019}t provide a secure connection",
                    format!("*{host}* sent an invalid response."),
                    &[],
                    name,
                ),
            }
        }
        Error::Timeout => make(
            REACH,
            format!("*{host}* took too long to respond."),
            CONNECTION,
            "ERR_TIMED_OUT",
        ),
        Error::Status(status) => {
            let code = format!("HTTP ERROR {status}");
            match status {
                404 | 410 => make(
                    &format!("This {host} page can\u{2019}t be found"),
                    format!("No webpage was found for the web address: *{url}*"),
                    &[],
                    &code,
                ),
                401 | 403 => make(
                    &format!("Access to {host} was denied"),
                    "You don\u{2019}t have authorization to view this page.".to_owned(),
                    &[],
                    &code,
                ),
                500.. => make(
                    WORKING,
                    format!("*{host}* is currently unable to handle this request."),
                    &[],
                    &code,
                ),
                _ => make(
                    WORKING,
                    "If the problem continues, contact the site owner.".to_owned(),
                    &[],
                    &code,
                ),
            }
        }
        Error::Io(_) if url.scheme() == "file" => make(
            "Your file couldn\u{2019}t be accessed",
            format!("*{url}* may have been moved, edited or deleted."),
            &[],
            "ERR_FILE_NOT_FOUND",
        ),
        Error::InvalidUrl(_) | Error::UnsupportedScheme(_) => make(
            REACH,
            format!(
                "The webpage at *{url}* might be temporarily down or it may have moved \
                 permanently to a new web address."
            ),
            &[],
            "ERR_INVALID_URL",
        ),
        Error::Blocked(_) if lumen_common::fetch::check_port(url).is_err() => make(
            REACH,
            format!(
                "The webpage at *{url}* might be temporarily down or it may have moved \
                 permanently to a new web address."
            ),
            &[],
            "ERR_UNSAFE_PORT",
        ),
        Error::Blocked(why) => make(
            "This content is blocked",
            "Contact the site owner to fix the issue.".to_owned(),
            &[],
            why,
        ),
        Error::TooLarge => make(
            "This page can\u{2019}t be displayed",
            format!("The document at *{host}* is too large."),
            &[],
            "",
        ),
        other => make(
            REACH,
            format!(
                "The webpage at *{url}* might be temporarily down or it may have moved \
                 permanently to a new web address."
            ),
            &[],
            &other.to_string(),
        ),
    }
}

fn class(name: &str) -> Vec<Attribute> {
    vec![Attribute::new("class", name)]
}

/// `*…*` in `text` becomes strong.
fn paragraph(doc: &mut Document, parent: NodeId, text: &str) {
    let p = add(doc, parent, "p", Vec::new(), "");
    for (i, part) in text.split('*').enumerate() {
        match i % 2 {
            _ if part.is_empty() => {}
            0 => {
                doc.append_text(p, part);
            }
            _ => {
                add(doc, p, "b", Vec::new(), part);
            }
        }
    }
}

/// `picture`: its paths, and where they begin.
fn start(url: &Url, title: &str, picture: (&str, &str), icon: &str) -> (Document, NodeId) {
    let (mut doc, body) = skeleton(url, Some(title), "");
    if let Some(head) = doc.head() {
        add(&mut doc, head, "style", Vec::new(), STYLE);
    }
    let main = add(&mut doc, body, "main", Vec::new(), "");
    let svg = |doc: &mut Document, parent, name: &str, attrs: &[(&str, &str)]| {
        let mut data = ElementData::new(name, Vec::new());
        data.namespace = Namespace::Svg;
        data.attrs = attrs.iter().map(|(n, v)| Attribute::new(*n, *v)).collect();
        let el = doc.create_node(NodeData::Element(data));
        doc.append_child(parent, el);
        el
    };
    let icon = [
        ("class", icon),
        ("viewBox", picture.1),
        ("fill", "none"),
        ("stroke", "currentColor"),
        ("stroke-width", "2.5"),
        ("stroke-linecap", "round"),
        ("stroke-linejoin", "round"),
        ("aria-hidden", "true"),
    ];
    let icon = svg(&mut doc, main, "svg", &icon);
    svg(&mut doc, icon, "path", &[("d", picture.0)]);
    (doc, main)
}

/// The page shown when `url` failed to load, titled with its host. Its button
/// loads the address again.
pub(crate) fn document(url: &Url, error: &Error) -> (Document, Option<Viewer>) {
    if let Error::Certificate(bad) = error {
        let (doc, viewer) = certificate(url, bad);
        return (doc, Some(viewer));
    }
    let title = url.host_str().filter(|h| !h.is_empty());
    let title = title.unwrap_or(url.as_str());
    let (mut doc, main) = start(url, title, SHEET, "");
    let text = text(url, error);
    add(&mut doc, main, "h1", Vec::new(), &text.heading);
    for part in &text.body {
        paragraph(&mut doc, main, part);
    }
    if !text.hints.is_empty() {
        add(&mut doc, main, "p", Vec::new(), "Try:");
        let list = add(&mut doc, main, "ul", Vec::new(), "");
        for hint in text.hints {
            add(&mut doc, list, "li", Vec::new(), hint);
        }
    }
    if !text.code.is_empty() {
        add(&mut doc, main, "p", class("code"), &text.code);
    }
    let row = add(&mut doc, main, "div", class("row"), "");
    let mut reload = class("act main");
    reload.push(Attribute::new("href", url.as_str()));
    add(&mut doc, row, "a", reload, "Reload");
    (doc, None)
}

fn certificate(url: &Url, bad: &BadCertificate) -> (Document, Viewer) {
    let (mut doc, main) = start(url, "Privacy error", WARNING, "bad");
    let host = &bad.host;
    let heading = "Your connection is not private";
    add(&mut doc, main, "h1", Vec::new(), heading);
    paragraph(
        &mut doc,
        main,
        &format!(
            "Attackers might be trying to steal your information from *{host}* (for example, \
             passwords, messages or credit cards)."
        ),
    );
    add(&mut doc, main, "p", class("code"), &bad.code.to_string());
    let row = add(&mut doc, main, "div", class("row"), "");
    let back = add(&mut doc, row, "button", class("main"), "Back to safety");
    let details = add(&mut doc, main, "details", Vec::new(), "");
    add(&mut doc, details, "summary", Vec::new(), "Advanced");
    let why = match bad.code {
        NetCode::CertDateInvalid => {
            "its security certificate has expired or is not valid yet. This may be caused by a \
             misconfiguration or an attacker intercepting your connection. Check that the clock \
             of this computer is right."
        }
        NetCode::CertCommonNameInvalid => {
            "its security certificate is from another site. This may be caused by a \
             misconfiguration or an attacker intercepting your connection."
        }
        NetCode::CertRevoked => {
            "its security certificate may be revoked. This may be caused by a misconfiguration \
             or an attacker intercepting your connection."
        }
        _ => {
            "its security certificate is not trusted. This may be caused by a misconfiguration \
             or an attacker intercepting your connection."
        }
    };
    paragraph(
        &mut doc,
        details,
        &format!("This server could not prove that it is *{host}*; {why}"),
    );
    let proceed = if bad.strict {
        paragraph(
            &mut doc,
            details,
            &format!(
                "You cannot visit *{host}* right now because the website asked browsers never \
                 to do so without a valid certificate (HSTS). Network errors and attacks are \
                 usually temporary, so this page will probably work later."
            ),
        );
        None
    } else {
        let p = add(&mut doc, details, "p", Vec::new(), "");
        let label = format!("Proceed to {host} (unsafe)");
        Some(add(&mut doc, p, "button", class("go"), &label))
    };
    let viewer = Viewer::Certificate {
        back,
        proceed,
        host: host.clone(),
        fingerprint: bad.fingerprint,
    };
    (doc, viewer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_say_what_happened_and_offer_to_try_again() {
        let u = Url::parse("https://example.com/x").unwrap();
        for (error, says) in [
            (
                Error::Connection(NetCode::NameNotResolved),
                "typo in example.com",
            ),
            (
                Error::Connection(NetCode::InternetDisconnected),
                "No internet",
            ),
            (Error::Timeout, "took too long to respond"),
            (Error::Status(503), "HTTP ERROR 503"),
        ] {
            let (doc, viewer) = document(&u, &error);
            let a = doc.elements_by_tag("a").next().unwrap();
            assert_eq!(
                doc.element(a).unwrap().attr("href"),
                Some("https://example.com/x")
            );
            let text = doc.text_content(doc.root());
            assert!(text.contains(says), "{text}");
            assert!(viewer.is_none());
        }
    }

    #[test]
    fn a_site_that_forbids_it_cannot_be_gone_on_to() {
        let u = Url::parse("https://example.com/x").unwrap();
        for strict in [false, true] {
            let bad = BadCertificate {
                host: "example.com".into(),
                port: 443,
                code: NetCode::CertDateInvalid,
                fingerprint: [7; 32],
                strict,
            };
            let (doc, viewer) = document(&u, &Error::Certificate(Box::new(bad)));
            let Some(Viewer::Certificate { proceed, .. }) = viewer else {
                panic!("no buttons");
            };
            assert_eq!(proceed.is_none(), strict);
            assert!(doc.text_content(doc.root()).contains("not private"));
        }
    }
}
