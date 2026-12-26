//! Navigations that become downloads (`Content-Disposition: attachment`,
//! types no document displays) and `<a download>` links: the suggested file
//! name and the decision.

use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Mutex, PoisonError};

use lumen_common::Url;
use lumen_common::msg::{BodyStream, ConsoleLevel, ConsoleMessage, DownloadRequest, EngineEvent};
use lumen_common::net::{Divert, ResponseHead};
use lumen_common::security::{DOWNLOAD_SANDBOXED, Sandbox};

/// MIME types a navigation displays as a document (HTML, text, images,
/// media); everything else is saved.
pub(crate) fn displayable(mime: Option<&str>) -> bool {
    match mime {
        None => true,
        Some(m) => {
            m == "text/html"
                || lumen_common::dom::xml::is_xml_type(m)
                || crate::pipeline::is_textual(m)
                || m.starts_with("image/")
                || m.starts_with("video/")
                || m.starts_with("audio/")
        }
    }
}

/// The response is to be saved, not displayed: the suggested file name.
pub(crate) fn download_name(
    disposition: Option<&str>,
    mime: Option<&str>,
    url: &Url,
) -> Option<String> {
    if !attached(disposition) && displayable(mime) {
        return None;
    }
    let named = disposition.and_then(disposition_filename);
    Some(sanitize(&named.unwrap_or_else(|| url_filename(url))))
}

/// What became of a response whose body no document reads.
pub(crate) enum Diverted {
    File(Box<DownloadRequest>),
    /// The document's player fetches it itself.
    Media(ResponseHead),
}

/// Bodies this much longer than what is kept of a document are saved, not
/// shown (a PDF; the net package's limit).
const MAX_SHOWN: u64 = 32 << 20;

/// Takes the body of a navigation's response that becomes a file straight
/// away, so that it is neither kept in memory nor bounded, into `slot`.
/// `pdfs`: the viewer shows them. `again`: the address brings it again.
pub(crate) fn divert(slot: Arc<Mutex<Option<Diverted>>>, pdfs: bool, again: bool) -> Divert {
    let keep = move |what| {
        *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(what);
    };
    Divert(Arc::new(move |head: &ResponseHead| {
        // (No type: that is told from the body.)
        let mime = head.mime_type()?;
        if matches!(head.status, 204 | 205 | 304) {
            return None;
        }
        let disposition = head.header("content-disposition");
        let pdf = matches!(mime.as_str(), "application/pdf" | "application/x-pdf");
        if pdf && pdfs && !attached(disposition) && head.length().is_none_or(|n| n <= MAX_SHOWN) {
            return None;
        }
        if head.length() == Some(0) && head.status >= 400 {
            return None;
        }
        let Some(filename) = download_name(disposition, Some(&mime), &head.url) else {
            if head.status < 400 && (mime.starts_with("video/") || mime.starts_with("audio/")) {
                keep(Diverted::Media(head.clone()));
                return Some(sync_channel(0).0);
            }
            return None;
        };
        let (sender, parts) = sync_channel(4);
        keep(Diverted::File(Box::new(DownloadRequest {
            url: head.url.clone(),
            filename,
            mime: Some(mime),
            body: None,
            stream: Some(BodyStream::new(parts, head, again)),
            client: None,
            gesture: false,
        })));
        Some(sender)
    }))
}

fn attached(disposition: Option<&str>) -> bool {
    disposition.is_some_and(|d| {
        d.split(';')
            .next()
            .is_some_and(|t| t.trim().eq_ignore_ascii_case("attachment"))
    })
}

/// `filename*=UTF-8''…` (preferred) or `filename=…` of a
/// `Content-Disposition` value.
pub(crate) fn disposition_filename(value: &str) -> Option<String> {
    let mut plain = None;
    for part in value.split(';').skip(1) {
        let Some((k, v)) = part.split_once('=') else {
            continue;
        };
        let (k, v) = (k.trim().to_ascii_lowercase(), v.trim());
        if k == "filename*" {
            let encoded = v.split_once("''").map_or(v, |(_, rest)| rest);
            let bytes = lumen_common::net::percent_decode(encoded.trim_matches('"').as_bytes());
            if let Ok(name) = String::from_utf8(bytes) {
                return Some(name);
            }
        } else if k == "filename" {
            plain = Some(v.trim_matches('"').to_owned());
        }
    }
    plain.filter(|n| !n.is_empty())
}

impl crate::engine::Engine {
    /// Whether a document restricted by `sandbox` may download; says so on
    /// the console when not.
    pub(crate) fn download_allowed(&mut self, sandbox: Sandbox) -> bool {
        let allowed = !sandbox.contains(Sandbox::DOWNLOADS);
        if !allowed {
            self.emit(EngineEvent::Console(ConsoleMessage {
                level: ConsoleLevel::Error,
                text: DOWNLOAD_SANDBOXED.to_owned(),
                source: None,
            }));
        }
        allowed
    }
}

/// The URL's last path segment (percent-decoded), else its host, else
/// `download`.
pub(crate) fn url_filename(url: &Url) -> String {
    DownloadRequest::name_from_url(url)
}

/// A file name Windows accepts (see [`DownloadRequest::sanitize_name`]).
pub(crate) fn sanitize(name: &str) -> String {
    DownloadRequest::sanitize_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decides_and_names_downloads() {
        let url = Url::parse("https://example.com/files/report%20v2.pdf").unwrap();
        // Displayable types stay documents.
        assert_eq!(download_name(None, Some("text/html"), &url), None);
        assert_eq!(download_name(None, Some("video/mp4"), &url), None);
        // Other types save under the URL's name.
        assert_eq!(
            download_name(None, Some("application/pdf"), &url).as_deref(),
            Some("report v2.pdf")
        );
        // Attachments always save, under their own name.
        assert_eq!(
            download_name(
                Some("attachment; filename=\"a:b.txt\""),
                Some("text/plain"),
                &url
            )
            .as_deref(),
            Some("a_b.txt")
        );
        assert_eq!(
            disposition_filename("attachment; filename=x.bin; filename*=UTF-8''na%C3%AFve.csv")
                .as_deref(),
            Some("naïve.csv")
        );
        assert_eq!(sanitize("../..\\evil.exe "), "evil.exe");
        assert_eq!(sanitize(" .. "), "download");
        assert_eq!(sanitize("nul.txt"), "_nul.txt");
        assert_eq!(sanitize("photo\u{202e}gpj.exe"), "photo_gpj.exe");
        let long = sanitize(&format!("{}.tar", "x".repeat(400)));
        assert!(long.len() < 200 && long.ends_with("x.tar"));
    }
}
