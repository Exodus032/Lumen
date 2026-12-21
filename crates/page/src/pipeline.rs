//! Navigation: fetch → document → stylesheets → style → scripts → frame →
//! images → `load` → `LoadFinished`; same-document navigation (fragments
//! and URLs the document pushed), error pages and `javascript:` URLs.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use encoding_rs::{Encoding, UTF_8};
use lumen_common::dom::{Document, ElementState, NodeId};
use lumen_common::geom::Point;
use lumen_common::layout::ImageMap;
use lumen_common::msg::{DownloadRequest, EngineEvent, LoadKind, PostData};
use lumen_common::net::{CacheMode, Destination, Method, Request, Response};
use lumen_common::script::{DomEvent, EventTarget};
use lumen_common::style::{MediaContext, StyleInput, Stylesheet};
use lumen_common::text::FontScope;
use lumen_common::{Error, Url};

use crate::css::{self, SheetDecl};
use crate::docs;
use crate::engine::{Cancelled, Engine};
use crate::forms;
use crate::loader::FetchCx;
use crate::scripts::{self, FragmentMarks};
use crate::state::{DocParts, DocState, SheetSource};

/// A freshly built document before styling.
struct Built {
    doc: Document,
    /// Images already decoded while building (image documents).
    images: ImageMap,
    /// Title to report instead of `Document::title`.
    title: Option<String>,
    /// Parsed from HTML (scripts may run).
    html: bool,
    /// File line of each inline `<script>` (JavaScript enabled only).
    script_lines: HashMap<NodeId, u32>,
    /// The PDF viewer's state (PDF responses).
    pdf: Option<Box<crate::pdf::PdfView>>,
}

/// How a `Navigate` relates to the current document.
enum SameDocument {
    /// A URL the document committed or pushed: `popstate`, no scroll.
    Traverse,
    /// Only the fragment differs: scroll to the target, `hashchange`.
    Fragment,
}

impl Engine {
    pub(crate) fn navigate(&mut self, url: Url, kind: LoadKind, post: Option<Arc<PostData>>) {
        if url.scheme() == "javascript" {
            self.run_javascript_url(&url);
            return;
        }
        // A POST is never a same-document navigation.
        if kind == LoadKind::Normal && post.is_none() {
            match self.same_document(&url) {
                Some(SameDocument::Traverse) => return self.traverse(url),
                Some(SameDocument::Fragment) => return self.navigate_fragment(url),
                None => {}
            }
        }
        self.abort_load();
        self.emit(EngineEvent::LoadStarted { url: url.clone() });
        self.loading = Some(url.clone());
        if self.load(url, kind, post).is_err() {
            self.abort_load();
        }
    }

    /// End the load in flight as cancelled (Stop, superseding Navigate):
    /// pending background fetches are dropped, the shell keeps its frame.
    pub(crate) fn abort_load(&mut self) {
        let Some(url) = self.loading.take() else {
            return;
        };
        self.awaiting_images = false;
        self.frames_deadline = None;
        if let Some(state) = self.state() {
            state.borrow_mut().loader.cancel();
        }
        if !self.shutting_down() {
            self.emit(EngineEvent::LoadFailed {
                url,
                error: Error::Cancelled,
            });
        }
    }

    /// Evaluate a `javascript:` URL in the current document (no-op without
    /// a scriptable document).
    pub(crate) fn run_javascript_url(&mut self, url: &Url) {
        self.with_activation(|engine| engine.with_script(|ctx| ctx.run_javascript_url(url)));
    }

    fn same_document(&self, url: &Url) -> Option<SameDocument> {
        let state = self.state()?;
        let st = state.borrow();
        if st.error_page {
            return None;
        }
        if *url != st.doc.url && st.history.contains(url) {
            return Some(SameDocument::Traverse);
        }
        (url.fragment().is_some() && without_fragment(&st.doc.url) == without_fragment(url))
            .then_some(SameDocument::Fragment)
    }

    /// Back/forward to a URL this document pushed or started with.
    fn traverse(&mut self, url: Url) {
        let Some(state) = self.state() else { return };
        let old = {
            let mut st = state.borrow_mut();
            let old = std::mem::replace(&mut st.doc.url, url.clone());
            let target = fragment_element(&st.doc);
            st.doc.set_target(target);
            old
        };
        self.emit(EngineEvent::NavigationCommitted { url: url.clone() });
        self.dispatch(
            EventTarget::Window,
            DomEvent::simple("popstate", false, false),
        );
        if old.fragment() != url.fragment() && without_fragment(&old) == without_fragment(&url) {
            self.dispatch(
                EventTarget::Window,
                DomEvent::simple("hashchange", false, false),
            );
        }
    }

    /// Same-document fragment navigation: no fetch, commit, `:target`,
    /// scroll, `hashchange`.
    fn navigate_fragment(&mut self, url: Url) {
        let Some(state) = self.state() else { return };
        let (old, point) = {
            let mut st = state.borrow_mut();
            let old = std::mem::replace(&mut st.doc.url, url.clone());
            st.remember_url(url.clone());
            let target = fragment_element(&st.doc);
            st.doc.set_target(target);
            (old, fragment_point(&mut st, true))
        };
        self.emit(EngineEvent::NavigationCommitted { url: url.clone() });
        if let Some(point) = point {
            self.emit(EngineEvent::ScrollTo(point));
        }
        if old.fragment() != url.fragment() {
            self.dispatch(
                EventTarget::Window,
                DomEvent::simple("hashchange", false, false),
            );
        }
    }

    /// The whole pipeline for one navigation, up to the first frame and the
    /// start of the image fetches (the loop finishes the load when they are
    /// done). Emits everything except the cancellation report.
    fn load(
        &mut self,
        url: Url,
        kind: LoadKind,
        post: Option<Arc<PostData>>,
    ) -> Result<(), Cancelled> {
        let cache = match kind {
            LoadKind::Normal => CacheMode::Default,
            LoadKind::Reload => CacheMode::Reload,
        };
        // `view-source:<url>` fetches `<url>` and shows its source.
        let view_source = (url.scheme() == "view-source")
            .then(|| Url::parse(&url.as_str()["view-source:".len()..]).ok())
            .flatten()
            .filter(|inner| matches!(inner.scheme(), "http" | "https" | "file" | "data"));
        if url.scheme() == "view-source" && view_source.is_none() {
            self.fail(url, Error::Network("Invalid view-source URL".to_owned()));
            return Ok(());
        }
        let fetch_url = view_source.clone().unwrap_or_else(|| url.clone());
        let mut request = Request::get(without_fragment(&fetch_url), Destination::Document);
        request.cache = cache;
        // A top-level navigation is first-party to the site it loads; a
        // frame document request keeps the top-level URL and the parent as
        // its referrer (cookie partitioning, third-party preferences).
        request.top_level = Some(
            self.frame_top
                .clone()
                .unwrap_or_else(|| request.url.clone()),
        );
        if let Some(referrer) = &self.frame_referrer {
            request.referrer = Some(referrer.clone());
        }
        if let Some(post) = &post {
            // Form submission (PLAN.md §9.2): never cached, Content-Type
            // and Referer/Origin of the submitting document.
            request.method = Method::Post;
            request.body = Some(post.body.clone());
            request.cache = CacheMode::NoStore;
            request
                .headers
                .push(("Content-Type".to_owned(), post.content_type.clone()));
            if let Some(referrer) = &post.referrer {
                request
                    .headers
                    .push(("Origin".to_owned(), referrer.origin().ascii_serialization()));
                request.referrer = Some(referrer.clone());
            }
        }
        let fetcher = self.services.fetcher.clone();
        let response = if url.scheme() == "about"
            && matches!(url.path(), "srcdoc" | "blank")
            && self.frame_srcdoc.is_some()
        {
            let body = self.frame_srcdoc.take().unwrap_or_default();
            Ok(Response {
                url: url.clone(),
                status: 200,
                headers: vec![(
                    "Content-Type".to_owned(),
                    "text/html; charset=utf-8".to_owned(),
                )],
                body: body.into_bytes(),
            })
        } else {
            self.parallel(1, |_| fetcher.fetch(&request))?
                .pop()
                .expect("one job, one result")
        };
        let response = match response {
            Ok(response) => response,
            Err(error) => {
                self.fail(url, error);
                return Ok(());
            }
        };
        let response = match &view_source {
            // The source as a generated document (no scripts, colored HTML).
            Some(_) => {
                let html = matches!(
                    response.mime_type().as_deref(),
                    None | Some("text/html" | "application/xhtml+xml")
                );
                let text = decode_text(&response.body);
                Response {
                    url: url.clone(),
                    status: 200,
                    headers: vec![(
                        "Content-Type".to_owned(),
                        "text/html; charset=utf-8".to_owned(),
                    )],
                    body: crate::view_source::render(url.as_str(), &text, html).into_bytes(),
                }
            }
            None => response,
        };
        // A PDF the built-in viewer shows (not an attachment, and a PDF
        // renderer exists; otherwise it downloads).
        let mut response = response;
        let pdf = match self.open_pdf(&mut response) {
            Some(Ok(opened)) => Some(opened),
            Some(Err(error)) => {
                self.fail(url, error);
                return Ok(());
            }
            None => None,
        };
        // An attachment or a type no document shows: save it, keep the
        // current document (the load ends as if stopped).
        if let Some(filename) = pdf
            .is_none()
            .then(|| crate::downloads::download_name(&response, &response.url))
            .flatten()
        {
            self.loading = None;
            self.awaiting_images = false;
            self.frames_deadline = None;
            self.emit(EngineEvent::Download(DownloadRequest {
                url: response.url.clone(),
                filename,
                mime: response.mime_type(),
                body: Some(Arc::new(response.body)),
            }));
            self.emit(EngineEvent::LoadFailed {
                url,
                error: Error::Cancelled,
            });
            return Ok(());
        }

        // Fragments survive redirects.
        let mut final_url = response.url.clone();
        if final_url.fragment().is_none() {
            final_url.set_fragment(url.fragment());
        }
        self.commit(&final_url);
        self.checkpoint()?;

        // JavaScript is decided once per navigation; the document keeps it
        // (the PDF viewer never runs script).
        let scripting = self.scripting_for(&final_url) && pdf.is_none();

        // Step 1. The response body is consumed (and freed) here.
        let charset = response.charset().map(str::to_owned);
        let refresh_header = response.header("refresh").map(str::to_owned);
        let built = match self.build_document(response, &final_url, scripting, pdf) {
            Ok(built) => built,
            Err(error) => {
                self.fail(final_url, error);
                return Ok(());
            }
        };
        let Built {
            mut doc,
            images,
            title,
            html,
            script_lines,
            pdf,
        } = built;
        let title = title.or_else(|| doc.title());
        if let Some(title) = &title {
            self.emit(EngineEvent::TitleChanged(title.clone()));
        }
        self.checkpoint()?;

        // Step 2: element state the first style can already see, sheets, style.
        let encoding = if html {
            document_encoding(charset.as_deref(), &doc)
        } else {
            UTF_8
        };
        let mut cx = self.fetch_cx(&doc.url, cache);
        cx.quirks = doc.quirks_mode == lumen_common::dom::QuirksMode::Quirks;
        self.mark_visited(&mut doc);
        // Form flags (`:checked`, `:disabled`, `:invalid`, …) before the first style.
        let pattern_misses = forms::sync(&mut doc, &forms::Patterns::default());
        let target = fragment_element(&doc);
        doc.set_target(target);
        let sources = self.load_stylesheets(&doc, &cx, encoding)?;
        let media = MediaContext {
            scripting,
            ..self.media()
        };
        // Declarative shadow roots' sheets apply to their trees only.
        let (sheets, scoped) = crate::state::cascade_sheets(&doc, &sources, |_| Vec::new());
        // Web fonts (`@font-face`) of this document register under its
        // own scope (dropped with the `DocState`).
        doc.font_scope = FontScope::new_unique();
        // No layout yet: `@container` conditions are false on the first pass.
        let no_sizes = HashMap::new();
        let styles = self.services.style.compute_styles(&StyleInput {
            document: &doc,
            author_sheets: &sheets,
            scoped_sheets: &scoped,
            container_sizes: &no_sizes,
            media: &media,
            text: self.services.text.as_ref(),
        });
        drop((sheets, scoped));
        self.checkpoint()?;
        let marks = Arc::new(Mutex::new(FragmentMarks::default()));
        let parts = self.doc_parts(cx.clone(), marks.clone(), encoding, false, scripting, title);
        self.install(
            DocState::new(doc, sources, styles, media, images, parts),
            marks,
        );
        if let Some(state) = self.state() {
            let mut st = state.borrow_mut();
            st.forms.pattern_misses = pattern_misses;
            st.scan_refresh(refresh_header.as_deref());
            st.pdf = pdf;
        }

        // Steps 3–6, first frame, step 7.
        let async_scripts = if html && scripting {
            self.run_parser_scripts(&cx, encoding, &script_lines)?
        } else {
            Vec::new()
        };
        self.autofocus();
        self.autofill_login_check();
        self.frame_dirty = true;
        self.render(true);
        self.load_scrolled = self.scroll_to_fragment(None);
        self.pdf_installed(&final_url);
        self.run_async_scripts(async_scripts)?;
        if let Some(state) = self.state() {
            state.borrow_mut().queue_parser_link_events();
        }

        // Step 8: images were queued by the first rendering update; frames
        // start now so the window `load` can wait for theirs.
        self.awaiting_images = true;
        self.sync_frames();
        self.maybe_finish_load();
        Ok(())
    }

    /// Once the load's images are in: final frame, `load` events,
    /// `LoadFinished`.
    pub(crate) fn maybe_finish_load(&mut self) {
        if !self.awaiting_images || self.loading.is_none() {
            return;
        }
        let Some(state) = self.state() else { return };
        if state.borrow().loader.pending_images() > 0 {
            return;
        }
        if self.frames_loading() {
            let deadline = *self
                .frames_deadline
                .get_or_insert_with(|| Instant::now() + crate::engine::FRAME_LOAD_WAIT);
            if Instant::now() < deadline {
                return;
            }
        }
        self.frames_deadline = None;
        self.awaiting_images = false;
        // `load`/`error` on each <img> first.
        self.run_tasks();
        self.render(true);
        let scrolled = self.load_scrolled.take();
        self.scroll_to_fragment(scrolled);
        self.dispatch(
            EventTarget::Node(NodeId::ROOT),
            DomEvent::simple("readystatechange", false, false),
        );
        self.dispatch(EventTarget::Window, DomEvent::simple("load", false, false));
        self.autofill_login_check();
        if let Some(state) = self.state() {
            state.borrow_mut().completely_loaded(Instant::now());
        }
        // Parsing and running the load's scripts left garbage behind; collect
        // it before the page's post-load work grows the heap further.
        if let crate::engine::Content::Page(page) = &mut self.content
            && let Some(script) = page.script.as_ref()
        {
            script.borrow_mut().collect_garbage();
        }
        if self.loading.take().is_some() {
            self.emit(EngineEvent::LoadFinished);
            self.gc_at = Some(Instant::now() + crate::engine::POST_LOAD_GC_DELAY);
        }
        self.print_deferred();
    }

    /// The response arrived: report the final URL and drop the old page
    /// (with its script context and JS heap).
    fn commit(&mut self, url: &Url) {
        self.emit(EngineEvent::NavigationCommitted { url: url.clone() });
        self.loading = Some(url.clone());
        self.drop_frames();
        // The document goes away with its open select popup.
        let popup_open = self
            .state()
            .is_some_and(|s| s.borrow().forms.popup.is_some());
        if popup_open {
            self.emit(EngineEvent::SelectPopup(None));
        }
        self.content = crate::engine::Content::Blank;
        self.text_suppressed = false;
        self.frame_dirty = false;
        self.awaiting_images = false;
        self.frames_deadline = None;
        self.load_scrolled = None;
        self.scroll = Point::ZERO;
        self.scroll_pending = false;
        self.last_raf = None;
        self.time_origin = Instant::now();
        self.painted = false;
        self.painted_contentful = false;
        if let Ok(mut timings) = self.resource_timings.lock() {
            timings.clear();
        }
        self.reset_pointer();
    }

    /// `LoadFailed`, then an error page (and its title) in place of the
    /// document.
    fn fail(&mut self, url: Url, error: Error) {
        self.loading = None;
        self.awaiting_images = false;
        self.frames_deadline = None;
        self.emit(EngineEvent::LoadFailed {
            url: url.clone(),
            error: error.clone(),
        });
        self.reset_pointer();
        let doc = docs::error_document(&url, &error);
        let title = doc.title();
        if let Some(title) = &title {
            self.emit(EngineEvent::TitleChanged(title.clone()));
        }
        let media = self.media();
        let no_sizes = HashMap::new();
        let styles = self.services.style.compute_styles(&StyleInput {
            document: &doc,
            author_sheets: &[],
            scoped_sheets: &[],
            container_sizes: &no_sizes,
            media: &media,
            text: self.services.text.as_ref(),
        });
        let marks = Arc::new(Mutex::new(FragmentMarks::default()));
        let cx = self.fetch_cx(&url, CacheMode::Default);
        let parts = self.doc_parts(cx, marks.clone(), UTF_8, true, false, title);
        self.install(
            DocState::new(doc, Vec::new(), styles, media, ImageMap::new(), parts),
            marks,
        );
        self.frame_dirty = true;
        self.render(true);
    }

    /// Whether a document loaded from `url` runs script: a script engine
    /// exists (`--disable-javascript` is authoritative), the user's
    /// `javascript` preference is on now, and the URL is not one of the
    /// privileged internal pages (PLAN.md §10.5), which never get a context.
    pub(crate) fn scripting_for(&self, url: &Url) -> bool {
        if let Some(forced) = self.frame_scripting {
            return forced && self.services.script.is_some();
        }
        self.services.script.is_some()
            && self.services.prefs.get().javascript
            && !is_internal_page(url)
    }

    fn fetch_cx(&self, referrer: &Url, cache: CacheMode) -> FetchCx {
        FetchCx {
            fetcher: self.services.fetcher.clone(),
            decoder: self.services.images.clone(),
            style: self.services.style.clone(),
            referrer: without_fragment(referrer),
            top_level: self
                .frame_top
                .clone()
                .unwrap_or_else(|| without_fragment(referrer)),
            cache,
            quirks: false,
            timings: self.resource_timings.clone(),
            script: self.services.script.clone(),
        }
    }

    fn doc_parts(
        &self,
        fetch: FetchCx,
        marks: Arc<Mutex<FragmentMarks>>,
        encoding: &'static Encoding,
        error_page: bool,
        scripting: bool,
        reported_title: Option<String>,
    ) -> DocParts {
        DocParts {
            services: self.services.clone(),
            out: self.out.clone(),
            cmds: self.cmds.clone(),
            fetch,
            marks,
            encoding,
            error_page,
            scripting: scripting && !error_page,
            viewport: self.viewport_info(),
            reported_title,
            frame_bridge: Rc::new(crate::frames::FrameBridge::new(self.frame_parent.clone())),
        }
    }

    /// `:visited` for links, before the first style (tracking is off, so
    /// nothing is recorded).
    fn mark_visited(&self, doc: &mut Document) {
        let links: Vec<NodeId> = doc
            .shadow_including_descendants(NodeId::ROOT)
            .filter(|&id| {
                doc.element(id)
                    .is_some_and(|e| (e.is("a") || e.is("area")) && e.has_attr("href"))
            })
            .collect();
        for link in links {
            let visited = doc
                .element(link)
                .and_then(|e| e.attr("href"))
                .and_then(|href| doc.resolve_url(href))
                .is_some_and(|url| self.services.visited.is_visited(&url));
            if visited {
                doc.set_element_state(link, ElementState::VISITED, true);
            }
        }
    }

    /// A PDF response the viewer can show, opened (its body moves into the
    /// result); `None`: not a PDF for the viewer (an attachment, or no PDF
    /// renderer: the body stays); `Some(Err)`: a PDF that failed to load.
    fn open_pdf(&self, response: &mut Response) -> Option<Result<crate::pdf::Opened, Error>> {
        let mime = response.mime_type()?;
        if !matches!(mime.as_str(), "application/pdf" | "application/x-pdf")
            || self.services.prefs.get().download_pdfs
        {
            return None;
        }
        let disposition = response.header("content-disposition").map(str::to_owned);
        let attachment = disposition.as_deref().is_some_and(|d| {
            d.split(';')
                .next()
                .is_some_and(|t| t.trim().eq_ignore_ascii_case("attachment"))
        });
        if attachment {
            return None;
        }
        let bytes = Arc::new(std::mem::take(&mut response.body));
        let doc = match self.services.media.open_pdf(Arc::clone(&bytes)) {
            Some(Ok(doc)) => doc,
            Some(Err(error)) => return Some(Err(error)),
            None => {
                response.body = Arc::try_unwrap(bytes).unwrap_or_else(|b| (*b).clone());
                return None;
            }
        };
        let name = disposition
            .as_deref()
            .and_then(crate::downloads::disposition_filename)
            .unwrap_or_else(|| crate::downloads::url_filename(&response.url));
        Some(Ok(crate::pdf::Opened {
            doc,
            bytes,
            filename: crate::pdf::pdf_filename(&crate::downloads::sanitize(&name)),
        }))
    }

    /// Wakes this engine (a PDF page render finished).
    fn pdf_waker(&self) -> Arc<dyn Fn() + Send + Sync> {
        let tx = self.wake.clone();
        Arc::new(move || {
            let _ = tx.send(lumen_common::msg::EngineCommand::Wake);
        })
    }

    /// Turn a response into a document according to its MIME type (the
    /// PDF viewer for an opened PDF).
    fn build_document(
        &self,
        response: Response,
        url: &Url,
        scripting: bool,
        pdf: Option<crate::pdf::Opened>,
    ) -> Result<Built, Error> {
        if let Some(opened) = pdf {
            let framed = self.frame_parent.is_some();
            let (doc, images, view) =
                crate::pdf::viewer(url, opened, self.viewport, framed, self.pdf_waker());
            return Ok(Built {
                doc,
                images,
                title: Some(view.title().to_owned()),
                html: false,
                script_lines: HashMap::new(),
                pdf: Some(view),
            });
        }
        let mime = response.mime_type();
        let mut images = ImageMap::new();
        let mut title = None;
        let mut html = false;
        let mut script_lines = HashMap::new();
        let doc = match mime.as_deref() {
            None | Some("text/html" | "application/xhtml+xml") => {
                html = true;
                let doc =
                    self.services
                        .html
                        .parse(&response.body, response.charset(), url, scripting);
                if scripting {
                    let encoding = document_encoding(response.charset(), &doc);
                    let (text, _, _) = encoding.decode(&response.body);
                    script_lines = scripts::inline_script_lines(&doc, &text);
                }
                doc
            }
            Some(m) if is_textual(m) => {
                docs::plain_text_document(url, &decode_text(&response.body))
            }
            // Direct links to media play in a media document, as in Chrome.
            Some(m) if m.starts_with("video/") || m.starts_with("audio/") => {
                let (doc, _) = docs::media_document(url, m.starts_with("video/"));
                doc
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
            // `downloads::displayable` sent every other type to a download.
            Some(m) => unreachable!("{m} responses are downloaded"),
        };
        let mut doc = doc;
        if url.scheme() == "about" {
            doc.fallback_base = self.frame_referrer.clone();
        }
        Ok(Built {
            doc,
            images,
            title,
            html,
            script_lines,
            pdf: None,
        })
    }

    /// Author stylesheets in document order, each preceded by its nested
    /// `@import`s. Links and the imports of `<style>` sheets load ≤ 6 at a
    /// time (each job follows its own import tree).
    fn load_stylesheets(
        &mut self,
        doc: &Document,
        cx: &FetchCx,
        encoding: &'static Encoding,
    ) -> Result<Vec<SheetSource>, Cancelled> {
        enum Job {
            Tree(Url, Vec<String>),
            Imports(Arc<dyn Stylesheet>, Vec<String>),
        }
        let base = doc.base_url();
        let mut sources = Vec::new();
        let mut jobs: Vec<(usize, Job)> = Vec::new();
        for decl in css::sheet_decls(doc, &HashMap::new()) {
            let (element, key, scope) = (decl.element(), decl.key(), decl.scope());
            let link = decl_link(&decl);
            let sheets = match decl {
                SheetDecl::Inline { css, media, .. } => {
                    let sheet = cx.style.parse_stylesheet_quirks(
                        &css,
                        &base,
                        &css::media_refs(&media),
                        cx.quirks,
                    );
                    if !sheet.imports().is_empty() {
                        jobs.push((sources.len(), Job::Imports(sheet.clone(), media)));
                    }
                    vec![sheet]
                }
                SheetDecl::Link { url, media, .. } => {
                    jobs.push((sources.len(), Job::Tree(url, media)));
                    Vec::new()
                }
            };
            sources.push(SheetSource {
                element,
                scope,
                key,
                link,
                sheets,
            });
        }
        let loaded = self.parallel(jobs.len(), |i| match &jobs[i].1 {
            Job::Tree(url, media) => {
                css::fetch_tree(cx, url, media, encoding, &mut vec![url.clone()], 0)
            }
            Job::Imports(sheet, media) => {
                css::imports_of(cx, sheet, media, encoding, &mut Vec::new(), 0)
            }
        })?;
        for ((index, job), sheets) in jobs.into_iter().zip(loaded) {
            let source = &mut sources[index];
            match job {
                Job::Tree(..) => source.sheets = sheets,
                Job::Imports(..) => {
                    let own = source.sheets.pop();
                    source.sheets = sheets;
                    source.sheets.extend(own);
                }
            }
        }
        Ok(sources)
    }

    /// After a load: scroll to the committed URL's fragment target, unless
    /// it is where we already scrolled (`previous`).
    fn scroll_to_fragment(&mut self, previous: Option<Point>) -> Option<Point> {
        let state = self.state()?;
        let target = {
            let mut st = state.borrow_mut();
            st.doc.url.fragment()?;
            fragment_point(&mut st, false)
        };
        if let Some(point) = target
            && target != previous
        {
            self.emit(EngineEvent::ScrollTo(point));
        }
        target
    }
}

/// The element named by the document URL's fragment (`id`, then `<a name>`).
fn fragment_element(doc: &Document) -> Option<NodeId> {
    let raw = doc.url.fragment()?;
    let decoded = percent_decode(raw);
    [decoded.as_str(), raw]
        .into_iter()
        .filter(|n| !n.is_empty())
        .find_map(|name| {
            doc.element_by_id(name).or_else(|| {
                doc.elements_by_tag("a")
                    .find(|&id| doc.element(id).and_then(|el| el.attr("name")) == Some(name))
            })
        })
}

/// Scroll position for the fragment of the document URL: the first box of
/// its target element. With `allow_top`, an empty fragment or `#top` means
/// the document start.
fn fragment_point(st: &mut DocState, allow_top: bool) -> Option<Point> {
    let decoded = percent_decode(st.doc.url.fragment()?);
    if let Some(node) = fragment_element(&st.doc) {
        st.update_style();
        st.flush_layout();
        let rect = st.layout.visual_rect(node)?;
        let x = if rect.max_x() > st.media.viewport.width {
            rect.x
        } else {
            0.0
        };
        return Some(Point::new(x, rect.y));
    }
    (allow_top && (decoded.is_empty() || decoded.eq_ignore_ascii_case("top")))
        .then_some(Point::ZERO)
}

/// `about:settings`, `about:bookmarks` and `about:newtab` (any query): the
/// shell's privileged pages, rendered without a script context.
/// Engine-generated pages run no script (the browser's own pages and
/// `view-source:` listings).
fn is_internal_page(url: &Url) -> bool {
    url.scheme() == "view-source"
        || (url.scheme() == "about"
            && matches!(
                url.path(),
                "settings" | "bookmarks" | "newtab" | "history" | "downloads"
            ))
}

fn without_fragment(url: &Url) -> Url {
    let mut url = url.clone();
    url.set_fragment(None);
    url
}

/// The document's encoding (fallback for its scripts and stylesheets):
/// `Content-Type` charset, then `<meta charset>`/`http-equiv`, then UTF-8.
fn document_encoding(charset: Option<&str>, doc: &Document) -> &'static Encoding {
    let label = |l: &str| Encoding::for_label(l.trim().trim_matches(['"', '\'']).as_bytes());
    charset
        .and_then(label)
        .or_else(|| {
            doc.elements_by_tag("meta").find_map(|id| {
                let el = doc.element(id)?;
                if let Some(c) = el.attr("charset") {
                    return label(c);
                }
                if !el
                    .attr("http-equiv")?
                    .trim()
                    .eq_ignore_ascii_case("content-type")
                {
                    return None;
                }
                let content = el.attr("content")?.to_ascii_lowercase();
                let rest = &content[content.find("charset=")? + "charset=".len()..];
                label(rest.split(';').next().unwrap_or(rest))
            })
        })
        .map(Encoding::output_encoding)
        .unwrap_or(UTF_8)
}

/// `%XX` decoding (invalid escapes kept literally), then lossy UTF-8.
fn percent_decode(s: &str) -> String {
    String::from_utf8_lossy(&lumen_common::net::percent_decode(s.as_bytes())).into_owned()
}

/// Text body → `String` (UTF-8 BOM stripped, invalid sequences replaced).
fn decode_text(body: &[u8]) -> String {
    let body = body.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(body);
    String::from_utf8_lossy(body).into_owned()
}

/// MIME types shown as plain text.
pub(crate) fn is_textual(mime: &str) -> bool {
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

/// A `<link>` declaration's URL identity without its media
/// ([`SheetSource::link`]).
pub(crate) fn decl_link(decl: &SheetDecl) -> Option<u64> {
    use std::hash::{Hash, Hasher};
    match decl {
        SheetDecl::Link { url, .. } => {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            url.as_str().hash(&mut h);
            Some(h.finish())
        }
        SheetDecl::Inline { .. } => None,
    }
}

#[cfg(test)]
mod tests {
    use lumen_common::fakes::DocBuilder;

    use super::*;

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

    #[test]
    fn document_encoding_sources() {
        let plain = DocBuilder::new("https://a.test/").finish();
        assert_eq!(
            document_encoding(Some("Windows-1252"), &plain).name(),
            "windows-1252"
        );
        assert_eq!(document_encoding(None, &plain), UTF_8);
        assert_eq!(
            document_encoding(Some("utf-16le"), &plain),
            UTF_8,
            "UTF-16 → UTF-8"
        );
        let meta = DocBuilder::new("https://a.test/")
            .open(
                "meta",
                &[
                    ("http-equiv", "Content-Type"),
                    ("content", "text/html; charset=Shift_JIS"),
                ],
            )
            .finish();
        assert_eq!(document_encoding(None, &meta).name(), "Shift_JIS");
        let charset = DocBuilder::new("https://a.test/")
            .open("meta", &[("charset", "koi8-r")])
            .finish();
        assert_eq!(document_encoding(None, &charset).name(), "KOI8-R");
    }
}
