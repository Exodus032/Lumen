//! Engine-generated content: synthetic documents for non-HTML responses and
//! error pages, and the crash page (built without style/layout engines).

use std::sync::Arc;

use lumen_common::display::{CornerRadii, DisplayItem, DisplayList};
use lumen_common::dom::{Attribute, Document, NodeId};
use lumen_common::geom::{Rect, Size};
use lumen_common::layout::PositionedGlyph;
use lumen_common::style::{Color, FontFamily, FontStyle, FontWeight};
use lumen_common::text::{FontDescriptor, TextSystem};
use lumen_common::{Error, Url};

pub(crate) const CRASH_BACKGROUND: Color = Color::rgb(0xF5, 0xF5, 0xF5);
const CRASH_ACCENT: Color = Color::rgb(0xC6, 0x28, 0x28);
const CRASH_TEXT: Color = Color::rgb(0x20, 0x20, 0x20);
const CRASH_SUBTLE: Color = Color::rgb(0x5F, 0x63, 0x68);
const CRASH_MARGIN: f32 = 48.0;
/// Longest panic message shown on the crash page, in chars.
const CRASH_MESSAGE_MAX: usize = 160;

/// Builds `<html><head>[<title>]</head><body …>` and returns the body.
fn skeleton(url: &Url, title: Option<&str>, body_style: &str) -> (Document, NodeId) {
    let mut doc = Document::new(url.clone());
    let html = doc.create_element("html", vec![]);
    doc.append_child(doc.root(), html);
    let head = doc.create_element("head", vec![]);
    doc.append_child(html, head);
    if let Some(title) = title {
        let t = doc.create_element("title", vec![]);
        doc.append_child(head, t);
        doc.append_text(t, title);
    }
    let attrs = match body_style {
        "" => Vec::new(),
        style => vec![Attribute::new("style", style)],
    };
    let body = doc.create_element("body", attrs);
    doc.append_child(html, body);
    (doc, body)
}

/// Appends `<name style=…>text</name>` to `parent`.
fn add(
    doc: &mut Document,
    parent: NodeId,
    name: &str,
    attrs: Vec<Attribute>,
    text: &str,
) -> NodeId {
    let el = doc.create_element(name, attrs);
    doc.append_child(parent, el);
    if !text.is_empty() {
        doc.append_text(el, text);
    }
    el
}

/// A `text/plain` (or other textual) response shown in a wrapping `<pre>`
/// (the second value; an empty one has none), in the colors the system
/// prefers.
pub(crate) fn plain_text_document(url: &Url, text: &str) -> (Document, Option<NodeId>) {
    let (mut doc, body) = skeleton(url, None, "");
    if text.is_empty() {
        return (doc, None);
    }
    if let Some(head) = doc.head() {
        let meta = vec![
            Attribute::new("name", "color-scheme"),
            Attribute::new("content", "light dark"),
        ];
        add(&mut doc, head, "meta", meta, "");
    }
    let pre = add(
        &mut doc,
        body,
        "pre",
        vec![Attribute::new(
            "style",
            "word-wrap: break-word; white-space: pre-wrap;",
        )],
        text,
    );
    (doc, Some(pre))
}

/// An image response shown alone, no larger than the window (`large`: it
/// is); returns the document and its `<img>`.
pub(crate) fn image_document(url: &Url, title: &str, large: bool) -> (Document, NodeId) {
    let (mut doc, body) = skeleton(
        url,
        Some(title),
        "margin: 0; height: 100%; display: flex; background-color: rgb(14, 14, 14)",
    );
    if let Some(html) = doc.document_element() {
        doc.set_attribute(html, "style", "height: 100%");
    }
    let img = add(
        &mut doc,
        body,
        "img",
        vec![
            Attribute::new("style", crate::viewer::image_style(large, false)),
            Attribute::new("src", url.as_str()),
        ],
        "",
    );
    (doc, img)
}

/// A media document (direct link to a video or audio file): the element
/// centred on dark, with controls, playing on load (Chromium's
/// `MediaDocument`).
pub(crate) fn media_document(url: &Url, video: bool) -> (Document, NodeId) {
    let name = crate::downloads::url_filename(url);
    let (mut doc, body) = skeleton(
        url,
        Some(&name),
        "margin: 0; background-color: #0e0e0e; height: 100vh; display: flex; align-items: center; justify-content: center",
    );
    let style = if video {
        "max-width: 100%; max-height: 100%"
    } else {
        "width: min(300px, 80%)"
    };
    let media = add(
        &mut doc,
        body,
        if video { "video" } else { "audio" },
        vec![
            Attribute::new("controls", ""),
            Attribute::new("autoplay", ""),
            Attribute::new("name", "media"),
            Attribute::new("style", style),
            Attribute::new("src", url.as_str()),
        ],
        "",
    );
    (doc, media)
}

/// Title for an image document, like Chromium's `name.png (800×600)`.
pub(crate) fn image_title(url: &Url, width: u32, height: u32) -> String {
    let name = url
        .path_segments()
        .and_then(|mut segments| segments.next_back())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| url.host_str().map(str::to_owned))
        .unwrap_or_else(|| url.as_str().to_owned());
    format!("{name} ({width}×{height})")
}

/// The page shown when a load fails (network error, unsupported content).
/// Its title is the failed URL's host (the URL itself without one), so the
/// tab no longer shows the previous page's title.
pub(crate) fn error_document(url: &Url, error: &Error) -> Document {
    let heading = match error {
        Error::Network(_) | Error::Timeout => "This site can't be reached",
        Error::Status(_) => "This page isn't working",
        Error::InvalidUrl(_) | Error::UnsupportedScheme(_) => "This address can't be opened",
        _ => "This page can't be displayed",
    };
    let title = url.host_str().unwrap_or(url.as_str());
    let (mut doc, body) = skeleton(
        url,
        Some(title),
        "margin: 0; padding: 64px 48px; background-color: #ffffff; color: #202124; font-family: sans-serif",
    );
    add(
        &mut doc,
        body,
        "h1",
        vec![Attribute::new(
            "style",
            "font-size: 24px; margin: 0 0 16px 0",
        )],
        heading,
    );
    add(
        &mut doc,
        body,
        "p",
        vec![Attribute::new(
            "style",
            "color: #5f6368; overflow-wrap: anywhere; margin: 0 0 8px 0",
        )],
        url.as_str(),
    );
    add(
        &mut doc,
        body,
        "p",
        vec![Attribute::new(
            "style",
            "color: #5f6368; font-size: 14px; margin: 0 0 24px 0",
        )],
        &error.to_string(),
    );
    let p = add(&mut doc, body, "p", vec![], "");
    add(
        &mut doc,
        p,
        "a",
        vec![Attribute::new("href", url.as_str())],
        "Try again",
    );
    doc
}

/// Decorative bar of the crash page (needs no text system).
pub(crate) fn crash_banner(list: &mut DisplayList, viewport: Size) {
    list.push(DisplayItem::Rect {
        rect: Rect::new(0.0, 0.0, viewport.width, 6.0),
        color: CRASH_ACCENT,
        radii: CornerRadii::ZERO,
    });
    list.push(DisplayItem::Rect {
        rect: Rect::new(CRASH_MARGIN, 40.0, 32.0, 32.0),
        color: CRASH_ACCENT,
        radii: CornerRadii::uniform(6.0),
    });
}

/// The "this tab crashed" page, drawn directly with the text system so it
/// does not depend on the style or layout engines (which may have panicked).
pub(crate) fn crash_list(text: &dyn TextSystem, viewport: Size, message: &str) -> DisplayList {
    let mut list = DisplayList::new(viewport, CRASH_BACKGROUND);
    crash_banner(&mut list, viewport);
    let mut message: String = message
        .lines()
        .next()
        .unwrap_or("")
        .chars()
        .take(CRASH_MESSAGE_MAX)
        .collect();
    if message.is_empty() {
        message.push_str("unknown error");
    }
    let lines = [
        (
            "Aw, snap! This tab crashed.",
            24.0,
            FontWeight::BOLD,
            CRASH_TEXT,
            112.0,
        ),
        (
            message.as_str(),
            14.0,
            FontWeight::NORMAL,
            CRASH_SUBTLE,
            144.0,
        ),
        (
            "Reload the page to try again.",
            14.0,
            FontWeight::NORMAL,
            CRASH_SUBTLE,
            168.0,
        ),
    ];
    let families: Arc<[FontFamily]> = Arc::from([FontFamily::SansSerif]);
    for (line, size, weight, color, baseline) in lines {
        let font = FontDescriptor {
            families: families.clone(),
            size,
            weight,
            style: FontStyle::Normal,
            scope: lumen_common::text::FontScope::NONE,
            script: Default::default(),
            settings: None,
            spaced: false,
        };
        let shaped = text.shape(line, &font);
        let mut pen = CRASH_MARGIN;
        let glyphs = shaped
            .glyphs
            .iter()
            .map(|g| {
                let glyph = PositionedGlyph {
                    font: g.font,
                    glyph_id: g.glyph_id,
                    cluster: 0,
                    x: pen + g.x_offset,
                    y: baseline + g.y_offset,
                };
                pen += g.x_advance;
                glyph
            })
            .collect();
        list.push(DisplayItem::Glyphs {
            color,
            font_size: size,
            glyphs,
        });
    }
    list
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_common::fakes::FixedWidthText;

    #[test]
    fn image_titles() {
        let u = Url::parse("https://example.com/a/cat.png?x=1").unwrap();
        assert_eq!(image_title(&u, 4, 3), "cat.png (4×3)");
        let u = Url::parse("https://example.com/").unwrap();
        assert_eq!(image_title(&u, 1, 2), "example.com (1×2)");
    }

    #[test]
    fn error_document_has_retry_link() {
        let u = Url::parse("https://example.com/x").unwrap();
        let doc = error_document(&u, &Error::Network("refused".into()));
        let a = doc.elements_by_tag("a").next().unwrap();
        assert_eq!(
            doc.element(a).unwrap().attr("href"),
            Some("https://example.com/x")
        );
        assert!(
            doc.text_content(doc.root())
                .contains("network error: refused")
        );
    }

    #[test]
    fn crash_list_has_text() {
        let list = crash_list(
            &FixedWidthText,
            Size::new(800.0, 600.0),
            "boom\nsecond line",
        );
        let runs: Vec<_> = list
            .items
            .iter()
            .filter_map(|i| match i {
                DisplayItem::Glyphs { glyphs, .. } => Some(glyphs.len()),
                _ => None,
            })
            .collect();
        assert_eq!(
            runs,
            [
                "Aw, snap! This tab crashed.".len(),
                4,
                "Reload the page to try again.".len()
            ]
        );
    }
}
