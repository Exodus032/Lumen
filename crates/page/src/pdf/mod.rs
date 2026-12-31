//! The built-in PDF viewer (Chrome's: a navigation to a PDF shows it in the
//! tab instead of downloading it). The viewer is an engine-generated,
//! script-free document ([`panel`]): a fixed toolbar and sidebar over the
//! pages on a dark background, each page an `<img>` whose image is the PDF
//! page as a vector image rendered at the size it is drawn ([`render`]).
//! The engine positions the pages ([`layout`]), runs the toolbar and the
//! viewer's keys natively (no script context exists), keeps the page
//! number in step with scrolling and asks for the renders the viewport
//! needs. Windows.Data.Pdf only renders: everything else is read from the
//! file ([`text`]) by a worker thread ([`worker`]): the text for find in
//! page, selection, copying and links ([`interact`]), the outline, form
//! fields ([`fields`]) and what makes an encrypted or damaged file one the
//! renderer loads.

mod fields;
mod interact;
mod layout;
mod panel;
mod render;
mod text;
mod worker;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use lumen_common::Error;
use lumen_common::Url;
use lumen_common::display::{DisplayItem, DisplayList};
use lumen_common::dom::{Document, NodeId};
use lumen_common::forms::TextSelection;
use lumen_common::geom::{Point, Rect, Size};
use lumen_common::layout::ImageMap;
use lumen_common::media::{
    MediaService, Password, PdfDocument, PdfRender, PdfRenderDone, PdfSource,
};
use lumen_common::msg::{
    DownloadRequest, EngineEvent, Key, KeyEvent, Modifiers, MouseButton, NamedKey, PrintJob,
};
use lumen_common::script::ScrollAlignment;
use lumen_common::style::{Color, ObjectFit};

use crate::engine::Engine;
use crate::forms;
use crate::state::DocState;

use layout::{
    Arrangement, Layout, SIDEBAR, TOOLBAR, fit_zoom, most_visible, page_top, parse_zoom, rotated,
    step_zoom, zoom_label,
};
pub(crate) use layout::{Fit, info_title};
use panel::{Facts, Panel, Tab};
use render::{Key as RenderKey, PageImage, Renderer, TILE, Use, page_render};
use text::{OpenError, Overview, Reader, Refusal};
use worker::TextWorker;

/// The sidebar opens by itself in windows at least this wide.
const ROOM_FOR_SIDEBAR: f32 = 1000.0;
/// Chrome remembers these two for the next document; here while the browser
/// runs.
static SIDEBAR_CLOSED: AtomicBool = AtomicBool::new(false);
static SPREADS: AtomicBool = AtomicBool::new(false);

/// A PDF response opened for viewing.
pub(crate) struct Opened {
    /// `None`: it needs a password.
    pub doc: Option<Arc<dyn PdfDocument>>,
    pub bytes: Arc<Vec<u8>>,
    /// Suggested download name (`.pdf` appended when missing).
    pub filename: String,
}

/// Open `bytes` with `media`: as they are, or with what an encrypted or
/// damaged file needs first. `None`: there is no PDF renderer;
/// `Some(Ok(None))`: a password is needed.
#[allow(clippy::type_complexity)]
pub(crate) fn open(
    media: &dyn MediaService,
    bytes: &Arc<Vec<u8>>,
) -> Option<Result<Option<Arc<dyn PdfDocument>>, Error>> {
    let mut source = PdfSource {
        bytes: bytes.clone(),
        ..Default::default()
    };
    let error = match media.open_pdf(&source)? {
        Ok(doc) => return Some(Ok(Some(doc))),
        Err(error) => error,
    };
    match Reader::open(bytes.clone(), "") {
        Err(OpenError::Encrypted(Refusal::Password)) => Some(Ok(None)),
        Err(_) => Some(Err(error)),
        Ok(reader) => {
            let (_, update, _) = reader.updates(false, false);
            if update.is_empty() {
                return Some(Err(error));
            }
            source.update = Arc::new(update);
            Some(media.open_pdf(&source)?.map(Some))
        }
    }
}

/// Stands in for a document that is still locked.
struct Locked;

impl PdfDocument for Locked {
    fn page_count(&self) -> usize {
        0
    }
    fn page_size(&self, _: usize) -> Size {
        Size::ZERO
    }
    fn render(&self, _: PdfRender, done: PdfRenderDone) {
        done(None);
    }
}

/// The viewer state of a document showing a PDF (`DocState::pdf`).
pub(crate) struct PdfView {
    renderer: Arc<Renderer>,
    text: TextWorker,
    interaction: interact::Interaction,
    panel: Panel,
    overview: Overview,
    controls: Vec<fields::Control>,
    /// The user changed form fields; what a copy with the changes has after
    /// the original bytes.
    edited: bool,
    saved: Arc<Vec<u8>>,
    annotations: bool,
    /// A password is asked for.
    locked: bool,
    /// The pages on screen.
    shown: Vec<usize>,
    /// The tiles over them, and where they go.
    tiles: Vec<(RenderKey, Rect)>,
    bytes: Arc<Vec<u8>>,
    url: Url,
    filename: String,
    title: String,
    /// Page sizes at 100 % (CSS px).
    sizes: Vec<Size>,
    zoom: f32,
    fit: Fit,
    how: Arrangement,
    sidebar: bool,
    /// What presenting goes back to.
    presenting: Option<(Fit, f32)>,
    /// What the page images were made for: rotation, and by page whether
    /// tiles go over it.
    images: (u16, Vec<bool>),
    layout: Layout,
    /// Width of the pages' container.
    span: f32,
    /// 0-based page the toolbar shows.
    current: usize,
    pages: Vec<NodeId>,
}

/// The viewer document for `opened` at `url`, its page images and state.
/// `framed`: shown in a frame (frames neither print nor present).
pub(crate) fn viewer(
    url: &Url,
    opened: Opened,
    viewport: Size,
    framed: bool,
    media: Arc<dyn MediaService>,
    waker: Arc<dyn Fn() + Send + Sync>,
) -> (Document, ImageMap, Box<PdfView>) {
    let Opened {
        doc: pdf,
        bytes,
        filename,
    } = opened;
    let title = info_title(&bytes).unwrap_or_else(|| filename.clone());
    let count = pdf.as_ref().map_or(0, |p| p.page_count());
    let load: worker::Open = Arc::new(move |source| media.open_pdf(source)?.ok());
    let text = TextWorker::new(bytes.clone(), count, load, waker.clone());

    let mut doc = Document::new(url.clone());
    let panel = Panel::new(&mut doc, &title, framed);
    let sidebar =
        !framed && viewport.width >= ROOM_FOR_SIDEBAR && !SIDEBAR_CLOSED.load(Ordering::Relaxed);
    let mut view = Box::new(PdfView {
        renderer: Renderer::new(Arc::new(Locked), waker),
        text,
        interaction: Default::default(),
        panel,
        overview: Overview::default(),
        controls: Vec::new(),
        edited: false,
        saved: Arc::default(),
        annotations: true,
        locked: pdf.is_none(),
        shown: Vec::new(),
        tiles: Vec::new(),
        bytes,
        url: url.clone(),
        filename,
        title,
        sizes: Vec::new(),
        zoom: 1.0,
        fit: Fit::Auto,
        how: Arrangement {
            top: TOOLBAR,
            spreads: SPREADS.load(Ordering::Relaxed),
            ..Default::default()
        },
        sidebar,
        presenting: None,
        images: (0, Vec::new()),
        layout: Layout::default(),
        span: 0.0,
        current: 0,
        pages: Vec::new(),
    });
    let mut images = ImageMap::new();
    match pdf {
        Some(pdf) => view.load(&mut doc, &mut images, pdf, viewport),
        None => {
            view.lay_out(&mut doc, viewport);
            view.panel.ask_password(&mut doc);
        }
    }
    (doc, images, view)
}

impl PdfView {
    /// The title the tab and toolbar show (the PDF's own, else the file name).
    pub(crate) fn title(&self) -> &str {
        &self.title
    }

    /// Show `pdf`: its pages, fitted to the viewport.
    fn load(
        &mut self,
        doc: &mut Document,
        images: &mut ImageMap,
        pdf: Arc<dyn PdfDocument>,
        viewport: Size,
    ) {
        self.locked = false;
        self.sizes = (0..pdf.page_count()).map(|i| pdf.page_size(i)).collect();
        self.renderer.replace(pdf);
        self.panel.set_page_count(doc, self.sizes.len());
        self.pages = (0..self.sizes.len())
            .map(|_| {
                panel::add(
                    doc,
                    self.panel.container,
                    "img",
                    &[("class", "page"), ("alt", ""), ("draggable", "false")],
                )
            })
            .collect();
        self.lay_out(doc, viewport);
        doc.set_attribute(self.panel.zoom_input, "value", zoom_label(self.zoom));
        self.images = (self.how.rotation, vec![false; self.sizes.len()]);
        for (i, &img) in self.pages.iter().enumerate() {
            images.insert(img, self.page_image(i));
        }
        self.show_thumbnails(doc, images);
        self.text.overview();
    }

    /// Whether page `i` is drawn in tiles at `scale`.
    fn tiled(&self, i: usize, scale: f32) -> bool {
        let r = self.layout.pages.get(i).copied().unwrap_or_default();
        page_render(r.width * scale, r.height * scale).is_some_and(|r| r.2)
    }

    fn page_image(&self, i: usize) -> lumen_common::image::ImageRef {
        // Any size above or below the limit for tiles.
        let drawn = if self.images.1.get(i) == Some(&true) {
            Size::new(1e4, 1e4)
        } else {
            Size::ZERO
        };
        PageImage::image(&self.renderer, i, self.how.rotation, Use::Page, drawn)
    }

    fn thumbnail(&self, i: usize) -> lumen_common::image::ImageRef {
        let purpose = Use::Thumbnail {
            faded: i != self.current,
        };
        PageImage::image(&self.renderer, i, self.how.rotation, purpose, Size::ZERO)
    }

    /// The thumbnails, once they are to be seen.
    fn show_thumbnails(&mut self, doc: &mut Document, images: &mut ImageMap) {
        let needed = self.sidebar && self.panel.tab == Tab::Thumbnails;
        if !needed || !self.panel.thumbnails.is_empty() || self.sizes.is_empty() {
            return;
        }
        self.panel
            .add_thumbnails(doc, &self.sizes, self.how.rotation);
        for i in 0..self.sizes.len() {
            images.insert(self.panel.thumbnails[i].0, self.thumbnail(i));
        }
        let current = self.panel.thumbnails[self.current].1;
        panel::set_class(doc, current, "on", true);
    }

    fn fitted_zoom(&self, viewport: Size) -> f32 {
        fit_zoom(
            self.fit,
            &self.sizes,
            &self.how,
            viewport,
            self.current,
            self.zoom,
        )
    }

    /// Zoom and positions for `viewport`.
    fn lay_out(&mut self, doc: &mut Document, viewport: Size) {
        let presenting = self.presenting.is_some();
        self.how.top = if presenting { 0.0 } else { TOOLBAR };
        self.how.left = if self.sidebar && !presenting {
            SIDEBAR
        } else {
            0.0
        };
        self.zoom = self.fitted_zoom(viewport);
        self.layout = layout::layout(&self.sizes, &self.how, self.zoom, viewport.width);
        self.span = viewport.width.max(self.layout.size.width);
        self.write_dom(doc);
    }

    /// The CSS `left` of document position `x` in the pages' container
    /// (which stays centered while a window is resized).
    fn left(&self, x: f32) -> String {
        format!("calc(50% + {:.3}px)", x - self.span / 2.0)
    }

    /// Positions and sizes of the pages and their container (style
    /// attributes), and what else shows.
    fn write_dom(&self, doc: &mut Document) {
        let p = &self.panel;
        doc.set_attribute(
            p.container,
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
                    "left:{};top:{:.3}px;width:{:.3}px;height:{:.3}px",
                    self.left(r.x),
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
        doc.set_attribute(p.toolbar, "data-fit", fit);
        doc.set_attribute(p.fit_button, "title", next);
        doc.set_attribute(p.fit_button, "aria-label", next);
        panel::set_hidden(doc, p.side, !self.sidebar);
        panel::set_class(doc, p.spreads_row, "on", self.how.spreads);
        panel::set_class(doc, p.annotations_row, "on", self.annotations);
        for (name, on) in [
            ("data-present", self.presenting.is_some()),
            ("data-locked", self.locked),
        ] {
            if on {
                doc.set_attribute(p.body, name, "");
            } else {
                doc.remove_attribute(p.body, name);
            }
        }
    }

    /// The point at the middle of the viewport below the toolbar as (page,
    /// x and y fraction of that page's rect).
    fn anchor(&self, scroll: Point, viewport: Size) -> (usize, f32, f32) {
        let middle = self.middle(viewport);
        let (x, y) = (scroll.x + middle.x, scroll.y + middle.y);
        let pages = &self.layout.pages;
        let below = |r: &Rect| y < r.max_y();
        // In a spread, the page the point is on.
        let page = pages
            .iter()
            .position(|r| below(r) && (!self.how.spreads || x < r.max_x()))
            .or_else(|| pages.iter().position(below))
            .unwrap_or(pages.len().saturating_sub(1));
        let r = pages.get(page).copied().unwrap_or_default();
        let frac = |v: f32, start: f32, len: f32| if len > 0.0 { (v - start) / len } else { 0.0 };
        (page, frac(x, r.x, r.width), frac(y, r.y, r.height))
    }

    /// The middle of the viewport's part that shows pages.
    fn middle(&self, viewport: Size) -> Point {
        let area = self.how.area(viewport);
        Point::new(
            self.how.left + area.width / 2.0,
            self.how.top + area.height / 2.0,
        )
    }

    /// The scroll offset that puts `anchor` back at the viewport's middle.
    fn anchored_scroll(&self, anchor: (usize, f32, f32), viewport: Size) -> Point {
        let r = self.layout.pages.get(anchor.0).copied().unwrap_or_default();
        let middle = self.middle(viewport);
        Point::new(
            r.x + anchor.1 * r.width - middle.x,
            r.y + anchor.2 * r.height - middle.y,
        )
    }

    /// Work out the pages and tiles on screen; the renders for them
    /// (`visible`) and the pages next to them (`nearby`), at the device
    /// size paint will draw them.
    fn wanted(
        &mut self,
        scroll: Point,
        viewport: Size,
        scale: f32,
    ) -> (Vec<RenderKey>, Vec<RenderKey>) {
        let (top, bottom) = (scroll.y + self.how.top, scroll.y + viewport.height);
        let (left, right) = (scroll.x + self.how.left, scroll.x + viewport.width);
        let turned = self.how.rotation % 180 == 90;
        let unturned = |w: u32, h: u32| if turned { (h, w) } else { (w, h) };
        let pages = &self.layout.pages;
        let key = |i: usize| -> Option<RenderKey> {
            let r = pages.get(i)?;
            let (w, h, _) = page_render(r.width * scale, r.height * scale)?;
            let (w, h) = unturned(w, h);
            Some(RenderKey::page(i, w, h))
        };
        let on_screen = |r: &Rect| {
            r.max_y() > top
                && r.y < bottom
                && (!self.how.spreads || r.max_x() > left && r.x < right)
        };
        let mut shown: Vec<usize> = (0..pages.len()).filter(|&i| on_screen(&pages[i])).collect();
        // A frame shorter than the toolbar still shows its current page.
        if shown.is_empty() && !pages.is_empty() {
            shown.push(self.current);
        }
        let mut visible: Vec<RenderKey> = shown.iter().filter_map(|&i| key(i)).collect();
        let mut tiles = Vec::new();
        for &i in shown.iter().filter(|&&i| self.tiled(i, scale)) {
            let r = pages[i];
            // Whole device pixels, so that tiles are drawn pixel for pixel.
            let (x, y) = ((r.x * scale).round(), (r.y * scale).round());
            let size = [r.width, r.height].map(|v| (v * scale).round().max(1.0) as u32);
            let range = |from: f32, to: f32, origin: f32, size: u32| {
                let at = |v: f32| ((v * scale - origin).clamp(0.0, size as f32) as u32).min(size);
                at(from) / TILE..at(to).div_ceil(TILE)
            };
            for row in range(top, bottom, y, size[1]) {
                for column in range(left, right, x, size[0]) {
                    let (tx, ty) = (column * TILE, row * TILE);
                    let (tw, th) = (TILE.min(size[0] - tx), TILE.min(size[1] - ty));
                    let part = match self.how.rotation {
                        90 => [ty, size[0] - tx - tw, th, tw],
                        180 => [size[0] - tx - tw, size[1] - ty - th, tw, th],
                        270 => [size[1] - ty - th, tx, th, tw],
                        _ => [tx, ty, tw, th],
                    };
                    let (w, h) = unturned(size[0], size[1]);
                    let key = RenderKey {
                        tile: Some((part, self.how.rotation)),
                        ..RenderKey::page(i, w, h)
                    };
                    let place = Rect::new(
                        (x + tx as f32) / scale,
                        (y + ty as f32) / scale,
                        tw as f32 / scale,
                        th as f32 / scale,
                    );
                    tiles.push((key, place));
                }
            }
        }
        visible.extend(tiles.iter().map(|t| t.0));
        self.tiles = tiles;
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
            let mut rotation = self.how.rotation;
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
                image: PageImage::image(&self.renderer, i, rotation, Use::Print, Size::ZERO),
                fit: ObjectFit::Fill,
                position: Default::default(),
                opacity: 1.0,
            });
            pages.push((top, top + paper.height));
        }
        PrintJob {
            heads: Vec::new(),
            marks: Vec::new(),
            notes: Vec::new(),
            list: Arc::new(list),
            paper,
            area: Rect::new(0.0, 0.0, paper.width, paper.height),
            scale: 1.0,
            pages,
            title: self.title.clone(),
            links: Vec::new(),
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

/// An action of the viewer's buttons and keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    ZoomIn,
    ZoomOut,
    ZoomReset,
    Fit,
    RotateLeft,
    RotateRight,
    Download,
    /// The copy with the changed fields, or the original.
    Save {
        changed: bool,
    },
    Print,
    Sidebar,
    ChooseTab(Tab),
    Page(usize),
    /// An outline item: go there; open or close it.
    Follow(usize),
    Expand(usize),
    /// Save an attached file.
    File(usize),
    More,
    Spreads,
    Annotations,
    Present,
    Properties,
    Close,
    Unlock,
}

impl Action {
    /// The action of a `data-pdf` attribute.
    fn parse(name: &str) -> Option<Action> {
        if let Some((kind, index)) = name.split_once(':') {
            let index: usize = index.parse().ok()?;
            return Some(match kind {
                "page" => Action::Page(index),
                "item" => Action::Follow(index),
                "open" => Action::Expand(index),
                "file" => Action::File(index),
                "tab" => Action::ChooseTab(match index {
                    0 => Tab::Thumbnails,
                    1 => Tab::Outline,
                    _ => Tab::Files,
                }),
                _ => return None,
            });
        }
        Some(match name {
            "zoom-in" => Action::ZoomIn,
            "zoom-out" => Action::ZoomOut,
            "fit" => Action::Fit,
            "rotate" => Action::RotateLeft,
            "download" => Action::Download,
            "save-changed" => Action::Save { changed: true },
            "save-original" => Action::Save { changed: false },
            "print" => Action::Print,
            "sidebar" => Action::Sidebar,
            "more" => Action::More,
            "spreads" => Action::Spreads,
            "annotations" => Action::Annotations,
            "present" => Action::Present,
            "properties" => Action::Properties,
            "close" => Action::Close,
            "unlock" => Action::Unlock,
            _ => return None,
        })
    }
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
        // With the values typed so far.
        self.with_pdf(|view, st| {
            view.sync_fields(st, true);
            view.settle();
        });
        while let Some(paper) = self.print_paper()
            && let Some(job) = self.pdf.as_deref().map(|v| v.print_job(paper))
            && self.print_emit(job)
        {}
    }
}

impl PdfView {
    /// Wait for the changes made so far and show them.
    fn settle(&mut self) {
        if let Some((doc, saved)) = self.text.settle() {
            self.changed(doc, saved);
        }
    }

    /// The document was loaded again with the user's changes.
    fn changed(&mut self, doc: Option<Arc<dyn PdfDocument>>, saved: Arc<Vec<u8>>) {
        self.saved = saved;
        // Other pages would mean the change went wrong.
        if let Some(doc) = doc.filter(|d| d.page_count() == self.sizes.len()) {
            self.renderer.replace(doc);
        }
    }

    /// The document's information arrived.
    fn informed(&mut self, st: &mut DocState, overview: Overview) {
        if !overview.title.is_empty() && overview.title != self.title {
            self.title.clone_from(&overview.title);
            for node in self.panel.titles {
                st.doc.set_text(node, self.title.clone());
            }
        }
        self.panel.fill(&mut st.doc, &overview);
        self.overview = overview;
    }

    /// New images where what they were made for changed.
    fn refresh_images(&mut self, st: &mut DocState, scale: f32) {
        let turned = self.images.0 != self.how.rotation;
        self.images.0 = self.how.rotation;
        for i in 0..self.pages.len() {
            let tiled = self.tiled(i, scale);
            if turned || self.images.1[i] != tiled {
                self.images.1[i] = tiled;
                st.images.insert(self.pages[i], self.page_image(i));
            }
        }
        if turned {
            self.panel
                .resize_thumbnails(&mut st.doc, &self.sizes, self.how.rotation);
            for i in 0..self.panel.thumbnails.len() {
                st.images
                    .insert(self.panel.thumbnails[i].0, self.thumbnail(i));
            }
        }
    }

    /// Page `current` shows most: the toolbar and the sidebar say so.
    fn set_current(&mut self, st: &mut DocState, current: usize) {
        if current == self.current {
            return;
        }
        let old = std::mem::replace(&mut self.current, current);
        if st.doc.focused() != Some(self.panel.page_input) {
            st.script_set_value(self.panel.page_input, &(current + 1).to_string());
        }
        for i in [old, current] {
            if let Some(&(image, holder)) = self.panel.thumbnails.get(i) {
                panel::set_class(&mut st.doc, holder, "on", i == current);
                st.images.insert(image, self.thumbnail(i));
                st.invalidate_subtree(holder);
                if i == current && self.sidebar && self.panel.tab == Tab::Thumbnails {
                    let nearest = ScrollAlignment::Nearest;
                    st.scroll_into_view_all(holder, nearest, nearest);
                }
            }
        }
    }

    fn password_field(&self) -> Option<NodeId> {
        self.panel.password.filter(|_| self.locked)
    }
}

impl Engine {
    pub(crate) fn is_pdf(&self) -> bool {
        self.state().is_some_and(|s| s.borrow().pdf.is_some())
    }

    /// Run `f` on the viewer of this document, if it is one.
    fn with_view<R>(&self, f: impl FnOnce(&mut PdfView, &mut DocState) -> R) -> Option<R> {
        self.state()?.borrow_mut().with_pdf(f)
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
        if let Some(Some(field)) = self.with_view(|v, _| v.password_field()) {
            self.move_focus(Some(field), false);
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

    /// Change zoom/fit/arrangement through `change`, lay the pages out
    /// again and keep the viewport's middle on the same spot of the
    /// document (fit to page shows the current page from its top).
    fn pdf_change(&mut self, change: impl FnOnce(&mut PdfView)) {
        let (scroll, viewport, scale) = (self.scroll, self.viewport, self.scale);
        let target = self.with_view(|view, st| {
            let anchor = view.anchor(scroll, viewport);
            change(view);
            view.lay_out(&mut st.doc, viewport);
            view.show_thumbnails(&mut st.doc, &mut st.images);
            view.refresh_images(st, scale);
            view.place_fields(st);
            st.script_set_value(view.panel.zoom_input, &zoom_label(view.zoom));
            if matches!(view.fit, Fit::Page | Fit::Height) {
                let top = page_top(&view.layout, view.current, view.zoom, view.how.top);
                Point::new(0.0, top)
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
        let Some(size) = self.with_view(|v, _| v.layout.size) else {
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
        let y = self.with_view(|v, _| {
            let index = index.min(v.sizes.len().saturating_sub(1));
            page_top(&v.layout, index, v.zoom, v.how.top)
        });
        if let Some(y) = y {
            self.pdf_scroll_to(Point::new(self.scroll.x, y));
        }
    }

    /// The document scrolled (or the viewer changed): the page number
    /// follows the page showing most, and the renders the viewport needs
    /// are asked for.
    pub(crate) fn pdf_scrolled(&mut self) {
        let (scroll, viewport, scale, visible) =
            (self.scroll, self.viewport, self.scale, self.visible);
        self.with_view(|view, st| {
            let current = most_visible(&view.layout, scroll.y, view.how.top, viewport.height);
            view.set_current(st, current);
            if visible {
                view.refresh_images(st, scale);
                let tiles = view.tiles.len();
                let (wanted, nearby) = view.wanted(scroll, viewport, scale);
                view.renderer.want(&wanted, &nearby);
                let mut shown: Vec<usize> = wanted.iter().map(|k| k.page).collect();
                shown.dedup();
                shown.sort_unstable();
                shown.dedup();
                view.text.want(shown.iter().copied());
                if shown != view.shown {
                    view.shown = shown;
                    view.place_fields(st);
                    // Highlights are drawn on the pages on screen.
                    st.highlights_changed();
                } else if tiles + view.tiles.len() > 0 {
                    st.highlights_changed();
                }
            }
        });
    }

    /// The viewport changed size or scale: refit (to the width or the
    /// page; any other zoom stays once the document was seen, as in
    /// Chrome) and ask for renders at the new size.
    pub(crate) fn pdf_resized(&mut self) {
        if self.is_pdf() {
            self.pdf_change(|v| {
                if v.fit == Fit::Auto && !v.shown.is_empty() {
                    v.fit = Fit::Fixed;
                }
            });
        }
    }

    /// Shown: ask for renders again; hidden: drop them (they are cheap to
    /// redo and a background tab should hold no pixels).
    pub(crate) fn pdf_visibility(&mut self, visible: bool) {
        if visible {
            self.pdf_scrolled();
        } else {
            self.with_view(|view, _| {
                view.renderer.trim();
                view.text.trim();
            });
        }
    }

    /// Finished renders: those pages get a fresh image (the rasterizer
    /// draws them again with the new render); and what the worker finished.
    pub(crate) fn pdf_poll(&mut self) {
        self.pdf_sync_fields(false);
        self.pdf_text_poll();
        let stale = self.with_view(|view, st| {
            let done = view.renderer.take_completed();
            let (mut pages, mut tiles, mut stale) = (false, false, false);
            for key in done {
                stale |= view.renderer.lookup(&key, false).is_none();
                if key.tile.is_some() {
                    tiles = true;
                } else if key.thumbnail {
                    if let Some(&(image, holder)) = view.panel.thumbnails.get(key.page) {
                        st.images.insert(image, view.thumbnail(key.page));
                        st.invalidate_subtree(holder);
                    }
                } else if let Some(&img) = view.pages.get(key.page) {
                    st.images.insert(img, view.page_image(key.page));
                    pages = true;
                }
            }
            if pages {
                st.invalidate_subtree(view.panel.container);
            }
            if tiles {
                st.highlights_changed();
            }
            stale
        });
        if stale == Some(true) {
            self.pdf_scrolled();
        }
    }

    /// The file is unlocked, or was not.
    fn pdf_unlocked(&mut self, doc: Option<Arc<dyn PdfDocument>>) {
        let viewport = self.viewport;
        let field = self.with_view(|view, st| {
            let field = view.password_field()?;
            match doc {
                None => {
                    view.panel.password_was_wrong(&mut st.doc);
                    let length = forms::raw_value(&st.doc, field).len() as u32;
                    st.select_text(
                        field,
                        TextSelection {
                            start: 0,
                            end: length,
                            ..Default::default()
                        },
                    );
                    Some(field)
                }
                Some(doc) => {
                    st.script_set_value(field, "");
                    view.panel.close_dialog(&mut st.doc);
                    view.load(&mut st.doc, &mut st.images, doc, viewport);
                    None
                }
            }
        });
        if field == Some(None) {
            self.move_focus(None, false);
            self.frame_dirty = true;
            self.render(true);
            self.pdf_open_fragment();
        }
    }

    /// Save a file of the viewer's.
    fn pdf_save(&mut self, filename: String, mime: Option<String>, body: Arc<Vec<u8>>) {
        let Some(url) = self.with_view(|v, _| v.url.clone()) else {
            return;
        };
        self.emit(EngineEvent::Download(DownloadRequest {
            url,
            filename,
            mime,
            body: Some(body),
            stream: None,
            client: None,
            gesture: true,
        }));
    }

    /// An attached file's content was read.
    fn pdf_attachment(&mut self, index: usize, data: Option<Vec<u8>>) {
        let name = self.with_view(|v, _| v.overview.files.get(index).cloned());
        if let (Some(Some(name)), Some(data)) = (name, data) {
            // The name is the file's: a plain name, no path.
            let name = crate::downloads::sanitize(&name);
            self.pdf_save(name, None, Arc::new(data));
        }
    }

    /// A left or middle click in the viewer: follow a page's link, or run
    /// a button's action (left).
    pub(crate) fn pdf_click(
        &mut self,
        target: NodeId,
        button: MouseButton,
        modifiers: Modifiers,
        pos: Point,
    ) -> bool {
        if self.with_view(|v, _| v.pages.contains(&target)) == Some(true) {
            return self.pdf_click_link(button, modifiers, pos);
        }
        if button != MouseButton::Left {
            return false;
        }
        let action = self.with_view(|_, st| {
            let doc = &st.doc;
            std::iter::once(target)
                .chain(doc.ancestors(target))
                .filter_map(|n| doc.element(n))
                .find_map(|e| Some((e.attr("data-pdf")?, e.has_attr("disabled"))))
                .filter(|(_, disabled)| !disabled)
                .and_then(|(name, _)| Action::parse(name))
        });
        match action.flatten() {
            Some(action) => {
                self.pdf_action(action);
                true
            }
            None => false,
        }
    }

    fn pdf_action(&mut self, action: Action) {
        let locked = self.with_view(|v, st| {
            // Any choice closes the menu it was made in.
            if action != Action::More && v.panel.menu_open(&st.doc) {
                v.panel.show_menu(&mut st.doc, None);
            }
            v.locked
        });
        if locked != Some(false) && action != Action::Unlock {
            return;
        }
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
            Action::RotateLeft => {
                self.pdf_change(|v| v.how.rotation = (v.how.rotation + 270) % 360);
            }
            Action::RotateRight => {
                self.pdf_change(|v| v.how.rotation = (v.how.rotation + 90) % 360);
            }
            Action::Download => {
                let original = self.with_view(|v, st| {
                    v.sync_fields(st, true);
                    if v.edited {
                        v.panel.show_menu(&mut st.doc, Some(v.panel.save_menu));
                    }
                    !v.edited
                });
                if original == Some(true) {
                    self.pdf_action(Action::Save { changed: false });
                }
            }
            Action::Save { changed } => {
                let file = self.with_view(|v, st| {
                    if !changed {
                        return (v.filename.clone(), v.bytes.clone());
                    }
                    v.sync_fields(st, true);
                    v.settle();
                    let bytes = [v.bytes.as_slice(), &v.saved].concat();
                    (v.filename.clone(), Arc::new(bytes))
                });
                if let Some((name, bytes)) = file {
                    self.pdf_save(name, Some("application/pdf".to_owned()), bytes);
                }
            }
            Action::Print => self.print(None),
            Action::Sidebar => self.pdf_change(|v| {
                v.sidebar = !v.sidebar;
                SIDEBAR_CLOSED.store(!v.sidebar, Ordering::Relaxed);
                // The zoom stays (Chrome).
                if v.fit == Fit::Auto {
                    v.fit = Fit::Fixed;
                }
            }),
            Action::ChooseTab(tab) => {
                self.with_view(|v, st| {
                    v.panel.choose(&mut st.doc, tab);
                    v.show_thumbnails(&mut st.doc, &mut st.images);
                });
            }
            Action::Page(index) => self.pdf_go_to(index),
            Action::Follow(index) => {
                let target = self.with_view(|v, _| v.overview.outline.get(index)?.target.clone());
                if let Some(Some(target)) = target {
                    let modifiers = Modifiers::default();
                    self.pdf_follow(&target, MouseButton::Left, modifiers);
                }
            }
            Action::Expand(index) => {
                self.with_view(|v, st| {
                    let outline = &v.overview.outline;
                    v.panel.toggle_row(&mut st.doc, outline, index);
                });
            }
            Action::File(index) => {
                self.with_view(|v, _| v.text.attachment(index));
            }
            Action::More => {
                self.with_view(|v, st| {
                    let open = v.panel.menu_open(&st.doc);
                    let menu = (!open).then_some(v.panel.menu);
                    v.panel.show_menu(&mut st.doc, menu);
                });
            }
            Action::Spreads => self.pdf_change(|v| {
                v.how.spreads = !v.how.spreads;
                SPREADS.store(v.how.spreads, Ordering::Relaxed);
                if v.fit == Fit::Auto {
                    v.fit = Fit::Fixed;
                }
            }),
            Action::Annotations => {
                self.with_view(|v, st| {
                    v.annotations = !v.annotations;
                    v.text.show_annotations(v.annotations);
                    v.write_dom(&mut st.doc);
                });
            }
            Action::Present => {
                self.move_focus(None, false);
                self.pdf_change(|v| {
                    v.presenting.get_or_insert((v.fit, v.zoom));
                    v.fit = Fit::Height;
                });
            }
            Action::Properties => {
                let close = self.with_view(|v, st| {
                    let facts = Facts {
                        overview: &v.overview,
                        filename: &v.filename,
                        bytes: v.bytes.len(),
                        sizes: &v.sizes,
                    };
                    v.panel.show_properties(&mut st.doc, &facts)
                });
                self.move_focus(close, false);
            }
            Action::Close => {
                self.with_view(|v, st| v.panel.close_dialog(&mut st.doc));
                self.move_focus(None, false);
            }
            Action::Unlock => {
                self.with_view(|v, st| {
                    if let Some(field) = v.password_field() {
                        let password = forms::raw_value(&st.doc, field).into_owned();
                        if !password.is_empty() {
                            v.text.unlock(Password::new(password));
                        }
                    }
                });
            }
        }
    }

    /// Escape: what is open closes; `false` when nothing was.
    fn pdf_escape(&mut self) -> bool {
        enum Open {
            Menu,
            Dialog,
            Presentation,
        }
        let open = self.with_view(|v, st| {
            if v.panel.menu_open(&st.doc) {
                Some(Open::Menu)
            } else if v.panel.shade.is_some() && !v.locked {
                Some(Open::Dialog)
            } else {
                v.presenting.map(|_| Open::Presentation)
            }
        });
        match open.flatten() {
            Some(Open::Menu) => {
                self.with_view(|v, st| v.panel.show_menu(&mut st.doc, None));
            }
            Some(Open::Dialog) => self.pdf_action(Action::Close),
            Some(Open::Presentation) => self.pdf_change(|v| {
                if let Some((fit, zoom)) = v.presenting.take() {
                    v.zoom = zoom;
                    v.fit = if fit == Fit::Auto { Fit::Fixed } else { fit };
                }
            }),
            None => return false,
        }
        true
    }

    /// The viewer's keys (before the page's own defaults): Ctrl+= / Ctrl+-
    /// / Ctrl+0 zoom, Ctrl+[ / Ctrl+] rotate, Ctrl+\ fits, Ctrl+S
    /// downloads, Enter and Escape in the fields, ←/→ (no horizontal
    /// scrolling) and, fitted to page, PageUp/PageDown turn pages; when
    /// presenting all of these and the space bar do. `None`: not the
    /// viewer's key.
    pub(crate) fn pdf_key(&mut self, key: KeyEvent) -> Option<bool> {
        let viewport = self.viewport;
        let (focused, page_input, zoom_input, password, fit, current, pages, wide) = self
            .with_view(|v, st| {
                (
                    st.doc.focused(),
                    v.panel.page_input,
                    v.panel.zoom_input,
                    v.password_field(),
                    v.fit,
                    v.current,
                    v.sizes.len(),
                    v.layout.size.width > viewport.width,
                )
            })?;
        let m = key.modifiers;
        let plain = !(m.ctrl || m.alt || m.meta || m.shift);
        if key.key == Key::Named(NamedKey::Escape) && plain && self.pdf_escape() {
            return Some(true);
        }
        let in_bar = focused.is_some_and(|f| f == page_input || f == zoom_input);
        let in_form = focused.is_some_and(|f| {
            password == Some(f) || self.with_view(|v, _| v.is_control(f)) == Some(true)
        });
        let presenting = fit == Fit::Height;
        let action = match key.key {
            Key::Character(c) if m.ctrl && !m.alt && !m.meta => match c {
                // Zooming would end the presentation's fit.
                '=' | '+' | '-' | '_' | '0' if presenting => return Some(true),
                '=' | '+' => Some(Action::ZoomIn),
                '-' | '_' => Some(Action::ZoomOut),
                '0' => Some(Action::ZoomReset),
                '[' => Some(Action::RotateLeft),
                ']' => Some(Action::RotateRight),
                '\\' => Some(Action::Fit),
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
            Key::Named(NamedKey::Enter) if focused == password && password.is_some() => {
                self.pdf_action(Action::Unlock);
                Some(true)
            }
            Key::Named(NamedKey::Enter) if in_bar && !m.ctrl && !m.alt => {
                let field = focused?;
                let text = self
                    .state()
                    .map(|s| s.borrow().text_state(field).0)
                    .unwrap_or_default();
                if field == page_input {
                    match text.trim().parse::<usize>() {
                        Ok(n) if n >= 1 && pages > 0 => {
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
            // The value typed takes effect.
            Key::Named(NamedKey::Enter) if in_form && plain => {
                let single = self.with_view(|_, st| {
                    focused.is_some_and(|f| st.doc.element(f).is_some_and(|e| e.is("input")))
                });
                if single != Some(true) {
                    return None;
                }
                self.pdf_sync_fields(true);
                Some(true)
            }
            // A row of the sidebar or a menu that has the focus.
            Key::Named(NamedKey::Enter) if focused.is_some() && plain => {
                let target = focused?;
                let modifiers = Modifiers::default();
                self.pdf_click(target, MouseButton::Left, modifiers, Point::ZERO)
                    .then_some(true)
            }
            Key::Named(NamedKey::Escape) if in_bar => {
                self.pdf_restore_fields(None);
                self.move_focus(None, false);
                Some(true)
            }
            Key::Named(NamedKey::ArrowLeft | NamedKey::ArrowRight)
                if plain && !in_bar && !in_form && !wide =>
            {
                let forward = key.key == Key::Named(NamedKey::ArrowRight);
                self.pdf_turn_page(current, pages, forward);
                Some(true)
            }
            Key::Named(NamedKey::ArrowUp | NamedKey::ArrowDown) if plain && presenting => {
                let forward = key.key == Key::Named(NamedKey::ArrowDown);
                self.pdf_turn_page(current, pages, forward);
                Some(true)
            }
            Key::Character(' ') if presenting && !(m.ctrl || m.alt || m.meta) => {
                self.pdf_turn_page(current, pages, !m.shift);
                Some(true)
            }
            Key::Named(NamedKey::PageUp | NamedKey::PageDown)
                if plain && !in_bar && !in_form && matches!(fit, Fit::Page | Fit::Height) =>
            {
                let forward = key.key == Key::Named(NamedKey::PageDown);
                self.pdf_turn_page(current, pages, forward);
                Some(true)
            }
            _ => None,
        }
    }

    fn pdf_turn_page(&mut self, current: usize, pages: usize, forward: bool) {
        let spread = self.with_view(|v, _| v.how.spread(current));
        let spread = spread.unwrap_or(current..current + 1);
        let next = if forward {
            spread.end.min(pages.saturating_sub(1))
        } else {
            spread.start.saturating_sub(1)
        };
        self.pdf_go_to(next);
    }

    /// Put the page number (`page`, else the current one) and the zoom back
    /// into their fields.
    fn pdf_restore_fields(&mut self, page: Option<usize>) {
        self.with_view(|view, st| {
            let page = page.unwrap_or(view.current);
            st.script_set_value(view.panel.page_input, &(page + 1).to_string());
            st.script_set_value(view.panel.zoom_input, &zoom_label(view.zoom));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_common::fakes::NoMedia;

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
            fn render(&self, _: PdfRender, done: PdfRenderDone) {
                done(None)
            }
        }
        let opened = Opened {
            doc: Some(Arc::new(Doc)),
            bytes: Arc::new(b"%PDF-1.4".to_vec()),
            filename: "a.pdf".to_owned(),
        };
        let url = Url::parse("https://example.com/a.pdf").unwrap();
        let (_, images, view) = viewer(
            &url,
            opened,
            Size::new(1480.0, 724.0),
            false,
            Arc::new(NoMedia),
            Arc::new(|| {}),
        );
        // The pages, and their thumbnails.
        assert_eq!(images.len(), 4);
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
