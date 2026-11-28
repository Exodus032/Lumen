//! End-to-end tests of the tab engine with fake services only.

use std::any::Any;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lumen_common::display::{CornerRadii, DisplayItem, DisplayList, DisplayListBuilder};
use lumen_common::dom::{Document, HtmlParser, NodeId};
use lumen_common::fakes::{
    ChannelSink, DocBuilder, FixedWidthText, MapFetcher, NoVisitedLinks, SolidImageDecoder,
    simple_styles,
};
use lumen_common::geom::{EdgeSizes, Point, Rect, Size};
use lumen_common::layout::{Fragment, FragmentKind, LayoutEngine, LayoutInput, LayoutTree};
use lumen_common::msg::{
    Disposition, EngineCommand, EngineEvent, InputEvent, LoadKind, Modifiers, MouseButton, TabId,
    TabSpawner,
};
use lumen_common::net::{CacheMode, Fetcher, Request, Response};
use lumen_common::style::{
    Color, ColorScheme, Cursor, Display, MediaContext, StyleEngine, StyleImport, StyleInput,
    StyleMap, StyleOrigin, Stylesheet,
};
use lumen_common::{EngineServices, Error, Result, Url};
use lumen_page::PageSpawner;

const TIMEOUT: Duration = Duration::from_secs(10);
const TAB: TabId = TabId(7);
const HOME: &str = "https://example.com/";

// --- fakes -------------------------------------------------------------------

/// Returns a prebuilt document per URL (fragment ignored); unknown URLs get
/// a body containing the response bytes as text.
#[derive(Default)]
struct FakeHtml {
    docs: HashMap<String, Document>,
    parses: AtomicUsize,
}

impl HtmlParser for FakeHtml {
    fn parse(
        &self,
        bytes: &[u8],
        _charset_hint: Option<&str>,
        url: &Url,
        _scripting: bool,
    ) -> Document {
        self.parses.fetch_add(1, Ordering::SeqCst);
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
struct FakeSheet {
    css: String,
    imports: Vec<Url>,
}

impl Stylesheet for FakeSheet {
    fn origin(&self) -> StyleOrigin {
        StyleOrigin::Author
    }
    fn imports(&self) -> Vec<StyleImport> {
        self.imports
            .iter()
            .map(|url| StyleImport {
                url: url.clone(),
                media: None,
            })
            .collect()
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Lines `@import <url>;` become imports; styles come from `simple_styles`
/// (`data-cursor="move"` sets `cursor: move`, `hidden` sets display none).
#[derive(Default)]
struct FakeStyle {
    /// Per `compute_styles` call: the sheets' CSS text in order, and the media.
    calls: Mutex<Vec<(Vec<String>, MediaContext)>>,
}

impl StyleEngine for FakeStyle {
    fn parse_stylesheet(&self, css: &str, base_url: &Url, _media: &[&str]) -> Arc<dyn Stylesheet> {
        let imports = css
            .lines()
            .filter_map(|l| l.trim().strip_prefix("@import "))
            .filter_map(|u| base_url.join(u.trim().trim_end_matches(';')).ok())
            .collect();
        Arc::new(FakeSheet {
            css: css.to_owned(),
            imports,
        })
    }

    fn compute_styles(&self, input: &StyleInput<'_>) -> StyleMap {
        let (doc, author_sheets, media) = (input.document, input.author_sheets, input.media);
        let sheets = author_sheets
            .iter()
            .map(|s| {
                s.as_any()
                    .downcast_ref::<FakeSheet>()
                    .expect("our sheet")
                    .css
                    .clone()
            })
            .collect();
        self.calls.lock().unwrap().push((sheets, *media));
        simple_styles(doc, |_, el, s| {
            if el.attr("data-cursor") == Some("move") {
                s.cursor = Cursor::Move;
            }
            if el.has_attr("hidden") {
                s.display = Display::None;
            }
        })
    }
}

/// Info recorded per layout call.
#[derive(Clone, Debug)]
struct LayoutCall {
    viewport: Size,
    images: Vec<NodeId>,
    text: String,
    tree: LayoutTree,
}

/// One 20px-high, viewport-wide row per displayed element and text node,
/// stacked in document order.
#[derive(Default)]
struct FakeLayout {
    calls: Mutex<Vec<LayoutCall>>,
    panic: AtomicBool,
}

impl FakeLayout {
    fn last(&self) -> LayoutCall {
        self.calls
            .lock()
            .unwrap()
            .last()
            .cloned()
            .expect("layout ran")
    }
}

impl LayoutEngine for FakeLayout {
    fn layout(&self, input: &LayoutInput<'_>) -> LayoutTree {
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
            let kind = match input.images.get(&id) {
                Some(image) => FragmentKind::Image(image.clone()),
                None => FragmentKind::Box,
            };
            let y = 20.0 * tree.fragments.len() as f32;
            let fid = tree.push(Fragment {
                node: Some(id),
                style: style.clone(),
                rect: Rect::new(0.0, y, input.viewport.width, 20.0),
                border: EdgeSizes::ZERO,
                padding: EdgeSizes::ZERO,
                kind,
                children: Vec::new(),
            });
            tree.root.get_or_insert(fid);
        }
        let content_height = 20.0 * tree.fragments.len() as f32;
        tree.document_size = Size::new(
            input.viewport.width,
            content_height.max(input.viewport.height),
        );
        let mut images: Vec<NodeId> = input.images.keys().copied().collect();
        images.sort();
        self.calls.lock().unwrap().push(LayoutCall {
            viewport: input.viewport,
            images,
            text: doc.text_content(doc.root()),
            tree: tree.clone(),
        });
        tree
    }
}

/// One `Rect` per fragment.
struct FakeDisplay;

impl DisplayListBuilder for FakeDisplay {
    fn build(&self, tree: &LayoutTree) -> DisplayList {
        let mut list = DisplayList::new(tree.document_size, Color::WHITE);
        for f in &tree.fragments {
            list.push(DisplayItem::Rect {
                rect: f.rect,
                color: Color::BLACK,
                radii: CornerRadii::ZERO,
            });
        }
        list
    }
}

/// Wraps a `MapFetcher`; requests for `gate` block until released.
struct GatedFetcher {
    inner: MapFetcher,
    gate: String,
    started: Mutex<Sender<()>>,
    release: Mutex<Receiver<()>>,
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
struct ModeFetcher {
    inner: MapFetcher,
    modes: Mutex<Vec<(String, CacheMode)>>,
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

struct Harness {
    tx: Sender<EngineCommand>,
    events: Receiver<(TabId, EngineEvent)>,
    html: Arc<FakeHtml>,
    style: Arc<FakeStyle>,
    layout: Arc<FakeLayout>,
}

impl Harness {
    fn new(fetcher: Arc<dyn Fetcher>, docs: Vec<Document>) -> Harness {
        let html = Arc::new(FakeHtml {
            docs: docs.into_iter().map(|d| (d.url.to_string(), d)).collect(),
            parses: AtomicUsize::new(0),
        });
        let style = Arc::new(FakeStyle::default());
        let layout = Arc::new(FakeLayout::default());
        let services = EngineServices {
            fetcher,
            html: html.clone(),
            style: style.clone(),
            text: Arc::new(FixedWidthText),
            layout: layout.clone(),
            display: Arc::new(FakeDisplay),
            images: Arc::new(SolidImageDecoder {
                width: 2,
                height: 2,
            }),
            script: None,
            visited: Arc::new(NoVisitedLinks),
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
        }
    }

    fn send(&self, cmd: EngineCommand) {
        self.tx.send(cmd).unwrap();
    }

    fn navigate(&self, url: &str) {
        self.send(EngineCommand::Navigate {
            url: url_of(url),
            kind: LoadKind::Normal,
        });
    }

    fn input(&self, event: InputEvent) {
        self.send(EngineCommand::Input(event));
    }

    fn next(&self) -> EngineEvent {
        let (tab, event) = self.events.recv_timeout(TIMEOUT).expect("engine event");
        assert_eq!(tab, TAB);
        event
    }

    /// Events up to and including the first matching one.
    fn until(&self, mut done: impl FnMut(&EngineEvent) -> bool) -> Vec<EngineEvent> {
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

    fn until_loaded(&self) -> Vec<EngineEvent> {
        self.until(|e| {
            matches!(
                e,
                EngineEvent::LoadFinished | EngineEvent::LoadFailed { .. }
            )
        })
    }

    /// Shut down; returns the events before `Exited` and checks the thread
    /// ended (it dropped its sink, disconnecting the event channel).
    fn shutdown(self) -> Vec<EngineEvent> {
        self.send(EngineCommand::Shutdown);
        let mut events = self.until(|e| *e == EngineEvent::Exited);
        events.pop();
        assert_thread_ended(&self.events);
        events
    }
}

fn assert_thread_ended(events: &Receiver<(TabId, EngineEvent)>) {
    match events.recv_timeout(TIMEOUT) {
        Err(RecvTimeoutError::Disconnected) => {}
        other => panic!("tab thread still alive: {other:?}"),
    }
}

fn url_of(s: &str) -> Url {
    Url::parse(s).unwrap()
}

fn names(events: &[EngineEvent]) -> Vec<&'static str> {
    events
        .iter()
        .map(|e| match e {
            EngineEvent::LoadStarted { .. } => "LoadStarted",
            EngineEvent::NavigationCommitted { .. } => "NavigationCommitted",
            EngineEvent::TitleChanged(_) => "TitleChanged",
            EngineEvent::FrameReady(_) => "FrameReady",
            EngineEvent::LoadFinished => "LoadFinished",
            EngineEvent::LoadFailed { .. } => "LoadFailed",
            EngineEvent::LinkHovered(_) => "LinkHovered",
            EngineEvent::CursorChanged(_) => "CursorChanged",
            EngineEvent::OpenUrl { .. } => "OpenUrl",
            EngineEvent::ScrollTo(_) => "ScrollTo",
            EngineEvent::Exited => "Exited",
            other => panic!("unexpected event {other:?}"),
        })
        .collect()
}

fn frames(events: &[EngineEvent]) -> Vec<&lumen_common::msg::Frame> {
    events
        .iter()
        .filter_map(|e| match e {
            EngineEvent::FrameReady(f) => Some(f),
            _ => None,
        })
        .collect()
}

/// Node ids of interest in [`home_doc`].
struct Home {
    doc: Document,
    link: NodeId,
    intro_text: NodeId,
    img: NodeId,
    section: NodeId,
}

fn home_doc() -> Home {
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

fn home_fetcher() -> MapFetcher {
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
fn point_of(h: &Harness, node: NodeId) -> Point {
    let rect = h
        .layout
        .last()
        .tree
        .first_fragment_for(node)
        .expect("node laid out")
        .rect;
    Point::new(rect.x + 1.0, rect.y + rect.height / 2.0)
}

// --- tests ---------------------------------------------------------------------

#[test]
fn successful_load_event_order() {
    let home = home_doc();
    let fetcher = Arc::new(home_fetcher());
    let h = Harness::new(fetcher.clone(), vec![home.doc.clone()]);
    h.navigate(HOME);
    let events = h.until_loaded();
    assert_eq!(
        names(&events),
        [
            "LoadStarted",
            "NavigationCommitted",
            "TitleChanged",
            "FrameReady",
            "FrameReady",
            "LoadFinished"
        ]
    );
    assert_eq!(events[0], EngineEvent::LoadStarted { url: url_of(HOME) });
    assert_eq!(
        events[1],
        EngineEvent::NavigationCommitted { url: url_of(HOME) }
    );
    assert_eq!(events[2], EngineEvent::TitleChanged("Test Page".into()));
    let gens: Vec<u64> = frames(&events).iter().map(|f| f.generation).collect();
    assert_eq!(gens, [1, 2]);
    let frame = frames(&events)[1];
    assert_eq!(frame.document_size.width, 800.0);
    assert!(!frame.display_list.items.is_empty());

    // Stylesheets in document order, imports before their importer; print
    // and alternate sheets are not even fetched.
    let calls = h.style.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].0,
        [
            "sheet-imp",
            "@import /imp.css;\nsheet-a",
            "inline1",
            "sheet-c"
        ]
    );
    assert_eq!(
        calls[0].1,
        MediaContext {
            viewport: Size::new(800.0, 600.0),
            device_pixel_ratio: 1.0,
            color_scheme: ColorScheme::Light,
        }
    );
    let requested: Vec<String> = fetcher.requests().iter().map(|u| u.to_string()).collect();
    assert!(
        !requested.iter().any(|u| u.ends_with("print.css")
            || u.ends_with("alt.css")
            || u.ends_with("hidden.png"))
    );
    // The image used twice is fetched once; display:none images not at all.
    assert_eq!(
        requested.iter().filter(|u| u.ends_with("img.png")).count(),
        1
    );

    // First layout without images, second with both <img> sharing one image.
    let layouts = h.layout.calls.lock().unwrap().clone();
    assert_eq!(layouts.len(), 2);
    assert!(layouts[0].images.is_empty());
    assert_eq!(layouts[1].images.len(), 2);
    assert!(layouts[1].images.contains(&home.img));
    assert!(h.shutdown().is_empty());
}

#[test]
fn network_error_emits_load_failed_then_error_page() {
    let h = Harness::new(Arc::new(MapFetcher::new()), vec![]);
    h.navigate("https://missing.test/x");
    let mut events = h.until_loaded();
    events.push(h.next());
    assert_eq!(names(&events), ["LoadStarted", "LoadFailed", "FrameReady"]);
    match &events[1] {
        EngineEvent::LoadFailed { url, error } => {
            assert_eq!(url.as_str(), "https://missing.test/x");
            assert!(matches!(error, Error::Network(_)));
        }
        other => panic!("unexpected {other:?}"),
    }
    assert!(h.layout.last().text.contains("This site can't be reached"));
    assert_eq!(
        h.html.parses.load(Ordering::SeqCst),
        0,
        "error page is generated, not parsed"
    );

    // The error page's "Try again" link reopens the URL.
    let link = h
        .layout
        .last()
        .tree
        .fragments
        .iter()
        .rev()
        .find_map(|f| f.node)
        .unwrap();
    let pos = point_of(&h, link);
    let down = InputEvent::MouseDown {
        pos,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
    };
    let up = InputEvent::MouseUp {
        pos,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
    };
    h.input(down);
    h.input(up);
    let events = h.shutdown();
    assert!(events.contains(&EngineEvent::OpenUrl {
        url: url_of("https://missing.test/x"),
        disposition: Disposition::CurrentTab
    }));
}

#[test]
fn unsupported_content_type_fails_after_commit() {
    let fetcher = MapFetcher::new().with(
        "https://example.com/f.bin",
        "application/octet-stream",
        "xx",
    );
    let h = Harness::new(Arc::new(fetcher), vec![]);
    h.navigate("https://example.com/f.bin");
    let mut events = h.until_loaded();
    events.push(h.next());
    assert_eq!(
        names(&events),
        [
            "LoadStarted",
            "NavigationCommitted",
            "LoadFailed",
            "FrameReady"
        ]
    );
    assert!(
        matches!(&events[2], EngineEvent::LoadFailed { error: Error::Other(m), .. } if m.contains("octet-stream"))
    );
    h.shutdown();
}

#[test]
fn plain_text_and_image_documents() {
    let fetcher = Arc::new(
        MapFetcher::new()
            .with(
                "https://example.com/readme.txt",
                "text/plain",
                "\u{feff}hello <b>world</b>",
            )
            .with("https://example.com/pics/cat.png", "image/png", "PNG"),
    );
    let h = Harness::new(fetcher.clone(), vec![]);
    h.navigate("https://example.com/readme.txt");
    let events = h.until_loaded();
    assert_eq!(
        names(&events),
        [
            "LoadStarted",
            "NavigationCommitted",
            "FrameReady",
            "LoadFinished"
        ]
    );
    assert_eq!(h.layout.last().text, "hello <b>world</b>");
    assert_eq!(h.html.parses.load(Ordering::SeqCst), 0);

    h.navigate("https://example.com/pics/cat.png");
    let events = h.until_loaded();
    assert_eq!(
        names(&events),
        [
            "LoadStarted",
            "NavigationCommitted",
            "TitleChanged",
            "FrameReady",
            "LoadFinished"
        ]
    );
    assert_eq!(events[2], EngineEvent::TitleChanged("cat.png (2×2)".into()));
    assert_eq!(h.layout.last().images.len(), 1);
    let cat_fetches = fetcher
        .requests()
        .iter()
        .filter(|u| u.path() == "/pics/cat.png")
        .count();
    assert_eq!(cat_fetches, 1, "image document reuses the response");
    h.shutdown();
}

#[test]
fn fragment_navigation_does_not_refetch() {
    let home = home_doc();
    let fetcher = Arc::new(home_fetcher());
    let h = Harness::new(fetcher.clone(), vec![home.doc.clone()]);
    h.navigate(HOME);
    h.until_loaded();
    let fetches = fetcher.requests().len();
    let section_y = h
        .layout
        .last()
        .tree
        .first_fragment_for(home.section)
        .unwrap()
        .rect
        .y;
    assert!(section_y > 0.0);

    h.navigate("https://example.com/#sec");
    assert_eq!(
        h.next(),
        EngineEvent::NavigationCommitted {
            url: url_of("https://example.com/#sec")
        }
    );
    assert_eq!(h.next(), EngineEvent::ScrollTo(Point::new(0.0, section_y)));
    h.navigate("https://example.com/#top");
    assert_eq!(
        h.next(),
        EngineEvent::NavigationCommitted {
            url: url_of("https://example.com/#top")
        }
    );
    assert_eq!(h.next(), EngineEvent::ScrollTo(Point::ZERO));
    // Unknown target: commit only.
    h.navigate("https://example.com/#nope");
    assert_eq!(
        h.next(),
        EngineEvent::NavigationCommitted {
            url: url_of("https://example.com/#nope")
        }
    );
    let html = h.html.clone();
    assert!(h.shutdown().is_empty());
    assert_eq!(fetcher.requests().len(), fetches);
    assert_eq!(html.parses.load(Ordering::SeqCst), 1);
    assert_eq!(doc_fetches(&fetcher), 1);
}

fn doc_fetches(fetcher: &MapFetcher) -> usize {
    fetcher
        .requests()
        .iter()
        .filter(|u| u.as_str() == HOME)
        .count()
}

#[test]
fn load_with_fragment_scrolls_after_frame() {
    let home = home_doc();
    let fetcher = Arc::new(home_fetcher());
    let h = Harness::new(fetcher.clone(), vec![home.doc.clone()]);
    h.navigate("https://example.com/#sec");
    let events = h.until_loaded();
    assert_eq!(
        names(&events),
        [
            "LoadStarted",
            "NavigationCommitted",
            "TitleChanged",
            "FrameReady",
            "ScrollTo",
            "FrameReady",
            "LoadFinished"
        ]
    );
    assert_eq!(
        events[1],
        EngineEvent::NavigationCommitted {
            url: url_of("https://example.com/#sec")
        }
    );
    // The fragment is not sent to the network.
    assert_eq!(fetcher.requests()[0].as_str(), HOME);
    h.shutdown();
}

#[test]
fn reload_bypasses_cache_and_refetches() {
    let home = home_doc();
    let fetcher = Arc::new(ModeFetcher {
        inner: home_fetcher(),
        modes: Mutex::default(),
    });
    let h = Harness::new(fetcher.clone(), vec![home.doc.clone()]);
    h.navigate(HOME);
    h.until_loaded();
    h.send(EngineCommand::Navigate {
        url: url_of("https://example.com/#sec"),
        kind: LoadKind::Reload,
    });
    let events = h.until_loaded();
    assert_eq!(names(&events)[0], "LoadStarted");
    let modes = fetcher.modes.lock().unwrap().clone();
    let reloads: Vec<_> = modes
        .iter()
        .filter(|(_, m)| *m == CacheMode::Reload)
        .collect();
    assert!(reloads.iter().any(|(u, _)| u == HOME));
    assert!(reloads.iter().any(|(u, _)| u.ends_with("a.css")));
    assert!(reloads.iter().any(|(u, _)| u.ends_with("img.png")));
    assert!(
        modes
            .iter()
            .take_while(|(u, _)| u != "https://example.com/img.png")
            .all(|(_, m)| *m == CacheMode::Default)
    );
    h.shutdown();
}

#[test]
fn link_hover_and_clicks() {
    let home = home_doc();
    let h = Harness::new(Arc::new(home_fetcher()), vec![home.doc.clone()]);
    h.navigate(HOME);
    h.until_loaded();
    let next = url_of("https://example.com/next?q=1");
    let link_text = h.layout.last().tree.fragments.iter().find_map(|f| {
        let n = f.node?;
        (home.doc.node(n).parent() == Some(home.link) && home.doc.node(n).is_text()).then_some(n)
    });
    let on_link = point_of(&h, link_text.unwrap());
    let on_text = point_of(&h, home.intro_text);
    let none = Modifiers::default();
    let ctrl = Modifiers { ctrl: true, ..none };
    let ctrl_shift = Modifiers {
        ctrl: true,
        shift: true,
        ..none
    };
    let click = |pos: Point, button, modifiers| {
        h.input(InputEvent::MouseDown {
            pos,
            button,
            modifiers,
        });
        h.input(InputEvent::MouseUp {
            pos,
            button,
            modifiers,
        });
    };

    h.input(InputEvent::MouseMove { pos: on_link });
    h.input(InputEvent::MouseMove { pos: on_link });
    click(on_link, MouseButton::Left, none);
    click(on_link, MouseButton::Left, ctrl);
    click(on_link, MouseButton::Middle, none);
    click(on_link, MouseButton::Left, ctrl_shift);
    click(on_link, MouseButton::Right, none);
    // Press on the link, release elsewhere: no activation.
    h.input(InputEvent::MouseDown {
        pos: on_link,
        button: MouseButton::Left,
        modifiers: none,
    });
    h.input(InputEvent::MouseUp {
        pos: on_text,
        button: MouseButton::Left,
        modifiers: none,
    });
    h.input(InputEvent::MouseMove {
        pos: Point::new(5.0, 10_000.0),
    });
    h.input(InputEvent::MouseMove { pos: on_link });
    h.input(InputEvent::MouseLeave);

    let open = |disposition| EngineEvent::OpenUrl {
        url: next.clone(),
        disposition,
    };
    assert_eq!(
        h.shutdown(),
        [
            EngineEvent::LinkHovered(Some(next.clone())),
            EngineEvent::CursorChanged(Cursor::Pointer),
            open(Disposition::CurrentTab),
            open(Disposition::NewBackgroundTab),
            open(Disposition::NewBackgroundTab),
            open(Disposition::NewForegroundTab),
            // Released over plain text.
            EngineEvent::LinkHovered(None),
            EngineEvent::CursorChanged(Cursor::Text),
            // Moved past the end of the document.
            EngineEvent::CursorChanged(Cursor::Default),
            EngineEvent::LinkHovered(Some(next.clone())),
            EngineEvent::CursorChanged(Cursor::Pointer),
            EngineEvent::LinkHovered(None),
            EngineEvent::CursorChanged(Cursor::Default),
        ]
    );
}

#[test]
fn explicit_cursor_style_wins() {
    let doc = DocBuilder::new(HOME)
        .open("html", &[])
        .open("body", &[])
        .open("div", &[("data-cursor", "move")])
        .text("drag me")
        .close()
        .close()
        .close()
        .finish();
    let div = doc.elements_by_tag("div").next().unwrap();
    let h = Harness::new(
        Arc::new(MapFetcher::new().with(HOME, "text/html", "")),
        vec![doc],
    );
    h.navigate(HOME);
    h.until_loaded();
    h.input(InputEvent::MouseMove {
        pos: point_of(&h, div),
    });
    assert_eq!(h.shutdown(), [EngineEvent::CursorChanged(Cursor::Move)]);
}

#[test]
fn resize_restyles_and_emits_new_frame() {
    let home = home_doc();
    let h = Harness::new(Arc::new(home_fetcher()), vec![home.doc.clone()]);
    h.navigate(HOME);
    h.until_loaded();
    h.send(EngineCommand::Resize {
        viewport: Size::new(500.0, 300.0),
        scale: 2.0,
    });
    let EngineEvent::FrameReady(frame) = h.next() else {
        panic!("expected frame")
    };
    assert_eq!(frame.generation, 3);
    assert_eq!(frame.document_size.width, 500.0);
    assert_eq!(h.layout.last().viewport, Size::new(500.0, 300.0));
    let media = h.style.calls.lock().unwrap().last().unwrap().1;
    assert_eq!(
        media,
        MediaContext {
            viewport: Size::new(500.0, 300.0),
            device_pixel_ratio: 2.0,
            color_scheme: ColorScheme::Light,
        }
    );
    // Same size again: nothing to do.
    h.send(EngineCommand::Resize {
        viewport: Size::new(500.0, 300.0),
        scale: 2.0,
    });
    assert!(h.shutdown().is_empty());
}

#[test]
fn hidden_tab_emits_no_frames_until_shown() {
    let home = home_doc();
    let h = Harness::new(Arc::new(home_fetcher()), vec![home.doc.clone()]);
    h.send(EngineCommand::SetVisible(false));
    h.navigate(HOME);
    let events = h.until_loaded();
    assert_eq!(
        names(&events),
        [
            "LoadStarted",
            "NavigationCommitted",
            "TitleChanged",
            "LoadFinished"
        ]
    );
    // Resizing while hidden is deferred too.
    h.send(EngineCommand::Resize {
        viewport: Size::new(640.0, 480.0),
        scale: 1.0,
    });
    h.send(EngineCommand::SetVisible(true));
    let EngineEvent::FrameReady(frame) = h.next() else {
        panic!("expected frame")
    };
    assert_eq!(frame.generation, 1);
    assert_eq!(frame.document_size.width, 640.0);
    h.send(EngineCommand::SetVisible(true));
    h.send(EngineCommand::SetVisible(false));
    h.send(EngineCommand::SetVisible(true));
    let events = h.shutdown();
    assert_eq!(
        names(&events),
        ["FrameReady"],
        "one frame per show, none while visible already"
    );
}

fn gated(gate: &str) -> (Arc<GatedFetcher>, Receiver<()>, Sender<()>) {
    let (started_tx, started) = mpsc::channel();
    let (release, release_rx) = mpsc::channel();
    let fetcher = GatedFetcher {
        inner: home_fetcher().with("https://other.test/", "text/html", "other"),
        gate: gate.to_owned(),
        started: Mutex::new(started_tx),
        release: Mutex::new(release_rx),
    };
    (Arc::new(fetcher), started, release)
}

#[test]
fn stop_during_stylesheet_fetch_abandons_load() {
    let home = home_doc();
    let (fetcher, started, release) = gated("https://example.com/a.css");
    let h = Harness::new(fetcher, vec![home.doc.clone()]);
    h.navigate(HOME);
    started.recv_timeout(TIMEOUT).unwrap();
    h.send(EngineCommand::Stop);
    // Give the engine a chance to see Stop while the fetch is still blocked.
    std::thread::sleep(Duration::from_millis(50));
    release.send(()).unwrap();
    let events = h.until_loaded();
    assert_eq!(
        names(&events),
        [
            "LoadStarted",
            "NavigationCommitted",
            "TitleChanged",
            "LoadFailed"
        ]
    );
    assert_eq!(
        events[3],
        EngineEvent::LoadFailed {
            url: url_of(HOME),
            error: Error::Cancelled
        }
    );
    assert!(
        h.style.calls.lock().unwrap().is_empty(),
        "styles never computed"
    );
    assert!(h.shutdown().is_empty(), "no frame after Stop");
}

#[test]
fn stop_during_document_fetch_never_commits() {
    let (fetcher, started, release) = gated(HOME);
    let h = Harness::new(fetcher, vec![]);
    h.navigate(HOME);
    started.recv_timeout(TIMEOUT).unwrap();
    h.send(EngineCommand::Stop);
    std::thread::sleep(Duration::from_millis(50));
    release.send(()).unwrap();
    let events = h.until_loaded();
    assert_eq!(
        events,
        [
            EngineEvent::LoadStarted { url: url_of(HOME) },
            EngineEvent::LoadFailed {
                url: url_of(HOME),
                error: Error::Cancelled
            }
        ]
    );
    assert!(h.shutdown().is_empty());
}

#[test]
fn new_navigation_supersedes_running_load() {
    let home = home_doc();
    let (fetcher, started, release) = gated("https://example.com/c.css");
    let h = Harness::new(fetcher, vec![home.doc.clone()]);
    h.navigate(HOME);
    started.recv_timeout(TIMEOUT).unwrap();
    h.navigate("https://other.test/");
    release.send(()).unwrap();
    let first = h.until_loaded();
    assert_eq!(
        names(&first),
        [
            "LoadStarted",
            "NavigationCommitted",
            "TitleChanged",
            "LoadFailed"
        ]
    );
    let second = h.until_loaded();
    assert_eq!(
        names(&second),
        [
            "LoadStarted",
            "NavigationCommitted",
            "FrameReady",
            "LoadFinished"
        ]
    );
    assert_eq!(
        second[1],
        EngineEvent::NavigationCommitted {
            url: url_of("https://other.test/")
        }
    );
    let EngineEvent::FrameReady(frame) = &second[2] else {
        unreachable!()
    };
    assert_eq!(frame.generation, 1);
    h.shutdown();
}

#[test]
fn shutdown_during_load_exits_quietly() {
    let home = home_doc();
    let (fetcher, started, release) = gated("https://example.com/a.css");
    let h = Harness::new(fetcher, vec![home.doc.clone()]);
    h.navigate(HOME);
    started.recv_timeout(TIMEOUT).unwrap();
    h.send(EngineCommand::Shutdown);
    release.send(()).unwrap();
    let events = h.until(|e| *e == EngineEvent::Exited);
    assert_eq!(
        names(&events),
        [
            "LoadStarted",
            "NavigationCommitted",
            "TitleChanged",
            "Exited"
        ]
    );
    assert_thread_ended(&h.events);
}

#[test]
fn panicking_layout_shows_crash_page_and_tab_survives() {
    let home = home_doc();
    let h = Harness::new(Arc::new(home_fetcher()), vec![home.doc.clone()]);
    h.layout.panic.store(true, Ordering::SeqCst);
    h.navigate(HOME);
    let mut events = h.until_loaded();
    events.push(h.next());
    assert_eq!(
        names(&events),
        [
            "LoadStarted",
            "NavigationCommitted",
            "TitleChanged",
            "LoadFailed",
            "FrameReady"
        ]
    );
    match &events[3] {
        EngineEvent::LoadFailed {
            url,
            error: Error::Other(message),
        } => {
            assert_eq!(url.as_str(), HOME);
            assert!(
                message.contains("crashed") && message.contains("fake layout exploded"),
                "{message}"
            );
        }
        other => panic!("unexpected {other:?}"),
    }
    let frame = frames(&events)[0];
    assert!(
        frame
            .display_list
            .items
            .iter()
            .any(|i| matches!(i, DisplayItem::Glyphs { .. }))
    );

    // The crash page follows resizes; the tab can load again afterwards.
    h.send(EngineCommand::Resize {
        viewport: Size::new(400.0, 300.0),
        scale: 1.0,
    });
    let EngineEvent::FrameReady(frame) = h.next() else {
        panic!("expected crash frame")
    };
    assert_eq!(frame.document_size, Size::new(400.0, 300.0));
    h.layout.panic.store(false, Ordering::SeqCst);
    h.navigate(HOME);
    assert_eq!(names(&h.until_loaded()).last(), Some(&"LoadFinished"));
    h.shutdown();
}

#[test]
fn shutdown_replies_exited_and_ends_thread() {
    let home = home_doc();
    let h = Harness::new(Arc::new(home_fetcher()), vec![home.doc.clone()]);
    h.navigate(HOME);
    h.until_loaded();
    assert!(h.shutdown().is_empty());
}

#[test]
fn dropping_sender_ends_thread_without_exited() {
    let h = Harness::new(Arc::new(MapFetcher::new()), vec![]);
    let Harness { tx, events, .. } = h;
    drop(tx);
    assert_thread_ended(&events);
}

#[test]
fn input_before_any_page_is_ignored() {
    let h = Harness::new(Arc::new(MapFetcher::new()), vec![]);
    h.input(InputEvent::MouseMove {
        pos: Point::new(1.0, 1.0),
    });
    h.send(EngineCommand::Stop);
    h.send(EngineCommand::SetVisible(true));
    assert!(h.shutdown().is_empty());
}
