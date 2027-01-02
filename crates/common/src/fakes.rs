//! Small deterministic implementations of the contracts, for unit tests in
//! every package (so no package needs another package's unfinished code).
//!
//! These are test aids, not production code; they are kept tiny on purpose.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

use crate::dom::{Attribute, Document, ElementData, NodeId, VisitedLinks};
use crate::fetch::Walk;
use crate::image::{DecodedImage, ImageDecoder, ImageRef};
use crate::media::{
    CanPlay, ControlsState, MediaPlayer, MediaService, PlayerSource, VideoSurface, VideoSurfaceRef,
};
use crate::msg::{EngineEvent, EventSink, TabId};
use crate::net::{Fetcher, Request, Response, Tainting};
use crate::style::{ComputedStyle, Direction, Display, FontWeight, StyleMap};
use crate::text::{
    BreakOpportunity, FontDescriptor, FontKey, FontMetrics, GlyphFormat, GlyphImage, GlyphKey,
    ShapedGlyph, ShapedText, TextSystem,
};
use crate::{Error, Result, Url};

/// Monospace fake: every `char` advances `0.5 × size`, ascent `0.8 × size`,
/// descent `0.2 × size`, line gap `0.2 × size` (so `line-height: normal`
/// is `1.2 × size`). Glyph id = low 16 bits of the code point, font
/// `FontKey(0)`. Break opportunities after every run of ASCII whitespace and
/// mandatory after `'\n'`. `Direction::Rtl` only reverses the glyph order
/// (visual order). Rasterizes every non-space glyph as a solid
/// coverage box `advance × ascent` sitting on the baseline.
#[derive(Clone, Copy, Debug, Default)]
pub struct FixedWidthText;

impl FixedWidthText {
    pub fn advance(size: f32) -> f32 {
        0.5 * size
    }
}

impl TextSystem for FixedWidthText {
    fn font_metrics(&self, font: &FontDescriptor) -> FontMetrics {
        let s = font.size;
        FontMetrics {
            ascent: 0.8 * s,
            descent: 0.2 * s,
            line_gap: 0.2 * s,
            x_height: 0.5 * s,
            cap_height: 0.7 * s,
            underline_offset: 0.1 * s,
            underline_thickness: (s / 16.0).max(1.0),
        }
    }

    fn shape_with_direction(
        &self,
        text: &str,
        font: &FontDescriptor,
        direction: Direction,
    ) -> ShapedText {
        let adv = Self::advance(font.size);
        let mut glyphs = Vec::with_capacity(text.len());
        let mut breaks = Vec::new();
        let mut prev_ws = false;
        for (i, ch) in text.char_indices() {
            if prev_ws && !ch.is_ascii_whitespace() {
                breaks.push(BreakOpportunity {
                    offset: i,
                    mandatory: false,
                });
            }
            glyphs.push(ShapedGlyph {
                font: FontKey(0),
                glyph_id: (ch as u32 & 0xFFFF) as u16,
                cluster: i as u32,
                x_advance: adv,
                x_offset: 0.0,
                y_offset: 0.0,
            });
            if ch == '\n' {
                breaks.push(BreakOpportunity {
                    offset: i + 1,
                    mandatory: true,
                });
                prev_ws = false;
            } else {
                prev_ws = ch.is_ascii_whitespace();
            }
        }
        breaks.dedup_by_key(|b| b.offset);
        if direction == Direction::Rtl {
            glyphs.reverse();
        }
        ShapedText {
            width: adv * glyphs.len() as f32,
            glyphs,
            metrics: self.font_metrics(font),
            breaks,
        }
    }

    fn rasterize_glyph(&self, key: &GlyphKey) -> Option<Arc<GlyphImage>> {
        let ch = char::from_u32(key.glyph_id as u32)?;
        if ch.is_whitespace() {
            return None;
        }
        let size = key.size_px();
        let width = Self::advance(size).round().max(1.0) as u32;
        let height = (0.8 * size).round().max(1.0) as u32;
        Some(Arc::new(GlyphImage {
            left: 0,
            top: height as i32,
            width,
            height,
            format: GlyphFormat::Alpha,
            data: vec![255; (width * height) as usize],
        }))
    }
}

/// Fetcher serving canned responses keyed by the full URL string; unknown
/// URLs → `Error::Network("not found")`. Records every request (method,
/// headers and body included, for form-submission tests).
#[derive(Debug, Default)]
pub struct MapFetcher {
    responses: HashMap<String, Response>,
    log: Mutex<Vec<Request>>,
    /// `blob:` URLs registered by the script under test.
    blobs: Mutex<HashMap<String, (String, Vec<u8>)>>,
}

impl MapFetcher {
    pub fn new() -> MapFetcher {
        MapFetcher::default()
    }

    /// Register a 200 response with the given content type and body.
    pub fn with(mut self, url: &str, content_type: &str, body: impl Into<Vec<u8>>) -> MapFetcher {
        let parsed = Url::parse(url).expect("MapFetcher::with: invalid URL");
        self.responses.insert(
            parsed.as_str().to_owned(),
            Response {
                url: parsed,
                status: 200,
                headers: vec![("Content-Type".to_owned(), content_type.to_owned())],
                body: body.into(),
                tainting: Tainting::Basic,
            },
        );
        self
    }

    /// Register an arbitrary response for `url`.
    pub fn with_response(mut self, url: &str, response: Response) -> MapFetcher {
        let parsed = Url::parse(url).expect("MapFetcher::with_response: invalid URL");
        self.responses.insert(parsed.as_str().to_owned(), response);
        self
    }

    /// URLs requested so far, in order.
    pub fn requests(&self) -> Vec<Url> {
        self.log
            .lock()
            .unwrap()
            .iter()
            .map(|r| r.url.clone())
            .collect()
    }

    /// Full requests so far, in order.
    pub fn request_log(&self) -> Vec<Request> {
        self.log.lock().unwrap().clone()
    }
}

/// Enforces the same rules as the real fetcher (local URLs, CORS checks,
/// tainting); a canned response with another URL than the requested one is
/// what a redirect to it returned.
impl Fetcher for MapFetcher {
    fn fetch(&self, request: &Request) -> Result<Response> {
        self.log.lock().unwrap().push(request.clone());
        let mut walk = Walk::new(request)?;
        if request.url.scheme() == "blob" {
            let blobs = self.blobs.lock().unwrap();
            let key = request.url.as_str().split('#').next().unwrap_or_default();
            let (content_type, body) = blobs
                .get(key)
                .ok_or_else(|| Error::Network(format!("not found: {}", request.url)))?;
            return Ok(Response {
                url: request.url.clone(),
                status: 200,
                headers: vec![
                    ("Content-Type".to_owned(), content_type.clone()),
                    ("Content-Length".to_owned(), body.len().to_string()),
                ],
                body: body.clone(),
                tainting: walk.tainting,
            });
        }
        let mut response = self
            .responses
            .get(walk.url.as_str())
            .cloned()
            .ok_or_else(|| Error::Network(format!("not found: {}", walk.url)))?;
        if response.url != walk.url && request.url.scheme().starts_with("http") {
            walk.redirect(302, Some(response.url.as_str()))?;
        }
        walk.check_response(&response.headers)?;
        response.tainting = walk.tainting;
        Ok(response)
    }

    fn register_blob(&self, url: &Url, content_type: &str, bytes: Vec<u8>) {
        self.blobs
            .lock()
            .unwrap()
            .insert(url.as_str().to_owned(), (content_type.to_owned(), bytes));
    }

    fn revoke_blob(&self, url: &Url) {
        self.blobs.lock().unwrap().remove(url.as_str());
    }
}

/// [`VisitedLinks`] with an empty history.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoVisitedLinks;

impl VisitedLinks for NoVisitedLinks {
    fn is_visited(&self, _url: &Url) -> bool {
        false
    }
}

/// Canvas service without bitmaps: every surface creation fails (script
/// sees a 0×0 canvas). Tests that need real pixels use `lumen-paint`'s
/// `PaintCanvas`.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoCanvas;

impl crate::canvas::CanvasService for NoCanvas {
    fn create(&self, _width: u32, _height: u32, _alpha: bool) -> Option<u32> {
        None
    }

    fn reset(&self, _handle: u32, _width: u32, _height: u32, _alpha: bool) {}

    fn release(&self, _handle: u32) {}

    fn copy(&self, _handle: u32) -> Option<u32> {
        None
    }

    fn bitmap_from_pixels(
        &self,
        _width: u32,
        _height: u32,
        _pixels: Vec<u8>,
        _premultiplied: bool,
    ) -> Option<u32> {
        None
    }

    fn dispatch(
        &self,
        _handle: u32,
        _ops: &[u8],
        _strings: &[String],
        _text: &dyn TextSystem,
        _sources: &mut dyn crate::canvas::CanvasSources,
    ) -> bool {
        false
    }

    fn taint(&self, _handle: u32) {}

    fn origin_clean(&self, _handle: u32) -> bool {
        true
    }

    fn snapshot(&self, _handle: u32) -> Option<crate::canvas::CanvasImage> {
        None
    }

    fn compose(&self, _handle: u32, _room: Vec<u8>) -> Option<crate::canvas::CanvasImage> {
        None
    }

    fn pass_over(&self, _handle: u32) {}

    fn is_still(&self, _handle: u32, _size: (u32, u32), _pixels: &[u8]) -> bool {
        false
    }

    fn shown(&self, _handle: u32) -> u64 {
        0
    }

    fn write(&self, _handle: u32, _write: &mut dyn FnMut(&mut [u8])) -> u64 {
        0
    }

    fn image_data(&self, _handle: u32) -> Option<crate::canvas::CanvasImage> {
        None
    }

    fn put_image_data(
        &self,
        _handle: u32,
        _x: i32,
        _y: i32,
        _width: u32,
        _height: u32,
        _pixels: &[u8],
    ) {
    }

    fn region(&self, _: u32, _: i32, _: i32, _: u32, _: u32) -> Option<Vec<u8>> {
        None
    }

    fn encode(
        &self,
        _handle: u32,
        _format: crate::canvas::PictureFormat,
        _quality: Option<f32>,
    ) -> Option<Vec<u8>> {
        None
    }

    fn revision(&self, _handle: u32) -> u64 {
        0
    }

    fn size(&self, _handle: u32) -> Option<(u32, u32)> {
        None
    }

    fn byte_size(&self, _handle: u32) -> usize {
        0
    }

    fn measure_text(
        &self,
        _font: &str,
        _text: &str,
        _place: crate::canvas::TextPlace,
        _text_system: &dyn TextSystem,
    ) -> [f32; 12] {
        [0.0; 12]
    }

    fn hit_test(&self, _path: &[u8], _spec: &crate::canvas::HitTest) -> bool {
        false
    }
}

/// Event sink forwarding into an mpsc channel.
#[derive(Debug)]
pub struct ChannelSink(pub Sender<(TabId, EngineEvent)>);

impl EventSink for ChannelSink {
    fn send(&self, tab: TabId, event: EngineEvent) {
        let _ = self.0.send((tab, event));
    }
}

/// Decoder that ignores the bytes and returns an opaque `width × height`
/// mid-grey image; empty input → `Error::Decode`.
#[derive(Clone, Copy, Debug)]
pub struct SolidImageDecoder {
    pub width: u32,
    pub height: u32,
}

impl ImageDecoder for SolidImageDecoder {
    fn decode(&self, bytes: &[u8], _content_type: Option<&str>) -> Result<DecodedImage> {
        if bytes.is_empty() {
            return Err(Error::Decode("empty image".to_owned()));
        }
        let pixels = [128u8, 128, 128, 255].repeat((self.width * self.height) as usize);
        Ok(DecodedImage::raster(self.width, self.height, pixels))
    }
}

/// Builds documents by hand without an HTML parser.
///
/// ```
/// # use lumen_common::fakes::DocBuilder;
/// let doc = DocBuilder::new("https://example.com/")
///     .open("html", &[]).open("body", &[])
///     .open("p", &[("class", "intro")]).text("Hello").close()
///     .close().close()
///     .finish();
/// assert_eq!(doc.text_content(doc.root()), "Hello");
/// ```
#[derive(Debug)]
pub struct DocBuilder {
    doc: Document,
    stack: Vec<NodeId>,
}

impl DocBuilder {
    pub fn new(url: &str) -> DocBuilder {
        let doc = Document::new(Url::parse(url).expect("DocBuilder: invalid URL"));
        DocBuilder {
            stack: vec![doc.root()],
            doc,
        }
    }

    /// Open an HTML element as a child of the current one and descend into it.
    pub fn open(mut self, name: &str, attrs: &[(&str, &str)]) -> DocBuilder {
        let attrs = attrs.iter().map(|(k, v)| Attribute::new(*k, *v)).collect();
        let id = self.doc.create_element(name, attrs);
        self.doc.append_child(*self.stack.last().unwrap(), id);
        self.stack.push(id);
        self
    }

    /// Append text to the current element.
    pub fn text(mut self, text: &str) -> DocBuilder {
        let parent = *self.stack.last().unwrap();
        self.doc.append_text(parent, text);
        self
    }

    /// Close the current element.
    pub fn close(mut self) -> DocBuilder {
        assert!(self.stack.len() > 1, "DocBuilder: close() without open()");
        self.stack.pop();
        self
    }

    /// The id of the element currently open (or the root).
    pub fn current(&self) -> NodeId {
        *self.stack.last().unwrap()
    }

    pub fn finish(self) -> Document {
        self.doc
    }
}

/// [`MediaService`] that supports nothing: `canPlayType` → `""`, MSE
/// `isTypeSupported` → `false`, `create_player` → `Error::Decode`. Used by
/// tests (and hosts) without media support.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoMedia;

impl MediaService for NoMedia {
    fn can_play_type(&self, _mime: &str) -> CanPlay {
        CanPlay::No
    }

    fn is_type_supported(&self, _mime: &str) -> bool {
        false
    }

    fn create_player(&self, _source: PlayerSource, _video: bool) -> Result<Box<dyn MediaPlayer>> {
        Err(Error::Decode("media unsupported".to_owned()))
    }
}

/// A [`VideoSurface`] that always shows the same frame (or the poster) and
/// controls state: layout, paint and shell tests use it instead of decoding.
#[derive(Debug, Default)]
pub struct StillSurface {
    pub frame: Option<ImageRef>,
    pub size: Option<(u32, u32)>,
    pub serial: AtomicU64,
    pub state: ControlsState,
    pub untouched: bool,
    /// How often somebody asked for the frame.
    pub asked: AtomicU64,
}

impl StillSurface {
    /// A surface showing `frame` at `size` with default (paused) controls.
    pub fn new(frame: Option<ImageRef>, size: Option<(u32, u32)>) -> StillSurface {
        StillSurface {
            frame,
            size,
            ..StillSurface::default()
        }
    }

    /// Wrap in the shared reference layout and paint consume.
    pub fn shared(self) -> VideoSurfaceRef {
        VideoSurfaceRef(Arc::new(self))
    }
}

impl VideoSurface for StillSurface {
    fn current_frame(&self) -> Option<ImageRef> {
        self.asked.fetch_add(1, Ordering::Relaxed);
        self.frame.clone()
    }

    fn serial(&self) -> u64 {
        self.serial.load(Ordering::Relaxed)
    }

    fn video_size(&self) -> Option<(u32, u32)> {
        self.size
    }

    fn controls(&self) -> ControlsState {
        self.state
    }

    fn untouched(&self) -> bool {
        self.untouched
    }
}

/// A crude "UA stylesheet" for tests that need a `StyleMap` without the css
/// package: inherits per [`ComputedStyle::inherit_from`], sets `display` from
/// the tag (`head/script/style/title/meta/link` → none, common block tags →
/// block, `li` → list-item, `b/strong` → bold, else inline), then lets `tweak`
/// adjust each element's style.
pub fn simple_styles(
    doc: &Document,
    mut tweak: impl FnMut(NodeId, &ElementData, &mut ComputedStyle),
) -> StyleMap {
    let mut map = StyleMap::new(doc.len());
    for id in doc.descendants(doc.root()) {
        let Some(el) = doc.element(id) else { continue };
        let parent_style = doc.ancestors(id).find_map(|a| map.get(a).cloned());
        if parent_style
            .as_ref()
            .is_some_and(|p| p.display == Display::None)
        {
            continue;
        }
        let mut s = match &parent_style {
            Some(p) => ComputedStyle::inherit_from(p),
            None => ComputedStyle::default(),
        };
        s.display = match el.name.as_str() {
            "head" | "script" | "style" | "title" | "meta" | "link" | "template" => Display::None,
            "html" | "body" | "div" | "p" | "section" | "article" | "header" | "footer" | "nav"
            | "main" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "ul" | "ol" | "pre"
            | "blockquote" | "form" | "hr" | "figure" | "aside" => Display::Block,
            "li" => Display::ListItem,
            _ => Display::Inline,
        };
        if matches!(
            el.name.as_str(),
            "b" | "strong" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "th"
        ) {
            s.font_weight = FontWeight::BOLD;
        }
        tweak(id, el, &mut s);
        map.set(id, Arc::new(s));
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doc_builder_and_traversal() {
        let doc = DocBuilder::new("https://example.com/a/")
            .open("html", &[])
            .open("head", &[])
            .open("title", &[])
            .text("  Hi \n there ")
            .close()
            .open("base", &[("href", "/b/")])
            .close()
            .close()
            .open("body", &[])
            .text("x")
            .text("y")
            .close()
            .close()
            .finish();
        assert_eq!(doc.title().as_deref(), Some("Hi there"));
        assert_eq!(
            doc.resolve_url("c.html").unwrap().as_str(),
            "https://example.com/b/c.html"
        );
        let body = doc.body().unwrap();
        assert_eq!(doc.children(body).count(), 1, "adjacent text merges");
        assert_eq!(doc.text_content(body), "xy");
        let names: Vec<_> = doc
            .descendants(doc.root())
            .filter_map(|id| doc.element(id).map(|e| e.name.clone()))
            .collect();
        assert_eq!(names, ["html", "head", "title", "base", "body"]);
    }

    #[test]
    fn insert_detach_keep_links_consistent() {
        let mut doc = Document::new(Url::parse("about:blank").unwrap());
        let root = doc.root();
        let a = doc.create_element("a", vec![]);
        let b = doc.create_element("b", vec![]);
        let c = doc.create_element("c", vec![]);
        doc.append_child(root, a);
        doc.append_child(root, c);
        doc.insert_before(root, b, c);
        assert_eq!(doc.children(root).collect::<Vec<_>>(), [a, b, c]);
        doc.detach(b);
        assert_eq!(doc.children(root).collect::<Vec<_>>(), [a, c]);
        doc.append_child(a, c);
        assert_eq!(doc.children(root).collect::<Vec<_>>(), [a]);
        assert_eq!(doc.ancestors(c).collect::<Vec<_>>(), [a, root]);
    }

    #[test]
    fn fixed_width_shaping() {
        let font = FontDescriptor::from_style(&ComputedStyle::default());
        let shaped = FixedWidthText.shape("ab cd\nef", &font);
        assert_eq!(shaped.width, 8.0 * 8.0);
        assert_eq!(
            shaped.breaks,
            [
                BreakOpportunity {
                    offset: 3,
                    mandatory: false
                },
                BreakOpportunity {
                    offset: 6,
                    mandatory: true
                }
            ]
        );
        assert_eq!(shaped.width_of(0..2), 16.0);
    }

    #[test]
    fn simple_styles_inherit_and_hide() {
        let doc = DocBuilder::new("https://example.com/")
            .open("html", &[])
            .open("head", &[])
            .open("title", &[])
            .close()
            .close()
            .open("body", &[])
            .open("b", &[])
            .close()
            .close()
            .close()
            .finish();
        let styles = simple_styles(&doc, |_, el, s| {
            if el.is("body") {
                s.font_size = 20.0;
            }
        });
        let b = doc.elements_by_tag("b").next().unwrap();
        assert_eq!(styles.get(b).unwrap().font_size, 20.0);
        assert_eq!(styles.get(b).unwrap().font_weight, FontWeight::BOLD);
        let title = doc.elements_by_tag("title").next().unwrap();
        assert!(styles.get(title).is_none(), "descendant of display:none");
    }
}
