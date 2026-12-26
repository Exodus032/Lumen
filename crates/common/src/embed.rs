//! What `<object>` and `<embed>` show.

use crate::Url;
use crate::dom::{Document, ElementData, Namespace, NodeId};

/// See [`Document::embedded`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Embedded {
    Image(Url),
    /// A document of its own.
    Frame(Url),
    /// The same, an SVG: its size is that of the picture.
    Svg(Url),
    /// Nothing Lumen can show: an `<object>` shows its children.
    Nothing,
}

impl Document {
    /// What the `<object>` or `<embed>` `id` shows; `None` for other
    /// elements. Its `type` decides, else the ending of its URL.
    pub fn embedded(&self, id: NodeId) -> Option<Embedded> {
        let el = self.element(id)?;
        let what = self.embedded_kind(el)?;
        // (It was tried.)
        Some(if self.image_failed(id) {
            Embedded::Nothing
        } else {
            what
        })
    }

    /// [`Self::embedded`], whether or not it failed to load.
    pub fn embedded_source(&self, id: NodeId) -> Option<Embedded> {
        self.embedded_kind(self.element(id)?)
    }

    fn embedded_kind(&self, el: &ElementData) -> Option<Embedded> {
        if el.namespace != Namespace::Html {
            return None;
        }
        let attr = match el.name.as_str() {
            "embed" => "src",
            "object" => "data",
            _ => return None,
        };
        let source = el.attr(attr).map(str::trim).filter(|s| !s.is_empty());
        let Some(url) = source.and_then(|s| self.resolve_url(s)) else {
            return Some(Embedded::Nothing);
        };
        if !matches!(url.scheme(), "http" | "https" | "file" | "data" | "blob") {
            return Some(Embedded::Nothing);
        }
        let stated = el
            .attr("type")
            .map(|t| t.split(';').next().unwrap_or("").trim())
            .filter(|t| !t.is_empty())
            .map(str::to_ascii_lowercase);
        let mime = match stated {
            Some(mime) => mime,
            None if url.scheme() == "data" => {
                let mime = url.path().split([',', ';']).next().unwrap_or("");
                mime.trim().to_ascii_lowercase()
            }
            None => {
                let file = url.path().rsplit('/').next().unwrap_or("");
                match file.rsplit_once('.') {
                    Some((_, ending)) => match crate::net::mime_from_extension(ending) {
                        Some(mime) => mime.to_owned(),
                        // (`.php` and the like.)
                        None if !matches!(ending, "swf" | "class" | "jar" | "dcr" | "xap") => {
                            "text/html".to_owned()
                        }
                        None => return Some(Embedded::Nothing),
                    },
                    None => "text/html".to_owned(),
                }
            }
        };
        Some(if mime == "image/svg+xml" {
            Embedded::Svg(url)
        } else if crate::image::type_supported(&mime) {
            Embedded::Image(url)
        } else if matches!(
            mime.as_str(),
            "text/html"
                | "text/plain"
                | "text/xml"
                | "text/css"
                | "text/javascript"
                | "application/xml"
                | "application/xhtml+xml"
                | "application/json"
                | "application/pdf"
        ) {
            Embedded::Frame(url)
        } else {
            Embedded::Nothing
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakes::DocBuilder;

    #[test]
    fn type_and_ending_decide() {
        let what = |attrs: &[(&str, &str)]| {
            let doc = DocBuilder::new("https://a.example/")
                .open("object", attrs)
                .close()
                .finish();
            let object = doc.elements_by_tag("object").next().unwrap();
            match doc.embedded(object).unwrap() {
                Embedded::Image(_) => "image",
                Embedded::Frame(_) => "frame",
                Embedded::Svg(_) => "svg",
                Embedded::Nothing => "nothing",
            }
        };
        assert_eq!(what(&[("data", "a.png")]), "image");
        assert_eq!(what(&[("data", "x"), ("type", "image/svg+xml")]), "svg");
        assert_eq!(what(&[("data", "a/b.pdf")]), "frame");
        assert_eq!(what(&[("data", "page")]), "frame");
        assert_eq!(what(&[("data", "a.swf")]), "nothing");
        assert_eq!(what(&[("data", "a.png"), ("type", "x/y")]), "nothing");
        assert_eq!(what(&[]), "nothing");
        assert_eq!(what(&[("data", "javascript:1")]), "nothing");
    }
}
