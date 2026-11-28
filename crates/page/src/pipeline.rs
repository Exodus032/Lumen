//! Navigation: fetch → document → stylesheets → style → layout → frame →
//! images → frame, plus same-document fragment navigation and error pages.

use std::collections::HashMap;
use std::sync::Arc;

use lumen_common::dom::{Document, ElementData, NodeId};
use lumen_common::geom::Point;
use lumen_common::image::ImageRef;
use lumen_common::layout::ImageMap;
use lumen_common::msg::{EngineEvent, LoadKind};
use lumen_common::net::{CacheMode, Destination, Fetcher, Request, Response};
use lumen_common::style::{Cursor, StyleEngine, StyleInput, Stylesheet};
use lumen_common::{Error, Url};

use crate::docs;
use crate::engine::{Cancelled, Content, Engine, Page, layout_page};

/// A freshly built document before styling.
struct Built {
    doc: Document,
    /// Images already decoded while building (image documents).
    images: ImageMap,
    /// Title to report instead of `Document::title`.
    title: Option<String>,
}

/// Where an author stylesheet comes from, in document order.
enum SheetSource {
    /// Parsed `<style>` sheet.
    Inline(Arc<dyn Stylesheet>),
    /// Index into the list of `<link>` URLs to fetch.
    Link(usize),
}

impl Engine {
    pub(crate) fn navigate(&mut self, url: Url, kind: LoadKind) {
        if kind == LoadKind::Normal && self.is_same_document(&url) {
            self.navigate_fragment(url);
            return;
        }
        self.emit(EngineEvent::LoadStarted { url: url.clone() });
        self.loading = Some(url.clone());
        if self.load(url, kind).is_err()
            && let Some(url) = self.loading.take()
            && !self.shutting_down()
        {
            self.emit(EngineEvent::LoadFailed {
                url,
                error: Error::Cancelled,
            });
        }
    }

    fn is_same_document(&self, url: &Url) -> bool {
        match &self.content {
            Content::Page(page) => {
                !page.error_page
                    && url.fragment().is_some()
                    && without_fragment(&page.url) == without_fragment(url)
            }
            Content::Blank | Content::Crashed(_) => false,
        }
    }

    /// Same-document navigation: no fetch, just commit and scroll.
    fn navigate_fragment(&mut self, url: Url) {
        let Content::Page(page) = &mut self.content else {
            return;
        };
        page.url = url.clone();
        let target = fragment_target(page, true);
        self.emit(EngineEvent::NavigationCommitted { url });
        if let Some(point) = target {
            self.emit(EngineEvent::ScrollTo(point));
        }
    }

    /// The whole pipeline for one navigation. Emits everything up to and
    /// including `LoadFinished`/`LoadFailed` except the cancellation report.
    fn load(&mut self, url: Url, kind: LoadKind) -> Result<(), Cancelled> {
        let cache = match kind {
            LoadKind::Normal => CacheMode::Default,
            LoadKind::Reload => CacheMode::Reload,
        };
        let mut request = Request::get(without_fragment(&url), Destination::Document);
        request.cache = cache;
        let fetcher = self.services.fetcher.clone();
        let response = self
            .parallel(1, |_| fetcher.fetch(&request))?
            .pop()
            .expect("one job, one result");
        let response = match response {
            Ok(response) => response,
            Err(error) => {
                self.fail(url, error);
                return Ok(());
            }
        };

        // Fragments survive redirects.
        let mut final_url = response.url.clone();
        if final_url.fragment().is_none() {
            final_url.set_fragment(url.fragment());
        }
        self.commit(&final_url);
        self.checkpoint()?;

        // The response body is consumed (and freed) here.
        let built = match self.build_document(response, &final_url) {
            Ok(built) => built,
            Err(error) => {
                self.fail(final_url, error);
                return Ok(());
            }
        };
        let Built { doc, images, title } = built;
        if let Some(title) = title.or_else(|| doc.title()) {
            self.emit(EngineEvent::TitleChanged(title));
        }
        self.checkpoint()?;

        let sheets = self.load_stylesheets(&doc, cache)?;
        let media = self.media();
        let styles = self.services.style.compute_styles(&StyleInput {
            document: &doc,
            author_sheets: &sheets,
            media: &media,
            text: self.services.text.as_ref(),
        });
        self.checkpoint()?;
        let layout = layout_page(&self.services, &doc, &styles, &images, media.viewport);
        self.content = Content::Page(Box::new(Page {
            url: final_url,
            doc,
            sheets,
            styles,
            layout,
            images,
            media,
            error_page: false,
        }));
        self.frame_dirty = true;
        self.sync();
        let scrolled = self.scroll_to_fragment(None);

        self.load_images(cache, scrolled)?;
        self.loading = None;
        self.emit(EngineEvent::LoadFinished);
        Ok(())
    }

    /// The response arrived: report the final URL and drop the old page.
    fn commit(&mut self, url: &Url) {
        self.emit(EngineEvent::NavigationCommitted { url: url.clone() });
        self.loading = Some(url.clone());
        self.content = Content::Blank;
        self.frame_dirty = false;
        self.hover.pressed = None;
        self.set_hover(None, Cursor::Default);
    }

    /// `LoadFailed`, then an error page in place of the document.
    fn fail(&mut self, url: Url, error: Error) {
        self.loading = None;
        self.emit(EngineEvent::LoadFailed {
            url: url.clone(),
            error: error.clone(),
        });
        self.hover.pressed = None;
        self.set_hover(None, Cursor::Default);
        let doc = docs::error_document(&url, &error);
        let media = self.media();
        let styles = self.services.style.compute_styles(&StyleInput {
            document: &doc,
            author_sheets: &[],
            media: &media,
            text: self.services.text.as_ref(),
        });
        let images = ImageMap::new();
        let layout = layout_page(&self.services, &doc, &styles, &images, media.viewport);
        self.content = Content::Page(Box::new(Page {
            url,
            doc,
            sheets: Vec::new(),
            styles,
            layout,
            images,
            media,
            error_page: true,
        }));
        self.frame_dirty = true;
        self.sync();
    }

    /// Turn a response into a document according to its MIME type.
    fn build_document(&self, response: Response, url: &Url) -> Result<Built, Error> {
        let mime = response.mime_type();
        let mut images = ImageMap::new();
        let mut title = None;
        let doc = match mime.as_deref() {
            None | Some("text/html" | "application/xhtml+xml") => self.services.html.parse(
                &response.body,
                response.charset(),
                url,
                self.services.script.is_some(),
            ),
            Some(m) if is_textual(m) => {
                docs::plain_text_document(url, &decode_text(&response.body))
            }
            Some(m) if m.starts_with("image/") => {
                let image = self
                    .services
                    .images
                    .decode(&response.body, response.content_type())?;
                let name = docs::image_title(url, image.width, image.height);
                let (doc, img) = docs::image_document(url, &name);
                images.insert(img, Arc::new(image));
                title = Some(name);
                doc
            }
            Some(m) => {
                return Err(Error::Other(format!(
                    "Lumen can't display content of type \"{m}\"."
                )));
            }
        };
        Ok(Built { doc, images, title })
    }

    /// Author stylesheets in document order, each preceded by its
    /// (one level of) `@import`s. Links and imports load ≤6 at a time.
    fn load_stylesheets(
        &mut self,
        doc: &Document,
        cache: CacheMode,
    ) -> Result<Vec<Arc<dyn Stylesheet>>, Cancelled> {
        let style = self.services.style.clone();
        let fetcher = self.services.fetcher.clone();
        let referrer = without_fragment(&doc.url);
        let base = doc.base_url();

        let mut sources = Vec::new();
        let mut links: Vec<(Url, Option<String>)> = Vec::new();
        for id in doc.descendants(doc.root()) {
            let Some(el) = doc.element(id) else { continue };
            let is_style = el.is("style");
            if !(is_style || el.is("link")) || in_template(doc, id) {
                continue;
            }
            let media = el.attr("media");
            if media.is_some_and(media_never_matches) {
                continue;
            }
            if is_style {
                if el.attr("type").is_some_and(|t| !is_css_type(t)) {
                    continue;
                }
                let css = wrap_media(doc.text_content(id), media);
                sources.push(SheetSource::Inline(style.parse_stylesheet(
                    &css,
                    &base,
                    &[],
                )));
            } else if let Some(url) = stylesheet_link(doc, el) {
                links.push((url, media.map(str::to_owned)));
                sources.push(SheetSource::Link(links.len() - 1));
            }
        }

        let linked = self.parallel(links.len(), |i| {
            let (url, media) = &links[i];
            fetch_sheet(
                fetcher.as_ref(),
                style.as_ref(),
                url,
                media.as_deref(),
                &referrer,
                cache,
            )
        })?;
        let mut sheets: Vec<Option<Arc<dyn Stylesheet>>> = sources
            .into_iter()
            .map(|source| match source {
                SheetSource::Inline(sheet) => Some(sheet),
                SheetSource::Link(i) => linked[i].clone(),
            })
            .collect();
        drop(linked);

        // One level of @import, fetched together; ranges map back to importers.
        let mut import_urls = Vec::new();
        let ranges: Vec<std::ops::Range<usize>> = sheets
            .iter()
            .map(|sheet| {
                let start = import_urls.len();
                if let Some(sheet) = sheet {
                    import_urls.extend(sheet.imports().into_iter().map(|import| import.url));
                }
                start..import_urls.len()
            })
            .collect();
        let mut imported = self.parallel(import_urls.len(), |i| {
            fetch_sheet(
                fetcher.as_ref(),
                style.as_ref(),
                &import_urls[i],
                None,
                &referrer,
                cache,
            )
        })?;

        let mut ordered = Vec::with_capacity(sheets.len() + imported.len());
        for (sheet, range) in sheets.iter_mut().zip(ranges) {
            ordered.extend(imported[range].iter_mut().filter_map(Option::take));
            ordered.extend(sheet.take());
        }
        Ok(ordered)
    }

    /// Fetch and decode `<img src>` (≤6 at a time), then relayout and send
    /// the second frame. `scrolled` is where the first frame scrolled to.
    fn load_images(&mut self, cache: CacheMode, scrolled: Option<Point>) -> Result<(), Cancelled> {
        let Content::Page(page) = &self.content else {
            return Ok(());
        };
        let mut index: HashMap<Url, usize> = HashMap::new();
        let mut jobs: Vec<(Url, Vec<NodeId>)> = Vec::new();
        for id in page.doc.elements_by_tag("img") {
            if page.images.contains_key(&id)
                || !page.styles.get(id).is_some_and(|s| s.is_displayed())
            {
                continue;
            }
            let Some(src) = page
                .doc
                .element(id)
                .and_then(|el| el.attr("src"))
                .filter(|s| !s.trim().is_empty())
            else {
                continue;
            };
            let Some(url) = page.doc.resolve_url(src) else {
                continue;
            };
            match index.get(&url) {
                Some(&i) => jobs[i].1.push(id),
                None => {
                    index.insert(url.clone(), jobs.len());
                    jobs.push((url, vec![id]));
                }
            }
        }
        drop(index);
        if jobs.is_empty() {
            return Ok(());
        }
        let referrer = without_fragment(&page.url);
        let fetcher = self.services.fetcher.clone();
        let decoder = self.services.images.clone();
        let decoded = self.parallel(jobs.len(), |i| {
            let mut request = Request::get(jobs[i].0.clone(), Destination::Image);
            request.referrer = Some(referrer.clone());
            request.cache = cache;
            let response = fetcher.fetch(&request).ok().filter(Response::is_success)?;
            let image = decoder
                .decode(&response.body, response.content_type())
                .ok()?;
            Some(ImageRef::new(image))
        })?;

        let Content::Page(page) = &mut self.content else {
            return Ok(());
        };
        let mut any = false;
        for ((_, nodes), image) in jobs.into_iter().zip(decoded) {
            if let Some(image) = image {
                any = true;
                for node in nodes {
                    page.images.insert(node, image.clone());
                }
            }
        }
        if any {
            page.layout = layout_page(
                &self.services,
                &page.doc,
                &page.styles,
                &page.images,
                page.media.viewport,
            );
            self.frame_dirty = true;
            self.sync();
            self.scroll_to_fragment(scrolled);
        }
        Ok(())
    }

    /// After a load: scroll to the committed URL's fragment target, unless
    /// it is where we already scrolled (`previous`).
    fn scroll_to_fragment(&mut self, previous: Option<Point>) -> Option<Point> {
        let Content::Page(page) = &self.content else {
            return None;
        };
        let target = fragment_target(page, false);
        if let Some(point) = target
            && target != previous
        {
            self.emit(EngineEvent::ScrollTo(point));
        }
        target
    }
}

fn fetch_sheet(
    fetcher: &dyn Fetcher,
    style: &dyn StyleEngine,
    url: &Url,
    media: Option<&str>,
    referrer: &Url,
    cache: CacheMode,
) -> Option<Arc<dyn Stylesheet>> {
    let mut request = Request::get(url.clone(), Destination::Style);
    request.referrer = Some(referrer.clone());
    request.cache = cache;
    let response = fetcher.fetch(&request).ok().filter(Response::is_success)?;
    let css = wrap_media(decode_text(&response.body), media);
    drop(response.body);
    Some(style.parse_stylesheet(&css, &response.url, &[]))
}

/// Scroll position for the fragment of `page.url`: the first box of the
/// element with that `id` (or `<a name>`). With `allow_top`, an empty
/// fragment or `#top` means the document start.
fn fragment_target(page: &Page, allow_top: bool) -> Option<Point> {
    let raw = page.url.fragment()?;
    let decoded = percent_decode(raw);
    for name in [decoded.as_str(), raw] {
        if name.is_empty() {
            continue;
        }
        let node = page
            .doc
            .descendants(page.doc.root())
            .find(|&id| page.doc.element(id).is_some_and(|el| el.id() == Some(name)))
            .or_else(|| {
                page.doc
                    .elements_by_tag("a")
                    .find(|&id| page.doc.element(id).and_then(|el| el.attr("name")) == Some(name))
            });
        if let Some(node) = node {
            let rect = page.layout.first_fragment_for(node)?.rect;
            let x = if rect.max_x() > page.media.viewport.width {
                rect.x
            } else {
                0.0
            };
            return Some(Point::new(x, rect.y));
        }
    }
    (allow_top && (decoded.is_empty() || decoded.eq_ignore_ascii_case("top")))
        .then_some(Point::ZERO)
}

fn without_fragment(url: &Url) -> Url {
    let mut url = url.clone();
    url.set_fragment(None);
    url
}

/// `%XX` decoding (invalid escapes kept literally), then lossy UTF-8.
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(h), Some(l)) = (hex(bytes[i + 1]), hex(bytes[i + 2]))
        {
            out.push((h * 16 + l) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Text body → `String` (UTF-8 BOM stripped, invalid sequences replaced).
fn decode_text(body: &[u8]) -> String {
    let body = body.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(body);
    String::from_utf8_lossy(body).into_owned()
}

/// MIME types shown as plain text.
fn is_textual(mime: &str) -> bool {
    mime.starts_with("text/")
        || mime.ends_with("+json")
        || mime.ends_with("+xml")
        || matches!(
            mime,
            "application/json"
                | "application/javascript"
                | "application/xml"
                | "application/x-javascript"
        )
}

fn is_css_type(t: &str) -> bool {
    let t = t.trim();
    t.is_empty() || t.eq_ignore_ascii_case("text/css")
}

/// `<link rel=stylesheet href>` (not alternate, not disabled), resolved.
fn stylesheet_link(doc: &Document, el: &ElementData) -> Option<Url> {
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

fn in_template(doc: &Document, id: NodeId) -> bool {
    doc.ancestors(id)
        .any(|a| doc.element(a).is_some_and(|el| el.is("template")))
}

/// True when a `media` attribute can only match non-screen media (e.g.
/// `print`), so the sheet need not even be fetched.
fn media_never_matches(media: &str) -> bool {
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

/// Scope a sheet to its `media` attribute by wrapping it in `@media`
/// (the style engine evaluates the query). Limitation: `@import` inside a
/// wrapped sheet becomes invalid and is dropped.
fn wrap_media(css: String, media: Option<&str>) -> String {
    match media.map(str::trim) {
        None => css,
        Some(m)
            if m.is_empty()
                || m.eq_ignore_ascii_case("all")
                || m.eq_ignore_ascii_case("screen") =>
        {
            css
        }
        Some(m) => format!("@media {m} {{\n{css}\n}}"),
    }
}

#[cfg(test)]
mod tests {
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
        assert_eq!(wrap_media("a{}".into(), Some("all")), "a{}");
        assert_eq!(
            wrap_media("a{}".into(), Some("(max-width: 600px)")),
            "@media (max-width: 600px) {\na{}\n}"
        );
    }

    #[test]
    fn percent_decoding() {
        assert_eq!(percent_decode("caf%C3%A9"), "café");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("a%2"), "a%2");
        assert_eq!(percent_decode("%zz"), "%zz");
    }

    #[test]
    fn textual_types() {
        assert!(is_textual("text/plain"));
        assert!(is_textual("application/json"));
        assert!(is_textual("image/svg+xml"));
        assert!(!is_textual("application/octet-stream"));
        assert_eq!(decode_text(b"\xEF\xBB\xBFhi"), "hi");
    }
}
