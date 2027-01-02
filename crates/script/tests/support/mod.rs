//! Test-local fakes: a `ScriptHost` over a `DocBuilder` document, a style
//! engine implementing `select`/`matches`/`media_matches` for tiny
//! selectors, an HTML parser whose `parse_fragment` handles a small tag
//! subset, and a fetcher that records full requests.

#![allow(dead_code)]

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lumen_common::canvas::{
    CanvasImage, CanvasService, CanvasSources, HitTest, PictureFormat, TextPlace,
};
use lumen_common::display::{DisplayList, DisplayListBuilder};
use lumen_common::dom::{
    Attribute, Document, ElementState, HtmlParser, Namespace, NodeData, NodeId,
};
use lumen_common::fakes::{
    self, DocBuilder, FixedWidthText, MapFetcher, NoVisitedLinks, SolidImageDecoder,
};
use lumen_common::forms::{InputType, TextSelection, Validity, ValidityFlags};
use lumen_common::geom::{Point, Rect, Size};
use lumen_common::layout::{LayoutEngine, LayoutInput, LayoutTree};
use lumen_common::media::{
    AppendError, AppendResult, CanPlay, ContentKeys, MediaPlayer, MediaService, PlayerEvent,
    PlayerSource, PlayerState, VideoSurfaceRef,
};
use lumen_common::msg::{
    ConsoleLevel, DialogReply, DialogRequest, EngineEvent, PopupShape, SessionEntry, TabId,
};
use lumen_common::net::{Fetcher, Request, Response};
use lumen_common::script::{
    ContextInfo, ElementScroll, FrameInfo, PostedMessage, ScriptContext, ScriptHost, ScriptService,
    ScrollAlignment, ViewportInfo,
};
use lumen_common::style::{
    Color, ColorOrigin, ComputedStyle, MediaContext, PseudoElement, StyleEngine, StyleImport,
    StyleInput, StyleMap, StyleOrigin, Stylesheet,
};
use lumen_common::text::TextSystem;
use lumen_common::{EngineServices, Error, Result, Url};
use lumen_paint::PaintCanvas;
use lumen_script::ScriptEngine;

pub const DOC_URL: &str = "https://example.com/page.html";

/// `doc` came with this `Content-Security-Policy`.
#[allow(dead_code)]
pub fn set_csp(doc: &mut Document, policy: &str) {
    let headers = [("Content-Security-Policy".to_owned(), policy.to_owned())];
    let csp = lumen_common::csp::Csp::of_response(&headers, &doc.url, 200);
    doc.csp = csp.map(std::sync::Arc::new);
}

/// `<html><head></head><body><div id=a class="box x"><p id=b>hello</p></div><span id=c></span></body></html>`
pub fn doc() -> Document {
    let mut d = DocBuilder::new(DOC_URL)
        .open("html", &[])
        .open("head", &[])
        .close()
        .open("body", &[])
        .open("div", &[("id", "a"), ("class", "box x")])
        .open("p", &[("id", "b")])
        .text("hello")
        .close()
        .close()
        .open("span", &[("id", "c")])
        .close()
        .close()
        .close()
        .finish();
    d.set_change_tracking(true);
    d
}

pub struct TestHost {
    pub doc: Document,
    pub entry: SessionEntry,
    pub events: Vec<EngineEvent>,
    pub dialogs: Vec<DialogRequest>,
    pub reply: DialogReply,
    pub viewport: ViewportInfo,
    pub forms: FormModel,
    /// `detached_image_changed` calls, in order.
    pub detached_images: Vec<NodeId>,
    /// CSSOM host calls, in order.
    pub sheet_overrides: Vec<(NodeId, String)>,
    pub constructed_sheets: Vec<(u32, String)>,
    pub adopted_sheets: Vec<(NodeId, Vec<u32>)>,
    /// Canvas host calls (`canvas_element`, `canvas_reset`, `image_pixels`).
    pub canvas_calls: Vec<String>,
    /// `image_pixels` answers.
    pub images: HashMap<NodeId, CanvasImage>,
    /// `media_surface_changed` calls, in order.
    /// Full screen is answered later.
    pub fullscreen_waits: bool,
    /// `picture_in_picture` calls.
    pub pictures: Vec<Option<NodeId>>,
    pub detached_sources: Vec<NodeId>,
    pub media_changes: Vec<(NodeId, Option<VideoSurfaceRef>)>,
    /// `media_cues_changed` calls, in order.
    pub cues: Vec<(NodeId, lumen_common::webvtt::Shown)>,
    /// `frame_list` answer (same-origin child realms in frame tests).
    pub frames: Vec<FrameInfo>,
    /// The browsing contexts the host knows; its own is `context`. What script
    /// does with others is in `window_calls`.
    pub context: u32,
    pub contexts: HashMap<u32, ContextInfo>,
    pub closed: HashSet<u32>,
    pub window_calls: Vec<String>,
    /// Of the windows it opened.
    pub shapes: Vec<Option<PopupShape>>,
    /// Pseudo-element computed styles and border boxes (for
    /// `getComputedStyle(el, '::before')` tests).
    pub pseudo_styles: HashMap<(NodeId, PseudoElement), Arc<ComputedStyle>>,
    pub pseudo_rects: HashMap<(NodeId, PseudoElement), Rect>,
    /// The canvas store backing element surfaces (`None` = elements have no
    /// bitmap, as before canvas tests needed one).
    pub canvas: Option<Arc<TestCanvas>>,
    /// Element → (surface handle, alpha) for `canvas_element`/`canvas_reset`.
    pub canvas_elements: HashMap<NodeId, (u32, bool)>,
    /// Whether the host offers a waker and how often it was called.
    pub waking: bool,
    pub wakes: Arc<AtomicUsize>,
    /// Inner scroll containers (`overflow: auto` stand-ins): node →
    /// offsets and sizes. `set_element_scroll` clamps and updates them.
    pub scrollers: HashMap<NodeId, ElementScroll>,
    /// `scroll_element_into_view` calls, in order.
    pub scrolled_into_view: Vec<(NodeId, ScrollAlignment, ScrollAlignment)>,
    /// Permission prompts reach a (test) answerer; otherwise undecided
    /// requests settle as dismissed at once.
    pub prompts: bool,
    pub tab: Option<TabId>,
    /// What `document.fonts` has from style sheets, the number of its state,
    /// and how often script had it listed.
    pub fonts: Vec<(
        lumen_common::style::FontFace,
        lumen_common::style::FontStatus,
    )>,
    pub fonts_version: u64,
    pub fonts_listed: usize,
}

/// A small stand-in for the page's form semantics behind the `ScriptHost`
/// form methods; records every mutating call (node indices) in `calls`.
#[derive(Default)]
pub struct FormModel {
    pub calls: Vec<String>,
    pub syncs: usize,
    pub values: HashMap<NodeId, String>,
    pub dirty_checked: HashSet<NodeId>,
    pub selections: HashMap<NodeId, TextSelection>,
    pub custom: HashMap<NodeId, String>,
    pub clipboard: Option<String>,
    /// File inputs' selections (`selected_files`).
    pub files: HashMap<NodeId, Vec<lumen_common::forms::SelectedFile>>,
}

fn html(d: &Document, id: NodeId, tag: &str) -> bool {
    d.element(id)
        .is_some_and(|e| e.namespace == Namespace::Html && e.is(tag))
}

fn input_type(d: &Document, id: NodeId) -> Option<InputType> {
    d.element(id).and_then(InputType::of)
}

fn is_text_control(d: &Document, id: NodeId) -> bool {
    html(d, id, "textarea") || input_type(d, id).is_some_and(InputType::is_text_entry)
}

fn is_checked(d: &Document, id: NodeId) -> bool {
    d.element_state(id).contains(ElementState::CHECKED)
}

fn has_attr(d: &Document, id: NodeId, name: &str) -> bool {
    d.element(id).is_some_and(|e| e.has_attr(name))
}

fn model_form_owner(d: &Document, id: NodeId) -> Option<NodeId> {
    let e = d.element(id)?;
    if let Some(f) = e.attr("form") {
        return d.element_by_id(f).filter(|&f| html(d, f, "form"));
    }
    d.ancestors(id).find(|&a| html(d, a, "form"))
}

fn is_listed(d: &Document, id: NodeId) -> bool {
    d.element(id).is_some_and(|e| {
        e.namespace == Namespace::Html
            && matches!(
                e.name.as_str(),
                "button" | "fieldset" | "input" | "object" | "output" | "select" | "textarea"
            )
    })
}

fn options(d: &Document, select: NodeId) -> Vec<NodeId> {
    d.descendants(select)
        .filter(|&o| html(d, o, "option"))
        .collect()
}

fn option_value(d: &Document, o: NodeId) -> String {
    d.element(o)
        .and_then(|e| e.attr("value"))
        .map_or_else(|| d.text_content(o).trim().to_owned(), str::to_owned)
}

fn tree_root(d: &Document, id: NodeId) -> NodeId {
    d.ancestors(id).last().unwrap_or(id)
}

impl TestHost {
    pub fn new(doc: Document) -> TestHost {
        TestHost {
            doc,
            entry: SessionEntry::default(),
            events: Vec::new(),
            dialogs: Vec::new(),
            reply: DialogReply {
                accepted: true,
                text: Some("answer".into()),
            },
            viewport: ViewportInfo {
                size: Size::new(800.0, 600.0),
                scroll: Point::new(0.0, 0.0),
                device_pixel_ratio: 1.0,
                visible: true,
                focused: true,
                preferred_color_scheme: lumen_common::style::ColorScheme::Light,
                print: false,
            },
            forms: FormModel::default(),
            detached_images: Vec::new(),
            sheet_overrides: Vec::new(),
            constructed_sheets: Vec::new(),
            adopted_sheets: Vec::new(),
            canvas_calls: Vec::new(),
            images: HashMap::new(),
            media_changes: Vec::new(),
            pictures: Vec::new(),
            fullscreen_waits: false,
            detached_sources: Vec::new(),
            cues: Vec::new(),
            frames: Vec::new(),
            context: 0,
            contexts: HashMap::new(),
            closed: HashSet::new(),
            window_calls: Vec::new(),
            shapes: Vec::new(),
            pseudo_styles: HashMap::new(),
            pseudo_rects: HashMap::new(),
            canvas: None,
            canvas_elements: HashMap::new(),
            waking: false,
            wakes: Arc::new(AtomicUsize::new(0)),
            scrollers: HashMap::new(),
            scrolled_into_view: Vec::new(),
            prompts: false,
            tab: None,
            fonts: Vec::new(),
            fonts_version: 0,
            fonts_listed: 0,
        }
    }

    /// A host that offers a waker (as the shell's does); `wakes` counts the
    /// times script asked for a rendering update.
    pub fn new_waking(doc: Document) -> TestHost {
        let mut host = TestHost::new(doc);
        host.waking = true;
        host
    }

    /// The wake count so far (workers repaint through this).
    pub fn wake_count(&self) -> usize {
        self.wakes.load(Ordering::Relaxed)
    }

    pub fn console(&self) -> Vec<(ConsoleLevel, String)> {
        self.events
            .iter()
            .filter_map(|e| match e {
                EngineEvent::Console(m) => Some((m.level, m.text.clone())),
                _ => None,
            })
            .collect()
    }

    pub fn logs(&self) -> Vec<String> {
        self.console()
            .into_iter()
            .filter(|(l, _)| *l == ConsoleLevel::Log)
            .map(|(_, t)| t)
            .collect()
    }
}

impl ScriptHost for TestHost {
    fn css_fonts_version(&mut self) -> u64 {
        self.fonts_version
    }

    fn css_font_faces(
        &mut self,
    ) -> Vec<(
        lumen_common::style::FontFace,
        lumen_common::style::FontStatus,
    )> {
        self.fonts_listed += 1;
        self.fonts.clone()
    }

    fn ask_fullscreen(&mut self, _: Option<NodeId>) -> bool {
        self.fullscreen_waits
    }

    fn picture_in_picture(&mut self, video: Option<NodeId>) -> bool {
        self.pictures.push(video);
        true
    }

    fn detached_sources(&mut self, element: NodeId) {
        self.detached_sources.push(element);
    }

    fn tab(&self) -> Option<TabId> {
        self.tab
    }

    fn frame_list(&mut self) -> Vec<FrameInfo> {
        self.frames.clone()
    }

    fn context(&self) -> u32 {
        self.context
    }

    fn context_info(&self, id: u32) -> Option<ContextInfo> {
        self.contexts.get(&id).cloned()
    }

    fn context_closed(&self, id: u32) -> bool {
        self.closed.contains(&id)
    }

    fn open_window(
        &mut self,
        url: Option<Url>,
        name: &str,
        shape: Option<PopupShape>,
        _: Option<Url>,
    ) -> Option<u32> {
        let id = 1000 + self.contexts.len() as u32;
        let url = url.map_or_else(|| "blank".to_owned(), |u| u.to_string());
        self.window_calls.push(format!("open {url} {name:?}"));
        self.shapes.push(shape);
        let info = ContextInfo {
            top: id,
            opener: Some(self.context),
            ..ContextInfo::default()
        };
        self.contexts.insert(id, info);
        Some(id)
    }

    fn navigate_context(&mut self, id: u32, url: Url, replace: bool) -> bool {
        self.window_calls.push(format!("go {id} {url} {replace}"));
        true
    }

    fn may_close(&mut self, _: u32) -> bool {
        true
    }

    fn close_context(&mut self, id: u32, asked: bool) {
        self.window_calls.push(format!("close {id} {asked}"));
        self.closed.insert(id);
    }

    fn focus_context(&mut self, id: u32) {
        self.window_calls.push(format!("focus {id}"));
    }

    fn disown_opener(&mut self) {
        if let Some(own) = self.contexts.get_mut(&self.context) {
            own.opener = None;
        }
    }

    fn post_to_context(&mut self, to: u32, message: PostedMessage, target_origin: &str) {
        let message = message.json();
        self.window_calls
            .push(format!("post {to} {message} {target_origin}"));
    }

    fn document(&self) -> &Document {
        &self.doc
    }

    fn document_mut(&mut self) -> &mut Document {
        &mut self.doc
    }

    fn session_entry(&self) -> SessionEntry {
        self.entry.clone()
    }

    fn set_session_entry(&mut self, entry: SessionEntry) {
        self.entry = entry;
    }

    fn set_sheet_override(&mut self, owner: NodeId, css: &str) {
        self.sheet_overrides.push((owner, css.to_owned()));
    }

    fn set_constructed_sheet(&mut self, sheet: u32, css: &str) {
        self.constructed_sheets.push((sheet, css.to_owned()));
    }

    fn set_adopted_sheets(&mut self, scope: NodeId, sheets: &[u32]) {
        self.adopted_sheets.push((scope, sheets.to_vec()));
    }

    fn canvas_element(
        &mut self,
        element: NodeId,
        width: u32,
        height: u32,
        alpha: bool,
    ) -> Option<u32> {
        self.canvas_calls.push(format!(
            "element {element:?} {width}x{height} alpha={alpha}"
        ));
        let canvas = self.canvas.clone()?;
        if let Some(&(handle, stored_alpha)) = self.canvas_elements.get(&element) {
            if stored_alpha == alpha {
                return Some(handle);
            }
            canvas.release(handle);
        }
        let handle = canvas.create(width, height, alpha)?;
        self.canvas_elements.insert(element, (handle, alpha));
        Some(handle)
    }

    fn canvas_reset(&mut self, element: NodeId, width: u32, height: u32) -> Option<u32> {
        self.canvas_calls
            .push(format!("reset {element:?} {width}x{height}"));
        let canvas = self.canvas.clone()?;
        let alpha = self.canvas_elements.get(&element).is_none_or(|e| e.1);
        if let Some((old, _)) = self.canvas_elements.remove(&element) {
            canvas.release(old);
        }
        let handle = canvas.create(width, height, alpha)?;
        self.canvas_elements.insert(element, (handle, alpha));
        Some(handle)
    }

    fn waker(&self) -> Option<Arc<dyn Fn() + Send + Sync>> {
        if !self.waking {
            return None;
        }
        let wakes = self.wakes.clone();
        Some(Arc::new(move || {
            wakes.fetch_add(1, Ordering::Relaxed);
        }))
    }

    fn image_pixels(&mut self, element: NodeId) -> Option<lumen_common::canvas::ElementImage> {
        self.canvas_calls.push(format!("pixels {element:?}"));
        self.images.get(&element).cloned().map(Into::into)
    }

    fn media_surface_changed(&mut self, element: NodeId, surface: Option<VideoSurfaceRef>) {
        self.media_changes.push((element, surface));
    }

    fn media_cues_changed(&mut self, element: NodeId, cues: lumen_common::webvtt::Shown) {
        self.cues.push((element, cues));
    }

    fn computed_style(
        &mut self,
        element: NodeId,
        pseudo: Option<PseudoElement>,
    ) -> Option<Arc<ComputedStyle>> {
        match pseudo {
            Some(which) => self.pseudo_styles.get(&(element, which)).cloned(),
            None if self.doc.is_connected(element) => fakes::simple_styles(&self.doc, |_, _, _| {})
                .get(element)
                .cloned(),
            None => None,
        }
    }

    fn pseudo_rect(&mut self, element: NodeId, pseudo: PseudoElement) -> Option<Rect> {
        self.pseudo_rects.get(&(element, pseudo)).copied()
    }

    /// Canned geometry: every connected element is a 100×20 box at
    /// (10, 20 × index).
    fn layout_rects(&mut self, node: NodeId) -> Vec<Rect> {
        if !self.doc.is_connected(node) || !self.doc.node(node).is_element() {
            return Vec::new();
        }
        vec![Rect::new(10.0, 20.0 * node.index() as f32, 100.0, 20.0)]
    }

    /// Canned hit test matching [`Self::layout_rects`].
    fn hit_test(&mut self, point: Point) -> Option<NodeId> {
        if !(10.0..110.0).contains(&point.x) || point.y < 0.0 {
            return None;
        }
        let index = (point.y / 20.0) as usize;
        self.doc
            .shadow_including_descendants(self.doc.root())
            .find(|&n| n.index() == index && self.doc.node(n).is_element())
    }

    fn document_size(&mut self) -> Size {
        Size::new(800.0, 2000.0)
    }

    fn element_scroll(&mut self, element: NodeId) -> Option<ElementScroll> {
        self.scrollers.get(&element).copied()
    }

    fn set_element_scroll(&mut self, element: NodeId, x: f32, y: f32) -> Option<Point> {
        let e = self.scrollers.get_mut(&element)?;
        let max_x = (e.scroll.width - e.client.width).max(0.0);
        let max_y = (e.scroll.height - e.client.height).max(0.0);
        e.offset = Point::new(x.clamp(0.0, max_x), y.clamp(0.0, max_y));
        Some(e.offset)
    }

    fn scroll_element_into_view(
        &mut self,
        element: NodeId,
        block: ScrollAlignment,
        inline: ScrollAlignment,
    ) -> Option<Point> {
        self.scrolled_into_view.push((element, block, inline));
        Some(Point::new(0.0, 40.0))
    }

    fn viewport(&self) -> ViewportInfo {
        self.viewport
    }

    fn emit(&mut self, event: EngineEvent) {
        self.events.push(event);
    }

    fn can_prompt(&self) -> bool {
        self.prompts
    }

    fn detached_image_changed(&mut self, element: NodeId) {
        self.detached_images.push(element);
    }

    fn dialog(&mut self, request: DialogRequest) -> DialogReply {
        self.dialogs.push(request);
        self.reply.clone()
    }

    fn form_sync(&mut self) {
        self.forms.syncs += 1;
        let d = &mut self.doc;
        for i in 0..d.len() {
            let id = NodeId::from_index(i);
            let Some(e) = d.element(id).filter(|e| e.namespace == Namespace::Html) else {
                continue;
            };
            let disableable = matches!(
                e.name.as_str(),
                "button" | "input" | "select" | "textarea" | "optgroup" | "option" | "fieldset"
            );
            let disabled = disableable && e.has_attr("disabled");
            let checkable = InputType::of(e).is_some_and(InputType::is_checkable);
            let default = if checkable {
                Some(e.has_attr("checked"))
            } else if e.is("option") {
                Some(e.has_attr("selected"))
            } else {
                None
            };
            let single_select = e.is("select") && !e.has_attr("multiple");
            d.set_element_state(id, ElementState::DISABLED, disabled);
            if let Some(on) = default
                && !self.forms.dirty_checked.contains(&id)
            {
                d.set_element_state(id, ElementState::CHECKED, on);
            }
            if single_select {
                let opts = options(d, id);
                if !opts.iter().any(|&o| is_checked(d, o))
                    && let Some(&first) = opts.first()
                {
                    d.set_element_state(first, ElementState::CHECKED, true);
                }
            }
        }
    }

    fn control_value(&mut self, element: NodeId) -> Option<String> {
        if html(&self.doc, element, "select") {
            self.form_sync();
            let d = &self.doc;
            return Some(
                options(d, element)
                    .into_iter()
                    .find(|&o| is_checked(d, o))
                    .map(|o| option_value(d, o))
                    .unwrap_or_default(),
            );
        }
        let d = &self.doc;
        if let Some(v) = self.forms.values.get(&element) {
            return Some(v.clone());
        }
        if html(d, element, "textarea") {
            return Some(d.text_content(element));
        }
        let t = input_type(d, element)?;
        Some(
            d.element(element)
                .and_then(|e| e.attr("value"))
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    if t.is_checkable() {
                        "on".into()
                    } else {
                        String::new()
                    }
                }),
        )
    }

    fn set_control_value(&mut self, element: NodeId, value: &str) -> bool {
        self.forms
            .calls
            .push(format!("set_control_value({}, {value})", element.index()));
        if html(&self.doc, element, "select") {
            self.form_sync();
            let mut found = false;
            for o in options(&self.doc, element) {
                let hit = !found && option_value(&self.doc, o) == value;
                found |= hit;
                self.forms.dirty_checked.insert(o);
                self.doc.set_element_state(o, ElementState::CHECKED, hit);
            }
            return true;
        }
        let t = input_type(&self.doc, element);
        if t == Some(InputType::File) {
            return value.is_empty();
        }
        if t.is_none() && !html(&self.doc, element, "textarea") {
            return false;
        }
        self.forms.values.insert(element, value.to_owned());
        self.forms
            .selections
            .insert(element, TextSelection::caret(value.len() as u32));
        true
    }

    fn set_checked(&mut self, element: NodeId, checked: bool) {
        self.forms
            .calls
            .push(format!("set_checked({}, {checked})", element.index()));
        self.form_sync();
        let d = &mut self.doc;
        let mut others = Vec::new();
        if checked {
            if input_type(d, element) == Some(InputType::Radio)
                && let Some(name) = d.element(element).and_then(|e| e.attr("name"))
            {
                let owner = model_form_owner(d, element);
                others = d
                    .descendants(tree_root(d, element))
                    .filter(|&o| {
                        o != element
                            && input_type(d, o) == Some(InputType::Radio)
                            && d.element(o).and_then(|e| e.attr("name")) == Some(name)
                            && model_form_owner(d, o) == owner
                    })
                    .collect();
            } else if html(d, element, "option")
                && let Some(select) = d.ancestors(element).find(|&a| html(d, a, "select"))
                && !has_attr(d, select, "multiple")
            {
                others = options(d, select)
                    .into_iter()
                    .filter(|&o| o != element)
                    .collect();
            }
        }
        for o in others {
            self.forms.dirty_checked.insert(o);
            d.set_element_state(o, ElementState::CHECKED, false);
        }
        self.forms.dirty_checked.insert(element);
        d.set_element_state(element, ElementState::CHECKED, checked);
    }

    fn selection(&mut self, element: NodeId) -> Option<TextSelection> {
        if !is_text_control(&self.doc, element) {
            return None;
        }
        let len = self.control_value(element).unwrap_or_default().len() as u32;
        Some(
            self.forms
                .selections
                .get(&element)
                .copied()
                .unwrap_or(TextSelection::caret(len)),
        )
    }

    fn set_selection(&mut self, element: NodeId, selection: TextSelection) {
        self.forms.calls.push(format!(
            "set_selection({}, {}, {}, {})",
            element.index(),
            selection.start,
            selection.end,
            selection.backward
        ));
        let len = self.control_value(element).unwrap_or_default().len() as u32;
        let end = selection.end.min(len);
        let start = selection.start.min(end);
        self.forms.selections.insert(
            element,
            TextSelection {
                start,
                end,
                backward: selection.backward,
            },
        );
    }

    fn validity(&mut self, element: NodeId) -> Validity {
        self.form_sync();
        let value = self.control_value(element).unwrap_or_default();
        let d = &self.doc;
        let t = input_type(d, element);
        let candidate = (t.is_some_and(|t| {
            !matches!(t, InputType::Hidden | InputType::Reset | InputType::Button)
        }) || html(d, element, "select")
            || html(d, element, "textarea")
            || (html(d, element, "button")
                && d.element(element)
                    .and_then(|e| e.attr("type"))
                    .is_none_or(|t| t.eq_ignore_ascii_case("submit"))))
            && !has_attr(d, element, "disabled")
            && !has_attr(d, element, "readonly");
        let mut flags = ValidityFlags::NONE;
        let mut message = String::new();
        if candidate && has_attr(d, element, "required") {
            let missing = if t.is_some_and(InputType::is_checkable) {
                !is_checked(d, element)
            } else {
                value.is_empty()
            };
            if missing {
                flags = flags | ValidityFlags::VALUE_MISSING;
                message = "Please fill out this field.".into();
            }
        }
        if let Some(m) = self.forms.custom.get(&element) {
            flags = flags | ValidityFlags::CUSTOM_ERROR;
            message = m.clone();
        }
        if !candidate {
            message.clear();
        }
        Validity {
            flags,
            will_validate: candidate,
            message,
        }
    }

    fn set_custom_validity(&mut self, element: NodeId, message: &str) {
        self.forms.calls.push(format!(
            "set_custom_validity({}, {message})",
            element.index()
        ));
        if message.is_empty() {
            self.forms.custom.remove(&element);
        } else {
            self.forms.custom.insert(element, message.to_owned());
        }
    }

    fn show_validation_message(&mut self, element: NodeId) {
        self.forms
            .calls
            .push(format!("show_validation_message({})", element.index()));
    }

    fn form_owner(&mut self, element: NodeId) -> Option<NodeId> {
        model_form_owner(&self.doc, element)
    }

    fn form_elements(&mut self, form: NodeId) -> Vec<NodeId> {
        let d = &self.doc;
        d.descendants(tree_root(d, form))
            .filter(|&n| is_listed(d, n) && model_form_owner(d, n) == Some(form))
            .collect()
    }

    fn form_entries(
        &mut self,
        form: NodeId,
        submitter: Option<NodeId>,
    ) -> Vec<(String, lumen_common::forms::EntryValue)> {
        use lumen_common::forms::EntryValue;
        self.form_sync();
        let mut out = Vec::new();
        for el in self.form_elements(form) {
            let d = &self.doc;
            let Some(name) = d
                .element(el)
                .and_then(|e| e.attr("name"))
                .filter(|n| !n.is_empty())
                .map(str::to_owned)
            else {
                continue;
            };
            if has_attr(d, el, "disabled") {
                continue;
            }
            let t = input_type(d, el);
            if html(d, el, "button") || t.is_some_and(InputType::is_button) {
                if Some(el) == submitter {
                    let v = d.element(el).and_then(|e| e.attr("value")).unwrap_or("");
                    out.push((name, EntryValue::Text(v.to_owned())));
                }
                continue;
            }
            if t.is_some_and(InputType::is_checkable) && !is_checked(d, el) {
                continue;
            }
            if t == Some(InputType::File) {
                match self.forms.files.get(&el).filter(|f| !f.is_empty()) {
                    Some(files) => out.extend(
                        files
                            .iter()
                            .map(|f| (name.clone(), EntryValue::File(Some(f.clone())))),
                    ),
                    None => out.push((name, EntryValue::File(None))),
                }
                continue;
            }
            if html(d, el, "select") {
                for o in options(d, el) {
                    if is_checked(d, o) {
                        out.push((name.clone(), EntryValue::Text(option_value(d, o))));
                    }
                }
                continue;
            }
            if t.is_none() && !html(d, el, "textarea") {
                continue;
            }
            let v = self.control_value(el).unwrap_or_default();
            out.push((name, EntryValue::Text(v)));
        }
        out
    }

    fn selected_files(&mut self, element: NodeId) -> Vec<lumen_common::forms::SelectedFile> {
        self.forms.files.get(&element).cloned().unwrap_or_default()
    }

    fn set_selected_files(
        &mut self,
        element: NodeId,
        files: Vec<lumen_common::forms::SelectedFile>,
    ) {
        self.forms.calls.push(format!(
            "set_selected_files({}, {})",
            element.index(),
            files.len()
        ));
        self.forms.files.insert(element, files);
    }

    fn open_file_chooser(&mut self, element: NodeId) -> bool {
        self.forms
            .calls
            .push(format!("open_file_chooser({})", element.index()));
        true
    }

    fn submit_form(&mut self, form: NodeId, submitter: Option<NodeId>) {
        self.forms.calls.push(format!(
            "submit_form({}, {:?})",
            form.index(),
            submitter.map(NodeId::index)
        ));
    }

    fn reset_form(&mut self, form: NodeId) {
        self.forms
            .calls
            .push(format!("reset_form({})", form.index()));
        for el in self.form_elements(form) {
            self.forms.values.remove(&el);
            self.forms.selections.remove(&el);
            self.forms.dirty_checked.remove(&el);
        }
    }

    fn clipboard_text(&self) -> Option<String> {
        self.forms.clipboard.clone()
    }
}

#[derive(Debug)]
struct Sheet;

impl Stylesheet for Sheet {
    fn origin(&self) -> StyleOrigin {
        StyleOrigin::Author
    }
    fn imports(&self) -> Vec<StyleImport> {
        Vec::new()
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// Selectors: comma lists of `tag`, `#id`, `.class`, `tag.class`, `*`.
#[derive(Default)]
pub struct TestStyle {
    pub selects: AtomicUsize,
}

fn compound_matches(doc: &Document, el: NodeId, sel: &str) -> Result<bool> {
    let Some(e) = doc.element(el) else {
        return Ok(false);
    };
    let sel = sel.trim();
    // `[name]`, `a[name]`: the engine's own queries.
    if let Some((before, name)) = sel.strip_suffix(']').and_then(|s| s.split_once('['))
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        let before = if before.is_empty() { "*" } else { before };
        return Ok(compound_matches(doc, el, before)? && e.attr(name).is_some());
    }
    if sel.is_empty() || sel.contains(|c: char| c.is_whitespace() || "[]>+~:!".contains(c)) {
        return Err(Error::Syntax(sel.to_owned()));
    }
    if sel == "*" {
        return Ok(true);
    }
    let mut rest = sel;
    let tag_end = rest.find(['#', '.']).unwrap_or(rest.len());
    let tag = &rest[..tag_end];
    if !tag.is_empty() && tag != e.name {
        return Ok(false);
    }
    rest = &rest[tag_end..];
    while !rest.is_empty() {
        let kind = rest.as_bytes()[0];
        let end = rest[1..].find(['#', '.']).map_or(rest.len(), |i| i + 1);
        let name = &rest[1..end];
        let ok = if kind == b'#' {
            e.id() == Some(name)
        } else {
            e.has_class(name)
        };
        if !ok {
            return Ok(false);
        }
        rest = &rest[end..];
    }
    Ok(true)
}

impl StyleEngine for TestStyle {
    fn parse_color(&self, text: &str, current: Color) -> Option<(Color, Option<ColorOrigin>)> {
        lumen_css::CssEngine::new().parse_color(text, current)
    }

    fn nested_style(
        &self,
        blocks: &[&str],
        media: &MediaContext,
        text: &dyn TextSystem,
    ) -> Option<Arc<ComputedStyle>> {
        lumen_css::CssEngine::new().nested_style(blocks, media, text)
    }

    fn cssom_parse(
        &self,
        text: &str,
        quirks: bool,
        descriptors: bool,
    ) -> Vec<lumen_common::style::CssDecl> {
        lumen_css::cssom::parse_block(text, quirks, descriptors)
    }

    fn cssom_expand(
        &self,
        name: &str,
        value: &str,
        quirks: bool,
        descriptors: bool,
    ) -> Option<Vec<(String, String)>> {
        lumen_css::cssom::expand(name, value, quirks, descriptors)
    }

    fn cssom_serialize(&self, decls: &[lumen_common::style::CssDecl]) -> String {
        lumen_css::cssom::serialize(decls)
    }

    fn cssom_value(&self, decls: &[lumen_common::style::CssDecl], name: &str) -> (String, bool) {
        lumen_css::cssom::value(decls, name)
    }

    fn parse_stylesheet(
        &self,
        _css: &str,
        _base_url: &Url,
        _media: &[&str],
    ) -> Arc<dyn Stylesheet> {
        Arc::new(Sheet)
    }

    fn compute_styles(&self, input: &StyleInput<'_>) -> StyleMap {
        fakes::simple_styles(input.document, |_, _, _| {})
    }

    fn select(
        &self,
        doc: &Document,
        scope: NodeId,
        selectors: &str,
        first_only: bool,
    ) -> Result<Vec<NodeId>> {
        self.selects.fetch_add(1, Ordering::SeqCst);
        let mut out = Vec::new();
        for id in doc.descendants(scope) {
            if self.matches(doc, id, selectors)? {
                out.push(id);
                if first_only {
                    break;
                }
            }
        }
        if out.is_empty() {
            // Validate even when nothing matched.
            for s in selectors.split(',') {
                compound_matches(doc, scope, s)?;
            }
        }
        Ok(out)
    }

    fn matches(&self, doc: &Document, element: NodeId, selectors: &str) -> Result<bool> {
        let mut any = false;
        for s in selectors.split(',') {
            any |= compound_matches(doc, element, s)?;
        }
        Ok(any)
    }

    /// Only `(min-width: Npx)` / `(max-width: Npx)`.
    fn media_matches(&self, query: &str, media: &MediaContext) -> Result<bool> {
        let q = query.trim().trim_start_matches('(').trim_end_matches(')');
        let Some((feature, value)) = q.split_once(':') else {
            return Ok(false);
        };
        let px: f32 = value
            .trim()
            .trim_end_matches("px")
            .parse()
            .unwrap_or(f32::NAN);
        Ok(match feature.trim() {
            "min-width" => media.viewport.width >= px,
            "max-width" => media.viewport.width <= px,
            "prefers-color-scheme" => {
                let dark = media.color_scheme == lumen_common::style::ColorScheme::Dark;
                dark == (value.trim() == "dark")
            }
            _ => false,
        })
    }
}

/// `parse_fragment` for `<tag attr="v">…</tag>`, void tags and text (no
/// entities); `serialize` the inverse.
pub struct TestHtml;

const VOID: &[&str] = &["br", "img", "input", "hr", "meta", "link"];

impl HtmlParser for TestHtml {
    fn parse(
        &self,
        _bytes: &[u8],
        _charset_hint: Option<&str>,
        url: &Url,
        _scripting: bool,
    ) -> Document {
        Document::new(url.clone())
    }

    fn parse_fragment(&self, doc: &mut Document, _context: NodeId, html: &str) -> Vec<NodeId> {
        let mut top = Vec::new();
        let mut stack: Vec<NodeId> = Vec::new();
        let mut rest = html;
        while !rest.is_empty() {
            if let Some(after) = rest.strip_prefix("</") {
                let end = after.find('>').unwrap_or(after.len());
                stack.pop();
                rest = &after[(end + 1).min(after.len())..];
            } else if let Some(after) = rest.strip_prefix('<') {
                let end = after.find('>').unwrap_or(after.len());
                let tag = after[..end].trim_end_matches('/');
                let mut parts = tag.splitn(2, char::is_whitespace);
                let name = parts.next().unwrap_or("").to_ascii_lowercase();
                let mut attrs = Vec::new();
                let mut a = parts.next().unwrap_or("").trim();
                while !a.is_empty() {
                    let eq = a.find('=').unwrap_or(a.len());
                    let key = a[..eq].trim().to_ascii_lowercase();
                    a = a[eq..].trim_start_matches('=');
                    let value = if let Some(q) = a.strip_prefix('"') {
                        let close = q.find('"').unwrap_or(q.len());
                        a = q[(close + 1).min(q.len())..].trim_start();
                        q[..close].to_owned()
                    } else {
                        let close = a.find(char::is_whitespace).unwrap_or(a.len());
                        let v = a[..close].to_owned();
                        a = a[close..].trim_start();
                        v
                    };
                    if !key.is_empty() {
                        attrs.push(Attribute::new(key, value));
                    }
                }
                let id = doc.create_element(name.clone(), attrs);
                match stack.last() {
                    Some(&p) => doc.append_child(p, id),
                    None => top.push(id),
                }
                let id = if name == "template" {
                    doc.template_content(id)
                } else {
                    id
                };
                if !VOID.contains(&name.as_str()) {
                    stack.push(id);
                }
                rest = &after[(end + 1).min(after.len())..];
            } else {
                let end = rest.find('<').unwrap_or(rest.len());
                let text = &rest[..end];
                match stack.last() {
                    Some(&p) => {
                        doc.append_text(p, text);
                    }
                    None => top.push(doc.create_text(text)),
                }
                rest = &rest[end..];
            }
        }
        top
    }

    fn serialize(&self, doc: &Document, node: NodeId, include_node: bool) -> String {
        fn ser(doc: &Document, n: NodeId, out: &mut String) {
            match &doc.node(n).data {
                NodeData::Element(e) => {
                    out.push('<');
                    out.push_str(&e.name);
                    for a in &e.attrs {
                        out.push_str(&format!(" {}=\"{}\"", a.name, a.value));
                    }
                    out.push('>');
                    if VOID.contains(&e.name.as_str()) {
                        return;
                    }
                    for c in doc.children(doc.existing_template_content(n).unwrap_or(n)) {
                        ser(doc, c, out);
                    }
                    out.push_str(&format!("</{}>", e.name));
                }
                NodeData::Text(t) => out.push_str(t),
                NodeData::Comment(c) => out.push_str(&format!("<!--{c}-->")),
                _ => {}
            }
        }
        let mut out = String::new();
        if include_node {
            ser(doc, node, &mut out);
        } else {
            for c in doc.children(doc.existing_template_content(node).unwrap_or(node)) {
                ser(doc, c, &mut out);
            }
        }
        out
    }
}

/// Records whole requests (method, headers, credentials) and delegates to a
/// [`MapFetcher`]; panics on requests for `/panic`.
pub struct Recorder {
    pub inner: MapFetcher,
    pub seen: Mutex<Vec<Request>>,
}

impl Recorder {
    pub fn new(inner: MapFetcher) -> Recorder {
        Recorder {
            inner,
            seen: Mutex::new(Vec::new()),
        }
    }

    pub fn requests(&self) -> Vec<Request> {
        self.seen.lock().unwrap().clone()
    }
}

impl Fetcher for Recorder {
    fn fetch(&self, request: &Request) -> Result<Response> {
        self.seen.lock().unwrap().push(request.clone());
        assert!(request.url.path() != "/panic", "a broken fetcher");
        self.inner.fetch(request)
    }

    fn register_blob(&self, url: &Url, content_type: &str, bytes: Vec<u8>) {
        self.inner.register_blob(url, content_type, bytes);
    }

    fn revoke_blob(&self, url: &Url) {
        self.inner.revoke_blob(url);
    }
}

struct NoLayout;

impl LayoutEngine for NoLayout {
    fn layout(&self, _input: &LayoutInput<'_>) -> LayoutTree {
        LayoutTree::default()
    }
}

struct NoDisplay;

impl DisplayListBuilder for NoDisplay {
    fn build(&self, _tree: &LayoutTree) -> DisplayList {
        DisplayList::default()
    }
}

/// The browser's, whose pockets debug builds check.
#[global_allocator]
static ALLOCATOR: lumen_memory::Allocator = lumen_memory::Allocator;

/// A page's thread has a pocket, unless `LUMEN_NO_POCKETS` is set.
pub fn pocket() -> lumen_memory::Expendable {
    static START: std::sync::Once = std::sync::Once::new();
    START.call_once(|| {
        if std::env::var_os("LUMEN_NO_POCKETS").is_none() {
            lumen_memory::start_pockets();
        }
    });
    lumen_memory::expendable()
}

pub struct Fixture {
    pub host: Rc<RefCell<TestHost>>,
    pub ctx: Box<dyn ScriptContext>,
    pub style: Arc<TestStyle>,
    pub fetcher: Arc<Recorder>,
    pub canvas: Arc<TestCanvas>,
    pub services: EngineServices,
    /// (Last: what is dropped before it may still go there.)
    pub pocket: lumen_memory::Expendable,
}

impl Fixture {
    pub fn run(&mut self, js: &str) {
        let url = Url::parse(DOC_URL).unwrap();
        self.ctx.run_classic(js, &url, None);
    }

    /// Gives page script `hidden(object)`, the keys of the state the browser
    /// keeps on it: Rust must hold out even against a page that has them.
    pub fn reveal_state(&mut self) {
        self.ctx.run_classic(
            "globalThis.hidden = o => Object.getOwnPropertySymbols(o, 'lumen.own');",
            &Url::parse("lumen:test").unwrap(),
            None,
        );
    }

    /// Evaluate `expr` and return it as a string (via `console.log`).
    pub fn eval(&mut self, expr: &str) -> String {
        self.eval_as(DOC_URL, expr)
    }

    /// The node behind the wrapper `expr` names, as only the browser's own
    /// scripts see it.
    pub fn node_id(&mut self, expr: &str) -> usize {
        let id = "s => String(s) === 'Symbol(lumen.id)'";
        self.eval_as(
            "lumen:test",
            &format!("(o => o[Object.getOwnPropertySymbols(o, 'lumen.own').find({id})])({expr})"),
        )
        .parse()
        .unwrap()
    }

    fn eval_as(&mut self, url: &str, expr: &str) -> String {
        let before = self.host.borrow().events.len();
        self.ctx.run_classic(
            &format!("console.log(String({expr}))"),
            &Url::parse(url).unwrap(),
            None,
        );
        let host = self.host.borrow();
        host.events[before..]
            .iter()
            .find_map(|e| match e {
                EngineEvent::Console(m) if m.level == ConsoleLevel::Log => Some(m.text.clone()),
                EngineEvent::Console(m) => panic!("evaluating {expr}: {}", m.text),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no output for {expr}: {:?}", &host.events[before..]))
    }

    pub fn errors(&self) -> Vec<String> {
        self.host
            .borrow()
            .console()
            .into_iter()
            .filter(|(l, _)| *l == ConsoleLevel::Error)
            .map(|(_, t)| t)
            .collect()
    }

    /// What the page engine does with violations: events (and the console).
    pub fn report_violations(&mut self) {
        let csp = self.host.borrow().document().csp.clone();
        for violation in csp.map(|csp| csp.take().1).unwrap_or_default() {
            self.ctx.security_violation(&violation);
        }
    }

    /// Run the page's pending tasks repeatedly for `timeout` (worker threads
    /// deliver their events to `run_pending`), returning early once `done`.
    pub fn pump_until(&mut self, timeout: Duration, done: impl Fn(&Fixture) -> bool) -> bool {
        let end = Instant::now() + timeout;
        loop {
            self.ctx.run_pending(Instant::now());
            self.report_violations();
            if done(self) {
                return true;
            }
            if Instant::now() >= end {
                return false;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

/// In-memory canvas service for script API tests: surfaces are straight
/// RGBA8 buffers, `dispatch` only records the batch (the rasterizer itself is
/// covered by `lumen-paint` tests).
#[derive(Default)]
pub struct TestCanvas {
    pub model: Mutex<CanvasModel>,
}

#[derive(Default)]
pub struct CanvasModel {
    pub surfaces: HashMap<u32, TestSurface>,
    pub next: u32,
    pub revision: u64,
    /// (handle, byte length, string table) per flush.
    pub dispatches: Vec<(u32, usize, Vec<String>)>,
}

pub struct TestSurface {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
    pub revision: u64,
    pub alpha: bool,
    pub tainted: bool,
    pub shown: u64,
}

impl TestCanvas {
    fn lock(&self) -> std::sync::MutexGuard<'_, CanvasModel> {
        self.model.lock().unwrap()
    }

    fn create_surface(m: &mut CanvasModel, width: u32, height: u32, alpha: bool) -> Option<u32> {
        if width == 0 || height == 0 {
            return None;
        }
        m.next += 1;
        m.revision += 1;
        let mut pixels = vec![0u8; width as usize * height as usize * 4];
        if !alpha {
            for px in pixels.chunks_exact_mut(4) {
                px[3] = 255;
            }
        }
        let revision = m.revision;
        let handle = m.next;
        m.surfaces.insert(
            handle,
            TestSurface {
                width,
                height,
                pixels,
                revision,
                alpha,
                tainted: false,
                shown: 0,
            },
        );
        Some(handle)
    }
}

impl CanvasService for TestCanvas {
    fn create(&self, width: u32, height: u32, alpha: bool) -> Option<u32> {
        Self::create_surface(&mut self.lock(), width, height, alpha)
    }

    fn reset(&self, handle: u32, width: u32, height: u32, alpha: bool) {
        let mut m = self.lock();
        m.surfaces.remove(&handle);
        m.revision += 1;
        let revision = m.revision;
        if width > 0 && height > 0 {
            let mut pixels = vec![0u8; width as usize * height as usize * 4];
            if !alpha {
                for px in pixels.chunks_exact_mut(4) {
                    px[3] = 255;
                }
            }
            m.surfaces.insert(
                handle,
                TestSurface {
                    width,
                    height,
                    pixels,
                    revision,
                    alpha,
                    tainted: false,
                    shown: 0,
                },
            );
        }
    }

    fn release(&self, handle: u32) {
        self.lock().surfaces.remove(&handle);
    }

    fn copy(&self, handle: u32) -> Option<u32> {
        let (width, height, alpha, tainted, pixels) = {
            let m = self.lock();
            let s = m.surfaces.get(&handle)?;
            (s.width, s.height, s.alpha, s.tainted, s.pixels.clone())
        };
        let mut m = self.lock();
        let copy = Self::create_surface(&mut m, width, height, alpha)?;
        if let Some(s) = m.surfaces.get_mut(&copy) {
            s.pixels = pixels;
            s.tainted = tainted;
        }
        Some(copy)
    }

    fn bitmap_from_pixels(
        &self,
        width: u32,
        height: u32,
        mut pixels: Vec<u8>,
        premultiplied: bool,
    ) -> Option<u32> {
        if premultiplied {
            for px in pixels.chunks_exact_mut(4) {
                let a = u32::from(px[3]);
                if a > 0 && a < 255 {
                    for c in &mut px[..3] {
                        *c = ((u32::from(*c) * 255 + a / 2) / a).min(255) as u8;
                    }
                }
            }
        }
        let mut m = self.lock();
        let handle = Self::create_surface(&mut m, width, height, true)?;
        if let Some(s) = m.surfaces.get_mut(&handle) {
            let need = width as usize * height as usize * 4;
            if pixels.len() >= need {
                s.pixels.copy_from_slice(&pixels[..need]);
            }
        }
        Some(handle)
    }

    fn dispatch(
        &self,
        handle: u32,
        ops: &[u8],
        strings: &[String],
        _text: &dyn TextSystem,
        _sources: &mut dyn CanvasSources,
    ) -> bool {
        let mut m = self.lock();
        m.dispatches.push((handle, ops.len(), strings.to_vec()));
        m.revision += 1;
        let revision = m.revision;
        if let Some(s) = m.surfaces.get_mut(&handle) {
            s.revision = revision;
            true
        } else {
            false
        }
    }

    fn taint(&self, handle: u32) {
        if let Some(s) = self.lock().surfaces.get_mut(&handle) {
            s.tainted = true;
        }
    }

    fn origin_clean(&self, handle: u32) -> bool {
        self.lock().surfaces.get(&handle).is_none_or(|s| !s.tainted)
    }

    fn snapshot(&self, handle: u32) -> Option<CanvasImage> {
        let m = self.lock();
        let s = m.surfaces.get(&handle)?;
        Some(CanvasImage {
            width: s.width,
            height: s.height,
            pixels: s.pixels.clone(),
            origin_clean: !s.tainted,
        })
    }

    fn compose(&self, handle: u32, _room: Vec<u8>) -> Option<CanvasImage> {
        self.pass_over(handle);
        self.snapshot(handle)
    }

    fn is_still(&self, _handle: u32, _size: (u32, u32), _pixels: &[u8]) -> bool {
        false
    }

    fn pass_over(&self, handle: u32) {
        if let Some(s) = self.lock().surfaces.get_mut(&handle) {
            s.shown = s.revision;
        }
    }

    fn shown(&self, handle: u32) -> u64 {
        self.lock().surfaces.get(&handle).map_or(0, |s| s.shown)
    }

    fn write(&self, handle: u32, write: &mut dyn FnMut(&mut [u8])) -> u64 {
        let mut m = self.lock();
        m.revision += 1;
        let revision = m.revision;
        let Some(s) = m.surfaces.get_mut(&handle) else {
            return 0;
        };
        // (This store keeps straight alpha.)
        write(&mut s.pixels);
        for px in s.pixels.chunks_exact_mut(4) {
            let a = u32::from(px[3]);
            if a > 0 && a < 255 {
                for c in &mut px[..3] {
                    *c = ((u32::from(*c) * 255 + a / 2) / a).min(255) as u8;
                }
            }
        }
        s.revision = revision;
        revision
    }

    fn image_data(&self, handle: u32) -> Option<CanvasImage> {
        self.snapshot(handle)
    }

    fn put_image_data(&self, handle: u32, x: i32, y: i32, width: u32, height: u32, pixels: &[u8]) {
        let mut m = self.lock();
        let Some(s) = m.surfaces.get_mut(&handle) else {
            return;
        };
        let (w, h) = (s.width as i32, s.height as i32);
        for row in 0..height as i32 {
            let py = y + row;
            if py < 0 || py >= h {
                continue;
            }
            for col in 0..width as i32 {
                let px = x + col;
                if px < 0 || px >= w {
                    continue;
                }
                let si = (row as usize * width as usize + col as usize) * 4;
                if si + 4 > pixels.len() {
                    continue;
                }
                let di = (py as usize * s.width as usize + px as usize) * 4;
                s.pixels[di..di + 4].copy_from_slice(&pixels[si..si + 4]);
            }
        }
        m.revision += 1;
        let revision = m.revision;
        if let Some(s) = m.surfaces.get_mut(&handle) {
            s.revision = revision;
        }
    }

    fn region(&self, handle: u32, x: i32, y: i32, width: u32, height: u32) -> Option<Vec<u8>> {
        let image = self.snapshot(handle)?;
        let at = |x: i32, y: i32| {
            let inside =
                (0..image.width as i32).contains(&x) && (0..image.height as i32).contains(&y);
            let i = (y * image.width as i32 + x) as usize * 4;
            if inside {
                image.pixels[i..i + 4].try_into().unwrap()
            } else {
                [0; 4]
            }
        };
        let rows = (0..height as i32).flat_map(|r| (0..width as i32).map(move |c| (c, r)));
        Some(rows.flat_map(|(c, r)| at(x + c, y + r)).collect())
    }

    fn encode(&self, handle: u32, format: PictureFormat, _: Option<f32>) -> Option<Vec<u8>> {
        let start: &[u8] = match format {
            PictureFormat::Png => b"\x89PNG\r\n\x1a\n",
            PictureFormat::Jpeg => b"\xff\xd8\xff",
            PictureFormat::WebP => b"RIFF",
        };
        let known = self.lock().surfaces.contains_key(&handle);
        known.then(|| start.to_vec())
    }

    fn revision(&self, handle: u32) -> u64 {
        self.lock().surfaces.get(&handle).map_or(0, |s| s.revision)
    }

    fn size(&self, handle: u32) -> Option<(u32, u32)> {
        self.lock()
            .surfaces
            .get(&handle)
            .map(|s| (s.width, s.height))
    }

    fn byte_size(&self, handle: u32) -> usize {
        self.lock()
            .surfaces
            .get(&handle)
            .map_or(0, |s| s.pixels.len())
    }

    fn measure_text(
        &self,
        font: &str,
        text: &str,
        place: TextPlace,
        text_system: &dyn TextSystem,
    ) -> [f32; 12] {
        PaintCanvas::new().measure_text(font, text, place, text_system)
    }

    fn hit_test(&self, _path: &[u8], _spec: &HitTest) -> bool {
        false
    }
}

pub fn services(style: Arc<TestStyle>, fetcher: Arc<Recorder>) -> EngineServices {
    EngineServices {
        fetcher,
        html: Arc::new(TestHtml),
        style,
        text: Arc::new(FixedWidthText),
        layout: Arc::new(NoLayout),
        display: Arc::new(NoDisplay),
        images: Arc::new(SolidImageDecoder {
            width: 1,
            height: 1,
        }),
        script: None,
        media: Arc::new(lumen_common::fakes::NoMedia),
        canvas: Arc::new(TestCanvas::default()),
        visited: Arc::new(NoVisitedLinks),
        prefs: Arc::default(),
    }
}

pub fn fixture_with(engine: &ScriptEngine, doc: Document, fetcher: MapFetcher) -> Fixture {
    let host = Rc::new(RefCell::new(TestHost::new(doc)));
    let style = Arc::new(TestStyle::default());
    let fetcher = Arc::new(Recorder::new(fetcher));
    let canvas = Arc::new(TestCanvas::default());
    let services = EngineServices {
        canvas: canvas.clone(),
        ..services(style.clone(), fetcher.clone())
    };
    let ctx = engine.create_context(host.clone(), &services);
    Fixture {
        host,
        ctx,
        style,
        fetcher,
        canvas,
        services: services.clone(),
        pocket: pocket(),
    }
}

pub fn fixture() -> Fixture {
    fixture_with(&ScriptEngine::new(), doc(), MapFetcher::new())
}

/// [`fixture`] whose host backs element canvases with real surfaces (as the
/// page does) instead of returning no bitmap.
pub fn fixture_canvas() -> Fixture {
    let fixture = fixture();
    let canvas = fixture.canvas.clone();
    fixture.host.borrow_mut().canvas = Some(canvas);
    fixture
}

/// [`fixture`] that draws and measures with the real painter and fonts (on
/// an `OffscreenCanvas`; elements have no bitmap).
pub fn fixture_painting() -> Fixture {
    let mut f = fixture();
    f.services.canvas = Arc::new(PaintCanvas::new());
    f.services.text = Arc::new(lumen_text::LumenTextSystem::new());
    f.ctx = ScriptEngine::new().create_context(f.host.clone(), &f.services);
    f
}

/// [`fixture`] whose host offers a waker like the shell's, so worker-originated
/// repaint notifications can be observed (`host.wake_count()`).
pub fn fixture_waking() -> Fixture {
    let host = Rc::new(RefCell::new(TestHost::new_waking(doc())));
    let style = Arc::new(TestStyle::default());
    let fetcher = Arc::new(Recorder::new(MapFetcher::new()));
    let canvas = Arc::new(TestCanvas::default());
    host.borrow_mut().canvas = Some(canvas.clone());
    let services = EngineServices {
        canvas: canvas.clone(),
        ..services(style.clone(), fetcher.clone())
    };
    let ctx = ScriptEngine::new().create_context(host.clone(), &services);
    Fixture {
        host,
        ctx,
        style,
        fetcher,
        canvas,
        services: services.clone(),
        pocket: pocket(),
    }
}

/// [`fixture`] whose services carry `prefs` (the test may change them live).
pub fn fixture_prefs(prefs: Arc<lumen_common::prefs::EnginePrefs>) -> Fixture {
    let host = Rc::new(RefCell::new(TestHost::new(doc())));
    let style = Arc::new(TestStyle::default());
    let fetcher = Arc::new(Recorder::new(MapFetcher::new()));
    let canvas = Arc::new(TestCanvas::default());
    let services = EngineServices {
        prefs,
        canvas: canvas.clone(),
        ..services(style.clone(), fetcher.clone())
    };
    let ctx = ScriptEngine::new().create_context(host.clone(), &services);
    Fixture {
        host,
        ctx,
        style,
        fetcher,
        canvas,
        services: services.clone(),
        pocket: pocket(),
    }
}

// --- media fake ------------------------------------------------------------------

/// One scripted media player: tests push `PlayerEvent`s into it and read the
/// calls it received.
pub struct FakePlayerState {
    pub events: Mutex<std::collections::VecDeque<PlayerEvent>>,
    pub current: Mutex<f64>,
    pub duration: Mutex<f64>,
    pub buffered: Mutex<Vec<(f64, f64)>>,
    pub video_size: Mutex<Option<(u32, u32)>>,
    pub has_audio: AtomicBool,
    pub playing: AtomicBool,
    pub muted: AtomicBool,
    pub volume: Mutex<f64>,
    pub active: AtomicBool,
    pub calls: Mutex<Vec<String>>,
    pub appended: Mutex<Vec<Vec<u8>>>,
    pub source_buffers: Mutex<Vec<(u32, String)>>,
    pub next_sb: AtomicU32,
    /// 0: succeed, 1: `QuotaExceeded`, 2: `Decode`.
    pub fail_append: AtomicU8,
    pub timestamp_offset: Mutex<f64>,
    /// `setMediaKeys()`.
    pub keys: Mutex<Option<Arc<ContentKeys>>>,
}

impl Default for FakePlayerState {
    fn default() -> Self {
        FakePlayerState {
            events: Mutex::new(std::collections::VecDeque::new()),
            current: Mutex::new(0.0),
            duration: Mutex::new(f64::NAN),
            buffered: Mutex::new(Vec::new()),
            video_size: Mutex::new(None),
            has_audio: AtomicBool::new(true),
            playing: AtomicBool::new(false),
            muted: AtomicBool::new(false),
            volume: Mutex::new(1.0),
            active: AtomicBool::new(false),
            calls: Mutex::new(Vec::new()),
            appended: Mutex::new(Vec::new()),
            source_buffers: Mutex::new(Vec::new()),
            next_sb: AtomicU32::new(1),
            fail_append: AtomicU8::new(0),
            timestamp_offset: Mutex::new(0.0),
            keys: Mutex::default(),
        }
    }
}

impl FakePlayerState {
    pub fn push(&self, event: PlayerEvent) {
        self.events.lock().unwrap().push_back(event);
    }
    pub fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

struct FakePlayer {
    state: Arc<FakePlayerState>,
    surface: VideoSurfaceRef,
}

impl MediaPlayer for FakePlayer {
    fn surface(&self) -> VideoSurfaceRef {
        self.surface.clone()
    }
    fn play(&mut self) {
        self.state.calls.lock().unwrap().push("play".into());
        self.state.playing.store(true, Ordering::SeqCst);
        self.state.active.store(true, Ordering::SeqCst);
    }
    fn pause(&mut self) {
        self.state.calls.lock().unwrap().push("pause".into());
        self.state.playing.store(false, Ordering::SeqCst);
        self.state.active.store(false, Ordering::SeqCst);
    }
    fn seek(&mut self, seconds: f64) {
        self.state
            .calls
            .lock()
            .unwrap()
            .push(format!("seek {seconds}"));
        *self.state.current.lock().unwrap() = seconds;
    }
    fn set_volume(&mut self, volume: f64, muted: bool) {
        *self.state.volume.lock().unwrap() = volume;
        self.state.muted.store(muted, Ordering::SeqCst);
    }
    fn set_rate(&mut self, rate: f64) {
        self.state
            .calls
            .lock()
            .unwrap()
            .push(format!("rate {rate}"));
    }
    fn current_time(&self) -> f64 {
        *self.state.current.lock().unwrap()
    }
    fn state(&self) -> PlayerState {
        PlayerState {
            current_time: *self.state.current.lock().unwrap(),
            duration: *self.state.duration.lock().unwrap(),
            buffered: self.state.buffered.lock().unwrap().clone(),
            video_size: *self.state.video_size.lock().unwrap(),
            has_audio: self.state.has_audio.load(Ordering::SeqCst),
            frames_decoded: 10,
            frames_dropped: 1,
            frames_presented: 9,
            audio_bytes_decoded: 3000,
            video_bytes_decoded: 90000,
        }
    }
    fn take_events(&mut self) -> Vec<PlayerEvent> {
        self.state.events.lock().unwrap().drain(..).collect()
    }
    fn active(&self) -> bool {
        self.state.active.load(Ordering::SeqCst) || !self.state.events.lock().unwrap().is_empty()
    }
    fn audible(&self) -> bool {
        self.state.playing.load(Ordering::SeqCst)
            && self.state.has_audio.load(Ordering::SeqCst)
            && !self.state.muted.load(Ordering::SeqCst)
            && *self.state.volume.lock().unwrap() > 0.0
    }
    fn add_source_buffer(&mut self, mime: &str) -> Option<u32> {
        let id = self.state.next_sb.fetch_add(1, Ordering::SeqCst);
        self.state
            .source_buffers
            .lock()
            .unwrap()
            .push((id, mime.to_owned()));
        Some(id)
    }
    fn append(&mut self, _sb: u32, bytes: &[u8]) -> Result<AppendResult, AppendError> {
        match self.state.fail_append.load(Ordering::SeqCst) {
            1 => return Err(AppendError::QuotaExceeded),
            2 => return Err(AppendError::Decode("bad segment".into())),
            _ => {}
        }
        self.state.appended.lock().unwrap().push(bytes.to_vec());
        Ok(AppendResult {
            init_segment: bytes.starts_with(b"init"),
            duration: None,
            buffered: self.state.buffered.lock().unwrap().clone(),
            timestamp_offset: *self.state.timestamp_offset.lock().unwrap(),
            in_segment: bytes.ends_with(b"half"),
        })
    }
    fn remove(&mut self, _sb: u32, start: f64, end: f64) -> Vec<(f64, f64)> {
        let mut old = self.state.buffered.lock().unwrap();
        let mut out = Vec::new();
        for (s, e) in old.drain(..) {
            if e <= start || s >= end {
                out.push((s, e));
            } else {
                if s < start {
                    out.push((s, start));
                }
                if e > end {
                    out.push((end, e));
                }
            }
        }
        *old = out;
        old.clone()
    }
    fn reset_parser(&mut self, _sb: u32) {
        self.state.calls.lock().unwrap().push("abort".into());
    }
    fn set_timestamp_offset(&mut self, _sb: u32, offset: f64) {
        *self.state.timestamp_offset.lock().unwrap() = offset;
    }
    fn set_sequence(&mut self, _sb: u32, on: bool) {
        self.state
            .calls
            .lock()
            .unwrap()
            .push(format!("sequence {on}"));
    }
    fn set_append_window(&mut self, _sb: u32, _start: f64, _end: f64) {}
    fn change_type(&mut self, _sb: u32, mime: &str) -> bool {
        !mime.contains("webm")
    }
    fn buffered(&self, _sb: u32) -> Vec<(f64, f64)> {
        self.state.buffered.lock().unwrap().clone()
    }
    fn set_duration(&mut self, seconds: f64) {
        *self.state.duration.lock().unwrap() = seconds;
    }
    fn end_of_stream(&mut self) {
        self.state.push(PlayerEvent::Ended);
    }
    fn set_keys(&mut self, keys: Option<Arc<ContentKeys>>) {
        *self.state.keys.lock().unwrap() = keys;
    }
}

/// A `MediaService` that records requests and lets tests script every
/// player's events. Configuration:
/// `FakeMedia::new()` then `auto(events)`, `video_size((w, h))`.
pub struct FakeMedia {
    pub players: Mutex<Vec<Arc<FakePlayerState>>>,
    /// `Some(request)` for a progressive player, `None` for MSE.
    pub requests: Mutex<Vec<Option<Request>>>,
    pub auto: Mutex<Vec<PlayerEvent>>,
    pub size: Mutex<Option<(u32, u32)>>,
    pub created: Mutex<Vec<String>>,
    /// More codecs for Media Source Extensions.
    pub codecs: Mutex<Vec<&'static str>>,
}

impl FakeMedia {
    pub fn new() -> Arc<FakeMedia> {
        Arc::new(FakeMedia {
            players: Mutex::new(Vec::new()),
            requests: Mutex::new(Vec::new()),
            auto: Mutex::new(Vec::new()),
            size: Mutex::new(None),
            created: Mutex::new(Vec::new()),
            codecs: Mutex::default(),
        })
    }

    /// Events queued into every player at creation, in order.
    pub fn auto(&self, events: Vec<PlayerEvent>) {
        *self.auto.lock().unwrap() = events;
    }

    pub fn video_size(&self, size: (u32, u32)) {
        *self.size.lock().unwrap() = Some(size);
    }

    pub fn player(&self, index: usize) -> Arc<FakePlayerState> {
        self.players.lock().unwrap()[index].clone()
    }

    pub fn request(&self, index: usize) -> Option<Request> {
        self.requests.lock().unwrap()[index].clone()
    }

    pub fn count(&self) -> usize {
        self.players.lock().unwrap().len()
    }
}

impl MediaService for FakeMedia {
    fn can_play_type(&self, mime: &str) -> CanPlay {
        let m = mime.to_ascii_lowercase();
        if m.contains("webm")
            || m.contains("vp9")
            || m.contains("vp09")
            || m.contains("av01")
            || m.contains("opus")
            || m.contains("ogg")
        {
            CanPlay::No
        } else if m.contains("avc1.64001f") || m.contains("mp4a.40.2") || m == "audio/mpeg" {
            CanPlay::Probably
        } else if m.contains("avc1") || m.contains("mp4a") || m.contains("mp4") {
            CanPlay::Maybe
        } else {
            CanPlay::No
        }
    }

    fn is_type_supported(&self, mime: &str) -> bool {
        let named = mime.split_once("codecs=\"").map_or("", |(_, rest)| rest);
        let mut named = named.trim_end_matches('"').split(',');
        let more = self.codecs.lock().unwrap();
        named.all(|codec| more.contains(&codec)) || self.can_play_type(mime) != CanPlay::No
    }

    fn create_player(
        &self,
        source: PlayerSource,
        video: bool,
    ) -> Result<Box<dyn MediaPlayer>, Error> {
        let request = match source {
            PlayerSource::Url { request, .. } => Some(request),
            PlayerSource::MediaSource | PlayerSource::Stream => None,
        };
        let state = Arc::new(FakePlayerState::default());
        *state.video_size.lock().unwrap() = if video {
            *self.size.lock().unwrap()
        } else {
            None
        };
        for event in self.auto.lock().unwrap().iter().cloned() {
            state.push(event);
        }
        self.created.lock().unwrap().push(match &request {
            Some(request) => format!("url {} video={video}", request.url),
            None => format!("mse video={video}"),
        });
        self.players.lock().unwrap().push(state.clone());
        self.requests.lock().unwrap().push(request);
        let surface = lumen_common::fakes::StillSurface {
            frame: None,
            size: *state.video_size.lock().unwrap(),
            ..lumen_common::fakes::StillSurface::default()
        }
        .shared();
        Ok(Box::new(FakePlayer { state, surface }))
    }
}

/// A document with `<video id=v src=clip.mp4>` and `<audio id=a>`.
pub fn media_doc() -> Document {
    let mut d = DocBuilder::new(DOC_URL)
        .open("html", &[])
        .open("head", &[])
        .close()
        .open("body", &[])
        .open("video", &[("id", "v"), ("src", "clip.mp4")])
        .close()
        .open("audio", &[("id", "a")])
        .close()
        .close()
        .close()
        .finish();
    d.set_change_tracking(true);
    d
}

/// [`fixture`] over `doc` whose services carry the scripted `media`.
pub fn fixture_with_media(doc: Document, media: Arc<FakeMedia>) -> Fixture {
    let host = Rc::new(RefCell::new(TestHost::new(doc)));
    let style = Arc::new(TestStyle::default());
    let fetcher = Arc::new(Recorder::new(MapFetcher::new()));
    let canvas = Arc::new(TestCanvas::default());
    let services = EngineServices {
        media,
        canvas: canvas.clone(),
        ..services(style.clone(), fetcher.clone())
    };
    let ctx = ScriptEngine::new().create_context(host.clone(), &services);
    Fixture {
        host,
        ctx,
        style,
        fetcher,
        canvas,
        services: services.clone(),
        pocket: pocket(),
    }
}

/// [`fixture_with_media`] over [`media_doc`].
pub fn media_fixture(media: Arc<FakeMedia>) -> Fixture {
    fixture_with_media(media_doc(), media)
}
