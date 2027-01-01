//! Fakes and harness shared by the engine integration tests.

#![allow(dead_code)]

pub mod script;

use std::any::Any;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lumen_common::display::{CornerRadii, DisplayItem, DisplayList, DisplayListBuilder};
use lumen_common::dom::{ChangeLog, Document, DomChange, ElementState, HtmlParser, NodeId};
use lumen_common::fakes::{
    ChannelSink, DocBuilder, FixedWidthText, MapFetcher, NoVisitedLinks, SolidImageDecoder,
    simple_styles,
};
use lumen_common::forms::{ControlState, InputType};
use lumen_common::geom::{EdgeSizes, Point, Rect, Size};
use lumen_common::layout::{
    CaretLine, Fragment, FragmentId, FragmentKind, LayoutDirty, LayoutEngine, LayoutInput,
    LayoutTree, Relayout, TextControlGeometry, VideoFragment, Widget,
};
use lumen_common::media::{
    AppendError, AppendResult, CanPlay, MediaPlayer, MediaService, PlayerEvent, PlayerSource,
    PlayerState, VideoSurfaceRef,
};
use lumen_common::msg::{
    EngineCommand, EngineEvent, Frame, InputEvent, LoadKind, SiteIconEvent, TabId, TabSpawner,
};
use lumen_common::net::{CacheMode, Fetcher, Request, Response};
use lumen_common::prefs::EnginePrefs;
use lumen_common::script::ScriptService;
use lumen_common::style::{
    Color, Cursor, Display, FontFace, FontFamily, FontSource, FontStyle, LengthPercentage,
    MaskImage, MediaContext, ObjectFit, Overflow, StyleDamage, StyleEngine, StyleImport,
    StyleInput, StyleMap, StyleOrigin, Stylesheet,
};
use lumen_common::{EngineServices, Result, Url};
use lumen_page::PageSpawner;

pub const TIMEOUT: Duration = Duration::from_secs(10);
pub const TAB: TabId = TabId(7);
pub const HOME: &str = "https://example.com/";

// --- fakes -------------------------------------------------------------------

/// Returns a prebuilt document per URL (fragment ignored); unknown URLs get
/// a body containing the response bytes as text. Records the scripting flag
/// of every parse.
#[derive(Default)]
pub struct FakeHtml {
    pub docs: HashMap<String, Document>,
    pub parses: AtomicUsize,
    pub scripting: Mutex<Vec<bool>>,
}

impl HtmlParser for FakeHtml {
    fn parse(
        &self,
        bytes: &[u8],
        _charset_hint: Option<&str>,
        url: &Url,
        scripting: bool,
    ) -> Document {
        self.parses.fetch_add(1, Ordering::SeqCst);
        self.scripting.lock().unwrap().push(scripting);
        let mut key = url.clone();
        key.set_fragment(None);
        let mut doc = match self.docs.get(key.as_str()) {
            Some(doc) => doc.clone(),
            None => DocBuilder::new(url.as_str())
                .open("html", &[])
                .open("body", &[])
                .text(&String::from_utf8_lossy(bytes))
                .finish(),
        };
        doc.url = url.clone();
        doc
    }

    fn parse_fragment(&self, _doc: &mut Document, _context: NodeId, _html: &str) -> Vec<NodeId> {
        Vec::new()
    }

    fn serialize(&self, _doc: &Document, _node: NodeId, _include_node: bool) -> String {
        String::new()
    }
}

#[derive(Debug)]
pub struct FakeSheet {
    pub css: String,
    pub imports: Vec<StyleImport>,
    pub font_faces: Vec<FontFace>,
}

impl Stylesheet for FakeSheet {
    fn origin(&self) -> StyleOrigin {
        StyleOrigin::Author
    }
    fn imports(&self) -> Vec<StyleImport> {
        self.imports.clone()
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn font_faces(&self) -> &[FontFace] {
        &self.font_faces
    }
}

/// One `restyle` call.
#[derive(Clone, Debug)]
pub struct RestyleCall {
    pub changes: ChangeLog,
    pub hovered: Option<NodeId>,
    pub damage: StyleDamage,
}

/// Each shadow root's sheets' CSS text, by shadow root.
pub type ScopedCss = Vec<(NodeId, Vec<String>)>;

/// Lines `@import <url> [media…];` become imports, lines
/// `@font-face <family> <url>…;` font faces; styles come from
/// `simple_styles` (`data-cursor="move"` sets `cursor: move`, `hidden` sets
/// display none, `data-bg`/`data-mask` set `background-image`/`mask-image`
/// to that URL resolved against the document, `data-font` the font family).
/// `restyle` recomputes; a log of only element-state changes reports
/// `state_damage` (default `None`: "no sheet uses :hover").
#[derive(Default)]
pub struct FakeStyle {
    /// Per `compute_styles` call: the sheets' CSS text in order, and the media.
    pub calls: Mutex<Vec<(Vec<String>, MediaContext)>>,
    /// Per `compute_styles` call: each shadow root's sheets' CSS text.
    pub scoped: Mutex<Vec<ScopedCss>>,
    /// Per `parse_stylesheet` call: CSS text and media conditions.
    pub parsed: Mutex<Vec<(String, Vec<String>)>>,
    /// Per `parse_stylesheet_quirks` call: the document's quirks mode.
    pub quirks: Mutex<Vec<bool>>,
    pub restyles: Mutex<Vec<RestyleCall>>,
    /// Number of `restyle_sheets` calls (each also recomputes through
    /// `compute_styles`, so `calls` records its sheets).
    pub sheet_restyles: AtomicUsize,
    pub state_damage: Mutex<StyleDamage>,
}

impl StyleEngine for FakeStyle {
    fn parse_stylesheet(&self, css: &str, base_url: &Url, media: &[&str]) -> Arc<dyn Stylesheet> {
        self.parsed.lock().unwrap().push((
            css.to_owned(),
            media.iter().map(|m| (*m).to_owned()).collect(),
        ));
        let imports = css
            .lines()
            .filter_map(|l| l.trim().strip_prefix("@import "))
            .filter_map(|rule| {
                let rule = rule.trim().trim_end_matches(';');
                let (url, media) = match rule.split_once(' ') {
                    Some((url, media)) => (url, Some(media.trim().to_owned())),
                    None => (rule, None),
                };
                Some(StyleImport {
                    url: base_url.join(url).ok()?,
                    media,
                    layer: None,
                })
            })
            .collect();
        let font_faces = css
            .lines()
            .filter_map(|l| l.trim().strip_prefix("@font-face "))
            .filter_map(|rule| {
                let mut words = rule.trim().trim_end_matches(';').split_whitespace();
                let family = words.next()?;
                Some(FontFace {
                    family: family.into(),
                    sources: words
                        .filter_map(|u| base_url.join(u).ok())
                        .map(|url| FontSource::Url { url, format: None })
                        .collect(),
                    weight: None,
                    style: FontStyle::default(),
                    unicode_range: Arc::new([]),
                    display: Default::default(),
                    overrides: Default::default(),
                    settings: None,
                    order: 0,
                })
            })
            .collect();
        Arc::new(FakeSheet {
            css: css.to_owned(),
            imports,
            font_faces,
        })
    }

    fn compute_styles(&self, input: &StyleInput<'_>) -> StyleMap {
        let (doc, author_sheets, media) = (input.document, input.author_sheets, input.media);
        let text = |s: &Arc<dyn Stylesheet>| {
            s.as_any()
                .downcast_ref::<FakeSheet>()
                .expect("our sheet")
                .css
                .clone()
        };
        let sheets = author_sheets.iter().map(text).collect();
        self.calls.lock().unwrap().push((sheets, *media));
        let mut scoped: Vec<(NodeId, Vec<String>)> = input
            .scoped_sheets
            .iter()
            .map(|s| (s.scope, s.sheets.iter().map(text).collect()))
            .collect();
        scoped.sort();
        self.scoped.lock().unwrap().push(scoped);
        simple_styles(doc, |_, el, s| {
            if el.attr("data-cursor") == Some("move") {
                s.cursor = Cursor::Move;
            }
            // `x-hidden`: like a `<script>`, never rendered.
            if el.has_attr("hidden") || el.name == "x-hidden" {
                s.display = Display::None;
            }
            if el.has_attr("data-scroll") {
                s.overflow_x = Overflow::Auto;
                s.overflow_y = Overflow::Auto;
            }
            if el.has_attr("data-overscroll") {
                s.overscroll_y = lumen_common::style::OverscrollBehavior::Contain;
            }
            if el.has_attr("data-hidden-overflow") {
                s.overflow_x = Overflow::Hidden;
                s.overflow_y = Overflow::Hidden;
            }
            if let Some(url) = el.attr("data-bg") {
                s.background_image = doc.resolve_url(url);
            }
            if let Some(url) = el.attr("data-mask").and_then(|u| doc.resolve_url(u)) {
                s.mask_image = MaskImage::Url(Arc::new(url));
            }
            if let Some(family) = el.attr("data-font") {
                s.font_family = Arc::new([FontFamily::Named(family.to_owned())]);
            }
        })
    }

    fn restyle(
        &self,
        input: &StyleInput<'_>,
        styles: &mut StyleMap,
        changes: &ChangeLog,
    ) -> StyleDamage {
        let only_state = !changes.overflowed
            && changes
                .changes
                .iter()
                .all(|c| matches!(c, DomChange::State { .. }));
        let damage = if changes.is_empty() {
            StyleDamage::None
        } else if only_state {
            *self.state_damage.lock().unwrap()
        } else {
            StyleDamage::Relayout
        };
        if damage != StyleDamage::None {
            // Changes one by one, as a real engine records them.
            let fresh = self.compute_styles(input);
            for id in input.document.ids() {
                match fresh.get(id) {
                    // A state change always shows.
                    Some(new)
                        if styles.get(id) != Some(new)
                            || changes.changes.iter().any(
                                |c| matches!(c, DomChange::State { element, .. } if *element == id),
                            ) =>
                    {
                        styles.replace(id, new.clone(), damage);
                    }
                    None if styles.get(id).is_some() => styles.remove(id),
                    _ => {}
                }
            }
        }
        self.restyles.lock().unwrap().push(RestyleCall {
            changes: changes.clone(),
            hovered: input.document.hovered(),
            damage,
        });
        damage
    }

    fn restyle_sheets(
        &self,
        input: &StyleInput<'_>,
        styles: &mut StyleMap,
        _changes: &ChangeLog,
    ) -> StyleDamage {
        self.sheet_restyles.fetch_add(1, Ordering::SeqCst);
        *styles = self.compute_styles(input);
        StyleDamage::Relayout
    }

    fn parse_stylesheet_quirks(
        &self,
        css: &str,
        base_url: &Url,
        media: &[&str],
        quirks: bool,
    ) -> Arc<dyn Stylesheet> {
        self.quirks.lock().unwrap().push(quirks);
        self.parse_stylesheet(css, base_url, media)
    }
}

/// Info recorded per layout call.
#[derive(Clone, Debug)]
pub struct LayoutCall {
    pub viewport: Size,
    pub images: Vec<NodeId>,
    pub text: String,
    pub tree: LayoutTree,
    /// The document's control table at layout time.
    pub controls: HashMap<NodeId, ControlState>,
    /// Elements with `CHECKED` (checkedness / selectedness) at layout time.
    pub checked: Vec<NodeId>,
    /// The media surfaces layout was given, by element.
    pub videos: Vec<NodeId>,
    /// The PDF viewer's buttons and rows by what they do (`data-pdf`).
    pub actions: HashMap<String, NodeId>,
    /// The controls over a PDF's form fields, in document order.
    pub fields: Vec<NodeId>,
}

/// One 20px-high, viewport-wide row per displayed element and text node,
/// stacked in document order. Checkboxes/radios/ranges/selects become
/// `Control` fragments carrying their flags; the focused text control gets
/// a `TextControlGeometry` with one caret stop every 10 px per `char`
/// (one 20 px line per `\n`-separated line, no scrolling).
///
/// `relayout_controls` and `relayout_subtrees` refuse unless `incremental`
/// is set; then they record the controls in `partial` (the roots in
/// `subtrees`) and replace the tree by a fresh (unrecorded) layout, as a
/// correct incremental layout would.
#[derive(Default)]
pub struct FakeLayout {
    pub calls: Mutex<Vec<LayoutCall>>,
    pub panic: AtomicBool,
    pub incremental: AtomicBool,
    /// Emit a linked tree (root → every other fragment) and
    /// `scroll_overflow` entries for elements styled `data-scroll`, so hit
    /// testing and inner scrolling work.
    pub scroll: AtomicBool,
    pub partial: Mutex<Vec<Vec<NodeId>>>,
    pub subtrees: Mutex<Vec<Vec<NodeId>>>,
}

impl FakeLayout {
    pub fn last(&self) -> LayoutCall {
        self.calls
            .lock()
            .unwrap()
            .last()
            .cloned()
            .expect("layout ran")
    }
}

impl LayoutEngine for FakeLayout {
    fn relayout_controls(
        &self,
        input: &LayoutInput<'_>,
        tree: &mut LayoutTree,
        controls: &[NodeId],
    ) -> bool {
        if !self.incremental.load(Ordering::SeqCst) {
            return false;
        }
        self.partial.lock().unwrap().push(controls.to_vec());
        *tree = self.build(input);
        true
    }

    fn relayout_subtrees(
        &self,
        input: &LayoutInput<'_>,
        tree: &mut LayoutTree,
        dirty: LayoutDirty<'_>,
    ) -> Relayout {
        if !self.incremental.load(Ordering::SeqCst) {
            return Relayout::Refused;
        }
        self.subtrees.lock().unwrap().push(dirty.roots.to_vec());
        *tree = self.build(input);
        Relayout::Within(dirty.roots.to_vec())
    }

    fn layout(&self, input: &LayoutInput<'_>) -> LayoutTree {
        let tree = self.build(input);
        let doc = input.document;
        let mut images: Vec<NodeId> = input.images.keys().copied().collect();
        images.sort();
        self.calls.lock().unwrap().push(LayoutCall {
            viewport: input.viewport,
            images,
            videos: {
                let mut v: Vec<NodeId> = input.videos.keys().copied().collect();
                v.sort();
                v
            },
            text: doc.text_content(doc.root()),
            actions: doc
                .descendants(doc.root())
                .filter_map(|n| Some((doc.element(n)?.attr("data-pdf")?.to_owned(), n)))
                .collect(),
            fields: doc
                .descendants(doc.root())
                .filter(|&n| {
                    let class = doc.element(n).and_then(|e| e.attr("class"));
                    class.is_some_and(|c| c.starts_with("field "))
                })
                .collect(),
            tree: tree.clone(),
            controls: doc.controls().map(|(id, c)| (id, c.clone())).collect(),
            checked: doc
                .descendants(doc.root())
                .filter(|&n| doc.element_state(n).contains(ElementState::CHECKED))
                .collect(),
        });
        tree
    }
}

impl FakeLayout {
    fn build(&self, input: &LayoutInput<'_>) -> LayoutTree {
        if self.panic.load(Ordering::SeqCst) {
            panic!("fake layout exploded");
        }
        let doc = input.document;
        let mut tree = LayoutTree::default();
        for id in doc.descendants(doc.root()) {
            let owner = if doc.node(id).is_element() {
                Some(id)
            } else {
                doc.node(id).parent()
            };
            let Some(style) = owner
                .and_then(|o| input.styles.get(o))
                .filter(|s| s.is_displayed())
            else {
                continue;
            };
            if !(doc.node(id).is_element() || doc.node(id).is_text()) {
                continue;
            }
            let control = doc.element(id).and_then(|el| match InputType::of(el) {
                Some(InputType::Checkbox) => Some(Widget::Checkbox {
                    checked: el.state.contains(ElementState::CHECKED),
                    indeterminate: el.state.contains(ElementState::INDETERMINATE),
                }),
                Some(InputType::Radio) => Some(Widget::Radio {
                    checked: el.state.contains(ElementState::CHECKED),
                }),
                Some(InputType::Hidden) => None,
                Some(_) => Some(Widget::Plain),
                None if el.is("select") => Some(Widget::Dropdown),
                None if el.is("textarea") => Some(Widget::Plain),
                None => None,
            });
            let kind = match (input.videos.get(&id), input.images.get(&id), control) {
                (Some(surface), poster, _) => FragmentKind::Video(VideoFragment {
                    surface: surface.clone(),
                    poster: poster.cloned(),
                    controls: if doc.element(id).is_some_and(|e| e.has_attr("controls")) {
                        lumen_common::media::ControlsBar::VIDEO
                    } else {
                        lumen_common::media::ControlsBar::None
                    },
                    cues: None,
                }),
                (None, Some(image), _) => FragmentKind::Image(image.clone()),
                (None, None, Some(widget)) => FragmentKind::Control(widget, doc.element_state(id)),
                (None, None, None) => FragmentKind::Box,
            };
            let y = 20.0 * tree.fragments.len() as f32;
            let fid = tree.push(Fragment {
                node: Some(id),
                style: style.clone(),
                rect: Rect::new(0.0, y, input.viewport.width, 20.0),
                border: EdgeSizes::ZERO,
                padding: EdgeSizes::ZERO,
                kind,
                margin: EdgeSizes::ZERO,
                sub: [0; 4],
                children: Vec::new(),
            });
            tree.root.get_or_insert(fid);
        }
        tree.text_control = text_control(doc, &tree);
        let content_height = 20.0 * tree.fragments.len() as f32;
        tree.document_size = Size::new(
            input.viewport.width,
            content_height.max(input.viewport.height),
        );
        // The fake tree is flat; hit testing (a paint-order walk over
        // fragment children) needs the rows linked under the root.
        if let Some(root) = tree.root {
            let others: Vec<FragmentId> = tree
                .fragments
                .iter()
                .enumerate()
                .filter(|(i, _)| *i != root.index())
                .map(|(i, _)| FragmentId(i as u32))
                .collect();
            tree.fragments[root.index()].children = others;
        }
        if self.scroll.load(Ordering::SeqCst) {
            supply_scroll(&mut tree, doc);
        }
        tree
    }
}

/// Link every fragment under the root and compute `scroll_overflow` for each
/// element whose computed style scrolls (`data-scroll`, see [`FakeStyle`]):
/// the union of its own and its DOM descendants' fragment rects.
fn supply_scroll(tree: &mut LayoutTree, doc: &Document) {
    let mut rects: HashMap<NodeId, Rect> = HashMap::new();
    for f in &tree.fragments {
        if let Some(n) = f.node {
            let e = rects.entry(n).or_insert(f.rect);
            *e = e.union(&f.rect);
        }
    }
    let mut found = Vec::new();
    for id in doc.descendants(doc.root()) {
        let Some(&own) = rects.get(&id) else { continue };
        let Some(el) = doc.element(id) else { continue };
        if !el.has_attr("data-scroll") {
            continue;
        }
        let mut ov = own;
        for d in doc.descendants(id) {
            if let Some(&r) = rects.get(&d) {
                ov = ov.union(&r);
            }
        }
        found.push((id, ov));
    }
    for (id, ov) in found {
        tree.scroll_overflow.insert(id, ov);
    }
}

/// Caret geometry of the focused text control: 10 px per `char`.
fn text_control(doc: &Document, tree: &LayoutTree) -> Option<Box<TextControlGeometry>> {
    let element = doc.focused()?;
    let el = doc.element(element)?;
    let textarea = el.is("textarea");
    if !textarea && !InputType::of(el).is_some_and(InputType::is_text_entry) {
        return None;
    }
    let rect = tree.first_fragment_for(element)?.rect;
    let value = match doc.control(element).and_then(|c| c.value.clone()) {
        Some(v) => v,
        None if textarea => doc.children(element).filter_map(|c| doc.text(c)).collect(),
        None => el.attr("value").unwrap_or("").to_owned(),
    };
    let mut lines = Vec::new();
    let mut start = 0;
    for (i, line) in value.split('\n').enumerate() {
        let mut stops: Vec<(u32, f32)> = line
            .char_indices()
            .enumerate()
            .map(|(n, (o, _))| ((start + o) as u32, rect.x + 10.0 * n as f32))
            .collect();
        stops.push((
            (start + line.len()) as u32,
            rect.x + 10.0 * line.chars().count() as f32,
        ));
        lines.push(CaretLine {
            top: rect.y + 20.0 * i as f32,
            height: 20.0,
            stops,
        });
        start += line.len() + 1;
    }
    let clip = Rect::new(rect.x, rect.y, rect.width, 20.0 * lines.len() as f32);
    Some(Box::new(TextControlGeometry {
        element,
        clip,
        scroll: Point::ZERO,
        lines,
    }))
}

/// One `Rect` per fragment; records the CSS image URLs each build saw.
/// With `patching` set, `patch` succeeds (records the roots and rebuilds
/// the list in place, as a correct patch would).
#[derive(Default)]
pub struct FakeDisplay {
    pub css_images: Mutex<Vec<Vec<String>>>,
    pub patching: AtomicBool,
    pub patches: Mutex<Vec<Vec<NodeId>>>,
}

impl FakeDisplay {
    fn list(tree: &LayoutTree) -> DisplayList {
        let mut list = DisplayList::new(tree.document_size, Color::WHITE);
        for f in &tree.fragments {
            match &f.kind {
                FragmentKind::Video(v) => list.push(DisplayItem::Video {
                    rect: f.content_box(),
                    surface: v.surface.clone(),
                    poster: v.poster.clone(),
                    fit: ObjectFit::Contain,
                    position: (
                        LengthPercentage::Percent(50.0),
                        LengthPercentage::Percent(50.0),
                    ),
                    opacity: 1.0,
                    controls: v.controls,
                }),
                FragmentKind::Frame(content) => list.push(DisplayItem::Frame {
                    rect: f.content_box(),
                    content: content.clone(),
                }),
                _ => list.push(DisplayItem::Rect {
                    rect: f.rect,
                    color: Color::BLACK,
                    radii: CornerRadii::ZERO,
                }),
            }
        }
        list
    }
}

impl DisplayListBuilder for FakeDisplay {
    fn build(&self, tree: &LayoutTree) -> DisplayList {
        let mut urls: Vec<String> = tree.css_images.keys().map(Url::to_string).collect();
        urls.sort();
        self.css_images.lock().unwrap().push(urls);
        FakeDisplay::list(tree)
    }

    fn patch(
        &self,
        tree: &LayoutTree,
        _geometry: &lumen_common::layout::GeometryTables,
        _list: &DisplayList,
        roots: &[NodeId],
        _repainted: &[lumen_common::display::Repaint],
    ) -> Option<DisplayList> {
        if !self.patching.load(Ordering::SeqCst) {
            return None;
        }
        self.patches.lock().unwrap().push(roots.to_vec());
        Some(FakeDisplay::list(tree))
    }
}

/// Wraps a `MapFetcher`; requests for `gate` block until released.
pub struct GatedFetcher {
    pub inner: MapFetcher,
    pub gate: String,
    pub started: Mutex<Sender<()>>,
    pub release: Mutex<Receiver<()>>,
}

impl Fetcher for GatedFetcher {
    fn fetch(&self, request: &Request) -> Result<Response> {
        if request.url.as_str() == self.gate {
            self.started.lock().unwrap().send(()).unwrap();
            self.release.lock().unwrap().recv_timeout(TIMEOUT).unwrap();
        }
        self.inner.fetch(request)
    }
}

/// Records the cache mode of every request.
pub struct ModeFetcher {
    pub inner: MapFetcher,
    pub modes: Mutex<Vec<(String, CacheMode)>>,
}

impl Fetcher for ModeFetcher {
    fn fetch(&self, request: &Request) -> Result<Response> {
        self.modes
            .lock()
            .unwrap()
            .push((request.url.to_string(), request.cache));
        self.inner.fetch(request)
    }
}

// --- harness -------------------------------------------------------------------

pub struct Harness {
    pub tx: Sender<EngineCommand>,
    pub events: Receiver<(TabId, EngineEvent)>,
    pub html: Arc<FakeHtml>,
    pub style: Arc<FakeStyle>,
    pub layout: Arc<FakeLayout>,
    pub display: Arc<FakeDisplay>,
    pub prefs: Arc<EnginePrefs>,
    pub media: Arc<TestMedia>,
}

impl Harness {
    pub fn new(fetcher: Arc<dyn Fetcher>, docs: Vec<Document>) -> Harness {
        Harness::with_script(fetcher, docs, None)
    }

    pub fn with_script(
        fetcher: Arc<dyn Fetcher>,
        docs: Vec<Document>,
        script: Option<Arc<dyn ScriptService>>,
    ) -> Harness {
        let html = Arc::new(FakeHtml {
            docs: docs.into_iter().map(|d| (d.url.to_string(), d)).collect(),
            ..FakeHtml::default()
        });
        let style = Arc::new(FakeStyle::default());
        let layout = Arc::new(FakeLayout::default());
        let display = Arc::new(FakeDisplay::default());
        let prefs = Arc::new(EnginePrefs::default());
        let media = Arc::new(TestMedia::default());
        let services = EngineServices {
            fetcher,
            html: html.clone(),
            style: style.clone(),
            text: Arc::new(FixedWidthText),
            layout: layout.clone(),
            display: display.clone(),
            images: Arc::new(SolidImageDecoder {
                width: 2,
                height: 2,
            }),
            script,
            media: media.clone(),
            canvas: Arc::new(lumen_common::fakes::NoCanvas),
            visited: Arc::new(NoVisitedLinks),
            prefs: prefs.clone(),
        };
        let (etx, events) = mpsc::channel();
        let tx = PageSpawner::new(services).spawn(TAB, Arc::new(ChannelSink(etx)));
        tx.send(EngineCommand::Resize {
            viewport: Size::new(800.0, 600.0),
            scale: 1.0,
        })
        .unwrap();
        Harness {
            tx,
            events,
            html,
            style,
            layout,
            display,
            prefs,
            media,
        }
    }

    pub fn send(&self, cmd: EngineCommand) {
        self.tx.send(cmd).unwrap();
    }

    pub fn navigate(&self, url: &str) {
        self.send(EngineCommand::Navigate {
            url: url_of(url),
            kind: LoadKind::Normal,
            post: None,
            initiator: lumen_common::net::Initiator::Browser,
        });
    }

    pub fn input(&self, event: InputEvent) {
        self.send(EngineCommand::Input(event));
    }

    /// The next event, but for [`EngineEvent::SiteIcon`] (see
    /// [`Self::next_icon`]): it follows every load.
    pub fn next(&self) -> EngineEvent {
        loop {
            let (tab, event) = self.events.recv_timeout(TIMEOUT).expect("engine event");
            assert_eq!(tab, TAB);
            if !matches!(event, EngineEvent::SiteIcon(_)) {
                return event;
            }
        }
    }

    pub fn next_icon(&self) -> SiteIconEvent {
        loop {
            let (_, event) = self.events.recv_timeout(TIMEOUT).expect("engine event");
            if let EngineEvent::SiteIcon(icon) = event {
                return icon;
            }
        }
    }

    /// The next event within `wait`, if any.
    pub fn next_within(&self, wait: Duration) -> Option<EngineEvent> {
        let end = Instant::now() + wait;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            match self.events.recv_timeout(left) {
                Ok((_, EngineEvent::SiteIcon(_))) => {}
                Ok((_, event)) => return Some(event),
                Err(_) => return None,
            }
        }
    }

    /// Events up to and including the first matching one.
    pub fn until(&self, mut done: impl FnMut(&EngineEvent) -> bool) -> Vec<EngineEvent> {
        let mut out = Vec::new();
        loop {
            let event = self.next();
            let stop = done(&event);
            out.push(event);
            if stop {
                return out;
            }
        }
    }

    pub fn until_loaded(&self) -> Vec<EngineEvent> {
        self.until(|e| {
            matches!(
                e,
                EngineEvent::LoadFinished | EngineEvent::LoadFailed { .. }
            )
        })
    }

    /// Shut down; returns the events before `Exited` and checks the thread
    /// ended (it dropped its sink, disconnecting the event channel).
    pub fn shutdown(self) -> Vec<EngineEvent> {
        self.send(EngineCommand::Shutdown);
        let mut events = self.until(|e| *e == EngineEvent::Exited);
        events.pop();
        assert_thread_ended(&self.events);
        events
    }
}

pub fn assert_thread_ended(events: &Receiver<(TabId, EngineEvent)>) {
    match events.recv_timeout(TIMEOUT) {
        Err(RecvTimeoutError::Disconnected) => {}
        other => panic!("tab thread still alive: {other:?}"),
    }
}

pub fn url_of(s: &str) -> Url {
    Url::parse(s).unwrap()
}

pub fn names(events: &[EngineEvent]) -> Vec<&'static str> {
    events
        .iter()
        .map(|e| match e {
            EngineEvent::LoadStarted { .. } => "LoadStarted",
            EngineEvent::NavigationCommitted { .. } => "NavigationCommitted",
            EngineEvent::TitleChanged(_) => "TitleChanged",
            EngineEvent::SiteIcon(_) => "SiteIcon",
            EngineEvent::FrameReady(_) => "FrameReady",
            EngineEvent::LoadFinished => "LoadFinished",
            EngineEvent::PictureInPicture(_) => "PictureInPicture",
            EngineEvent::LoadFailed { .. } => "LoadFailed",
            EngineEvent::External { .. } => "External",
            EngineEvent::Stayed => "Stayed",
            EngineEvent::InsecureContent => "InsecureContent",
            EngineEvent::CloseAnswer(_) => "CloseAnswer",
            EngineEvent::Guarded(_) => "Guarded",
            EngineEvent::Entered => "Entered",
            EngineEvent::CopiedSession(_) => "CopiedSession",
            EngineEvent::LinkHovered(_) => "LinkHovered",
            EngineEvent::CursorChanged(_) => "CursorChanged",
            EngineEvent::OpenUrl { .. } => "OpenUrl",
            EngineEvent::OpenSandboxed { .. } => "OpenSandboxed",
            EngineEvent::DocumentOrigin(_) => "DocumentOrigin",
            EngineEvent::OpenPopup { .. } => "OpenPopup",
            EngineEvent::CloseWindow => "CloseWindow",
            EngineEvent::FocusWindow => "FocusWindow",
            EngineEvent::WindowsCut => "WindowsCut",
            EngineEvent::NextWindow { .. } => "NextWindow",
            EngineEvent::PlaceWindow(_) => "PlaceWindow",
            EngineEvent::Asleep(_) => "Asleep",
            EngineEvent::OutOfMemory => "OutOfMemory",
            EngineEvent::CookieWindow(_) => "CookieWindow",
            EngineEvent::ScrollTo(_) => "ScrollTo",
            EngineEvent::Exited => "Exited",
            EngineEvent::HistoryUpdate { .. } => "HistoryUpdate",
            EngineEvent::NavigationEntry { .. } => "NavigationEntry",
            EngineEvent::NavigationState { .. } => "NavigationState",
            EngineEvent::ScrollRestoration(_) => "ScrollRestoration",
            EngineEvent::HistoryTraverse(_) => "HistoryTraverse",
            EngineEvent::KeyUnhandled(_) => "KeyUnhandled",
            EngineEvent::Console(_) => "Console",
            EngineEvent::Dialog(_) => "Dialog",
            EngineEvent::TextInput(_) => "TextInput",
            EngineEvent::SelectPopup(_) => "SelectPopup",
            EngineEvent::Picker(_) => "Picker",
            EngineEvent::Autofill(_) => "Autofill",
            EngineEvent::DragOperation(_) => "DragOperation",
            EngineEvent::WheelPassed { .. } => "WheelPassed",
            EngineEvent::FrameFocused => "FrameFocused",
            EngineEvent::ValidationMessage(_) => "ValidationMessage",
            EngineEvent::SetClipboard(_) => "SetClipboard",
            EngineEvent::RequestPaste => "RequestPaste",
            EngineEvent::FileChooser(_) => "FileChooser",
            EngineEvent::PermissionPrompt(_) => "PermissionPrompt",
            EngineEvent::DisplayCapture(_) => "DisplayCapture",
            EngineEvent::Notification(_) => "Notification",
            EngineEvent::ContextMenu(_) => "ContextMenu",
            EngineEvent::FindReply { .. } => "FindReply",
            EngineEvent::Download(_) => "Download",
            EngineEvent::PrintRequest => "PrintRequest",
            EngineEvent::PrintJob(_) => "PrintJob",
            EngineEvent::AudioPlaying(_) => "AudioPlaying",
            EngineEvent::PointerLock(_) => "PointerLock",
            EngineEvent::Fullscreen(_) => "Fullscreen",
            EngineEvent::Memory(_) => "Memory",
            EngineEvent::PdfViewer => "PdfViewer",
            EngineEvent::AllowCertificate { .. } => "AllowCertificate",
            EngineEvent::BackToSafety => "BackToSafety",
            EngineEvent::Unresponsive(_) => "Unresponsive",
            EngineEvent::Pong => "Pong",
            EngineEvent::PageLost => "PageLost",
            EngineEvent::EvalResult(_) => "EvalResult",
            EngineEvent::Inspect(_) => "Inspect",
            EngineEvent::Tools(_) => "Tools",
            EngineEvent::Accessibility(_) => "Accessibility",
        })
        .collect()
}

pub fn frames(events: &[EngineEvent]) -> Vec<&Frame> {
    events
        .iter()
        .filter_map(|e| match e {
            EngineEvent::FrameReady(f) => Some(f),
            _ => None,
        })
        .collect()
}

/// Node ids of interest in [`home_doc`].
pub struct Home {
    pub doc: Document,
    pub link: NodeId,
    pub intro_text: NodeId,
    pub img: NodeId,
    pub section: NodeId,
}

pub fn home_doc() -> Home {
    let b = DocBuilder::new(HOME)
        .open("html", &[])
        .open("head", &[])
        .open("title", &[])
        .text("  Test   Page ")
        .close()
        .open("link", &[("rel", "stylesheet"), ("href", "/a.css")])
        .close()
        .open("style", &[])
        .text("inline1")
        .close()
        .open(
            "link",
            &[
                ("rel", "stylesheet"),
                ("href", "print.css"),
                ("media", "print"),
            ],
        )
        .close()
        .open(
            "link",
            &[("rel", "alternate stylesheet"), ("href", "alt.css")],
        )
        .close()
        .open("link", &[("rel", "Stylesheet"), ("href", "/c.css")])
        .close()
        .close()
        .open("body", &[])
        .open("p", &[])
        .text("Intro");
    let intro = b.current();
    let b = b.close().open("a", &[("href", "/next?q=1")]).text("Next");
    let link = b.current();
    let b = b.close().open("img", &[("src", "img.png")]);
    let img = b.current();
    let b = b
        .close()
        .open("img", &[("src", "img.png")])
        .close()
        .open("img", &[("src", "hidden.png"), ("hidden", "")])
        .close()
        .open("p", &[("id", "sec")])
        .text("Section");
    let section = b.current();
    let doc = b.close().close().close().finish();
    let intro_text = doc.node(intro).first_child().unwrap();
    Home {
        doc,
        link,
        intro_text,
        img,
        section,
    }
}

pub fn home_fetcher() -> MapFetcher {
    MapFetcher::new()
        .with(HOME, "text/html; charset=utf-8", "<html>")
        .with(
            "https://example.com/a.css",
            "text/css",
            "@import /imp.css;\nsheet-a",
        )
        .with("https://example.com/imp.css", "text/css", "sheet-imp")
        .with("https://example.com/c.css", "text/css", "sheet-c")
        .with("https://example.com/print.css", "text/css", "sheet-print")
        .with("https://example.com/alt.css", "text/css", "sheet-alt")
        .with("https://example.com/img.png", "image/png", "PNG")
        .with("https://example.com/hidden.png", "image/png", "PNG")
}

/// Center of the first fragment of `node` in the last layout.
pub fn point_of(h: &Harness, node: NodeId) -> Point {
    let rect = h
        .layout
        .last()
        .tree
        .first_fragment_for(node)
        .expect("node laid out")
        .rect;
    Point::new(rect.x + 1.0, rect.y + rect.height / 2.0)
}

// --- media fake ------------------------------------------------------------------

/// Records every player request; players answer with a fixed surface.
#[derive(Default)]
pub struct TestMedia {
    pub requests: Mutex<Vec<Option<Request>>>,
    pub players: Mutex<Vec<Arc<TestPlayer>>>,
    pub created: Mutex<Vec<String>>,
    pub size: Mutex<Option<(u32, u32)>>,
    /// Open PDFs (`open_pdf`): bodies starting with `%PDF` load as
    /// [`TestPdf`]s (one Letter page per `/Page` in the body), others fail.
    pub pdf: AtomicBool,
    /// Every page render the open PDFs were asked for.
    pub pdf_renders: Arc<Mutex<Vec<(usize, u32, u32)>>>,
    /// The page announced questions about supported types.
    pub prepared: AtomicBool,
    /// What every PDF was opened with after its bytes.
    pub pdf_updates: Mutex<Vec<Arc<Vec<u8>>>>,
}

/// A fake PDF: Letter pages, renders answered at once in solid grey.
pub struct TestPdf {
    pub pages: usize,
    pub renders: Arc<Mutex<Vec<(usize, u32, u32)>>>,
}

impl lumen_common::media::PdfDocument for TestPdf {
    fn page_count(&self) -> usize {
        self.pages
    }
    fn page_size(&self, _index: usize) -> Size {
        Size::new(816.0, 1056.0)
    }
    fn render(
        &self,
        request: lumen_common::media::PdfRender,
        done: lumen_common::media::PdfRenderDone,
    ) {
        let (width, height) = request.size();
        self.renders
            .lock()
            .unwrap()
            .push((request.page, width, height));
        done(Some(vec![128; width as usize * height as usize * 4]));
    }
}

impl TestMedia {
    pub fn player(&self, index: usize) -> Arc<TestPlayer> {
        self.players.lock().unwrap()[index].clone()
    }
}

pub struct TestPlayer {
    pub calls: Mutex<Vec<String>>,
    pub size: Option<(u32, u32)>,
    pub surface: VideoSurfaceRef,
}

impl TestPlayer {
    fn note(&self, call: impl Into<String>) {
        self.calls.lock().unwrap().push(call.into());
    }
}

struct TestPlayerHandle(Arc<TestPlayer>);

impl MediaPlayer for TestPlayerHandle {
    fn surface(&self) -> VideoSurfaceRef {
        self.0.surface.clone()
    }
    fn play(&mut self) {
        self.0.note("play");
    }
    fn pause(&mut self) {
        self.0.note("pause");
    }
    fn seek(&mut self, seconds: f64) {
        self.0.note(format!("seek {seconds}"));
    }
    fn set_volume(&mut self, volume: f64, muted: bool) {
        self.0.note(format!("volume {volume} {muted}"));
    }
    fn set_rate(&mut self, rate: f64) {
        self.0.note(format!("rate {rate}"));
    }
    fn current_time(&self) -> f64 {
        0.0
    }
    fn state(&self) -> PlayerState {
        PlayerState {
            duration: 10.0,
            video_size: self.0.size,
            has_audio: true,
            ..PlayerState::default()
        }
    }
    fn take_events(&mut self) -> Vec<PlayerEvent> {
        Vec::new()
    }
    fn active(&self) -> bool {
        false
    }
    fn audible(&self) -> bool {
        false
    }
    fn add_source_buffer(&mut self, _mime: &str) -> Option<u32> {
        None
    }
    fn append(&mut self, _sb: u32, _bytes: &[u8]) -> Result<AppendResult, AppendError> {
        Err(AppendError::Decode("no MSE in this fake".into()))
    }
    fn remove(&mut self, _sb: u32, _start: f64, _end: f64) -> Vec<(f64, f64)> {
        Vec::new()
    }
    fn reset_parser(&mut self, _sb: u32) {}
    fn set_timestamp_offset(&mut self, _sb: u32, _offset: f64) {}
    fn set_append_window(&mut self, _sb: u32, _start: f64, _end: f64) {}
    fn change_type(&mut self, _sb: u32, _mime: &str) -> bool {
        false
    }
    fn buffered(&self, _sb: u32) -> Vec<(f64, f64)> {
        Vec::new()
    }
    fn set_duration(&mut self, _seconds: f64) {}
    fn end_of_stream(&mut self) {}
}

impl MediaService for TestMedia {
    fn can_play_type(&self, mime: &str) -> CanPlay {
        let m = mime.to_ascii_lowercase();
        if m.contains("mp4") && !m.contains("webm") && !m.contains("vp9") && !m.contains("av01") {
            CanPlay::Probably
        } else {
            CanPlay::No
        }
    }
    fn is_type_supported(&self, mime: &str) -> bool {
        self.can_play_type(mime) != CanPlay::No
    }
    fn prepare(&self) {
        self.prepared.store(true, Ordering::SeqCst);
    }
    fn open_pdf(
        &self,
        source: &lumen_common::media::PdfSource,
    ) -> Option<Result<Arc<dyn lumen_common::media::PdfDocument>>> {
        let bytes = &source.bytes;
        if !self.pdf.load(Ordering::SeqCst) {
            return None;
        }
        if !bytes.starts_with(b"%PDF") {
            return Some(Err(lumen_common::Error::Decode("not a PDF".to_owned())));
        }
        // Encrypted ones are locked with "user".
        let encrypted = bytes.windows(8).any(|w| w == b"/Encrypt");
        if encrypted && source.password.as_str() != "user" {
            return Some(Err(lumen_common::Error::Decode("locked".to_owned())));
        }
        self.pdf_updates.lock().unwrap().push(source.update.clone());
        let pages = bytes.windows(5).filter(|w| w == b"/Page").count().max(1);
        Some(Ok(Arc::new(TestPdf {
            pages,
            renders: self.pdf_renders.clone(),
        })))
    }
    fn create_player(&self, source: PlayerSource, video: bool) -> Result<Box<dyn MediaPlayer>> {
        let request = match source {
            PlayerSource::Url { request, .. } => Some(request),
            PlayerSource::MediaSource | PlayerSource::Stream => None,
        };
        self.created.lock().unwrap().push(match &request {
            Some(request) => format!("url {} video={video}", request.url),
            None => format!("mse video={video}"),
        });
        let size = if video {
            *self.size.lock().unwrap()
        } else {
            None
        };
        let surface = lumen_common::fakes::StillSurface::new(None, size).shared();
        let player = Arc::new(TestPlayer {
            calls: Mutex::new(Vec::new()),
            size,
            surface,
        });
        self.requests.lock().unwrap().push(request);
        self.players.lock().unwrap().push(player.clone());
        Ok(Box::new(TestPlayerHandle(player)))
    }
}
