//! JavaScript contract (phase 2, PLAN.md §8).
//!
//! Three roles:
//! - [`ScriptService`] — process-wide, in [`crate::EngineServices::script`]
//!   (`None` = JavaScript disabled). Implemented by `lumen-script`
//!   (`ScriptEngine`, QuickJS-NG via rquickjs). Owns process-wide state
//!   such as `localStorage`.
//! - [`ScriptContext`] — one JS realm (QuickJS runtime + context) for **one
//!   document** of one tab. Created lazily by the page engine on the tab
//!   thread, only when the document has something to run (a script, an
//!   inline `on*` handler being dispatched, a `javascript:` URL), and
//!   dropped with the document (navigation, tab discard). Not `Send`: it
//!   lives and dies on its tab thread.
//! - [`ScriptHost`] — implemented by `lumen-page`: owns the document, styles
//!   and layout and gives script synchronous access to them (style/layout
//!   flushes for `getComputedStyle`/`getBoundingClientRect`), plus the shell
//!   channel (console, navigation, dialogs).
//!
//! Ownership: the page keeps its per-document state in an
//! `Rc<RefCell<…>>` implementing [`ScriptHost`] and hands a clone to
//! [`ScriptService::create_context`]. Native DOM functions borrow the host
//! only for the duration of one DOM operation. The page **must not** hold a
//! borrow of its state while calling into a [`ScriptContext`], and host
//! methods never call back into the context (no re-entrancy). All calls
//! happen on the tab thread.

use std::any::Any;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A finished subresource fetch, as `PerformanceResourceTiming` reports it.
/// `start`/`end` are Instant values (the script engine converts them to
/// `performance.now()`-relative milliseconds).
#[derive(Clone, Debug)]
pub struct ResourceTiming {
    pub url: String,
    /// What the document may read of the response.
    pub tainting: crate::net::Tainting,
    /// `PerformanceResourceTiming.initiatorType`: `script`, `link`, `img`,
    /// `css`, `fetch`, `xmlhttprequest`, `other`.
    pub initiator: String,
    pub start: Instant,
    pub end: Instant,
    pub transfer_size: u64,
    pub encoded_body_size: u64,
    pub decoded_body_size: u64,
    /// What the network layer knows (`None`: cached or not from the network).
    pub fetch: Option<crate::net::FetchTiming>,
}

/// How the document came (`PerformanceNavigationTiming`).
#[derive(Clone, Debug)]
pub struct NavigationTiming {
    pub kind: crate::msg::LoadKind,
    /// When the navigation started: the document's time origin.
    pub start: Instant,
    /// When the document's bytes were there.
    pub end: Instant,
    pub fetch: Option<crate::net::FetchTiming>,
    pub status: u16,
    pub body_size: u64,
}

/// Something `PerformanceObserver` reports that only the page engine sees.
#[derive(Clone, Debug)]
pub enum Vital {
    /// A larger paint of text or an image than any before.
    LargestPaint {
        element: NodeId,
        size: f64,
        image: bool,
    },
    LayoutShift {
        value: f64,
        recent_input: bool,
        sources: Vec<ShiftSource>,
    },
    /// The first paint of an element with an `elementtiming` attribute: its
    /// visible part, relative to the viewport, and an image's natural size.
    ElementPaint {
        element: NodeId,
        identifier: String,
        id: String,
        rect: Rect,
        natural: Option<(u32, u32)>,
    },
    /// The engine was busy without a break.
    LongTask { start: Instant, duration: Duration },
}

/// Where a navigation goes (`PageSwapEvent.activation`): `key` and `id` as
/// in the session history, `state` serialized.
#[derive(Clone, Debug, PartialEq)]
pub struct NextEntry {
    /// `NavigationType`.
    pub kind: &'static str,
    pub key: u64,
    pub id: u64,
    pub url: String,
    pub index: i32,
    pub state: Option<String>,
}

/// One custom highlight: its `::highlight()` and its ranges as
/// `(start node, offset, end node, offset)`, in tree order each.
#[derive(Clone, Debug, PartialEq)]
pub struct CustomHighlight {
    pub which: PseudoElement,
    pub ranges: Vec<(NodeId, u32, NodeId, u32)>,
}

/// A box a layout shift moved: its visible part before and after, relative
/// to the viewport.
#[derive(Clone, Debug)]
pub struct ShiftSource {
    pub node: NodeId,
    pub before: Rect,
    pub after: Rect,
}

impl ResourceTiming {
    /// A resource row whose request and response timestamps are `now` (hosts
    /// that do not time their fetches).
    pub fn now(
        url: impl Into<String>,
        initiator: impl Into<String>,
        encoded_body_size: u64,
    ) -> ResourceTiming {
        let now = Instant::now();
        ResourceTiming {
            url: url.into(),
            tainting: Default::default(),
            initiator: initiator.into(),
            start: now,
            end: now,
            transfer_size: encoded_body_size,
            encoded_body_size,
            decoded_body_size: encoded_body_size,
            fetch: None,
        }
    }
}

/// `NavigateEvent.navigationType`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavigationType {
    Push,
    Replace,
    Reload,
    Traverse,
}

impl NavigationType {
    pub fn as_str(self) -> &'static str {
        match self {
            NavigationType::Push => "push",
            NavigationType::Replace => "replace",
            NavigationType::Reload => "reload",
            NavigationType::Traverse => "traverse",
        }
    }
}

/// A navigation as [`ScriptContext::navigate_event`] tells it.
#[derive(Clone, Debug)]
pub struct NavigateEvent<'a> {
    pub kind: NavigationType,
    pub url: &'a Url,
    pub same_document: bool,
    pub user_initiated: bool,
    pub cancelable: bool,
    /// The link followed.
    pub source: Option<NodeId>,
    /// `<a download>`: the suggested name.
    pub download: Option<&'a str>,
    /// Traversals: [`crate::msg::NavEntry::id`] of the destination.
    pub entry: Option<u64>,
}

impl<'a> NavigateEvent<'a> {
    pub fn new(kind: NavigationType, url: &'a Url, same_document: bool) -> NavigateEvent<'a> {
        NavigateEvent {
            kind,
            url,
            same_document,
            user_initiated: false,
            cancelable: true,
            source: None,
            download: None,
            entry: None,
        }
    }
}

/// What the page's `navigate` listeners decided.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NavigateResult {
    #[default]
    Proceed,
    /// Canceled, or script carries it out (`intercept()`).
    Stop,
    /// Commit it; script restores the scroll offset when it is done.
    KeepScroll,
}

use crate::canvas::ElementImage;
use crate::dom::{Document, NodeId};
use crate::forms::{TextSelection, Validity};
use crate::geom::{Point, Rect, Size};
use crate::media::VideoSurfaceRef;
use crate::msg::{
    DialogReply, DialogRequest, EngineEvent, Key, KeyEvent, Modifiers, MouseButton, NamedKey,
    PopupShape, SessionEntry, TabId, WindowPlace,
};
use crate::style::{ColorScheme, ComputedStyle, PseudoElement};
use crate::{EngineServices, Url};

/// Process-wide script service. Implemented by `lumen-script`.
pub trait ScriptService: Send + Sync {
    /// Create a realm for the document owned by `host`. Called on the tab
    /// thread. `services` gives the context the fetcher (`fetch`, XHR,
    /// modules, `document.cookie`), the HTML parser (`innerHTML`) and the
    /// style engine (`querySelector`, `matches`).
    fn create_context(
        &self,
        host: Rc<RefCell<dyn ScriptHost>>,
        services: &EngineServices,
    ) -> Box<dyn ScriptContext>;

    /// Start compiling a classic script off the tab thread as soon as its
    /// text is known (called on fetch helpers). `source` and `url` must be
    /// exactly what a later [`ScriptContext::run_classic`] receives
    /// (`external`: run with an element that has `src`), which then only
    /// runs the compiled code; anything else is simply compiled there as
    /// usual. `wait`: return once compiled, so the script reaches the tab
    /// thread ready to run. Services without background compilation keep
    /// this default, which does nothing.
    fn precompile_classic(&self, source: &str, url: &Url, external: bool, wait: bool) {
        let _ = (source, url, external, wait);
    }

    /// Whether documents of `origin` need a realm even when they have no
    /// script: a service worker counts them among its clients.
    fn serves(&self, origin: &crate::Origin) -> bool {
        let _ = origin;
        false
    }

    /// Whether the user's switch `name` is on for the page at `url`; `usual`:
    /// where it is not set for the site. (A site's process asks the browser:
    /// not for every event.)
    fn switched(&self, url: &Url, name: crate::permissions::PermissionName, usual: bool) -> bool {
        let _ = (url, name);
        usual
    }

    /// Where the profile keeps what its sites store, for their own processes:
    /// this one leaves it to them from now on (`None`: nothing is kept).
    fn hand_over(&self) -> Option<crate::disk::Stores> {
        None
    }
}

/// One child browsing context as script sees it (`window.frames`, named
/// access, `iframe.contentWindow`).
#[derive(Clone, Debug, PartialEq)]
pub struct FrameInfo {
    /// The `<iframe>` element in the parent document.
    pub element: NodeId,
    /// `name` attribute (often the target name).
    pub name: String,
    /// Current child URL.
    pub url: Url,
    /// Serialized origin (`"null"` for an opaque sandboxed origin).
    pub origin: String,
    /// Same origin as the parent document (script may access its DOM).
    pub same_origin: bool,
    /// The child's document finished loading.
    pub loaded: bool,
    /// Its browsing context ([`ScriptHost::context`]), once it has one.
    pub context: Option<u32>,
}

/// Where a browsing context is among those that can reach each other: the
/// frames of a tab, the windows they opened and the ones that opened them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ContextInfo {
    /// `window.parent`, `None` for a tab's own.
    pub parent: Option<u32>,
    pub top: u32,
    pub opener: Option<u32>,
    /// Its frames in tree order, with their names.
    pub frames: Vec<(u32, String)>,
}

/// What became of a navigation with a target ([`ScriptHost::navigate_target`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Targeted {
    /// The target is this document's own browsing context.
    Here,
    /// This other one; it navigates.
    Context(u32),
    /// A frame that has no context yet navigates once it does.
    Frame,
    /// There is one, but this document may not navigate it.
    Refused,
    /// `_blank`, or no context has this name.
    Missing,
}

/// Viewport facts script can observe (`innerWidth`, `scrollY`,
/// `devicePixelRatio`, `document.visibilityState`, `document.hasFocus()`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewportInfo {
    /// CSS px.
    pub size: Size,
    /// Shell scroll offset (document px at the viewport's top-left).
    pub scroll: Point,
    pub device_pixel_ratio: f32,
    pub visible: bool,
    /// The page area has keyboard focus.
    pub focused: bool,
    /// The user's color-scheme preference (`SetColorScheme`), independent of
    /// the page's used scheme; drives `prefers-color-scheme` in `matchMedia`.
    pub preferred_color_scheme: ColorScheme,
    /// The document is laid out for printing (`matchMedia('print')`);
    /// `size` is then the page area.
    pub print: bool,
}

/// A step of the print flow ([`ScriptHost::print`]), in order; script fires
/// `beforeprint` after `Settings`, the media-query `change` events after
/// `Media`, and `afterprint` and `change` events after `Pages` returns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrintStep {
    /// Get print settings (the shell is asked unless the browser started
    /// the job). `false`: nothing is printed now (refused, already
    /// printing, a frame, or deferred until `load`); no further steps.
    Settings,
    /// Switch the document to print media (page-area viewport).
    Media,
    /// Lay out and paginate, hand the pages to the shell, wait until its
    /// print dialog closes and switch back to the screen.
    Pages,
}

/// What script does with a document's view transition
/// ([`ScriptHost::view_transition`]).
#[derive(Clone, Debug, PartialEq)]
pub enum TransitionStep {
    /// Its types; `None`: there is no transition any more.
    Types(Option<Vec<Box<str>>>),
    /// Keep the old state; no frame shows until the next step.
    Capture,
    /// Animate to the new state.
    Activate,
    /// Fails when it cannot go on (the viewport was resized).
    Check,
    /// Free it and show the page.
    End,
}

/// `scrollIntoView` alignment (CSSOM View `ScrollLogicalPosition`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScrollAlignment {
    #[default]
    Start,
    Center,
    End,
    Nearest,
    /// `scrollIntoViewIfNeeded()` and focus moves: nothing when visible,
    /// the nearest edge when partly visible, else centered.
    CenterIfNeeded,
}

/// Inner-scroll geometry of a scroll-container element.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ElementScroll {
    /// Current `scrollLeft`/`scrollTop`.
    pub offset: Point,
    /// `scrollWidth`/`scrollHeight` (content plus padding, at least the
    /// client size).
    pub scroll: Size,
    /// `clientWidth`/`clientHeight` (padding box without scrollbar gutters).
    pub client: Size,
}

/// A native-controls action the page applies to a media element's player
/// (sent through [`ScriptContext::media_control`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MediaControl {
    TogglePlay,
    ToggleMute,
    /// Fraction of the seekable duration, `0.0..=1.0`.
    Seek(f64),
    /// By this fraction of the duration.
    SeekBy(f64),
    /// `0.0..=1.0`.
    Volume(f64),
    VolumeBy(f64),
    ToggleFullscreen,
    /// Show the next caption track; none after the last.
    NextCaptions,
    /// The next of the usual speeds; the slowest after the fastest.
    NextSpeed,
    /// Into a window of its own, or back.
    TogglePicture,
}

/// A `postMessage` to another window: its data as the script engine wrote
/// it, and what it transfers. The engine takes back whatever the message
/// carries when the last copy goes away undelivered.
#[derive(Clone, Default)]
pub struct PostedMessage {
    json: String,
    /// The ports it brings into another process ([`PortLinks`]).
    pub links: Vec<String>,
    /// (Only dropped: see above.)
    _cargo: Option<Arc<dyn Any + Send + Sync>>,
}

impl PostedMessage {
    pub fn new(json: String, cargo: Option<Arc<dyn Any + Send + Sync>>) -> PostedMessage {
        PostedMessage {
            json,
            links: Vec::new(),
            _cargo: cargo,
        }
    }

    /// As it goes from one process to another, or arrives there.
    pub fn linked(json: String, links: Vec<String>) -> PostedMessage {
        PostedMessage {
            json,
            links,
            _cargo: None,
        }
    }

    pub fn json(&self) -> &str {
        &self.json
    }
}

impl From<&str> for PostedMessage {
    fn from(json: &str) -> PostedMessage {
        PostedMessage::new(json.to_owned(), None)
    }
}

impl PartialEq for PostedMessage {
    fn eq(&self, other: &PostedMessage) -> bool {
        self.json == other.json
    }
}

impl std::fmt::Debug for PostedMessage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("PostedMessage").field(&self.json).finish()
    }
}

/// What passes between the two ends of a `MessagePort` in two processes.
#[derive(Clone, Debug, PartialEq)]
pub enum PortNews {
    Message(PostedMessage),
    /// The other end is gone.
    Closed,
}

/// Sends news over a link.
pub type PortWay = Arc<dyn Fn(&str, PortNews) + Send + Sync>;

/// The ports of a process with ends in others. A port that goes there with a
/// message leaves its place behind, and both are connected by a link, whose
/// name is the ticket that the port travels under.
pub trait PortLinks: Send + Sync {
    /// How news gets to the other processes.
    fn connect(&self, way: PortWay);

    /// `message` leaves this process: `send` gets it as it goes, before any
    /// news of its links does.
    fn ship(&self, message: PostedMessage, send: &mut dyn FnMut(PostedMessage));

    /// It has arrived here.
    fn land(&self, message: PostedMessage) -> PostedMessage;

    /// News from the other end of `link`.
    fn told(&self, link: &str, news: PortNews);
}

/// The page engine's side of the script contract (one per document).
/// Implemented by `lumen-page`.
pub trait ScriptHost {
    fn document(&self) -> &Document;

    /// Mutations must use the recording methods of [`Document`] so the page
    /// can restyle/relayout incrementally.
    fn document_mut(&mut self) -> &mut Document;

    /// Apply pending DOM changes to styles and return the computed style of
    /// `element` (or of its pseudo-element). `None` for nodes without a style
    /// (detached, inside `display: none`, no such pseudo-element). Its
    /// lengths are the ones before zooming ([`crate::zoom`]).
    fn computed_style(
        &mut self,
        element: NodeId,
        pseudo: Option<PseudoElement>,
    ) -> Option<Arc<ComputedStyle>>;

    /// The `zoom` of `element` (or of its pseudo-element) and its ancestors:
    /// the methods here give places and sizes as shown, script gets them
    /// divided by this. Of the styles there are, 1 without a box.
    fn zoom(&mut self, element: NodeId, pseudo: Option<PseudoElement>) -> f32 {
        let _ = (element, pseudo);
        1.0
    }

    /// Where a scroll of `scroller` (`None`: the document) to `to` ends by
    /// scroll snapping; `None` when it does not snap. `relative`: it is a
    /// scroll by a distance.
    fn snap_target(
        &mut self,
        scroller: Option<NodeId>,
        to: Point,
        relative: bool,
    ) -> Option<Point> {
        let _ = (scroller, to, relative);
        None
    }

    /// Take a step of the document's view transition; the error is a
    /// `DOMException`'s `name: message`.
    fn view_transition(&mut self, step: TransitionStep) -> Result<(), String> {
        let _ = step;
        Ok(())
    }

    /// Used `width`, `height` and `transform` of the `::view-transition-group()`
    /// node `group`, in the old and in the new state.
    fn transition_places(&mut self, group: NodeId) -> Vec<String> {
        let _ = group;
        Vec::new()
    }

    /// Bring style and layout up to date and return the border boxes (document
    /// px) of all fragments generated by `node`, in fragment order (empty when
    /// not rendered). `getBoundingClientRect` = union − scroll;
    /// `offsetWidth`/`clientWidth` derive from the first rect.
    fn layout_rects(&mut self, node: NodeId) -> Vec<Rect>;

    /// Whether `node` has boxes for script only: a closed `<details>` or
    /// `content-visibility: hidden` hides it.
    fn concealed(&mut self, node: NodeId) -> bool {
        let _ = node;
        false
    }

    /// [`Self::layout_rects`] of the bytes `bytes` of a text node.
    fn text_rects(&mut self, node: NodeId, bytes: std::ops::Range<usize>) -> Vec<Rect> {
        let _ = bytes;
        self.layout_rects(node)
    }

    /// Used margins and padding (px) of `node`'s first fragment, for the
    /// resolved values of `margin-*`/`padding-*` (`getComputedStyle` gives
    /// `auto` and percentages as px); `None` when not rendered.
    fn layout_edges(
        &mut self,
        node: NodeId,
    ) -> Option<(crate::geom::EdgeSizes, crate::geom::EdgeSizes)> {
        let _ = node;
        None
    }

    /// The border box of `node`'s first fragment in layout geometry (before
    /// transforms), for the resolved values of `width`/`height` and the
    /// origin properties; `None` when not rendered.
    fn layout_box(&mut self, node: NodeId) -> Option<crate::geom::Rect> {
        let _ = node;
        None
    }

    /// The border and padding boxes of `node` in layout geometry: before
    /// transforms and scrolling, with sticky displacements (`offsetTop` &
    /// co.). Of an inline element's boxes, the first one's corner and the
    /// size of them all; `None` when not rendered.
    fn offset_box(&mut self, node: NodeId) -> Option<(crate::geom::Rect, crate::geom::Rect)> {
        let rects = self.layout_rects(node);
        let all = rects.iter().copied().reduce(|a, b| a.union(&b))?;
        let rect = crate::geom::Rect::new(rects[0].x, rects[0].y, all.width, all.height);
        Some((rect, rect))
    }

    /// What `node.focus()` focuses (`kind`: `node` is of a focusable kind):
    /// nothing when it is not rendered, hidden or inert, a shadow host's
    /// delegate. Hosts without styles focus every such element.
    fn focus_target(&mut self, node: NodeId, kind: bool) -> Option<NodeId> {
        kind.then_some(node)
    }

    /// Whether the frame of `element` can have the focus because something in
    /// it does: `visibility: hidden` frames can, those not rendered cannot.
    fn frame_takes_focus(&mut self, element: NodeId) -> bool {
        let _ = element;
        true
    }

    /// `scrollWidth`/`scrollHeight` of a box that is no scroll container:
    /// its padding box grown over what sticks out; `None` when `node` has
    /// no such box.
    fn overflow_size(&mut self, node: NodeId) -> Option<Size> {
        let _ = node;
        None
    }

    /// The sizes of the boxes of `nodes`, laid out now, for resize observers.
    fn box_sizes(&mut self, nodes: &[NodeId]) -> Vec<crate::sight::BoxSizes> {
        vec![Default::default(); nodes.len()]
    }

    /// How the targets of `query` show in the layout there is, for
    /// intersection observers.
    fn sights(&mut self, query: &crate::sight::SightQuery<'_>) -> Vec<crate::sight::Sight> {
        vec![Default::default(); query.targets.len()]
    }

    /// Numbers that change with every layout, and whenever a box may show
    /// elsewhere (layout, scrolling, transforms, clips, the frame's place).
    fn geometry_epochs(&self) -> (u64, u64) {
        (0, 0)
    }

    /// `Element.animate()`: run or change an animation.
    fn set_animation(&mut self, animation: crate::style::ScriptAnimation) {
        let _ = animation;
    }

    /// Animation `id` of `node` has no effect any more.
    fn remove_animation(
        &mut self,
        node: NodeId,
        pseudo: Option<crate::style::PseudoElement>,
        id: u32,
    ) {
        let _ = (node, pseudo, id);
    }

    /// Change a running CSS animation or transition of `node`.
    fn control_motion(
        &mut self,
        node: NodeId,
        pseudo: Option<crate::style::PseudoElement>,
        name: &str,
        transition: bool,
        control: crate::style::MotionControl,
    ) {
        let _ = (node, pseudo, name, transition, control);
    }

    /// Bring styles up to date and return what that did to CSS animations
    /// and transitions, as [`ScriptContext::motion`] gets it otherwise.
    fn take_motion(&mut self) -> Vec<crate::style::MotionEvent> {
        Vec::new()
    }

    /// What the `animation-timeline` of `node`'s CSS animation `name` watches
    /// (`None`: the clock, or nothing).
    fn animation_timeline(
        &mut self,
        _node: NodeId,
        _name: &str,
    ) -> Option<crate::timeline::Watched> {
        None
    }

    /// Where a scroll timeline is; `None` when it is inactive.
    fn timeline_position(
        &mut self,
        _watched: &crate::timeline::Watched,
    ) -> Option<crate::timeline::Position> {
        None
    }

    /// The nearest scroll container around `node` (`None`: the viewport).
    fn scroller_of(&mut self, _node: NodeId) -> Option<NodeId> {
        None
    }

    /// The CSS `transform` of the SVG element `node` (inside an image) as a
    /// map of its parent's user space; `None` without one.
    fn svg_transform(&mut self, node: NodeId) -> Option<crate::geom::Affine> {
        let _ = node;
        None
    }

    /// The resolved `top`/`right`/`bottom`/`left` of `node`'s positioned box
    /// ([`crate::layout::LayoutTree::resolved_insets`]); `None` when static
    /// or not rendered.
    fn layout_insets(&mut self, node: NodeId) -> Option<crate::geom::Edges<Option<f32>>> {
        let _ = node;
        None
    }

    /// Register the font file `data` as the script `FontFace` `face` for
    /// this document (`document.fonts.add` of a loaded face) and relayout;
    /// `false` when the data is not a usable font.
    fn add_font_face(&mut self, face: crate::style::FontFace, data: Vec<u8>) -> bool {
        let _ = (face, data);
        false
    }

    /// The document's `@font-face` rules (`document.fonts` lists them), with
    /// the loads its text asks for started.
    fn css_font_faces(&mut self) -> Vec<(crate::style::FontFace, crate::style::FontStatus)> {
        Vec::new()
    }

    /// Another number whenever [`Self::css_font_faces`] says something else,
    /// with the same loads started: pages ask for their fonts all the time.
    fn css_fonts_version(&mut self) -> u64 {
        0
    }

    /// The faces of [`Self::css_font_faces`] (by index) that `text` in
    /// `families` (lowercase) at `weight` and `style` uses; starts loading
    /// them if `load`.
    fn match_font_faces(
        &mut self,
        families: &[String],
        weight: crate::style::FontWeight,
        style: crate::style::FontStyle,
        text: &str,
        load: bool,
    ) -> Vec<usize> {
        let _ = (families, weight, style, text, load);
        Vec::new()
    }

    /// Script changed the document's selection (`Selection` API): anchor
    /// and focus boundary points (text offsets in UTF-16 code units),
    /// `None` = no selection. The page paints it.
    fn set_document_selection(&mut self, selection: Option<(NodeId, u32, NodeId, u32)>) {
        let _ = selection;
    }

    /// `Selection.modify()`: the document selection moved or extended by
    /// `granularity` (`character`, `word`, `line`, `lineboundary`, …) in
    /// rendered order; the new anchor and focus, `None` when the host has
    /// no rendering, no selection or does not know the granularity.
    fn modify_selection(
        &mut self,
        extend: bool,
        forward: bool,
        granularity: &str,
    ) -> Option<(NodeId, u32, NodeId, u32)> {
        let _ = (extend, forward, granularity);
        None
    }

    /// The document selection's text as `Selection.toString()` gives it
    /// (rendered text with block line breaks, like `innerText`); `None`
    /// when the host has no rendering (the range's text is used).
    fn document_selection_text(&mut self) -> Option<String> {
        None
    }

    /// Used track lists of grid container `node`, for the resolved values
    /// of `grid-template-columns`/`-rows`; `None` when it is not laid out
    /// as a grid.
    fn grid_tracks(&mut self, node: NodeId) -> Option<crate::layout::GridTracks> {
        let _ = node;
        None
    }

    /// `document.write` made `nodes`: the scripts among them count as the
    /// parser's for content security policies.
    fn scripts_written(&mut self, nodes: &[NodeId]) {
        let _ = nodes;
    }

    /// Of `roots`, the `<script>` elements an insertion just connected that
    /// run during the insertion (HTML "prepare the script element": an
    /// inline classic script executes immediately, before the inserting call
    /// returns): marked started and returned with their text, in order.
    /// External, module and import-map scripts keep running as tasks.
    fn start_inserted_scripts(&mut self, roots: &[NodeId]) -> Vec<(NodeId, String)> {
        let _ = roots;
        Vec::new()
    }

    /// The border box (document px, transformed) of `element`'s
    /// pseudo-element `pseudo`, if it generated a box. `getComputedStyle`
    /// reports the pseudo's own used size for `width`/`height` (the element's
    /// fragments carry the pseudo box's own style, so this filters by it).
    fn pseudo_rect(&mut self, element: NodeId, pseudo: PseudoElement) -> Option<Rect> {
        let _ = (element, pseudo);
        None
    }

    /// Bring layout up to date and return the topmost node painted at
    /// `point` (document px), honoring `visibility` and `pointer-events`
    /// ([`crate::layout::LayoutTree::hit_test_at`] with the current scroll);
    /// for `elementFromPoint`. May be a text node. `None` when nothing is
    /// laid out there.
    fn hit_test(&mut self, point: Point) -> Option<NodeId> {
        let _ = point;
        None
    }

    /// The text position nearest to `point` (document px) in the box hit
    /// there: a text node and a UTF-16 offset; for `caretPositionFromPoint`.
    /// `None` when the box has no text.
    fn caret_at(&mut self, point: Point) -> Option<(NodeId, u32)> {
        let _ = point;
        None
    }

    /// Inner-scroll state of scroll-container `element` (`None` when it is
    /// not one): offsets, `scrollWidth`/`scrollHeight`,
    /// `clientWidth`/`clientHeight` without scrollbars.
    fn element_scroll(&mut self, element: NodeId) -> Option<ElementScroll> {
        let _ = element;
        None
    }

    /// Set scroll-container `element`'s offsets (clamped to its range) and
    /// return the applied `(scrollLeft, scrollTop)`; `None` when the element
    /// does not scroll. Emits the element's `scroll` event asynchronously.
    fn set_element_scroll(&mut self, element: NodeId, x: f32, y: f32) -> Option<Point> {
        let _ = (element, x, y);
        None
    }

    /// `scrollIntoView` of `element`: scrolls every scroll-container
    /// ancestor (nearest first) and then the document viewport. Returns the
    /// viewport target when the document must scroll.
    fn scroll_element_into_view(
        &mut self,
        element: NodeId,
        block: ScrollAlignment,
        inline: ScrollAlignment,
    ) -> Option<Point> {
        let _ = (element, block, inline);
        None
    }

    /// The session-history entry of this document (`history.state`,
    /// `length`, `scrollRestoration`).
    fn session_entry(&self) -> SessionEntry {
        SessionEntry::default()
    }

    /// Script changed the current entry (`pushState`, `replaceState`,
    /// `scrollRestoration`); the caller emits the matching event.
    fn set_session_entry(&mut self, entry: SessionEntry) {
        let _ = entry;
    }

    /// Script navigates to `url`: when that only changes the fragment,
    /// commit it here (URL, `:target`, session entry, `HistoryUpdate`, the
    /// queued `hashchange`) and return `true`; the realm then fires
    /// `popstate`, moves focus and scrolls. `false`: a navigation the shell
    /// decides (the default, for hosts without fragment support).
    fn navigate_fragment(&mut self, url: &Url, replace: bool) -> bool {
        let _ = (url, replace);
        false
    }

    /// The element the document URL's fragment names.
    fn fragment_target(&self) -> Option<NodeId> {
        None
    }

    /// Where the document scrolls for its URL's fragment (`#top` and `#`:
    /// the start); `None` when the fragment names nothing.
    fn fragment_point(&mut self) -> Option<Point> {
        None
    }

    /// `oldURL` and `newURL` of the `hashchange` being dispatched.
    fn hash_change(&self) -> Option<(Url, Url)> {
        None
    }

    /// Move keyboard/scroll focus to the innermost scroll container around
    /// `element` (pointer press, so arrow/Page keys scroll it).
    fn focus_scroll_container(&mut self, element: NodeId) {
        let _ = element;
    }

    /// Bring layout up to date and return the scrollable document size
    /// (`scrollWidth`/`scrollHeight` of the document element).
    /// Intrinsic size and load state of an `<img>` (`naturalWidth`,
    /// `complete`, `decode()`), connected or not.
    fn image_state(&mut self, element: NodeId) -> (u32, u32, ImageState) {
        let _ = element;
        (0, 0, ImageState::Empty)
    }

    /// The URL an `<img>` chose from `srcset`, `<picture>` and `src`
    /// (`currentSrc`).
    fn image_source(&mut self, element: NodeId) -> Option<String> {
        let _ = element;
        None
    }

    /// Bring styles up to date and return the computed value of custom
    /// property `name` on `element` (`None` when unset).
    fn custom_property(&mut self, element: NodeId, name: &str) -> Option<String> {
        let _ = (element, name);
        None
    }

    fn document_size(&mut self) -> Size;

    /// What this document's requests and navigations are made as. Default:
    /// a top-level document.
    fn client(&self) -> crate::net::Client {
        crate::net::Client::top(self.document().url.clone())
    }

    fn viewport(&self) -> ViewportInfo;

    /// A frame's viewport follows its box in the parent document, which script
    /// may just have changed, and the scroll position what a layout moves
    /// ([`Self::viewport`] is asked next).
    fn settle_viewport(&mut self) {}

    /// How this document came; `None` in hosts that do not load it.
    fn navigation_timing(&self) -> Option<NavigationTiming> {
        None
    }

    /// A page observes layout shifts from now on.
    fn observe_layout_shifts(&mut self) {}

    /// `requestPointerLock()` on `node` (`unadjusted`: raw movement), or its
    /// end. The answer is [`ScriptContext::pointer_lock`].
    fn lock_pointer(&mut self, _node: Option<NodeId>, _unadjusted: bool) {}

    /// `requestFullscreen()` of `node`, or its end. `true`: the answer comes
    /// with [`ScriptContext::fullscreen`]; else it just is so.
    fn ask_fullscreen(&mut self, _node: Option<NodeId>) -> bool {
        false
    }

    /// `requestPictureInPicture()` of the video `node`, or its end. The
    /// answer is [`ScriptContext::picture_in_picture`]; `false`: there is no
    /// picture to show.
    fn picture_in_picture(&mut self, _node: Option<NodeId>) -> bool {
        false
    }

    /// First paints of elements with `elementtiming` are wanted from now on
    /// (those until the first input always).
    fn observe_element_paints(&mut self) {}

    /// The custom highlights (`CSS.highlights`), lowest first.
    fn set_highlights(&mut self, highlights: Vec<CustomHighlight>) {
        let _ = highlights;
    }

    /// Whether an [`crate::msg::EngineEvent::PermissionPrompt`] reaches
    /// someone who answers it (the shell). Hosts that cannot show prompts
    /// (tests) get every undecided permission request settled at once as
    /// a dismissed prompt.
    fn can_prompt(&self) -> bool {
        false
    }

    /// The tab the document is in, as a page or a frame.
    fn tab(&self) -> Option<TabId> {
        None
    }

    /// Whether the `<link>` element `link` has its style sheet; `false`: it
    /// is not what `integrity` asks for; `None`: not finished, refused or not
    /// found. Hosts that load none let script fetch what it reads.
    fn link_sheet(&mut self, link: NodeId) -> Option<bool> {
        let _ = link;
        Some(true)
    }

    /// Navigate the browsing context named `target` (a name or `_parent` …)
    /// to `url` (`None`: only look it up). The caller does what is left to do
    /// ([`Targeted::Here`], [`Targeted::Missing`]). Hosts without frames have
    /// only this one.
    fn navigate_target(&mut self, url: Option<Url>, target: &str) -> Targeted {
        let _ = url;
        let own = ["", "_self", "_parent", "_top"];
        if own.iter().any(|k| target.eq_ignore_ascii_case(k)) {
            Targeted::Here
        } else {
            Targeted::Missing
        }
    }

    /// This document's browsing context, a number unique in the process
    /// (0: the host has none).
    fn context(&self) -> u32 {
        0
    }

    /// Where the browsing context `id` is; `None` when it is gone, or was cut
    /// off from this one.
    fn context_info(&self, id: u32) -> Option<ContextInfo> {
        let _ = id;
        None
    }

    /// `window.closed` of the browsing context `id`.
    fn context_closed(&self, id: u32) -> bool {
        let _ = id;
        false
    }

    /// Makes sure that the document of a browsing context of this origin on
    /// this thread has its realm; whether it does. The caller must not hold a
    /// borrow of this host while calling it.
    fn context_starter(&self) -> Option<Rc<dyn Fn(u32) -> bool>> {
        None
    }

    /// `window.open` of a window that does not exist yet (`url` `None`:
    /// empty): its browsing context, `None` if it may not open. The user's
    /// gesture is used up. `base`: the empty document's, if script of another
    /// document opens it.
    fn open_window(
        &mut self,
        url: Option<Url>,
        name: &str,
        shape: Option<PopupShape>,
        base: Option<Url>,
    ) -> Option<u32> {
        let _ = (url, name, shape, base);
        None
    }

    /// The tab opened next without a link to this document is a window called
    /// `name`, a small one of this `shape`.
    fn next_window(&mut self, name: &str, shape: Option<PopupShape>) {
        let _ = (name, shape);
    }

    /// Where the browser's window is.
    fn window_place(&self) -> WindowPlace {
        WindowPlace::default()
    }

    /// Where the document's viewport is in that of its tab, CSS px.
    fn corner(&self) -> Point {
        Point::ZERO
    }

    /// Move or size this document's small window.
    fn place_window(&mut self, place: WindowPlace) {
        let _ = place;
    }

    /// Navigate the browsing context `id` for this document (`replace`: its
    /// current entry); whether this document may.
    fn navigate_context(&mut self, id: u32, url: Url, replace: bool) -> bool {
        let _ = (id, url, replace);
        false
    }

    /// Whether this document may close the window `id`; if not, the console
    /// says why.
    fn may_close(&mut self, id: u32) -> bool {
        let _ = id;
        false
    }

    /// Close the window `id`, which this document may ([`Self::may_close`]);
    /// `asked`: its page has agreed.
    fn close_context(&mut self, id: u32, asked: bool) {
        let _ = (id, asked);
    }

    /// This document, or something in it, takes the focus: the documents
    /// around it, which another runtime has, focus its frame.
    fn focus_own_frame(&mut self) {}

    /// The focus left the frame `element`: nothing in it keeps it.
    fn unfocus_frame(&mut self, element: NodeId) {
        let _ = element;
    }

    /// Bring the window `id` to the front, if this document may.
    fn focus_context(&mut self, id: u32) {
        let _ = id;
    }

    /// `window.opener = null`.
    fn disown_opener(&mut self) {}

    /// The nodes leave the document: the browsing contexts of the frames
    /// among and in them are gone at once.
    fn detach_frames(&mut self, nodes: &[NodeId]) {
        let _ = nodes;
    }

    /// Script opened the document for writing (`true`), which ends a
    /// navigation that began before, or has closed it (`false`): it is
    /// loaded.
    fn document_written(&mut self, open: bool) {
        let _ = open;
    }

    /// Script set `window.name`.
    fn set_window_name(&mut self, name: &str) {
        let _ = name;
    }

    /// The user acted in the document before this one, of the same site, or
    /// in one around this frame that lets it play (`allow="autoplay"`): media
    /// may play as if they had in this one.
    fn activated_before(&self) -> bool {
        false
    }

    /// When the user last pressed a key or button in this document
    /// (transient activation), unless script has used it up.
    fn activated_at(&self) -> Option<Instant> {
        None
    }

    /// Whether the user's gesture of `at` has been used up, by any document in
    /// the tab.
    fn gesture_used(&self, at: Instant) -> bool {
        let _ = at;
        false
    }

    /// Script used the user's gesture up (`window.open`).
    fn consume_activation(&mut self) {}

    /// A thread-safe closure that wakes the tab thread's event loop (an
    /// engine command). Worker and network helper threads call it after
    /// queueing an event, so idle pages need no polling. `None` in hosts
    /// without an event loop (tests).
    fn waker(&self) -> Option<Arc<dyn Fn() + Send + Sync>> {
        None
    }

    /// The `sessionStorage` of the tab. Default: one nobody else has.
    fn session_storage(&self) -> crate::web_storage::SessionStorage {
        Default::default()
    }

    /// The click under way is the browser's own doing: no gesture of the
    /// user's.
    fn presses_itself(&self) -> bool {
        false
    }

    /// The user clicked or typed in this document at some time.
    fn user_activated(&self) -> bool {
        false
    }

    /// What of leaving the document comes next.
    fn departing(&mut self, step: Departure) {
        let _ = step;
    }

    /// Fire `beforeunload` in the frames of this document that run on other
    /// threads. Each answers whether it objects, or never.
    fn ask_frames(&mut self) -> Vec<std::sync::mpsc::Receiver<bool>> {
        Vec::new()
    }

    /// The browsing contexts on this thread that are in frames of this
    /// document which are not: [`Self::ask_frames`] leaves them out.
    fn contexts_below(&self) -> Vec<u32> {
        Vec::new()
    }

    /// Forward a script-originated event to the shell. Script emits only
    /// `Console`, `OpenUrl`, `ScrollTo`, `HistoryUpdate` (after it has set
    /// `document.url` itself), `ScrollRestoration`, `HistoryTraverse`,
    /// `AudioPlaying` and (during
    /// user activation, `navigator.clipboard.writeText`) `SetClipboard`;
    /// title changes are detected by the page from the document.
    fn emit(&mut self, event: EngineEvent);

    /// Show a modal dialog and block until the user answers (see
    /// [`DialogRequest`]); returns a cancelled reply if the tab is being
    /// navigated away or shut down meanwhile.
    fn dialog(&mut self, request: DialogRequest) -> DialogReply;

    /// `window.print()` and the browser's print flow, one step at a time
    /// (see [`PrintStep`]). `false` when printing is unavailable.
    fn print(&mut self, step: PrintStep) -> bool {
        let _ = step;
        false
    }

    /// The script about to run is the parser's own: its `document.write`
    /// output goes into the document right after it. Scripts inserted by
    /// other scripts cannot write (browsers ignore them, too), although the
    /// parser may still be waiting for one of its own when they run.
    fn parser_script(&self) -> bool {
        true
    }

    /// `src`, `srcset` or `sizes` of the disconnected `<img>` `element` was
    /// set or removed (`new Image()` preloads). The change log skips
    /// disconnected nodes, so script reports it here; the host fetches the
    /// source and later dispatches `load`/`error` to `element` like for a
    /// connected image. Default: images are not loaded (test hosts).
    fn detached_image_changed(&mut self, element: NodeId) {
        let _ = element;
    }

    /// The disconnected `<video>` or `<audio>` `element` got `<source>`
    /// children, which the change log does not report either: the host calls
    /// [`ScriptContext::media_inserted`] as for a connected one.
    fn detached_sources(&mut self, element: NodeId) {
        let _ = element;
    }

    /// Script set `src` of the connected image or frame `element` to the value it
    /// has, which loads it again (the change log has no change to show).
    fn source_repeated(&mut self, element: NodeId) {
        let _ = element;
    }

    // --- canvas 2D (phase 5) --------------------------------------------------

    /// The surface of the `<canvas>` `element`, created at its bitmap size
    /// (or replaced when `alpha` differs from the earlier `getContext`
    /// option). The page keeps the element→handle mapping (for painting the
    /// canvas as a replaced box and for document lifetime) and returns the
    /// handle; `None` when the bitmap is empty (0 area or over the 32 Mpx
    /// budget).
    fn canvas_element(
        &mut self,
        element: NodeId,
        width: u32,
        height: u32,
        alpha: bool,
    ) -> Option<u32> {
        let _ = (element, width, height, alpha);
        None
    }

    /// `canvas.width`/`canvas.height` changed: reset the bitmap to the new
    /// size and clear it. Returns the (possibly new) surface handle.
    fn canvas_reset(&mut self, element: NodeId, width: u32, height: u32) -> Option<u32> {
        let _ = (element, width, height);
        None
    }

    /// Decoded pixels of an `<img>` or the current frame of a `<video>`
    /// (`drawImage`, `createPattern`, `createImageBitmap`): premultiplied
    /// RGBA8, `None` while not loaded. Default: no pixels (test hosts).
    fn image_pixels(&mut self, element: NodeId) -> Option<ElementImage> {
        let _ = element;
        None
    }

    /// Width, height and origin-clean flag of what [`Self::image_pixels`]
    /// would return, without copying the pixels.
    fn image_info(&mut self, element: NodeId) -> Option<(u32, u32, bool)> {
        self.image_pixels(element)
            .map(|i| (i.width, i.height, i.origin_clean))
    }

    /// Media element `element` gained its surface (`Some`: attach; also sent
    /// when its video size changed, meaning "relayout") or lost it (`None`:
    /// detach). The page keeps its [`crate::media::VideoMap`] and invalidates
    /// layout. Default: media elements show nothing (test hosts).
    fn media_surface_changed(&mut self, element: NodeId, surface: Option<VideoSurfaceRef>) {
        let _ = (element, surface);
    }

    /// The cues to draw over the video `element` changed. Default: none are
    /// drawn.
    fn media_cues_changed(&mut self, element: NodeId, cues: crate::webvtt::Shown) {
        let _ = (element, cues);
    }

    // --- form controls (phase 3, PLAN.md §9) ---------------------------------
    //
    // The page owns HTML's form semantics; script exposes them. None of these
    // dispatch events (no re-entrancy): the script API that requires events
    // (`requestSubmit`, `reset`, `checkValidity`/`reportValidity`, `select`,
    // `click()` activation) fires them itself around these calls. Offsets
    // are UTF-8 byte offsets into the value (script converts from UTF-16).
    // The defaults describe a host without form support (test hosts).

    /// Bring the form-derived [`crate::dom::ElementState`] flags (`CHECKED`,
    /// `DISABLED`, `VALID`, …) up to date with DOM mutations made so far in
    /// this task. Script calls it before selector matching
    /// (`querySelector*`, `matches`, `closest`); every other form method
    /// syncs on its own.
    fn form_sync(&mut self) {}

    /// The validity a form-associated custom element gave itself changed
    /// ([`crate::forms::Internals`]): update the form flags.
    fn internals_changed(&mut self) {}

    /// The next submission of `form` sends `entries` (a `formdata` listener
    /// changed them).
    fn set_form_entries(&mut self, form: NodeId, entries: Vec<(String, crate::forms::EntryValue)>) {
        let _ = (form, entries);
    }

    /// [`Self::form_sync`], also when `element` is in a tree that is not in
    /// the document (yet).
    fn form_sync_around(&mut self, element: NodeId) {
        let _ = element;
        self.form_sync();
    }

    /// The `value` IDL attribute of an `<input>` (any mode), `<textarea>` or
    /// `<select>`; `None` for other elements.
    fn control_value(&mut self, element: NodeId) -> Option<String> {
        let _ = element;
        None
    }

    /// Set the `value` IDL attribute (sanitized; text controls: dirty flag
    /// set, caret moved to the end; `<select>`: selects the first option
    /// with that value, else none). Returns `false` when not allowed
    /// (`InvalidStateError`: a non-empty value on a file input).
    fn set_control_value(&mut self, element: NodeId, value: &str) -> bool {
        let _ = (element, value);
        false
    }

    /// Edit the text of a text control as the user does (`command`: an
    /// `inputType`; `text`: what is inserted), without events. `false`:
    /// nothing changed.
    fn edit_control(&mut self, element: NodeId, command: &str, text: &str) -> bool {
        let _ = (element, command, text);
        false
    }

    /// Whether the user may edit the text of `element`, undo its last edit
    /// and redo an undone one.
    fn control_edits(&mut self, element: NodeId) -> [bool; 3] {
        let _ = element;
        [false; 3]
    }

    /// Set checkedness of a checkbox/radio (dirty; unchecks the rest of a
    /// radio group) or selectedness of an `<option>` (dirty; single-select
    /// `<select>` deselects the others).
    fn set_checked(&mut self, element: NodeId, checked: bool) {
        let _ = (element, checked);
    }

    /// Selection of a text control (`selectionStart`/`End`/`Direction`);
    /// `None` when `element` is not one.
    fn selection(&mut self, element: NodeId) -> Option<TextSelection> {
        let _ = element;
        None
    }

    /// `setSelectionRange`/`select()`/`selectionStart = …` (clamped to the
    /// value and to `char` boundaries).
    fn set_selection(&mut self, element: NodeId, selection: TextSelection) {
        let _ = (element, selection);
    }

    /// The `pattern`s and values the validity of `element` waits for.
    fn pattern_misses(&mut self, element: NodeId) -> Vec<(String, String)> {
        let _ = element;
        Vec::new()
    }

    /// Whether `value` of `element` matches `pattern` (`None`: the pattern
    /// is not a regular expression).
    fn pattern_result(
        &mut self,
        element: NodeId,
        pattern: String,
        value: String,
        matches: Option<bool>,
    ) {
        let _ = (element, pattern, value, matches);
    }

    /// Constraint validation state (`validity`, `willValidate`,
    /// `validationMessage`).
    fn validity(&mut self, element: NodeId) -> Validity {
        let _ = element;
        Validity::default()
    }

    /// `setCustomValidity(message)` (empty clears).
    fn set_custom_validity(&mut self, element: NodeId, message: &str) {
        let _ = (element, message);
    }

    /// `reportValidity()` found `element` invalid and its `invalid` event was
    /// not canceled: focus it, scroll it into view and show the validation
    /// bubble ([`EngineEvent::ValidationMessage`]).
    fn show_validation_message(&mut self, element: NodeId) {
        let _ = element;
    }

    /// The form owner of a form-associated element (`form` attribute,
    /// parser association, else nearest ancestor `<form>`).
    fn form_owner(&mut self, element: NodeId) -> Option<NodeId> {
        let _ = element;
        None
    }

    /// The form's listed elements in tree order (`form.elements`).
    fn form_elements(&mut self, form: NodeId) -> Vec<NodeId> {
        let _ = form;
        Vec::new()
    }

    /// The form's entry list for `submitter` (`new FormData(form, submitter)`;
    /// a file input contributes one entry per selected file, or an empty
    /// file entry).
    fn form_entries(
        &mut self,
        form: NodeId,
        submitter: Option<NodeId>,
    ) -> Vec<(String, crate::forms::EntryValue)> {
        let _ = (form, submitter);
        Vec::new()
    }

    /// The selected files of file input `element` (`input.files`).
    fn selected_files(&mut self, element: NodeId) -> Vec<crate::forms::SelectedFile> {
        let _ = element;
        Vec::new()
    }

    /// Replace the selected files of file input `element` without events
    /// (`input.files = …`, `value = ''`).
    fn set_selected_files(&mut self, element: NodeId, files: Vec<crate::forms::SelectedFile>) {
        let _ = (element, files);
    }

    /// Open the file chooser for file input `element` (`click()`,
    /// `showPicker()` during user activation; script checks activation):
    /// emits [`crate::msg::EngineEvent::FileChooser`] and remembers the
    /// input for the answer. `false` when `element` is no enabled file
    /// input (or a chooser is already open).
    fn open_file_chooser(&mut self, element: NodeId) -> bool {
        let _ = element;
        false
    }

    /// Open the date/time/color picker of `element` (`showPicker()` during
    /// user activation; script checks activation): emits
    /// [`crate::msg::EngineEvent::Picker`]. `false` when `element` is no
    /// enabled, editable date/time/color input.
    fn open_picker(&mut self, element: NodeId) -> bool {
        let _ = element;
        false
    }

    /// The types of the files of the OS file drag being dispatched (empty
    /// without one): all a document may know of them before the drop.
    fn drag_file_types(&self) -> Vec<String> {
        Vec::new()
    }

    /// The files of the `drop` being dispatched. Empty at any other time:
    /// the page can reach whatever its realm is given.
    fn drag_files(&self) -> Vec<crate::forms::SelectedFile> {
        Vec::new()
    }

    /// What the drag being dispatched carries besides files: with values
    /// during a `drop`; before it only the formats, and only of a drag from
    /// elsewhere (the realm knows its own).
    fn drag_data(&self) -> Option<Arc<crate::msg::DragData>> {
        None
    }

    /// `dragstart` was not canceled: what the drag carries, for frames and
    /// fields it is dropped on.
    fn set_drag_data(&mut self, data: crate::msg::DragData) {
        let _ = data;
    }

    /// `DataTransfer.setDragImage()`: show `element` with the pointer at
    /// `hotspot` in it.
    fn set_drag_image(&mut self, element: NodeId, hotspot: Point) {
        let _ = (element, hotspot);
    }

    /// The answer of the `dragover` being dispatched.
    fn set_drag_operation(&mut self, operation: DragOperation) {
        let _ = operation;
    }

    /// Whether text dropped on `element` is inserted (it is in an editable
    /// field or an editing host).
    fn takes_dropped_text(&mut self, element: NodeId) -> bool {
        let _ = element;
        false
    }

    /// Submit without events or validation (`form.submit()`, or after a
    /// script-dispatched `submit` event was not canceled): build the request
    /// from `method`/`action`/`enctype`/`target` (overridden by the
    /// submitter's `form*` attributes) and emit `OpenUrl`.
    fn submit_form(&mut self, form: NodeId, submitter: Option<NodeId>) {
        let _ = (form, submitter);
    }

    /// The reset algorithm without the `reset` event (`form.reset()` after
    /// its event was not canceled).
    fn reset_form(&mut self, form: NodeId) {
        let _ = form;
    }

    /// The text being pasted while the page dispatches the trusted `paste`,
    /// `beforeinput` and `input` events of one paste
    /// (`clipboardData.getData('text/plain')`, `InputEvent.data` for
    /// `insertFromPaste`); `None` otherwise.
    fn clipboard_text(&self) -> Option<String> {
        None
    }

    /// The text of the IME event being dispatched: `CompositionEvent.data`,
    /// `InputEvent.data` of `insertCompositionText`, `insertReplacementText`
    /// and a multi-character `insertText` commit; `None` otherwise (`data` is then `null`, or
    /// `""` for composition events).
    fn event_text(&self) -> Option<String> {
        None
    }

    /// An IME composition is in progress (`KeyboardEvent.isComposing`).
    fn composing(&self) -> bool {
        false
    }

    // --- CSSOM (site compat, 2026-12-09) ---------------------------------------
    //
    // Script owns the CSSOM objects (rule lists are parsed in JS); the host
    // only receives the resulting sheet text. Each call is itself the change
    // signal: the host re-parses the affected sheet and restyles at its next
    // rendering update. Defaults: CSSOM changes don't render (test hosts).

    /// The CSSOM sheet of `<style>` element `owner` was modified
    /// (`insertRule`/`deleteRule`/`replaceSync` on it): use `css` as that
    /// element's sheet source instead of its text. The override lasts until
    /// the element's text changes again (then the host drops it and parses
    /// the text, as browsers re-create the sheet) or the element is removed.
    fn set_sheet_override(&mut self, owner: NodeId, css: &str) {
        let _ = (owner, css);
    }

    /// `sheet.disabled` of the sheet of `<style>` or `<link>` element `owner`:
    /// a disabled sheet stays loaded and applies nowhere.
    fn set_sheet_disabled(&mut self, owner: NodeId, disabled: bool) {
        let _ = (owner, disabled);
    }

    /// Create or replace the text of constructed sheet `sheet`
    /// (`new CSSStyleSheet()` + `replace`/`replaceSync`/`insertRule`/
    /// `deleteRule`). Ids are chosen by script, unique per context; one
    /// sheet may be adopted by many scopes and should be parsed once.
    fn set_constructed_sheet(&mut self, sheet: u32, css: &str) {
        let _ = (sheet, css);
    }

    /// Constructed sheet `sheet` was garbage-collected; it is no longer
    /// adopted anywhere.
    fn drop_constructed_sheet(&mut self, sheet: u32) {
        let _ = sheet;
    }

    /// `adoptedStyleSheets` of `scope` (the document, [`NodeId::ROOT`], or a
    /// shadow root) is now `sheets`, in order (cascade: after the scope's
    /// own `<style>`/`<link>` sheets). Empty = none.
    fn set_adopted_sheets(&mut self, scope: NodeId, sheets: &[u32]) {
        let _ = (scope, sheets);
    }

    /// The document's child frames (empty without iframes).
    fn frame_list(&mut self) -> Vec<FrameInfo> {
        Vec::new()
    }

    /// `postMessage` to the document the browsing context `to` shows, if its
    /// origin matches `target_origin` (`"*"`: any, `"/"`: this one's).
    fn post_to_context(&mut self, to: u32, message: PostedMessage, target_origin: &str) {
        let _ = (to, message, target_origin);
    }

    /// Starts the same-origin `about:blank` browsing context of an
    /// `<iframe>` element synchronously (its realm and initial document
    /// exist when the call returns), as browsers do on insertion. The caller
    /// must not hold a borrow of this host while calling it (the frame's
    /// engine runs inside). The closure returns whether it started a frame.
    /// Its second argument tells that the element was just inserted: a frame
    /// it had before is discarded, and also one of another kind loads anew.
    fn frame_starter(&self) -> Option<Rc<dyn Fn(NodeId, bool) -> bool>> {
        None
    }
}

/// Creates linked same-origin child realms of one realm, also while that
/// realm is running script (synchronous `about:blank` frames). Obtained with
/// [`ScriptContext::child_realms`].
pub trait ChildRealms {
    /// A child realm for the frame `element` (`name`: its initial
    /// `window.name`): the parent reaches its window as `contentWindow`, it
    /// reaches the parent's as `window.parent`/`window.top`.
    fn create(
        &self,
        element: NodeId,
        name: &str,
        host: Rc<RefCell<dyn ScriptHost>>,
        services: &EngineServices,
    ) -> Option<Box<dyn ScriptContext>>;

    /// A realm in the same runtime for a document of the same origin that is
    /// no child of this one: another window, or a frame with a foreign parent.
    fn beside(
        &self,
        host: Rc<RefCell<dyn ScriptHost>>,
        services: &EngineServices,
    ) -> Option<Box<dyn ScriptContext>>;

    /// The realm these are made for is still there.
    fn alive(&self) -> bool;

    /// The browsing context `id` is gone: script no longer finds its window.
    fn remove(&self, id: u32);

    /// The browsing context `id` shows a document outside this runtime now:
    /// its window becomes that of another origin.
    fn leave(&self, id: u32);

    /// The realm of the browsing context `id` is that of the empty document
    /// before its first one, which gets the same window if it has the same
    /// origin: what script put there stays.
    fn initial(&self, id: u32);
}

/// The steps of leaving a document ([`ScriptHost::departing`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Departure {
    /// `beforeunload` is being dispatched: nothing opens or navigates.
    Asking,
    /// It is over; the document goes on for now.
    Asked,
    /// Its script was asked and may navigate: the page's next `OpenUrl` or
    /// reload in its own place does not ask again.
    Agreed,
    /// The document goes for good: nothing opens or navigates any more.
    Leaving,
    /// `document.visibilityState` is `hidden` from here on.
    Hidden,
}

/// What `beforeunload` came to ([`ScriptContext::before_unload`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Leave {
    Go,
    /// The user chose to stay.
    Stay,
    /// The page objects, and the user was not asked.
    Objects,
}

/// Load state of an image element ([`ScriptHost::image_state`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageState {
    /// No source to load (`complete`).
    Empty,
    Loading,
    Loaded,
    /// The source failed to load or decode (`complete`, no size).
    Broken,
}

/// Where an event is dispatched. The document is `Node(NodeId::ROOT)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EventTarget {
    Window,
    Node(NodeId),
}

/// How long a gesture lets script do what needs one (Chrome).
pub const ACTIVATION_TIME: Duration = Duration::from_secs(5);

/// Pointer data of a mouse event.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MouseDetail {
    /// Document px (`pageX/Y`); script derives `clientX/Y` with the scroll offset.
    pub pos: Point,
    pub button: MouseButton,
    /// DOM `buttons` bit mask of buttons held after this event.
    pub buttons: u16,
    pub modifiers: Modifiers,
    /// `relatedTarget` for `mouseover`/`mouseout`/`mouseenter`/`mouseleave`.
    pub related: Option<NodeId>,
    /// `detail` (click count) for `click`/`mousedown`/`mouseup`.
    pub click_count: u32,
    /// `movementX/Y` of a move.
    pub movement: Point,
}

/// What a drop does (`DataTransfer.dropEffect`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DragOperation {
    /// The drop is refused.
    #[default]
    None,
    Copy,
    Link,
    Move,
}

impl DragOperation {
    pub const fn as_str(self) -> &'static str {
        match self {
            DragOperation::None => "none",
            DragOperation::Copy => "copy",
            DragOperation::Link => "link",
            DragOperation::Move => "move",
        }
    }

    pub fn parse(effect: &str) -> DragOperation {
        match effect {
            "copy" => DragOperation::Copy,
            "link" => DragOperation::Link,
            "move" => DragOperation::Move,
            _ => DragOperation::None,
        }
    }
}

/// `InputEvent.inputType` of a trusted `beforeinput`/`input` event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum InputKind {
    InsertText,
    /// Enter in a `<textarea>`.
    InsertLineBreak,
    InsertFromPaste,
    InsertFromDrop,
    /// A misspelled word gives way to a suggestion.
    InsertReplacementText,
    DeleteContentBackward,
    DeleteContentForward,
    DeleteWordBackward,
    DeleteWordForward,
    DeleteByCut,
    HistoryUndo,
    HistoryRedo,
    /// An IME composition update or commit (`isComposing` true; the data
    /// comes from [`ScriptHost::event_text`]).
    InsertCompositionText,
}

impl InputKind {
    /// The DOM `inputType` string.
    pub const fn as_str(self) -> &'static str {
        match self {
            InputKind::InsertText => "insertText",
            InputKind::InsertLineBreak => "insertLineBreak",
            InputKind::InsertFromPaste => "insertFromPaste",
            InputKind::InsertFromDrop => "insertFromDrop",
            InputKind::InsertReplacementText => "insertReplacementText",
            InputKind::DeleteContentBackward => "deleteContentBackward",
            InputKind::DeleteContentForward => "deleteContentForward",
            InputKind::DeleteWordBackward => "deleteWordBackward",
            InputKind::DeleteWordForward => "deleteWordForward",
            InputKind::DeleteByCut => "deleteByCut",
            InputKind::HistoryUndo => "historyUndo",
            InputKind::HistoryRedo => "historyRedo",
            InputKind::InsertCompositionText => "insertCompositionText",
        }
    }
}

/// Event-specific payload.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum EventDetail {
    /// Plain `Event` (`load`, `DOMContentLoaded`, `resize`, `scroll`,
    /// `hashchange` with [`ScriptHost::hash_change`], `visibilitychange`,
    /// `change`, `select`, `reset`, `invalid`, …).
    None,
    /// `popstate`: `state` is `history.state` for a traversal, `null` for a
    /// fragment navigation.
    PopState {
        traversal: bool,
    },
    /// `scrollsnapchange`, `scrollsnapchanging`: the elements snapped to.
    Snap {
        block: Option<NodeId>,
        inline: Option<NodeId>,
    },
    Mouse(MouseDetail),
    /// `keydown`/`keyup`/`keypress`.
    Key(KeyEvent),
    /// `focus`/`blur`/`focusin`/`focusout`.
    Focus {
        related: Option<NodeId>,
    },
    /// `beforeinput`/`input` (`InputEvent`): `data` is the inserted
    /// character for `InsertText`, `None` otherwise (for `InsertFromPaste`
    /// and `InsertFromDrop` script reads the text from
    /// [`ScriptHost::clipboard_text`]; for
    /// `InsertCompositionText` and a `None` `InsertText`, from
    /// [`ScriptHost::event_text`]).
    Input {
        kind: InputKind,
        data: Option<char>,
    },
    /// `compositionstart`/`compositionupdate`/`compositionend`
    /// (`CompositionEvent`; `data` from [`ScriptHost::event_text`]).
    Composition,
    /// `submit` (`SubmitEvent.submitter`).
    Submit {
        submitter: Option<NodeId>,
    },
    /// `copy`/`cut`/`paste` (`ClipboardEvent`; pasted text via
    /// [`ScriptHost::clipboard_text`]).
    Clipboard,
    /// `dragstart`/`drag`/`dragenter`/`dragover`/`dragleave`/`drop`/
    /// `dragend` (`DragEvent`): the pointer state; the realm keeps the drag
    /// data store (`DataTransfer`) for the operation. Dispatch returns for
    /// `dragover` whether the target accepts the drop (canceled with a
    /// `dropEffect` other than `none`, or a field that takes the text; see
    /// [`ScriptHost::set_drag_operation`]). `operation`: for `drop` and
    /// `dragend`, what the drop does. `file_drag`: the number of the drag
    /// from elsewhere this event belongs to (no source element here), 0
    /// for an in-page drag. The contents come from
    /// [`ScriptHost::drag_files`] and [`ScriptHost::drag_data`], for `drop`
    /// only.
    Drag {
        mouse: MouseDetail,
        operation: DragOperation,
        file_drag: u32,
    },
    /// `wheel` (`WheelEvent`): the pointer state plus the scroll delta in
    /// CSS px (`deltaMode` 0).
    Wheel {
        mouse: MouseDetail,
        dx: f32,
        dy: f32,
    },
}

/// A trusted (user-agent generated) event for [`ScriptContext::dispatch_event`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DomEvent {
    /// DOM event type, e.g. `"click"`.
    pub event_type: &'static str,
    pub bubbles: bool,
    pub cancelable: bool,
    pub detail: EventDetail,
}

impl DomEvent {
    /// Whether it gives the document transient activation: a press of a
    /// button or of a key other than Escape and the modifiers.
    pub fn is_gesture(&self) -> bool {
        match self.detail {
            EventDetail::Key(key) => {
                use NamedKey::{Alt, CapsLock, Control, Escape, Meta, Shift};
                self.event_type == "keydown"
                    && !matches!(
                        key.key,
                        Key::Named(Escape | Alt | CapsLock | Control | Meta | Shift)
                    )
            }
            EventDetail::Mouse(_) => matches!(self.event_type, "mousedown" | "pointerdown"),
            _ => false,
        }
    }

    /// A plain event without payload.
    pub const fn simple(event_type: &'static str, bubbles: bool, cancelable: bool) -> DomEvent {
        DomEvent {
            event_type,
            bubbles,
            cancelable,
            detail: EventDetail::None,
        }
    }
}

/// Starts fetching what the module script with this source, URL and nonce
/// imports (once, however often it is asked), from any thread; without a
/// source also the module itself.
pub type ImportFetcher = Arc<dyn Fn(Option<&str>, &Url, &str) + Send + Sync>;

/// One JS realm bound to one document. Implemented by `lumen-script`.
///
/// Script errors never surface as Rust errors: uncaught exceptions are
/// reported through [`ScriptHost::emit`] as `ConsoleLevel::Error` messages.
/// Every entry point runs the microtask queue (promise jobs) to completion
/// before returning.
pub trait ScriptContext {
    /// Fire `securitypolicyviolation` for `violation`.
    fn security_violation(&mut self, violation: &crate::csp::Violation) {
        let _ = violation;
    }

    /// The developer tools look at the document: tell them of what script
    /// does ([`crate::msg::EngineEvent::Inspect`]).
    fn inspect_start(&mut self) {}

    /// One of their commands about script.
    fn inspect(&mut self, json: &str) {
        let _ = json;
    }

    /// They are gone.
    fn inspect_stop(&mut self) {}

    /// The document is the page of the developer tools: it gets the way to
    /// the tab they look at ([`crate::msg::EngineEvent::Tools`]).
    fn be_tools(&mut self) {}

    /// For that page.
    fn tools_messages(&mut self, messages: &[crate::inspect::ToolsMessage]) {
        let _ = messages;
    }

    /// Run a classic script. `url` is the script URL (inline: the document
    /// URL); `element` is the `<script>` element (`document.currentScript`),
    /// `None` for synthetic scripts.
    fn run_classic(&mut self, source: &str, url: &Url, element: Option<NodeId>);

    /// The errors of the scripts run as `url` from now on tell the page
    /// nothing (HTML "muted errors": the response was opaque).
    fn mute_script(&mut self, url: &Url);

    /// The parser got further, and `nodes` (by number) came into view
    /// ([`Document::parser_moves`](crate::dom::Document::parser_moves)).
    fn parser_moved(&mut self, nodes: std::ops::Range<usize>) {
        let _ = nodes;
    }

    /// Evaluate `source` in the main realm and return the JSON string of its
    /// completion value (test automation, `LUMEN_AUTOMATION=1`). Errors are
    /// the exception message. The default: scripting is unavailable.
    fn eval_to_string(&mut self, source: &str) -> Result<String, String> {
        let _ = source;
        Err("JavaScript is disabled".to_owned())
    }

    /// Whether all that the module script `source` imports statically is
    /// there; else it is fetched, and the host's waker called as it arrives.
    fn module_ready(&mut self, source: &str, url: &Url, element: Option<NodeId>) -> bool {
        let _ = (source, url, element);
        true
    }

    /// Run a module script (`<script type=module>`); static imports that are
    /// not there yet ([`Self::module_ready`]) are fetched synchronously
    /// through the fetcher (`Destination::Script`). `false`: one of the former could
    /// not be loaded, so nothing ran.
    fn run_module(&mut self, source: &str, url: &Url, element: Option<NodeId>) -> bool;

    /// What fetches ahead the imports of module scripts that are going to
    /// run, by the import maps there are now.
    fn import_fetcher(&self) -> Option<ImportFetcher> {
        None
    }

    /// Evaluate a `javascript:` URL activated by the user (link click).
    fn run_javascript_url(&mut self, url: &Url);

    /// Dispatch a trusted event through capture/target/bubble phases,
    /// including inline `on*` attribute handlers (compiled lazily on first
    /// dispatch). Returns `true` if a listener called `preventDefault()`.
    fn dispatch_event(&mut self, target: EventTarget, event: &DomEvent) -> bool;

    /// Run everything due at `now`: expired timers (`setTimeout`/
    /// `setInterval`), callbacks of finished network requests (`fetch`,
    /// XHR, dynamic `import()`), `queueMicrotask`/promise jobs.
    fn run_pending(&mut self, now: Instant);

    /// When the page loop should call [`Self::run_pending`] next: the
    /// earliest timer, or a short poll interval while network requests are
    /// in flight. `None` = nothing scheduled.
    fn next_wakeup(&self) -> Option<Instant>;

    /// `requestAnimationFrame` callbacks are registered and may run now.
    fn wants_animation_frame(&self) -> bool;

    /// When they may run (`None`: there are none). Loops that draw WebGL
    /// are held back while nobody sees them or uses the page.
    fn animation_frame_due(&self) -> Option<Instant> {
        self.wants_animation_frame().then(Instant::now)
    }

    /// The tab has WebGL canvases: [`Self::canvas_views`] and
    /// [`Self::user_input`] matter.
    fn paces_canvases(&self) -> bool {
        false
    }

    /// Whether the tab is visible, and which canvases (by surface) are in
    /// view; `None`: it is not in the document.
    fn canvas_views(&mut self, visible: bool, views: &[(u32, Option<bool>)]) {
        let _ = (visible, views);
    }

    /// The user moved, clicked, scrolled or typed in the page.
    fn user_input(&mut self) {}

    /// Run an editing command in the focused `contenteditable` host at the
    /// current selection (`command` is an `InputEvent.inputType` such as
    /// `insertText`, `deleteContentBackward`, `insertParagraph`,
    /// `formatBold`, or `selectAll`; `data` its text): fires
    /// `beforeinput`/`input` and mutates the DOM. `false` when nothing
    /// applied (no editing host at the selection).
    fn edit_command(&mut self, command: &str, data: Option<&str>) -> bool {
        let _ = (command, data);
        false
    }

    /// The `insertCompositionText` editing command: the selection (the IME
    /// composition) becomes `text`, with the caret `cursor` UTF-16 units
    /// into it before `input` fires. `false` when nothing applied.
    fn edit_composition(&mut self, text: &str, cursor: u32) -> bool {
        let _ = (text, cursor);
        false
    }

    /// Run the browser's print flow (Ctrl+P, the menu, a `window.print()`
    /// deferred until `load`) as `window.print()` would, without calling a
    /// page override of it: `beforeprint`, [`ScriptHost::print`] steps,
    /// media-query `change` events, `afterprint`. `false` when the realm
    /// could not run it (the page then prints without events).
    fn print(&mut self) -> bool {
        false
    }

    /// The user changed the page's text selection (anchor and focus
    /// boundary points, `None` = none): `getSelection()` reflects it and
    /// `selectionchange` fires.
    fn set_user_selection(&mut self, selection: Option<(NodeId, u32, NodeId, u32)>) {
        let _ = selection;
    }

    /// A layout pass changed box geometry (also without script, e.g. when a
    /// stylesheet or font arrives).
    fn layout_changed(&mut self) {}

    /// When resize observers (if `sizes`) and intersection observers (if
    /// `sights`) have to look at their targets (`None`: nothing they see
    /// changed). `paints`: a frame is coming.
    fn observers_due(&self, paints: bool, sizes: bool, sights: bool) -> Option<Instant> {
        let _ = (paints, sizes, sights);
        None
    }

    /// Whether intersection observers have targets, and whether what covers
    /// them matters.
    fn watches_places(&self) -> (bool, bool) {
        (false, false)
    }

    /// Between layout and paint: tell resize observers, in rounds of deeper
    /// and deeper targets as their callbacks change the layout.
    fn observe_sizes(&mut self) {}

    /// Look at the targets of intersection observers in the final layout of
    /// a frame ([`Self::deliver_sights`] tells them).
    fn observe_sights(&mut self) {}

    /// They saw something they have to be told, in a task of its own.
    fn has_sights(&self) -> bool {
        false
    }

    /// Run the callbacks of intersection observers.
    fn deliver_sights(&mut self) {}

    /// The document changed and may have SVG animations.
    fn smil_changed(&mut self) {}

    /// The pointer is locked now, or no more or not.
    fn pointer_lock(&mut self, _locked: bool) {}

    /// The page has the whole screen now, or no longer. `frame`: something in
    /// this frame of it has.
    fn fullscreen(&mut self, _on: bool, _frame: Option<NodeId>) {}

    /// News of the window with the video.
    fn picture_in_picture(&mut self, _news: crate::msg::PictureInPictureNews) {}

    /// Entries for performance observers (the host is not borrowed).
    fn vitals(&mut self, entries: Vec<Vital>) {
        let _ = entries;
    }

    /// A frame was handed to the shell: pending event timings end here.
    fn frame_sent(&mut self) {}

    /// The `navigate` event of a navigation the page or the shell carries
    /// out. Does nothing for pages that do not use the Navigation API.
    fn navigate_event(&mut self, nav: &NavigateEvent<'_>) -> NavigateResult {
        let _ = nav;
        NavigateResult::Proceed
    }

    /// A same-document navigation of this type was committed (before its
    /// `popstate`).
    fn navigated(&mut self, kind: NavigationType) {
        let _ = kind;
    }

    /// A subresource the page loaded finished: record a
    /// `PerformanceResourceTiming` entry. The default ignores it.
    fn resource_timing(&mut self, timing: &ResourceTiming) {
        let _ = timing;
    }

    /// The page painted its first frame (`first_paint`) or its first
    /// contentful frame (`first_contentful`): record the corresponding
    /// `PerformancePaintTiming` entry (each at most once). The default
    /// ignores it.
    fn paint_timing(&mut self, first_paint: bool, first_contentful: bool) {
        let _ = (first_paint, first_contentful);
    }

    /// What the last style updates did to CSS animations and transitions:
    /// fire their `animation*`/`transition*` events, now and when the rest
    /// of each run comes to them.
    fn motion(&mut self, events: &[crate::style::MotionEvent]) {
        let _ = events;
    }

    /// Fire `pageswap` (`swap`: the document goes) or `pagereveal` (its first
    /// frame comes) with the types of the view transition between the
    /// documents, if there is one; whether that goes on. `next`: the entry
    /// of the document to come, of the same origin.
    fn page_event(
        &mut self,
        swap: bool,
        types: Option<&[Box<str>]>,
        next: Option<&NextEntry>,
    ) -> bool {
        let _ = (swap, types, next);
        false
    }

    /// Faces of [`ScriptHost::css_font_faces`] loaded or failed.
    fn fonts_changed(&mut self) {}

    /// Run the registered animation frame callbacks with
    /// `performance.now()`-style `timestamp_ms`.
    fn run_animation_frame(&mut self, timestamp_ms: f64);

    /// Tab visibility changed: fire `visibilitychange` and throttle (hidden:
    /// timers ≥ 1 s apart) or unthrottle timers.
    fn set_visible(&mut self, visible: bool);

    /// Nothing the document plays is heard, whatever it does.
    fn set_muted(&mut self, _muted: bool) {}

    /// Fire `beforeunload` in the document and those of its frames in this
    /// runtime (the others: [`ScriptHost::ask_frames`]). A document that
    /// objects and that the user has used shows [`DialogKind::Leave`]
    /// (`show`), at most once.
    ///
    /// [`DialogKind::Leave`]: crate::msg::DialogKind::Leave
    fn before_unload(&mut self, reload: bool, show: bool) -> Leave {
        let _ = (reload, show);
        Leave::Go
    }

    /// The document goes: `pagehide`, `visibilitychange` and `unload` in it,
    /// then in those of its frames in this runtime. Script gets only a short
    /// time, and only once.
    fn unload(&mut self) {}

    /// The user's last gesture is used up.
    fn consume_activation(&mut self) {}

    /// Whether the document listens to `beforeunload`.
    fn guards(&self) -> bool {
        false
    }

    /// Run a full garbage collection (tab hidden, memory pressure).
    fn collect_garbage(&mut self);

    /// Whether so much came to the heap since the last collection that the
    /// next quiet moment should have one. The engine by itself waits until
    /// a heap is half as large again.
    fn heap_grew(&self) -> bool {
        false
    }

    /// When the documents that are gone and had their realm in this heap are
    /// worth a collection; `None`: there are none.
    fn collection_due(&self) -> Option<std::time::Instant> {
        None
    }

    /// Collect what loading the page left behind, unless the heap is so
    /// large that this stalls the page (it was collected while it grew, and
    /// the engine collects again a little later).
    fn collect_load_garbage(&mut self) {
        self.collect_garbage();
    }

    /// Bytes currently allocated by the JS heap (for budgets and MEMORY.md).
    fn heap_bytes(&self) -> usize;

    /// Phase 3 (PLAN.md §9): whether `value` matches an `<input pattern>`
    /// (`^(?:pattern)$` compiled with the `v` flag, compiled patterns cached
    /// ≤ 16). `None` = invalid pattern or unsupported: the constraint is
    /// ignored. The page asks only when a context already exists (it never
    /// creates one just for validation).
    fn pattern_matches(&mut self, pattern: &str, value: &str) -> Option<bool> {
        let _ = (pattern, value);
        None
    }

    /// A `<script type="importmap">` would run now (parser order, or when
    /// inserted): parse `json` (relative URLs against `base`, the document's
    /// base URL), validate and merge it into the context's import map;
    /// errors go to the console. Later module resolution (static and
    /// dynamic imports) uses the merged map. Default: ignored.
    fn register_import_map(&mut self, json: &str, base: &Url) {
        let _ = (json, base);
    }

    /// The `integrity` member of the import map `json`: module URLs and
    /// their metadata (`<script type=module src>` obeys it, too).
    fn import_map_integrity(&self, json: &str, base: &Url) -> Vec<(String, String)> {
        let _ = (json, base);
        Vec::new()
    }

    /// Media element `element` became connected (`<video>`, `<audio>`, or a
    /// `<source>` child of a media element): run the resource-selection
    /// algorithm when its `networkState` is `EMPTY`. Default: ignored.
    fn media_inserted(&mut self, element: NodeId) {
        let _ = element;
    }

    /// Apply a native-controls action (play/pause, mute, seek) to the media
    /// element `element`. Default: ignored.
    fn media_control(&mut self, element: NodeId, action: MediaControl) {
        let _ = (element, action);
    }

    /// Deliver a `message` event of a document of `origin` in the browsing
    /// context `from`, outside this runtime.
    fn deliver_message(&mut self, message: PostedMessage, origin: &str, from: u32) {
        let _ = (message, origin, from);
    }

    /// A factory for realms of same-origin child frames **in this runtime**
    /// (their objects cross directly, like the spec's same agent cluster)
    /// that works without borrowing this context (see [`ChildRealms`]).
    /// `None` when the implementation cannot share realms (the page then
    /// isolates the frame like a cross-origin one).
    fn child_realms(&mut self) -> Option<Rc<dyn ChildRealms>> {
        None
    }

    /// The realm was created after its document's `load` (a script-free
    /// document whose realm script asked for later): `document.readyState`
    /// is `complete`.
    fn document_complete(&mut self) {}

    /// Downcast hook for implementation-specific access; `None` by default.
    fn as_any_mut(&mut self) -> Option<&mut dyn Any> {
        None
    }

    /// This realm belongs to a frame whose parent document is of another
    /// origin.
    fn in_foreign_frame(&mut self) {}

    /// The document may not run scripts of its own (a sandboxed frame
    /// without `allow-scripts`): no timers, no handler attributes. The realm
    /// is there for the scripts of its same-origin parent.
    fn forbid_scripts(&mut self) {}

    /// The initial browsing-context name (`<iframe name>`): `window.name`.
    fn set_window_name(&mut self, name: &str) {
        let _ = name;
    }
}
