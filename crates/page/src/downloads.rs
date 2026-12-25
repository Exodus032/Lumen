//! Navigations that become downloads (`Content-Disposition: attachment`,
//! types no document displays) and `<a download>` links: the suggested file
//! name and the decision.

use lumen_common::Url;
use lumen_common::msg::{ConsoleLevel, ConsoleMessage, DownloadRequest, EngineEvent};
use lumen_common::net::Response;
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
pub(crate) fn download_name(response: &Response, url: &Url) -> Option<String> {
    let disposition = response.header("content-disposition");
    let attachment = disposition.is_some_and(|d| {
        d.split(';')
            .next()
            .is_some_and(|t| t.trim().eq_ignore_ascii_case("attachment"))
    });
    if !attachment && displayable(response.mime_type().as_deref()) {
        return None;
    }
    let named = disposition.and_then(disposition_filename);
    Some(sanitize(&named.unwrap_or_else(|| url_filename(url))))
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

    fn response(headers: &[(&str, &str)]) -> Response {
        Response {
            url: Url::parse("https://example.com/files/report%20v2.pdf").unwrap(),
            status: 200,
            headers: headers
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
            body: Vec::new(),
            tainting: Default::default(),
        }
    }

    #[test]
    fn decides_and_names_downloads() {
        let url = Url::parse("https://example.com/files/report%20v2.pdf").unwrap();
        // Displayable types stay documents.
        assert_eq!(
            download_name(&response(&[("Content-Type", "text/html")]), &url),
            None
        );
        assert_eq!(
            download_name(&response(&[("Content-Type", "video/mp4")]), &url),
            None
        );
        // Other types save under the URL's name.
        assert_eq!(
            download_name(&response(&[("Content-Type", "application/pdf")]), &url).as_deref(),
            Some("report v2.pdf")
        );
        // Attachments always save, under their own name.
        assert_eq!(
            download_name(
                &response(&[
                    ("Content-Type", "text/plain"),
                    ("Content-Disposition", "attachment; filename=\"a:b.txt\"")
                ]),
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
    }
}
