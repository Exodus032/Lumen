//! The built-in PDF viewer (Chrome's: a navigation to a PDF shows it in the
//! tab instead of downloading it). The viewer is an engine-generated,
//! script-free document: a fixed toolbar (title, page N / M, zoom − / % /
//! +, fit to page/width, rotate, download, print) over the pages stacked on
//! a dark background, each page an `<img>` whose image is the PDF page as
//! a vector image rendered at the size it is drawn ([`render`]). The
//! engine positions the pages ([`layout`]), runs the toolbar and the
//! viewer's keys natively (no script context exists), keeps the page
//! number in step with scrolling and asks for the renders the viewport
//! needs. Windows.Data.Pdf only renders: the text for find in page,
//! selection, copying and links is read from the file ([`text`]) by a
//! worker thread ([`worker`]) and used by [`interact`].
//!
//! Gaps against Chrome: no thumbnails sidebar, outline, forms or
//! annotations other than links.

mod interact;
mod layout;
mod render;
mod text;
mod worker;

use std::sync::Arc;

use lumen_common::Url;
use lumen_common::display::{DisplayItem, DisplayList};
use lumen_common::dom::{Attribute, Document, ElementData, Namespace, NodeData, NodeId};
use lumen_common::geom::{Point, Rect, Size};
use lumen_common::layout::ImageMap;
use lumen_common::media::PdfDocument;
use lumen_common::msg::{
    DownloadRequest, EngineEvent, Key, KeyEvent, Modifiers, MouseButton, NamedKey, PrintJob,
};
use lumen_common::style::{Color, ObjectFit};

use crate::engine::Engine;
use crate::state::DocState;

pub(crate) use layout::{Fit, info_title};
use layout::{
    Layout, TOOLBAR, device_size, fit_zoom, most_visible, page_top, parse_zoom, rotated, step_zoom,
    zoom_label,
};
use render::{Key as RenderKey, PAGE_PIXEL_LIMIT, PageImage, Renderer};
use worker::TextWorker;

/// The viewer's style sheet (Chrome's PDF viewer colours and metrics:
/// 56 px toolbar `#3c3c3c`, background `#282828`; quiet square controls).
const STYLE: &str = "\
html{background:#282828}\
body{margin:0;font:13px 'Segoe UI',system-ui,sans-serif;color:#f1f1f1}\
#toolbar{position:fixed;top:0;left:0;right:0;height:56px;z-index:1;display:flex;align-items:center;\
padding:0 16px;box-sizing:border-box;background:#3c3c3c;user-select:none;cursor:default}\
#title{flex:1 1 0;min-width:0;padding-right:16px;font-weight:700;white-space:nowrap;overflow:hidden;\
text-overflow:ellipsis}\
#center{flex:none;display:flex;align-items:center}\
#end{flex:1 1 0;display:flex;justify-content:flex-end;align-items:center;gap:4px}\
#toolbar input{box-sizing:border-box;height:20px;margin:0;border:0;padding:0 4px;background:#1e1e1e;\
color:#f1f1f1;font:inherit;text-align:center;outline:0}\
#of{margin-left:4px;white-space:nowrap}\
.sep{width:1px;height:20px;margin:0 12px;background:#5f6368}\
#zoom{width:44px;margin:0 4px}\
#toolbar button{display:flex;align-items:center;justify-content:center;width:32px;height:32px;margin:0;\
border:0;padding:0;background:transparent;color:inherit}\
#toolbar button:hover{background:#4f4f4f}\
#toolbar button:active{background:#5c5c5c}\
#toolbar svg{width:20px;height:20px}\
#toolbar[data-fit=page] .to-page,#toolbar[data-fit=width] .to-width{display:none}\
#pages{position:relative}\
.page{position:absolute;display:block;background:#fff;box-shadow:0 2px 6px rgba(0,0,0,.5)}";

/// Toolbar icons: 24-unit outline paths drawn at 20 px.
const ICON_ZOOM_OUT: &str = "M5 12h14";
const ICON_ZOOM_IN: &str = "M12 5v14M5 12h14";
/// Fit to page: a page with arrows to its top and bottom.
const ICON_FIT_PAGE: &str = "M6 3h12v18H6zM9.5 9 12 6.5 14.5 9M9.5 15l2.5 2.5 2.5-2.5";
/// Fit to width: a page with arrows to its sides.
const ICON_FIT_WIDTH: &str = "M3 6h18v12H3zM9 9.5 6.5 12 9 14.5M15 9.5l2.5 2.5-2.5 2.5";
const ICON_ROTATE: &str = "M5 10a7.5 7.5 0 1 1 1.6 6.8M5 4.5V10h5.5";
const ICON_DOWNLOAD: &str = "M12 4v11M7 10l5 5 5-5M5 20h14";
const ICON_PRINT: &str = "M7 9V4h10v5M7 17H4v-8h16v8h-3M7 14h10v6H7z";

/// A PDF response opened for viewing.
pub(crate) struct Opened {
    pub doc: Arc<dyn PdfDocument>,
    pub bytes: Arc<Vec<u8>>,
    /// Suggested download name (`.pdf` appended when missing).
    pub filename: String,
}

/// The viewer state of a document showing a PDF (`DocState::pdf`).
pub(crate) struct PdfView {
    renderer: Arc<Renderer>,
    text: TextWorker,
    interaction: interact::Interaction,
    /// The pages on screen.
    shown: Vec<usize>,
    bytes: Arc<Vec<u8>>,
    url: Url,
    filename: String,
    title: String,
    /// Page sizes at 100 % (CSS px).
    sizes: Vec<Size>,
    zoom: f32,
    fit: Fit,
    /// Clockwise degrees: 0, 90, 180 or 270.
    rotation: u16,
    /// The rotation the page images were made for.
    image_rotation: u16,
    layout: Layout,
    /// 0-based page the toolbar shows.
    current: usize,
    toolbar: NodeId,
    container: NodeId,
    pages: Vec<NodeId>,
    page_input: NodeId,
    zoom_input: NodeId,
    fit_button: NodeId,
}

/// A detached element in `ns` with `attrs`.
fn element(doc: &mut Document, ns: Namespace, name: &str, attrs: &[(&str, &str)]) -> NodeId {
    let mut data = ElementData::new(
        name,
        attrs.iter().map(|(k, v)| Attribute::new(*k, *v)).collect(),
    );
    data.namespace = ns;
    doc.create_node(NodeData::Element(data))
}

fn add(doc: &mut Document, parent: NodeId, name: &str, attrs: &[(&str, &str)]) -> NodeId {
    let el = element(doc, Namespace::Html, name, attrs);
    doc.append_child(parent, el);
    el
}

/// A toolbar button running viewer action `action`, with `icons` (path
/// data, optional class each).
fn button(
    doc: &mut Document,
    parent: NodeId,
    action: &str,
    label: &str,
    icons: &[(&str, &str)],
) -> NodeId {
    let b = add(
        doc,
        parent,
        "button",
        &[
            ("data-pdf", action),
            ("title", label),
            ("aria-label", label),
        ],
    );
    for &(path, class) in icons {
        let svg = element(
            doc,
            Namespace::Svg,
            "svg",
            &[
                ("viewBox", "0 0 24 24"),
                ("width", "20"),
                ("height", "20"),
                ("class", class),
                ("fill", "none"),
                ("stroke", "#f1f1f1"),
                ("stroke-width", "1.75"),
            ],
        );
        doc.append_child(b, svg);
        let p = element(doc, Namespace::Svg, "path", &[("d", path)]);
        doc.append_child(svg, p);
    }
    b
}

/// The viewer document for `opened` at `url`, its page images and state.
/// `framed`: shown in a frame (no print button: frames do not print).
pub(crate) fn viewer(
    url: &Url,
    opened: Opened,
    viewport: Size,
    framed: bool,
    waker: Arc<dyn Fn() + Send + Sync>,
) -> (Document, ImageMap, Box<PdfView>) {
    let Opened {
        doc: pdf,
        bytes,
        filename,
    } = opened;
    let title = info_title(&bytes).unwrap_or_else(|| filename.clone());
    let sizes: Vec<Size> = (0..pdf.page_count()).map(|i| pdf.page_size(i)).collect();
    let text = TextWorker::new(bytes.clone(), sizes.len(), waker.clone());
    let renderer = Renderer::new(pdf, waker);

    let mut doc = Document::new(url.clone());
    let html = add(&mut doc, NodeId::ROOT, "html", &[]);
    let head = add(&mut doc, html, "head", &[]);
    let t = add(&mut doc, head, "title", &[]);
    doc.append_text(t, &title);
    let style = add(&mut doc, head, "style", &[]);
    doc.append_text(style, STYLE);
    let body = add(&mut doc, html, "body", &[]);

    let toolbar = add(&mut doc, body, "div", &[("id", "toolbar")]);
    let name = add(&mut doc, toolbar, "div", &[("id", "title")]);
    doc.append_text(name, &title);
    let center = add(&mut doc, toolbar, "div", &[("id", "center")]);
    let digits = sizes.len().to_string().len().max(1);
    let page_width = format!("width:{}px", 16 + 8 * digits);
    let page_input = add(
        &mut doc,
        center,
        "input",
        &[
            ("id", "page"),
            ("value", "1"),
            ("aria-label", "Page number"),
            ("style", &page_width),
        ],
    );
    let of = add(&mut doc, center, "span", &[("id", "of")]);
    doc.append_text(of, &format!("/ {}", sizes.len()));
    add(&mut doc, center, "div", &[("class", "sep")]);
    button(
        &mut doc,
        center,
        "zoom-out",
        "Zoom out",
        &[(ICON_ZOOM_OUT, "")],
    );
    let zoom_input = add(
        &mut doc,
        center,
        "input",
        &[
            ("id", "zoom"),
            ("value", "100%"),
            ("aria-label", "Zoom level"),
        ],
    );
    button(
        &mut doc,
        center,
        "zoom-in",
        "Zoom in",
        &[(ICON_ZOOM_IN, "")],
    );
    add(&mut doc, center, "div", &[("class", "sep")]);
    let fit_button = button(
        &mut doc,
        center,
        "fit",
        "Fit to page",
        &[(ICON_FIT_PAGE, "to-page"), (ICON_FIT_WIDTH, "to-width")],
    );
    button(
        &mut doc,
        center,
        "rotate",
        "Rotate counterclockwise",
        &[(ICON_ROTATE, "")],
    );
    let end = add(&mut doc, toolbar, "div", &[("id", "end")]);
    button(
        &mut doc,
        end,
        "download",
        "Download",
        &[(ICON_DOWNLOAD, "")],
    );
    if !framed {
        button(&mut doc, end, "print", "Print", &[(ICON_PRINT, "")]);
    }

    let container = add(&mut doc, body, "div", &[("id", "pages")]);
    let mut images = ImageMap::new();
    let pages: Vec<NodeId> = (0..sizes.len())
        .map(|i| {
            let img = add(
                &mut doc,
                container,
                "img",
                &[("class", "page"), ("alt", ""), ("draggable", "false")],
            );
            images.insert(img, PageImage::image(&renderer, i, 0, false));
            img
        })
        .collect();

    let mut view = Box::new(PdfView {
        renderer,
        text,
        interaction: Default::default(),
        shown: Vec::new(),
        bytes,
        url: url.clone(),
        filename,
        title,
        sizes,
        zoom: 1.0,
        fit: Fit::Auto,
        rotation: 0,
        image_rotation: 0,
        layout: Layout::default(),
        current: 0,
        toolbar,
        container,
        pages,
        page_input,
        zoom_input,
        fit_button,
    });
    view.zoom = view.fitted_zoom(viewport);
    view.layout = layout::layout(&view.sizes, view.rotation, view.zoom, viewport.width);
    view.write_dom(&mut doc);
    doc.set_attribute(zoom_input, "value", zoom_label(view.zoom));
    (doc, images, view)
}

impl PdfView {
    /// The title the tab and toolbar show (the PDF's own, else the file name).
    pub(crate) fn title(&self) -> &str {
        &self.title
    }

    fn fitted_zoom(&self, viewport: Size) -> f32 {
        fit_zoom(
            self.fit,
            &self.sizes,
            self.rotation,
            viewport,
            self.current,
            self.zoom,
        )
    }

    /// Positions and sizes of the pages and their container (style
    /// attributes; pages centre in the container, which is at least as
    /// wide as the viewport).
    fn write_dom(&self, doc: &mut Document) {
        doc.set_attribute(
            self.container,
            "style",
            format!(
                "width:max(100%,{:.2}px);height:{:.2}px",
                self.layout.size.width, self.layout.size.height
            ),
        );
        for (&img, r) in self.pages.iter().zip(&self.layout.pages) {
            doc.set_attribute(
                img,
                "style",
                format!(
                    "left:calc(50% - {:.3}px);top:{:.3}px;width:{:.3}px;height:{:.3}px",
                    r.width / 2.0,
                    r.y,
                    r.width,
                    r.height
                ),
            );
        }
        let (fit, next) = if self.fit == Fit::Page {
            ("page", "Fit to width")
        } else {
            ("width", "Fit to page")
        };
        doc.set_attribute(self.toolbar, "data-fit", fit);
        doc.set_attribute(self.fit_button, "title", next);
        doc.set_attribute(self.fit_button, "aria-label", next);
    }

    /// The point at the middle of the viewport below the toolbar as (page,
    /// x and y fraction of that page's rect).
    fn anchor(&self, scroll: Point, viewport: Size) -> (usize, f32, f32) {
        let y = scroll.y + TOOLBAR + (viewport.height - TOOLBAR).max(0.0) / 2.0;
        let x = scroll.x + viewport.width / 2.0;
        let page = self
            .layout
            .pages
            .iter()
            .position(|r| y < r.max_y())
            .unwrap_or(self.layout.pages.len().saturating_sub(1));
        let r = self.layout.pages.get(page).copied().unwrap_or_default();
        let frac = |v: f32, start: f32, len: f32| if len > 0.0 { (v - start) / len } else { 0.0 };
        (page, frac(x, r.x, r.width), frac(y, r.y, r.height))
    }

    /// The scroll offset that puts `anchor` back at the viewport's middle.
    fn anchored_scroll(&self, anchor: (usize, f32, f32), viewport: Size) -> Point {
        let r = self.layout.pages.get(anchor.0).copied().unwrap_or_default();
        Point::new(
            r.x + anchor.1 * r.width - viewport.width / 2.0,
            r.y + anchor.2 * r.height - TOOLBAR - (viewport.height - TOOLBAR).max(0.0) / 2.0,
        )
    }

    /// Renders for the pages on screen (`visible`) and one page either side
    /// (`nearby`), at the device size paint will draw them.
    fn wanted(
        &self,
        scroll: Point,
        viewport: Size,
        scale: f32,
    ) -> (Vec<RenderKey>, Vec<RenderKey>) {
        let (top, bottom) = (scroll.y + TOOLBAR, scroll.y + viewport.height);
        let key = |i: usize| -> Option<RenderKey> {
            let r = self.layout.pages.get(i)?;
            let (w, h) = device_size(r.width * scale, r.height * scale, PAGE_PIXEL_LIMIT)?;
            Some(if self.rotation % 180 == 90 {
                (i, h, w)
            } else {
                (i, w, h)
            })
        };
        let mut shown: Vec<usize> = (0..self.layout.pages.len())
            .filter(|&i| {
                let r = self.layout.pages[i];
                r.max_y() > top && r.y < bottom
            })
            .collect();
        // A frame shorter than the toolbar still shows its current page.
        if shown.is_empty() && !self.layout.pages.is_empty() {
            shown.push(self.current);
        }
        let visible = shown.iter().filter_map(|&i| key(i)).collect();
        let mut nearby = Vec::new();
        if let (Some(&first), Some(&last)) = (shown.first(), shown.last()) {
            nearby.extend(key(last + 1));
            if first > 0 {
                nearby.extend(key(first - 1));
            }
        }
        (visible, nearby)
    }

    /// The print job: each page fitted into the whole paper (Chrome's "fit
    /// to printable area"), turned when its orientation differs from the
    /// paper's, rendered at the printer's resolution.
    fn print_job(&self, paper: Size) -> PrintJob {
        let n = self.sizes.len();
        let mut list = DisplayList::new(
            Size::new(paper.width, paper.height * n as f32),
            Color::rgb(255, 255, 255),
        );
        let mut pages = Vec::with_capacity(n);
        for i in 0..n {
            let mut rotation = self.rotation;
            let mut size = rotated(self.sizes[i], rotation);
            if (size.width > size.height) != (paper.width > paper.height) {
                rotation = (rotation + 90) % 360;
                size = rotated(self.sizes[i], rotation);
            }
            let k = (paper.width / size.width).min(paper.height / size.height);
            let (w, h) = (size.width * k, size.height * k);
            let top = paper.height * i as f32;
            list.push(DisplayItem::Image {
                rect: Rect::new(
                    (paper.width - w) / 2.0,
                    top + (paper.height - h) / 2.0,
                    w,
                    h,
                ),
                image: PageImage::image(&self.renderer, i, rotation, true),
                fit: ObjectFit::Fill,
                position: Default::default(),
                opacity: 1.0,
            });
            pages.push((top, top + paper.height));
        }
        PrintJob {
            list: Arc::new(list),
            paper,
            area: Rect::new(0.0, 0.0, paper.width, paper.height),
            scale: 1.0,
            pages,
            title: self.title.clone(),
        }
    }

    /// Bytes held for the viewer (the PDF, the page renders and text).
    pub(crate) fn memory(&self) -> usize {
        self.bytes.len() + self.renderer.cached_bytes() + self.text.cached_bytes()
    }
}

/// `name` with a `.pdf` extension.
pub(crate) fn pdf_filename(name: &str) -> String {
    if name.to_ascii_lowercase().ends_with(".pdf") {
        name.to_owned()
    } else {
        format!("{name}.pdf")
    }
}

/// A viewer action of the toolbar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    ZoomIn,
    ZoomOut,
    ZoomReset,
    Fit,
    RotateLeft,
    RotateRight,
    Download,
    Print,
}

impl DocState {
    /// Run `f` on the viewer state (taken out of the document state for the
    /// call); `None` if this is no PDF document.
    fn with_pdf<R>(&mut self, f: impl FnOnce(&mut PdfView, &mut DocState) -> R) -> Option<R> {
        let mut view = self.pdf.take()?;
        let r = f(&mut view, self);
        self.pdf = Some(view);
        Some(r)
    }

    /// Print the PDF's pages (`EngineCommand::Print` on a viewer document,
    /// after [`DocState::print_begin`]).
    pub(crate) fn print_pdf(&mut self) {
        let Some(paper) = self.print_paper() else {
            return;
        };
        let Some(job) = self.pdf.as_deref().map(|v| v.print_job(paper)) else {
            return;
        };
        self.print_emit(job);
    }
}

impl Engine {
    pub(crate) fn is_pdf(&self) -> bool {
        self.state().is_some_and(|s| s.borrow().pdf.is_some())
    }

    /// After the viewer document was installed: tell the shell (Ctrl+wheel
    /// zooms the PDF), go to the URL's fragment (unless the load restores a
    /// scroll offset), ask for the first renders.
    pub(crate) fn pdf_installed(&mut self) {
        if !self.is_pdf() {
            return;
        }
        if self.frame_parent.is_none() {
            self.emit(EngineEvent::PdfViewer);
        }
        if self.load_fragment {
            self.pdf_open_fragment();
        } else {
            self.pdf_scrolled();
        }
    }

    /// In a viewer document: go to the URL's `#page=N` / `#zoom=N`.
    pub(crate) fn pdf_open_fragment(&mut self) {
        if !self.is_pdf() {
            return;
        }
        let Some(url) = self.state().map(|s| s.borrow().doc.url.clone()) else {
            return;
        };
        let mut page = None;
        let mut zoom = None;
        for part in url.fragment().unwrap_or("").split('&') {
            match part.split_once('=') {
                Some(("page", n)) => page = n.trim().parse::<usize>().ok(),
                Some(("zoom", z)) => zoom = parse_zoom(z.split(',').next().unwrap_or("")),
                _ => {}
            }
        }
        if let Some(z) = zoom {
            self.pdf_change(|v| {
                v.fit = Fit::Fixed;
                v.zoom = z;
            });
        }
        match page {
            Some(n) if n > 1 => self.pdf_go_to(n - 1),
            _ => self.pdf_scrolled(),
        }
    }

    /// Change zoom/fit/rotation through `change`, lay the pages out again
    /// and keep the viewport's middle on the same spot of the document (fit
    /// to page shows the current page from its top).
    fn pdf_change(&mut self, change: impl FnOnce(&mut PdfView)) {
        let (scroll, viewport) = (self.scroll, self.viewport);
        let Some(state) = self.state() else { return };
        let target = state.borrow_mut().with_pdf(|view, st| {
            let anchor = view.anchor(scroll, viewport);
            change(view);
            view.zoom = view.fitted_zoom(viewport);
            view.layout = layout::layout(&view.sizes, view.rotation, view.zoom, viewport.width);
            view.write_dom(&mut st.doc);
            if view.image_rotation != view.rotation {
                view.image_rotation = view.rotation;
                for (i, &img) in view.pages.iter().enumerate() {
                    st.images.insert(
                        img,
                        PageImage::image(&view.renderer, i, view.rotation, false),
                    );
                }
            }
            st.script_set_value(view.zoom_input, &zoom_label(view.zoom));
            if view.fit == Fit::Page {
                Point::new(0.0, page_top(&view.layout, view.current, view.zoom))
            } else {
                view.anchored_scroll(anchor, viewport)
            }
        });
        let Some(target) = target else { return };
        // The new document size reaches the shell before the scroll offset
        // it clamps against it.
        self.frame_dirty = true;
        self.render(true);
        self.pdf_scroll_to(target);
    }

    /// Scroll the viewer to `p` (clamped to the pages).
    fn pdf_scroll_to(&mut self, p: Point) {
        let Some(size) = self
            .state()
            .and_then(|s| s.borrow().pdf.as_deref().map(|v| v.layout.size))
        else {
            return;
        };
        let v = self.viewport;
        let p = Point::new(
            p.x.clamp(0.0, (size.width - v.width).max(0.0)),
            p.y.clamp(0.0, (size.height - v.height).max(0.0)),
        );
        // A move updates the page number and renders (`pdf_scrolled`).
        if self.move_document_scroll(p) {
            self.emit(EngineEvent::ScrollTo(p));
        } else {
            self.pdf_scrolled();
        }
    }

    /// Show page `index` (0-based) at the top.
    fn pdf_go_to(&mut self, index: usize) {
        let Some(y) = self.state().and_then(|s| {
            let st = s.borrow();
            let v = st.pdf.as_deref()?;
            Some(page_top(
                &v.layout,
                index.min(v.sizes.len().saturating_sub(1)),
                v.zoom,
            ))
        }) else {
            return;
        };
        let x = self.scroll.x;
        self.pdf_scroll_to(Point::new(x, y));
    }

    /// The document scrolled (or the viewer changed): the page number
    /// follows the page showing most, and the renders the viewport needs
    /// are asked for.
    pub(crate) fn pdf_scrolled(&mut self) {
        let (scroll, viewport, scale, visible) =
            (self.scroll, self.viewport, self.scale, self.visible);
        let Some(state) = self.state() else { return };
        state.borrow_mut().with_pdf(|view, st| {
            let current = most_visible(&view.layout, scroll.y, viewport.height);
            if current != view.current {
                view.current = current;
                if st.doc.focused() != Some(view.page_input) {
                    st.script_set_value(view.page_input, &(current + 1).to_string());
                }
            }
            if visible {
                let (shown, nearby) = view.wanted(scroll, viewport, scale);
                view.renderer.want(&shown, &nearby);
                view.want_text(&shown);
                if !shown.iter().map(|k| k.0).eq(view.shown.iter().copied()) {
                    view.shown = shown.iter().map(|k| k.0).collect();
                    // Highlights are drawn on the pages on screen.
                    st.highlights_changed();
                }
            }
        });
    }

    /// The viewport changed size or scale: refit (unless the zoom is the
    /// user's) and ask for renders at the new size.
    pub(crate) fn pdf_resized(&mut self) {
        let fixed = self
            .state()
            .and_then(|s| s.borrow().pdf.as_deref().map(|v| v.fit == Fit::Fixed));
        match fixed {
            Some(false) => self.pdf_change(|_| {}),
            Some(true) => self.pdf_scrolled(),
            None => {}
        }
    }

    /// Shown: ask for renders again; hidden: drop them (they are cheap to
    /// redo and a background tab should hold no pixels).
    pub(crate) fn pdf_visibility(&mut self, visible: bool) {
        if visible {
            self.pdf_scrolled();
        } else if let Some(state) = self.state()
            && let Some(view) = state.borrow().pdf.as_deref()
        {
            view.renderer.trim();
            view.text.trim();
        }
    }

    /// Finished renders: those pages get a fresh image (the rasterizer
    /// draws them again with the new render); and what the text worker
    /// finished.
    pub(crate) fn pdf_poll(&mut self) {
        self.pdf_text_poll();
        let Some(state) = self.state() else { return };
        state.borrow_mut().with_pdf(|view, st| {
            let done = view.renderer.take_completed();
            if done.is_empty() {
                return;
            }
            for page in done {
                if let Some(&img) = view.pages.get(page) {
                    st.images.insert(
                        img,
                        PageImage::image(&view.renderer, page, view.rotation, false),
                    );
                }
            }
            st.invalidate_subtree(view.container);
        });
    }

    /// A left or middle click in the viewer: follow a page's link, or run
    /// a toolbar button's action (left).
    pub(crate) fn pdf_click(
        &mut self,
        target: NodeId,
        button: MouseButton,
        modifiers: Modifiers,
        pos: Point,
    ) -> bool {
        let on_page = self.state().is_some_and(|s| {
            s.borrow()
                .pdf
                .as_deref()
                .is_some_and(|v| v.pages.contains(&target))
        });
        if on_page {
            return self.pdf_click_link(button, modifiers, pos);
        }
        if button != MouseButton::Left {
            return false;
        }
        let action = self.state().and_then(|s| {
            let st = s.borrow();
            st.pdf.as_ref()?;
            let doc = &st.doc;
            let action = std::iter::once(target)
                .chain(doc.ancestors(target))
                .find_map(|n| doc.element(n)?.attr("data-pdf"))?;
            Some(match action {
                "zoom-in" => Action::ZoomIn,
                "zoom-out" => Action::ZoomOut,
                "fit" => Action::Fit,
                "rotate" => Action::RotateLeft,
                "download" => Action::Download,
                "print" => Action::Print,
                _ => return None,
            })
        });
        match action {
            Some(action) => {
                self.pdf_action(action);
                true
            }
            None => false,
        }
    }

    fn pdf_action(&mut self, action: Action) {
        match action {
            Action::ZoomIn | Action::ZoomOut => self.pdf_change(|v| {
                v.zoom = step_zoom(v.zoom, action == Action::ZoomIn);
                v.fit = Fit::Fixed;
            }),
            Action::ZoomReset => self.pdf_change(|v| v.fit = Fit::Auto),
            Action::Fit => self.pdf_change(|v| {
                v.fit = if v.fit == Fit::Page {
                    Fit::Width
                } else {
                    Fit::Page
                };
            }),
            Action::RotateLeft => self.pdf_change(|v| v.rotation = (v.rotation + 270) % 360),
            Action::RotateRight => self.pdf_change(|v| v.rotation = (v.rotation + 90) % 360),
            Action::Download => {
                let request = self.state().and_then(|s| {
                    let st = s.borrow();
                    let v = st.pdf.as_deref()?;
                    Some(DownloadRequest {
                        url: v.url.clone(),
                        filename: v.filename.clone(),
                        mime: Some("application/pdf".to_owned()),
                        body: Some(v.bytes.clone()),
                        client: None,
                        gesture: true,
                    })
                });
                if let Some(request) = request {
                    self.emit(EngineEvent::Download(request));
                }
            }
            Action::Print => self.print(None),
        }
    }

    /// The viewer's keys (before the page's own defaults): Ctrl+= / Ctrl+-
    /// / Ctrl+0 zoom, Ctrl+[ / Ctrl+] rotate, Ctrl+S downloads, Enter and
    /// Escape in the page and zoom fields, ←/→ (no horizontal scrolling)
    /// and, fitted to page, PageUp/PageDown turn pages. `None`: not the
    /// viewer's key.
    pub(crate) fn pdf_key(&mut self, key: KeyEvent) -> Option<bool> {
        let (focused, page_input, zoom_input, fit, current, pages, wide) = {
            let state = self.state()?;
            let st = state.borrow();
            let v = st.pdf.as_deref()?;
            (
                st.doc.focused(),
                v.page_input,
                v.zoom_input,
                v.fit,
                v.current,
                v.sizes.len(),
                v.layout.size.width > self.viewport.width,
            )
        };
        let m = key.modifiers;
        let in_field = focused.is_some_and(|f| f == page_input || f == zoom_input);
        let plain = !(m.ctrl || m.alt || m.meta || m.shift);
        let action = match key.key {
            Key::Character(c) if m.ctrl && !m.alt && !m.meta => match c {
                '=' | '+' => Some(Action::ZoomIn),
                '-' | '_' => Some(Action::ZoomOut),
                '0' => Some(Action::ZoomReset),
                '[' => Some(Action::RotateLeft),
                ']' => Some(Action::RotateRight),
                's' | 'S' if !m.shift => Some(Action::Download),
                _ => None,
            },
            _ => None,
        };
        if let Some(action) = action {
            self.pdf_action(action);
            return Some(true);
        }
        match key.key {
            Key::Named(NamedKey::Enter) if in_field && !m.ctrl && !m.alt => {
                let field = focused?;
                let text = self
                    .state()
                    .map(|s| s.borrow().text_state(field).0)
                    .unwrap_or_default();
                if field == page_input {
                    match text.trim().parse::<usize>() {
                        Ok(n) if n >= 1 => {
                            let index = (n - 1).min(pages - 1);
                            self.pdf_restore_fields(Some(index));
                            self.pdf_go_to(index);
                        }
                        _ => self.pdf_restore_fields(None),
                    }
                } else {
                    match parse_zoom(&text) {
                        Some(z) => self.pdf_change(|v| {
                            v.zoom = z;
                            v.fit = Fit::Fixed;
                        }),
                        None => self.pdf_restore_fields(None),
                    }
                }
                self.move_focus(None, false);
                Some(true)
            }
            Key::Named(NamedKey::Escape) if in_field => {
                self.pdf_restore_fields(None);
                self.move_focus(None, false);
                Some(true)
            }
            Key::Named(NamedKey::ArrowLeft | NamedKey::ArrowRight)
                if plain && !in_field && !wide =>
            {
                let forward = key.key == Key::Named(NamedKey::ArrowRight);
                self.pdf_turn_page(current, pages, forward);
                Some(true)
            }
            Key::Named(NamedKey::PageUp | NamedKey::PageDown)
                if plain && !in_field && fit == Fit::Page =>
            {
                let forward = key.key == Key::Named(NamedKey::PageDown);
                self.pdf_turn_page(current, pages, forward);
                Some(true)
            }
            _ => None,
        }
    }

    fn pdf_turn_page(&mut self, current: usize, pages: usize, forward: bool) {
        let next = if forward {
            (current + 1).min(pages.saturating_sub(1))
        } else {
            current.saturating_sub(1)
        };
        self.pdf_go_to(next);
    }

    /// Put the page number (`page`, else the current one) and the zoom back
    /// into their fields.
    fn pdf_restore_fields(&mut self, page: Option<usize>) {
        let Some(state) = self.state() else { return };
        state.borrow_mut().with_pdf(|view, st| {
            let page = page.unwrap_or(view.current);
            st.script_set_value(view.page_input, &(page + 1).to_string());
            st.script_set_value(view.zoom_input, &zoom_label(view.zoom));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn download_names_end_in_pdf() {
        assert_eq!(pdf_filename("1706.03762"), "1706.03762.pdf");
        assert_eq!(pdf_filename("Report.PDF"), "Report.PDF");
    }

    #[test]
    fn print_jobs_fit_and_turn_pages_to_the_paper() {
        struct Doc;
        impl PdfDocument for Doc {
            fn page_count(&self) -> usize {
                2
            }
            fn page_size(&self, i: usize) -> Size {
                [Size::new(816.0, 1056.0), Size::new(1122.0, 794.0)][i]
            }
            fn render(&self, _: usize, _: u32, _: u32, done: lumen_common::media::PdfRenderDone) {
                done(None)
            }
        }
        let opened = Opened {
            doc: Arc::new(Doc),
            bytes: Arc::new(b"%PDF-1.4".to_vec()),
            filename: "a.pdf".to_owned(),
        };
        let url = Url::parse("https://example.com/a.pdf").unwrap();
        let (_, images, view) = viewer(
            &url,
            opened,
            Size::new(1280.0, 724.0),
            false,
            Arc::new(|| {}),
        );
        assert_eq!(images.len(), 2);
        assert_eq!(view.zoom, 1.0);
        let paper = Size::new(794.0, 1123.0);
        let job = view.print_job(paper);
        assert_eq!(job.pages, [(0.0, 1123.0), (1123.0, 2246.0)]);
        let rects: Vec<(Rect, u32, u32)> = job
            .list
            .items
            .iter()
            .map(|i| match i {
                DisplayItem::Image { rect, image, .. } => (*rect, image.width, image.height),
                _ => unreachable!(),
            })
            .collect();
        // Letter on A4: as wide as the paper, centred vertically.
        assert!((rects[0].0.width - 794.0).abs() < 0.01);
        assert!((rects[0].0.y - (1123.0 - 1056.0 * 794.0 / 816.0) / 2.0).abs() < 0.01);
        // The landscape page is turned to portrait.
        assert_eq!((rects[1].1, rects[1].2), (794, 1122));
        assert!(rects[1].0.y >= 1123.0);
    }
}
