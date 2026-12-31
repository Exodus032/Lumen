//! Author stylesheets: which elements declare them, CSS decoding (CSS
//! Syntax §3.2: BOM → `Content-Type` charset → `@charset` → referrer's
//! encoding), and fetching a sheet with its nested `@import`s (≤ 4 deep,
//! cycles skipped). Media conditions are passed to
//! `StyleEngine::parse_stylesheet`, which evaluates them on every restyle.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use encoding_rs::{Encoding, UTF_8, UTF_16BE, UTF_16LE};
use lumen_common::Url;
use lumen_common::dom::xml::XmlNode;
use lumen_common::dom::{Document, ElementData, NodeData, NodeId};
use lumen_common::net::Destination;
use lumen_common::style::Stylesheet;

use crate::loader::{Asker, FetchCx, InsertedBy};

/// Deepest `@import` nesting followed below a top-level sheet.
pub(crate) const MAX_IMPORT_DEPTH: usize = 4;

/// A stylesheet declaration in the document, in tree order.
pub(crate) enum SheetDecl {
    Inline {
        element: NodeId,
        /// [`NodeId::ROOT`] or the shadow root whose tree holds `element`.
        scope: NodeId,
        css: String,
        media: Vec<String>,
    },
    Link {
        element: NodeId,
        scope: NodeId,
        url: Url,
        media: Vec<String>,
        asker: Asker,
    },
}

impl SheetDecl {
    pub fn element(&self) -> NodeId {
        match self {
            SheetDecl::Inline { element, .. } | SheetDecl::Link { element, .. } => *element,
        }
    }

    pub fn scope(&self) -> NodeId {
        match self {
            SheetDecl::Inline { scope, .. } | SheetDecl::Link { scope, .. } => *scope,
        }
    }

    /// Identity of the declaration's content: equal keys reuse the sheets.
    pub fn key(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        match self {
            SheetDecl::Inline { css, media, .. } => {
                0u8.hash(&mut hasher);
                css.hash(&mut hasher);
                media.hash(&mut hasher);
            }
            SheetDecl::Link { url, media, .. } => {
                1u8.hash(&mut hasher);
                url.as_str().hash(&mut hasher);
                media.hash(&mut hasher);
            }
        }
        hasher.finish()
    }
}

/// `<style>` and `<link rel=stylesheet>` elements in tree order (outside
/// `<template>`; print-only ones too, inactive through their media list
/// until the document is printed): the document's,
/// then those of each connected shadow tree (by shadow root id; scopes do
/// not cascade against each other). A `<style>` with a CSSOM override
/// (`overrides`: element → (its text when overridden, sheet CSS), see
/// `ScriptHost::set_sheet_override`) declares the override's CSS; one the
/// content security policy refuses declares nothing. `parsed`: the parser
/// made the links.
pub(crate) fn sheet_decls(
    doc: &Document,
    overrides: &HashMap<NodeId, (String, String)>,
    parsed: bool,
) -> Vec<SheetDecl> {
    let mut decls = Vec::new();
    let mut scopes = vec![doc.root()];
    if doc.has_shadow_roots() {
        let start = scopes.len();
        scopes.extend(
            doc.shadow_roots()
                .map(|(_, root)| root)
                .filter(|&root| doc.is_connected(root)),
        );
        scopes[start..].sort();
    }
    for scope in scopes {
        for id in doc.descendants(scope) {
            if let Some((href, media)) = instruction_sheet(doc, id) {
                if let Some(url) = doc.resolve_url(&href) {
                    decls.push(SheetDecl::Link {
                        element: id,
                        scope,
                        url,
                        media: media_list(media.as_deref()),
                        asker: Asker::of(doc, id, InsertedBy::Parser),
                    });
                }
                continue;
            }
            let Some(el) = doc.element(id) else { continue };
            // (An SVG `<style>` styles the whole document too.)
            let is_style = el.is("style")
                || (el.namespace == lumen_common::dom::Namespace::Svg && el.name == "style");
            if !(is_style || el.is("link")) {
                continue;
            }
            // A `<link media="print">` still loads and fires `load` (Chrome):
            // the async-CSS idiom `media="print" onload="this.media='all'"`
            // (ASOS' header icons) depends on it; its rules stay inactive
            // through the media list.
            let media = media_list(el.attr("media"));
            if is_style {
                if el.attr("type").is_some_and(|t| !is_css_type(t)) {
                    continue;
                }
                let css = match overrides.get(&id) {
                    Some((_, css)) => css.clone(),
                    None => {
                        let css = doc.text_content(id);
                        if let Some(csp) = &doc.csp
                            && !csp.allows_style(
                                id,
                                &css,
                                doc.usable_nonce(id),
                                parsed,
                                doc.url.as_str(),
                            )
                        {
                            continue;
                        }
                        css
                    }
                };
                decls.push(SheetDecl::Inline {
                    element: id,
                    scope,
                    css,
                    media,
                });
            } else if let Some(url) = stylesheet_link(doc, el) {
                decls.push(SheetDecl::Link {
                    element: id,
                    scope,
                    url,
                    media,
                    asker: Asker::of(
                        doc,
                        id,
                        if parsed {
                            InsertedBy::Parser
                        } else {
                            InsertedBy::Script
                        },
                    ),
                });
            }
        }
    }
    decls
}

/// A `media` attribute or `@import` media list as a condition list (empty
/// = unconditional).
pub(crate) fn media_list(media: Option<&str>) -> Vec<String> {
    match media.map(str::trim) {
        None => Vec::new(),
        Some(m) if m.is_empty() || m.eq_ignore_ascii_case("all") => Vec::new(),
        Some(m) => vec![m.to_owned()],
    }
}

pub(crate) fn media_refs(media: &[String]) -> Vec<&str> {
    media.iter().map(String::as_str).collect()
}

/// Decode a stylesheet. Returns the text and the encoding used (the
/// fallback for its imports).
pub(crate) fn decode_css(
    bytes: &[u8],
    charset: Option<&str>,
    fallback: &'static Encoding,
) -> (String, &'static Encoding) {
    if let Some((encoding, bom)) = Encoding::for_bom(bytes) {
        let (text, _) = encoding.decode_without_bom_handling(&bytes[bom..]);
        return (text.into_owned(), encoding);
    }
    let encoding = charset
        .and_then(|label| Encoding::for_label(label.trim().as_bytes()))
        .or_else(|| at_charset(bytes))
        .unwrap_or(fallback);
    let (text, _) = encoding.decode_without_bom_handling(bytes);
    (text.into_owned(), encoding)
}

/// The encoding named by a leading `@charset "…";` rule (UTF-16 labels mean
/// UTF-8: the rule was readable as ASCII, so the bytes are not UTF-16).
fn at_charset(bytes: &[u8]) -> Option<&'static Encoding> {
    let rest = bytes.strip_prefix(b"@charset \"")?;
    let end = rest.iter().take(64).position(|&b| b == b'"')?;
    if rest.get(end + 1) != Some(&b';') {
        return None;
    }
    let encoding = Encoding::for_label(&rest[..end])?;
    Some(if encoding == UTF_16BE || encoding == UTF_16LE {
        UTF_8
    } else {
        encoding
    })
}

/// Texts shorter than this are parsed for each document.
const SHARE_FROM: usize = 16 << 10;

/// A sheet some document uses; locked while one is being parsed.
type SharedSheet = Arc<Mutex<Option<Weak<dyn Stylesheet>>>>;

/// The parsed sheets in use, by [`sheet_key`].
static SHEETS: Mutex<Option<HashMap<[u8; 32], SharedSheet>>> = Mutex::new(None);

/// Everything the parsed form depends on, and the site of the tab: pages of
/// other sites cannot tell from the time it takes what this one loaded.
fn sheet_key(css: &str, base: &Url, media: &[String], cx: &FetchCx) -> [u8; 32] {
    let mut head = lumen_common::site::site_key(&cx.client.top_level.origin());
    for part in std::iter::once(base.as_str()).chain(media.iter().map(String::as_str)) {
        head.push('\n');
        head.push_str(&part.len().to_string());
        head.push(':');
        head.push_str(part);
    }
    head.push(if cx.quirks { 'q' } else { 's' });
    let mut key = lumen_common::sha2::sha256(head.as_bytes()).to_vec();
    key.extend(lumen_common::sha2::sha256(css.as_bytes()));
    lumen_common::sha2::sha256(&key)
}

/// Parse `css`, or take the sheet another document of the same tab or site
/// has from the same text (a page's many embedded players, tabs of one
/// site): sheets are immutable, script changes its own copy.
fn shared_sheet(css: &str, base: &Url, media: &[String], cx: &FetchCx) -> Arc<dyn Stylesheet> {
    let parse = || {
        cx.style
            .parse_stylesheet_quirks(css, base, &media_refs(media), cx.quirks)
    };
    if css.len() < SHARE_FROM {
        return parse();
    }
    let slot = {
        let key = sheet_key(css, base, media, cx);
        let mut sheets = SHEETS.lock().unwrap_or_else(PoisonError::into_inner);
        let sheets = sheets.get_or_insert_default();
        // (Someone who parses holds the slot.)
        sheets.retain(|_, slot| {
            Arc::strong_count(slot) > 1
                || slot
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .as_ref()
                    .is_some_and(|sheet| sheet.strong_count() > 0)
        });
        Arc::clone(sheets.entry(key).or_default())
    };
    let mut slot = slot.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(sheet) = slot.as_ref().and_then(Weak::upgrade) {
        return sheet;
    }
    let sheet = parse();
    *slot = Some(Arc::downgrade(&sheet));
    sheet
}

/// The sheet of the `<link>` `asker` and its imports.
pub(crate) fn fetch_link(
    cx: &FetchCx,
    asker: &Asker,
    url: &Url,
    media: &[String],
    fallback: &'static Encoding,
) -> Vec<Arc<dyn Stylesheet>> {
    fetch_tree(cx, asker, url, media, fallback, &mut vec![url.clone()], 0)
}

/// Fetch, decode and parse the sheet at `url` under `media`, preceded by
/// its imports (depth-first). `chain` holds the URLs of the importing
/// sheets (cycle detection); `depth` is this sheet's import depth.
fn fetch_tree(
    cx: &FetchCx,
    asker: &Asker,
    url: &Url,
    media: &[String],
    fallback: &'static Encoding,
    chain: &mut Vec<Url>,
    depth: usize,
) -> Vec<Arc<dyn Stylesheet>> {
    let Some(response) = cx.get_for(asker, url, Destination::Style) else {
        return Vec::new();
    };
    let (css, encoding) = decode_css(&response.body, response.charset(), fallback);
    drop(response.body);
    let sheet = shared_sheet(&css, &response.url, media, cx);
    drop(css);
    let mut sheets = imports_of(cx, &sheet, media, encoding, chain, depth);
    sheets.push(sheet);
    sheets
}

/// The (nested) imports of `sheet` (at import depth `depth`), in cascade
/// order. Each import's media is its own list plus the importer's.
pub(crate) fn imports_of(
    cx: &FetchCx,
    sheet: &Arc<dyn Stylesheet>,
    media: &[String],
    fallback: &'static Encoding,
    chain: &mut Vec<Url>,
    depth: usize,
) -> Vec<Arc<dyn Stylesheet>> {
    if depth >= MAX_IMPORT_DEPTH {
        return Vec::new();
    }
    let mut sheets = Vec::new();
    for import in sheet.imports() {
        if chain.contains(&import.url) {
            continue;
        }
        let mut combined = media.to_vec();
        combined.extend(media_list(import.media.as_deref()));
        chain.push(import.url.clone());
        // (An import does not have its importer's nonce.)
        let mut fetched = fetch_tree(
            cx,
            &Asker::default(),
            &import.url,
            &combined,
            fallback,
            chain,
            depth + 1,
        );
        if let Some(layer) = &import.layer {
            fetched = fetched
                .into_iter()
                .map(|s| s.prefixed_layers(layer).unwrap_or(s))
                .collect();
        }
        sheets.extend(fetched);
        chain.pop();
    }
    sheets
}

pub(crate) fn is_css_type(t: &str) -> bool {
    let t = t.trim();
    t.is_empty() || t.eq_ignore_ascii_case("text/css")
}

/// The `href` and `media` of an `<?xml-stylesheet?>` before the root element
/// of an XML document (CSS only).
pub(crate) fn instruction_sheet(doc: &Document, id: NodeId) -> Option<(String, Option<String>)> {
    let Some(XmlNode::Instruction { target }) = doc.xml_node(id) else {
        return None;
    };
    if &**target != "xml-stylesheet" || !doc.is_xml() || doc.node(id).parent() != Some(doc.root()) {
        return None;
    }
    let NodeData::Comment(data) = &doc.node(id).data else {
        return None;
    };
    let attr = |name: &str| {
        let mut rest = data.as_str();
        while let Some((key, tail)) = rest.split_once('=') {
            let tail = tail.trim_start();
            let quote = tail.chars().next().filter(|c| matches!(c, '"' | '\''))?;
            let (value, after) = tail[1..].split_once(quote)?;
            if key.trim() == name {
                return Some(value.replace("&amp;", "&"));
            }
            rest = after;
        }
        None
    };
    let css = attr("type").is_none_or(|t| is_css_type(&t));
    if !css || attr("alternate").as_deref() == Some("yes") {
        return None;
    }
    Some((attr("href")?, attr("media")))
}

/// `<link rel=stylesheet href>` (not alternate, not disabled), resolved.
pub(crate) fn stylesheet_link(doc: &Document, el: &ElementData) -> Option<Url> {
    let rel = el.attr("rel")?;
    let mut tokens = rel.split_ascii_whitespace();
    let is_sheet = tokens.clone().any(|t| t.eq_ignore_ascii_case("stylesheet"));
    if !is_sheet || tokens.any(|t| t.eq_ignore_ascii_case("alternate")) || el.has_attr("disabled") {
        return None;
    }
    if el.attr("type").is_some_and(|t| !is_css_type(t)) {
        return None;
    }
    doc.resolve_url(el.attr("href").filter(|h| !h.trim().is_empty())?)
}

/// `<link rel=preload|modulepreload|prefetch href=…>` (an HTML link).
pub(crate) fn preload_link(doc: &Document, el: &ElementData) -> bool {
    el.attr("rel").is_some_and(|rel| {
        rel.split_ascii_whitespace().any(|t| {
            t.eq_ignore_ascii_case("preload")
                || t.eq_ignore_ascii_case("modulepreload")
                || t.eq_ignore_ascii_case("prefetch")
        })
    }) && el
        .attr("href")
        .is_some_and(|h| doc.resolve_url(h).is_some())
}

/// The script of a `<link rel=modulepreload>`.
pub(crate) fn preloaded_module(doc: &Document, el: &ElementData) -> Option<Url> {
    let rel = el.attr("rel").filter(|_| el.is("link"))?;
    let is = |t: &str| t.eq_ignore_ascii_case("modulepreload");
    // (Workers and such have a graph of their own.)
    let script = |a: &str| a.trim().is_empty() || a.eq_ignore_ascii_case("script");
    if !rel.split_ascii_whitespace().any(is) || !el.attr("as").is_none_or(script) {
        return None;
    }
    doc.resolve_url(el.attr("href").filter(|h| !h.trim().is_empty())?)
}

/// True when a media query list can only match media other than the screen
/// (e.g. `print`): the fallback for `<source media>` lists the style
/// engine cannot evaluate.
pub(crate) fn media_never_matches(media: &str) -> bool {
    const OTHER_MEDIA: [&str; 9] = [
        "print",
        "speech",
        "aural",
        "braille",
        "embossed",
        "handheld",
        "projection",
        "tty",
        "tv",
    ];
    let media = media.trim();
    !media.is_empty()
        && media.split(',').all(|query| {
            let mut words = query
                .split(|c: char| c.is_ascii_whitespace() || c == '(')
                .filter(|w| !w.is_empty());
            let mut first = words.next().unwrap_or("");
            if first.eq_ignore_ascii_case("only") {
                first = words.next().unwrap_or("");
            }
            OTHER_MEDIA.iter().any(|m| first.eq_ignore_ascii_case(m))
        })
}

#[cfg(test)]
mod tests {
    use encoding_rs::WINDOWS_1252;

    use super::*;

    #[test]
    fn media_attribute_filtering() {
        assert!(media_never_matches("print"));
        assert!(media_never_matches(" PRINT , speech"));
        assert!(media_never_matches("only print and (min-width: 1px)"));
        assert!(!media_never_matches("screen"));
        assert!(!media_never_matches("print, screen"));
        assert!(!media_never_matches("(max-width: 600px)"));
        assert!(!media_never_matches("not print"));
        assert!(media_list(Some(" all ")).is_empty());
        assert!(media_list(Some("")).is_empty());
        assert_eq!(
            media_list(Some(" (max-width: 600px) ")),
            ["(max-width: 600px)"]
        );
    }

    #[test]
    fn css_decoding_order() {
        // BOM wins over everything.
        let (text, enc) = decode_css(
            b"\xEF\xBB\xBFa{content:'\xC3\xA9'}",
            Some("windows-1252"),
            WINDOWS_1252,
        );
        assert_eq!((text.as_str(), enc), ("a{content:'é'}", UTF_8));
        // Content-Type charset beats @charset.
        let (text, _) = decode_css(b"@charset \"utf-8\";\xE9", Some("windows-1252"), UTF_8);
        assert!(text.ends_with('é'));
        // @charset beats the referrer's encoding.
        let (text, enc) = decode_css(b"@charset \"iso-8859-1\";\xE9", None, UTF_8);
        assert!(text.ends_with('é'));
        assert_eq!(enc, WINDOWS_1252);
        // UTF-16 in @charset means UTF-8.
        let (_, enc) = decode_css(b"@charset \"utf-16\";a", None, WINDOWS_1252);
        assert_eq!(enc, UTF_8);
        // Referrer's encoding last.
        let (text, _) = decode_css(b"\xE9", None, WINDOWS_1252);
        assert_eq!(text, "é");
        // Invalid UTF-8 is replaced, not dropped.
        let (text, _) = decode_css(b"a\xFFb", None, UTF_8);
        assert_eq!(text, "a\u{FFFD}b");
    }
}
