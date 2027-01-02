//! Per-document state, shared with script as its [`ScriptHost`], and the
//! style half of the rendering update: change log → side effects (scripts,
//! sheets, images, title, `:visited`) → `restyle` → damage.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError};

use encoding_rs::Encoding;
use lumen_common::display::{FrameContentRef, Repaint};
use lumen_common::dom::{
    ChangeLog, Document, DomChange, ElementState, MAX_TRACKED_CHANGES, Namespace, NodeId,
};
use lumen_common::embed::Embedded;
use lumen_common::forms::{InputType, TextSelection, Validity};
use lumen_common::geom::{EdgeSizes, Point, Rect, Size};
use lumen_common::image::DecodedImage;
use lumen_common::layout::{
    CssImageMap, FragmentHit, FragmentKind, GeometryTables, ImageMap, LayoutDirty, LayoutInput,
    LayoutTree, Relayout, Widget,
};
use lumen_common::media::{VideoMap, VideoSurfaceRef};
use lumen_common::msg::FramePoint;
use lumen_common::msg::{
    ConsoleLevel, ConsoleMessage, DialogReply, DialogRequest, Disposition, EngineEvent,
    PictureInPicture, PopupShape, SessionEntry, WindowPlace,
};
use lumen_common::net::{Client, Initiator};
use lumen_common::script::{
    ACTIVATION_TIME, CustomHighlight, DomEvent, ElementScroll, EventTarget, ImageState,
    NavigationTiming, PostedMessage, ScriptHost, ScrollAlignment, ViewportInfo,
};
use lumen_common::security::Sandbox;
use lumen_common::style::{
    Color, ComputedStyle, ContainerSize, Display, FontFace, FontSource, FontStatus, FontStyle,
    FontWeight, MediaContext, Overflow, Position, PseudoElement, ScopedSheets, StyleChange,
    StyleDamage, StyleInput, StyleMap, Stylesheet,
};
use lumen_common::text::FontScope;
use lumen_common::{EngineServices, Url, external};

use crate::css::{self, SheetDecl};
use crate::engine::{Commands, Laps, Outbox, layout_page};
use crate::fields::FormUi;
use crate::forms::{self, Kind};
use crate::frames::FrameBridge;
use crate::images::{self, ImageSource};
use crate::loader::{FetchCx, InsertedBy, Loader, Payload, Target, Work};
use crate::motion::{Asked, UNSEEN};
use crate::pictures::Place;
use crate::scripts::{self, FragmentMarks};
use crate::session::FramePoints;
use crate::svg;
use crate::vitals::Vitals;

/// Layout/style passes for `@container` feedback (CSS Containment §4: the
/// first pass assumes false, then layout-measured sizes are fed back; a
/// second pass converges for size-contained containers).
const CONTAINER_PASSES: usize = 3;

/// Attributes whose change forces a relayout (PLAN.md §8.2).
const LAYOUT_ATTRS: [&str; 10] = [
    "colspan", "rowspan", "width", "height", "src", "srcset", "size", "cols", "rows", "span",
];

/// Attributes of form elements whose change forces a relayout (the
/// displayed value, placeholder, widget kind, range position, labels).
const FORM_LAYOUT_ATTRS: [&str; 9] = [
    "value",
    "placeholder",
    "type",
    "multiple",
    "min",
    "max",
    "step",
    "label",
    "selected",
];

/// State flags that layout copies into control fragments (widgets,
/// placeholder text): a change relayouts even when no style rule uses them.
const LAYOUT_STATES: ElementState = ElementState::CHECKED
    .union(ElementState::INDETERMINATE)
    .union(ElementState::DISABLED)
    .union(ElementState::FOCUS_VISIBLE)
    .union(ElementState::PLACEHOLDER_SHOWN);

/// More changed subtrees than this between two layouts count as one: the
/// whole document's.
const MAX_DIRTY_SUBTREES: usize = 128;

pub(crate) const PSEUDOS: [PseudoElement; 6] = [
    PseudoElement::Before,
    PseudoElement::After,
    PseudoElement::Marker,
    PseudoElement::FirstLine,
    PseudoElement::FirstLetter,
    PseudoElement::Backdrop,
];

/// Stylesheets contributed by one `<style>`/`<link>` element.
pub(crate) struct SheetSource {
    pub element: NodeId,
    /// [`NodeId::ROOT`] or the shadow root whose tree holds `element`.
    pub scope: NodeId,
    /// Identity of the declaration (kind, text/URL, media): a change means
    /// re-parse/re-fetch.
    pub key: u64,
    /// For a `<link>`: its URL's identity without the media, so a changed
    /// `media` attribute re-applies the loaded sheet instead of refetching.
    pub link: Option<u64>,
    /// Imports first, then the element's own sheet (empty while loading).
    pub sheets: Vec<Arc<dyn Stylesheet>>,
    /// The `<link>`'s file did not load, or may not be used.
    pub failed: bool,
}

/// A script ready to run as a task.
pub(crate) struct ReadyScript {
    pub node: NodeId,
    pub kind: scripts::ScriptKind,
    pub url: Url,
    pub source: String,
    /// Its errors are not for the page.
    pub muted: bool,
    pub external: bool,
}

/// Work queued for the event loop.
pub(crate) enum Task {
    Event(EventTarget, DomEvent),
    Script(ReadyScript),
    /// A `javascript:` URL this document navigates itself to (form action,
    /// `location`); `activation`: during a user gesture.
    JavascriptUrl {
        url: Url,
        activation: bool,
    },
    /// A `<video>`/`<audio>` (or a `<source>` child's parent) became
    /// connected: script runs resource selection.
    MediaInserted(NodeId),
    /// `hashchange` from the first URL to the second.
    HashChange(Box<(Url, Url)>),
    /// A font of an `@font-face` rule loaded or failed.
    FontsChanged,
    /// `window.print()` ran while script wrote the document, which is closed
    /// now.
    Print,
}

/// Byte budget of [`DocState::preloaded`] (decoded RGBA): ≈ 70 thumbnails
/// of 60 × 60 px, the size of a search-suggestion list's preloads.
const PRELOAD_KEEP_BYTES: usize = 1 << 20;

/// The chosen source of an `<img>` that is disconnected or not displayed,
/// and its outcome (`None` while the fetch runs, then whether it decoded).
struct DetachedImage {
    source: Option<ImageSource>,
    loaded: Option<bool>,
    /// The source once loaded (`drawImage`).
    image: Option<lumen_common::image::ImageRef>,
    /// The loaded image's size.
    size: (u32, u32),
}

/// Everything a document needs besides its tree.
pub(crate) struct DocParts {
    pub services: EngineServices,
    pub out: Outbox,
    pub cmds: Rc<Commands>,
    pub dialogs: crate::frames::Dialogs,
    pub within: Option<crate::frames::Within>,
    pub fetch: FetchCx,
    pub marks: Arc<Mutex<FragmentMarks>>,
    pub encoding: &'static Encoding,
    pub hiding: crate::hide::Hiding,
    pub error_page: bool,
    pub scripting: bool,
    pub viewport: ViewportInfo,
    pub reported_title: Option<String>,
    pub frame_bridge: Rc<FrameBridge>,
    pub wake: crate::engine::Waker,
    pub place: crate::group::Place,
    pub engines: Rc<crate::host::Host>,
}

/// Most pending animation/transition starts kept for script.
const MOTION_LIMIT: usize = 4096;
/// More repainted nodes than this between two frames: build the display
/// list afresh.
const MAX_REPAINTS: usize = 128;

/// The element with the whole screen: that is over when it or its document
/// goes.
pub struct FillsScreen {
    pub node: NodeId,
    out: Outbox,
    /// The browser knows.
    over: bool,
}

impl Drop for FillsScreen {
    fn drop(&mut self) {
        if !self.over {
            self.out.emit(EngineEvent::Fullscreen(false));
        }
    }
}

/// A video that has a window of its own, until this goes (with its document
/// at the latest).
pub struct Pictured {
    surface: VideoSurfaceRef,
    out: Outbox,
    /// The window goes on with another video.
    passed_on: bool,
}

impl Pictured {
    pub fn shown(&self) {
        self.surface.set_away(true);
    }
}

impl Drop for Pictured {
    fn drop(&mut self) {
        self.surface.set_away(false);
        if !self.passed_on {
            self.out.emit(EngineEvent::PictureInPicture(None));
        }
    }
}

/// One document and everything derived from it. Lives in an
/// `Rc<RefCell<…>>` shared with the script context (PLAN.md §8.2 "Roles").
pub(crate) struct DocState {
    /// What may be a cookie window ([`crate::consent`]).
    pub(crate) cookie_windows: crate::consent::Notes,
    pub doc: Document,
    /// What the blocker hides here.
    pub hiding: crate::hide::Hiding,
    pub error_page: bool,
    /// Document encoding: fallback for scripts and stylesheets.
    pub encoding: &'static Encoding,
    /// JavaScript is enabled (inserted scripts are collected).
    pub scripting: bool,
    pub sources: Vec<SheetSource>,
    /// Document-scope author sheets in cascade order (flattened `sources`
    /// of [`NodeId::ROOT`], then the document's adopted sheets).
    pub sheets: Vec<Arc<dyn Stylesheet>>,
    /// Sheets of each connected shadow tree (its `<style>`/`<link>`s, then
    /// its adopted sheets); empty without shadow roots.
    scoped_sheets: Vec<ScopedSheets>,
    /// Content-box sizes of query containers the current styles were
    /// computed with (the last layout that changed them); empty without
    /// `@container` rules. See [`Self::flush_layout`].
    pub(crate) used_container_sizes: HashMap<NodeId, ContainerSize>,
    /// Counts changes of the lists of sheets.
    pub(crate) sheets_epoch: u64,
    /// The developer tools look at the document.
    pub(crate) inspector: Option<Rc<RefCell<crate::inspect::Inspector>>>,
    /// CSSOM-modified `<style>` sheets: element → (its text when the
    /// override was set, the sheet's CSS). Used while the text is unchanged.
    sheet_overrides: HashMap<NodeId, (String, String)>,
    /// Owners of sheets script disabled (`sheet.disabled`).
    disabled_sheets: HashSet<NodeId>,
    /// Constructed sheets (`new CSSStyleSheet()`), parsed once each.
    constructed: HashMap<u32, Arc<dyn Stylesheet>>,
    /// `adoptedStyleSheets` per scope (document or shadow root).
    adopted: HashMap<NodeId, Vec<u32>>,
    /// Known outermost inline `<svg>` elements (bug 2): what their image in
    /// `images` was made from. Empty on pages without inline SVG.
    svgs: HashMap<NodeId, SvgEntry>,
    /// `<svg>`s whose subtree changed (or that are new): serialize again.
    svg_checks: Vec<NodeId>,
    /// The files their `<use>`s name.
    svg_files: svg::SvgFiles,
    /// Decoded inline SVGs by markup hash (`None`: failed to decode); many
    /// icons share one markup. Entries no `<svg>` uses are dropped after
    /// every check.
    svg_cache: HashMap<u64, Option<lumen_common::image::ImageRef>>,
    /// Styles changed: an `<svg>`'s `color` or display may differ.
    svg_restyled: bool,
    /// `@font-face` rules fetched or being fetched ([`face_key`]).
    fonts_requested: HashMap<u64, FontStatus>,
    /// Changes of `fonts_requested`.
    fonts_epoch: u64,
    /// The faces registered for this document.
    fonts_loaded: Vec<FontFace>,
    /// Look for newly used `@font-face` rules at the next style update.
    fonts_scan: bool,
    /// Some used face was skipped because no character of the document is
    /// in its `unicode-range`: text changes rescan.
    fonts_skipped: bool,
    pub styles: StyleMap,
    pub media: MediaContext,
    pub layout: LayoutTree,
    /// Derived geometry of `layout` for script queries; reset whenever its
    /// fragments or scroll state change ([`Self::geometry_changed`]).
    pub(crate) geometry: GeometryTables,
    /// See [`Self::snap_areas`]; of the same layout and styles.
    /// The user typed or chose something ([`EngineEvent::Entered`]).
    pub(crate) entered: bool,
    pub(crate) snap_areas: std::cell::OnceCell<Vec<(u32, Option<NodeId>)>>,
    pub images: ImageMap,
    /// Media surfaces of this document's `<video>`/`<audio>` elements
    /// (attached and detached by script, fed to layout).
    pub videos: VideoMap,
    /// Canvas 2D surfaces of this document (element → handle + snapshot
    /// revision). Released with the element/document.
    pub(crate) canvases: crate::canvas::CanvasMap,
    /// Styles, boxes or scroll offsets are others than when
    /// [`Self::update_scroll_states`] last looked.
    pub(crate) scroll_states_due: bool,
    /// Some canvas out of view shows an older picture than it has.
    pub(crate) canvases_behind: bool,
    /// Decoded CSS images (`background-image`, `mask-image`) by URL; the
    /// `Arc` is handed to every layout tree before painting.
    pub css_images: Arc<CssImageMap>,
    /// Embedded frame content by `<iframe>` element: the live child display
    /// list, its scroll and size. The page's frame runtime owns the entries;
    /// layout marks the matching fragments [`FragmentKind::Frame`].
    pub frame_contents: HashMap<NodeId, FrameContentRef>,
    /// The cues over videos.
    pub cue_layers: HashMap<NodeId, crate::cues::CueLayer>,
    /// Script's view of this document's frames and its parent realm.
    pub frame_bridge: Rc<FrameBridge>,
    /// CSS image URLs fetched or being fetched (once per document; failures
    /// are not retried).
    css_requested: HashSet<Url>,
    /// URLs used by `content: url()`: those boxes size from the decoded
    /// image, so its arrival must relay out (unlike background images).
    content_image_urls: HashSet<Url>,
    /// Styles changed since CSS image URLs were last collected.
    css_scan: bool,
    /// The source URL chosen for each `<img>` (loaded or loading).
    image_srcs: HashMap<NodeId, ImageSource>,
    /// `<img>` elements whose source must be (re)selected.
    pub(crate) image_checks: Vec<NodeId>,
    pub(crate) lazy_images: crate::lazy_images::LazyImages,
    /// Disconnected `<img>`s whose source script set (`new Image()`
    /// preloads, see [`Self::check_detached_image`]): the source and its
    /// outcome. They fetch without being displayed; the decoded pixels are
    /// not kept. Entries live until the node is recycled (≈ 100 B each).
    detached_images: HashMap<NodeId, DetachedImage>,
    /// Connected images whose selected source failed to load.
    /// Decoded images of recent disconnected-`<img>` preloads, newest last,
    /// ≤ [`PRELOAD_KEEP_BYTES`]: a CSS image of the same URL (the usual
    /// reason to preload) takes it instead of fetching and decoding again.
    pub(crate) preloaded: Vec<(ImageSource, lumen_common::image::ImageRef)>,
    /// Pixels were decoded for script or a print since the last
    /// `Engine::review_pictures`.
    pub(crate) pictures_used: bool,
    /// What was hidden and laid out for script last ([`crate::reveal`]), and
    /// whether `styles`, `layout` and `geometry` are that now.
    pub(crate) revealed: Option<Box<crate::reveal::Revealed>>,
    pub(crate) revealing: bool,
    /// Layout is out of date. Write through [`Self::invalidate_layout`],
    /// [`Self::invalidate_subtree`] and [`Self::invalidate_control`].
    pub layout_dirty: bool,
    /// With `layout_dirty`: a full layout is needed. Otherwise only
    /// `dirty_subtrees` and `dirty_controls` changed and `flush_layout`
    /// tries the incremental relayouts.
    full_layout: bool,
    /// Who asked for it (`LUMEN_TRACE_ENGINE`).
    full_layout_at: Option<&'static std::panic::Location<'static>>,
    /// Elements whose descendants changed (children, text, attributes,
    /// styles), for `relayout_subtrees`.
    dirty_subtrees: Vec<NodeId>,
    /// The changed elements in them ([`LayoutDirty::touched`]).
    touched: Vec<NodeId>,
    /// Elements just inserted (alone) into a connected parent: once styled,
    /// an undisplayed one (`<script>`, a hidden container) changes no
    /// layout; a displayed one makes its parent a dirty subtree.
    inserted_elements: Vec<NodeId>,
    /// Text controls whose value, selection, scroll, focus or flags
    /// changed, for `relayout_controls`.
    dirty_controls: Vec<NodeId>,
    /// The shell's frame is outdated (display list must be rebuilt).
    pub paint_dirty: bool,
    /// It is, but nobody sees where: the display list is brought up to date
    /// then, or with the next change that shows.
    pub(crate) unseen_until: Option<std::time::Instant>,
    /// A layout pass ran since the engine last told script (observers).
    pub layout_ran: bool,
    /// Elements whose `scroll` event is owed at the next animation frame
    /// (one per element per frame).
    pub scroll_events: Vec<NodeId>,
    /// Elements whose `scroll` event fired last frame: their `scrollend`
    /// fires at the next animation frame.
    pub scroll_ended: Vec<NodeId>,
    /// Innermost scroll container of the last pointer press (or of the
    /// focused element): keyboard scrolling targets it first.
    pub scroll_focus: Option<NodeId>,
    /// What style updates did to animations and transitions since the
    /// engine last handed it to script.
    pub motion: Vec<lumen_common::style::MotionEvent>,
    /// Some of it came since the last rendering turn.
    pub(crate) motion_waits: bool,
    /// Elements whose animations script changed since the last style update.
    animated: Vec<NodeId>,
    /// The running CSS animations/transitions and which of them need frames.
    pub(crate) motion_plan: crate::motion::MotionPlan,
    /// Scrolling drives some animation: it needs a rendering update.
    pub(crate) scroll_driven: bool,
    /// `<link rel=preload|modulepreload|prefetch>`s that got their `load`.
    link_events: HashSet<NodeId>,
    /// The parser's stylesheet `<link>`s (fetched before scripts ran) and
    /// whether their sheet loaded; their events are queued after the
    /// parser's scripts.
    parser_links: Vec<(NodeId, bool)>,
    /// Since the last emitted display list, layout changed only inside these
    /// roots (incremental relayouts) and painting only at
    /// [`Self::repainted`], so `DisplayListBuilder::patch` may update that
    /// list; `None`: anything else changed (full layout, CSS image, scroll
    /// offsets) — build afresh.
    pub patch_roots: Option<Vec<NodeId>>,
    /// Nodes whose fragments paint differently since then.
    pub repainted: Vec<Repaint>,
    /// The view transition under way.
    pub(crate) transition: Option<Box<crate::transition::Transition>>,
    restyle_all: bool,
    /// [`Self::used_container_sizes`] changed since the last style update.
    pub(crate) containers_changed: bool,
    /// Elements with scroll buttons or groups of scroll markers.
    pub(crate) scroll_boxes: Vec<NodeId>,
    /// Scrollers the user moved since the last frame.
    pub(crate) user_scrolled: Vec<NodeId>,
    /// Scrollers on their way to a snap position.
    pub(crate) gliding: Vec<NodeId>,
    /// Where `scroll-state(scrolled)` containers were scrolled last, and
    /// their last directions.
    pub(crate) scrolled: HashMap<NodeId, (Point, u16)>,
    /// Those a script is scrolling to a place: that is no direction.
    pub(crate) placed: HashMap<NodeId, Point>,
    sheets_dirty: bool,
    /// The author sheet set changed since the last style update (inserted,
    /// removed or loaded sheets): restyle with `restyle_sheets`.
    sheets_changed: bool,
    /// A shadow root's `adoptedStyleSheets` entry was dropped with a
    /// recycled node: the flattened scoped list must be rebuilt once.
    adopted_dirty: bool,
    title_dirty: bool,
    reported_title: Option<String>,
    /// Changes whose side effects ran but that were not restyled yet.
    pending: ChangeLog,
    /// "Already started" `<script>` elements.
    pub started: HashSet<NodeId>,
    /// `<a>`/`<area>` elements whose `:visited` state was looked up (again
    /// only when their `href` changes).
    links: HashSet<NodeId>,
    pub tasks: VecDeque<Task>,
    /// Tasks for elements behind a script the parser waits for.
    pub(crate) unreached_tasks: Vec<Task>,
    /// Inserted module scripts whose imports are on their way.
    pub(crate) waiting_modules: Vec<ReadyScript>,
    /// How the document came, and what performance observers want to know.
    pub navigation_timing: Option<NavigationTiming>,
    pub vitals: Vitals,
    /// [`Document::tree_version`] when script last looked for SVG animations.
    pub smil_seen: u64,
    /// The element that has the pointer (`requestPointerLock`), and the one
    /// it was asked for.
    pub pointer_lock: Option<NodeId>,
    pub pointer_lock_asked: Option<NodeId>,
    /// What has the whole screen, or asked for it.
    pub full: Option<FillsScreen>,
    /// The video in a window of its own.
    pub picture: Option<Pictured>,
    /// The current session-history entry (`history.state` & co.).
    pub entry: SessionEntry,
    /// Where this document's entries stood when they were last looked at
    /// (a frame's: [`Self::note_entry`]).
    pub(crate) point: Option<FramePoint>,
    /// The markup an `about:srcdoc` document was made of.
    pub(crate) srcdoc: Option<Arc<str>>,
    /// What the frames of the tab showed at the entries of this document.
    pub(crate) frame_points: FramePoints,
    /// A traversal or the load restored a scroll offset in this document.
    pub scroll_restored: bool,
    /// The URLs of the `hashchange` being dispatched.
    pub hash_change: Option<(Url, Url)>,
    pub viewport: ViewportInfo,
    /// Inside a trusted `click`/`keydown` dispatch: popups allowed.
    pub user_activation: bool,
    /// Page-private form state (editing session, popup, drag, paste, …).
    pub forms: FormUi,
    /// The page's text selection (`getSelection()`), painted when not
    /// collapsed.
    pub selection: Option<crate::selection::PageSelection>,
    /// A mouse text selection in progress, extended by pointer moves until
    /// release.
    pub selection_drag: Option<crate::selection::SelectionDrag>,
    /// Files dragged from the OS over this document.
    pub file_drag: Option<crate::dnd::FileDrag>,
    /// What the `drop` being dispatched delivers (script may read it).
    pub dropped: Option<crate::dnd::Dropped>,
    /// What script said during `dragstart`: what the drag carries, and its
    /// picture with the pointer's place in it.
    pub drag_data: Option<Arc<lumen_common::msg::DragData>>,
    pub drag_image: Option<(NodeId, Point)>,
    /// The answer of the last `dragover`.
    pub drag_operation: lumen_common::script::DragOperation,
    /// Find in page: query, matches and the active one (`None`: bar closed).
    pub find: Option<crate::find::FindState>,
    pub(crate) misspelled: Option<Box<crate::spelling::Misspelled>>,
    /// The IME composition in progress (`ime.rs`).
    pub(crate) ime: Option<crate::ime::Composition>,
    /// The text of the IME event being dispatched (`event_text`).
    pub(crate) ime_text: Option<String>,
    /// Settings of a print job the browser started (Ctrl+P), taken by
    /// [`Self::print_begin`]; `None`: `window.print()` asks the shell.
    pub print_settings: Option<lumen_common::msg::PrintSettings>,
    /// The document is laid out for print (see `print.rs`).
    pub(crate) print_session: Option<Box<crate::print::PrintSession>>,
    /// `window.print()` ran before `load`: print once loaded.
    pub print_after_load: bool,
    /// This document is the built-in PDF viewer (`pdf/mod.rs`).
    pub(crate) pdf: Option<Box<crate::pdf::PdfView>>,
    pub(crate) icons: crate::icons::Icons,
    /// What the browser adds to a document that is no web page.
    pub(crate) viewer: Option<Box<crate::viewer::Viewer>>,
    /// Bumped by every layout pass and every highlight (selection, find)
    /// change: the painted highlight spans are recomputed when the pair
    /// differs from `highlights_key`.
    pub layout_epoch: u64,
    pub(crate) moves: crate::anchoring::Moves,
    pub highlight_epoch: u64,
    /// Bumped whenever a box may show elsewhere: layouts, scrolling,
    /// transforms, clips, the frame's place.
    pub(crate) geometry_epoch: u64,
    /// The boxes observers look at, and where this frame is in the tab.
    pub(crate) observed: lumen_common::sight::BoxIndex,
    pub(crate) sight: Option<lumen_common::sight::FrameSight>,
    /// The page's custom highlights (`CSS.highlights`), lowest first.
    pub custom_highlights: Vec<CustomHighlight>,
    /// The texts the URL named behind `:~:`, and where they are.
    pub(crate) text_directives: Vec<crate::text_fragment::TextDirective>,
    pub(crate) target_texts: Vec<(crate::selection::Boundary, crate::selection::Boundary)>,
    /// The snap targets (vertically, horizontally) scrollers rest at, and
    /// those a scroll of them would end at (`scrollsnapchange`,
    /// `scrollsnapchanging`).
    pub(crate) snapped: HashMap<NodeId, crate::snap::Snapped>,
    pub(crate) snapping: HashMap<NodeId, crate::snap::Snapped>,
    /// Where scripts are scrolling scrollers that snap.
    pub(crate) snap_goals: HashMap<NodeId, Point>,
    /// What [`Self::snap_after_layout`] last looked at.
    pub(crate) snap_settled: Option<crate::snap::Settled>,
    /// The events of that to come.
    pub(crate) snap_events: Vec<crate::snap::SnapNews>,
    pub highlights_key: Option<(u64, u64)>,
    marks: Arc<Mutex<FragmentMarks>>,
    pub loader: Loader,
    /// Wakes the engine.
    wake: crate::engine::Waker,
    /// Its browsing context.
    pub(crate) place: crate::group::Place,
    /// The engines on this thread.
    pub(crate) engines: Rc<crate::host::Host>,
    /// The empty document a frame begins with: what replaces it makes no
    /// history entry.
    pub(crate) empty: bool,
    /// Script opened it for writing then.
    pub(crate) written_at: Option<std::time::Instant>,
    /// The threads that wait for this document's answer to `beforeunload`.
    pub(crate) askers: Vec<crate::host::HostLink>,
    /// Scripts `document.write` made (for content security policies).
    written_scripts: HashSet<NodeId>,
    /// External scripts that run in the order they were inserted in
    /// ([`Document::script_in_order`]), with what became of their fetch.
    ordered_scripts: VecDeque<(NodeId, Option<Task>)>,
    /// `integrity` of module scripts by URL, from the import maps.
    pub(crate) module_integrity: HashMap<String, String>,
    /// Navigations of frames without an engine yet.
    pub(crate) early_openings: Vec<crate::targets::Opening>,
    pub(crate) leaving: crate::leaving::Leaving,
    /// The user clicked or typed in this document at some time.
    pub(crate) user_activated: bool,
    /// [`ScriptHost::activated_at`].
    pub(crate) activated_at: Option<std::time::Instant>,
    /// [`ScriptHost::activated_before`].
    pub(crate) activated_before: bool,
    /// The declared refresh (`<meta http-equiv=refresh>`, `Refresh` header)
    /// still to come; taken when due or canceled.
    pub refresh: Option<crate::refresh::Refresh>,
    /// The delay of the last refresh that counted (also after it was
    /// canceled): see [`Self::declare_refresh`].
    refresh_declared: Option<std::time::Duration>,
    /// The `load` event fired: declared refreshes start their timer at once.
    pub(crate) completely_loaded: bool,
    pub(crate) services: EngineServices,
    pub out: Outbox,
    pub(crate) cmds: Rc<Commands>,
    pub(crate) dialogs: crate::frames::Dialogs,
    /// The place of a frame on its parent's thread.
    pub(crate) within: Option<crate::frames::Within>,
    /// Set by the engine when the script context is created: worker/fetch
    /// helper threads call it to wake the tab thread.
    pub waker: Option<Arc<dyn Fn() + Send + Sync>>,
    /// The script context's factory for same-origin child frame realms.
    pub(crate) child_realms: Option<Rc<dyn lumen_common::script::ChildRealms>>,
    /// Starts an `about:blank` frame from script (see
    /// [`crate::engine::Engine::install_frame_starter`]).
    pub(crate) frame_starter: Option<Rc<dyn Fn(NodeId, bool) -> bool>>,
    /// Frames script started that the engine has not listed yet.
    pub(crate) started_frames: Vec<crate::frames::StartedFrame>,
    /// Those it discarded before that (their script may still be running),
    /// and the elements whose listed frame is to go.
    pub(crate) discarded_frames: Vec<crate::frames::StartedFrame>,
    pub(crate) moved_frames: Vec<NodeId>,
    /// Frame elements whose `src` script set, to whatever.
    pub(crate) sent_frames: Vec<NodeId>,
    /// See [`ScriptHost::next_window`].
    next_window: Option<(String, Option<PopupShape>)>,
    /// The document's frame elements, as of the tree version they were
    /// read at.
    pub(crate) frame_specs: crate::frames::FrameSpecs,
}

impl DocState {
    /// `node` has the screen, or asks for it.
    pub fn fill_screen(&mut self, node: NodeId) {
        match &mut self.full {
            Some(full) => full.node = node,
            None => {
                self.full = Some(FillsScreen {
                    node,
                    out: self.out.clone(),
                    over: false,
                });
            }
        }
    }

    /// The browser has ended it.
    pub fn leave_screen(&mut self) {
        if let Some(full) = &mut self.full {
            full.over = true;
        }
        self.full = None;
    }

    /// The document goes away: the frames the engine has not listed, and no
    /// script starts another.
    pub(crate) fn close_frames(&mut self) -> Vec<crate::frames::StartedFrame> {
        self.frame_starter = None;
        let mut unlisted = std::mem::take(&mut self.started_frames);
        unlisted.append(&mut self.discarded_frames);
        unlisted
    }

    /// A gesture of the user is going on or was a moment ago.
    pub(crate) fn activation(&self) -> bool {
        self.user_activation
            || self
                .activated_at
                .is_some_and(|at| at.elapsed() < ACTIVATION_TIME && !self.place.gesture_used(at))
    }

    /// The border boxes of `node` (document px) in the current layout.
    pub(crate) fn rects_now(&self, node: NodeId) -> Vec<Rect> {
        let rects = self.layout.document_rects_in(
            node,
            self.styles.get(node),
            self.viewport.scroll,
            &self.geometry,
        );
        self.with_block_in_inline_boxes(node, rects)
    }

    /// An inline element's client rects also cover the block-level boxes
    /// it contains, each as wide as the anonymous block-in-inline box around
    /// it (its block container's content box), and drop the empty line
    /// fragments around them (Chrome: a custom element left `display:
    /// inline` around its `<header>` measures the header; Microsoft's nav
    /// sized its overflow menu from a 0 px wrapper).
    pub(crate) fn with_block_in_inline_boxes(&self, node: NodeId, own: Vec<Rect>) -> Vec<Rect> {
        let inline = |id: NodeId| self.is_inline(id);
        let blocks = self.blocks_in_inline(node);
        if blocks.is_empty() {
            return own;
        }
        // The block container the anonymous block-in-inline boxes fill.
        let container =
            std::iter::successors(self.doc.flat_parent(node), |&p| self.doc.flat_parent(p))
                .find(|&p| !inline(p))
                .and_then(|p| {
                    let content = self.layout.first_fragment_for(p)?;
                    let shown = self
                        .layout
                        .document_rects_in(
                            p,
                            self.styles.get(p),
                            self.viewport.scroll,
                            &self.geometry,
                        )
                        .into_iter()
                        .next()?;
                    // (Transforms move and scale it like the box itself.)
                    let (own, content) = (content.rect, content.content_box());
                    let scale = if own.width > 0.0 {
                        shown.width / own.width
                    } else {
                        1.0
                    };
                    let x = shown.x + (content.x - own.x) * scale;
                    Some(Rect::new(x, 0.0, content.width * scale, 0.0))
                });
        let mut out: Vec<Rect> = own.into_iter().filter(|r| r.width > 0.0).collect();
        for b in blocks {
            for r in self.layout.document_rects_in(
                b,
                self.styles.get(b),
                self.viewport.scroll,
                &self.geometry,
            ) {
                out.push(match container {
                    Some(c) => Rect::new(c.x, r.y, c.width, r.height),
                    None => r,
                });
            }
        }
        out
    }

    fn is_inline(&self, node: NodeId) -> bool {
        self.styles
            .get(node)
            .is_some_and(|s| s.display == lumen_common::style::Display::Inline)
    }

    /// The blocks inside the inline element `node`, also those in inline boxes
    /// and `display: contents` (such as a slot) inside it.
    fn blocks_in_inline(&self, node: NodeId) -> Vec<NodeId> {
        use lumen_common::style::{Display, Float, Position};
        let mut blocks: Vec<NodeId> = Vec::new();
        if !self.is_inline(node) {
            return blocks;
        }
        let mut inner: Vec<NodeId> = self.doc.flat_children(node).collect();
        inner.reverse();
        while let Some(c) = inner.pop() {
            let Some(s) = self.styles.get(c) else {
                continue;
            };
            if s.float != Float::None || matches!(s.position, Position::Absolute | Position::Fixed)
            {
                continue;
            }
            match s.display {
                Display::Inline | Display::Contents => {
                    let at = inner.len();
                    inner.extend(self.doc.flat_children(c));
                    inner[at..].reverse();
                }
                Display::None => {}
                display if display.is_inline_level() => {}
                _ => blocks.push(c),
            }
        }
        blocks
    }

    /// A document whose first styles were computed with change tracking off;
    /// turns tracking on. Every `<img>` is queued for source selection.
    pub fn new(
        mut doc: Document,
        sources: Vec<SheetSource>,
        styles: StyleMap,
        media: MediaContext,
        images: ImageMap,
        parts: DocParts,
    ) -> DocState {
        doc.set_change_tracking(true);
        // One walk: `<img>`/`<video poster>` for source selection, links
        // (the page marked `:visited` before the first style), inline SVG.
        let mut image_checks = Vec::new();
        let mut links = HashSet::new();
        let mut svg_checks = Vec::new();
        let mut media_checks = Vec::new();
        for id in doc.shadow_including_descendants(NodeId::ROOT) {
            let Some(el) = doc.element(id) else { continue };
            if images::is_image_element(el) {
                image_checks.push(id);
            } else if el.is("a") || el.is("area") || el.link_href().is_some() {
                links.insert(id);
            } else if el.namespace == Namespace::Svg && svg::is_outermost_svg(&doc, id) {
                svg_checks.push(id);
            }
            if el.namespace == Namespace::Html {
                if el.is("video") || el.is("audio") {
                    media_checks.push(id);
                } else if el.is("source")
                    && let Some(parent) = doc.node(id).parent()
                    && doc
                        .element(parent)
                        .is_some_and(|m| m.is("video") || m.is("audio"))
                {
                    media_checks.push(parent);
                }
            }
        }
        let mut parser_links: Vec<(NodeId, bool)> = sources
            .iter()
            .filter(|s| doc.element(s.element).is_some_and(|e| e.is("link")))
            .map(|s| (s.element, !s.sheets.is_empty()))
            .collect();
        parser_links.sort();
        let mut state = DocState {
            cookie_windows: crate::consent::Notes::default(),
            error_page: parts.error_page,
            hiding: parts.hiding,
            encoding: parts.encoding,
            scripting: parts.scripting,
            sheets: Vec::new(),
            scoped_sheets: Vec::new(),
            used_container_sizes: HashMap::new(),
            sheets_epoch: 0,
            inspector: None,
            sheet_overrides: HashMap::new(),
            disabled_sheets: HashSet::new(),
            constructed: HashMap::new(),
            adopted: HashMap::new(),
            svgs: HashMap::new(),
            svg_checks,
            svg_cache: HashMap::new(),
            svg_files: HashMap::new(),
            svg_restyled: false,
            fonts_requested: HashMap::new(),
            fonts_epoch: 0,
            fonts_loaded: Vec::new(),
            fonts_scan: true,
            fonts_skipped: false,
            sources,
            styles,
            media,
            layout: LayoutTree::default(),
            geometry: GeometryTables::default(),
            snap_areas: Default::default(),
            entered: false,
            // Pre-decoded images (image documents) are kept as they are.
            image_srcs: HashMap::new(),
            images,
            videos: VideoMap::new(),
            canvases: HashMap::new(),
            canvases_behind: false,
            scroll_states_due: true,
            css_images: Arc::default(),
            frame_contents: HashMap::new(),
            cue_layers: HashMap::new(),
            frame_bridge: parts.frame_bridge,
            css_requested: HashSet::new(),
            content_image_urls: HashSet::new(),
            css_scan: true,
            image_checks,
            lazy_images: Default::default(),
            detached_images: HashMap::new(),
            preloaded: Vec::new(),
            pictures_used: false,
            layout_dirty: true,
            full_layout: true,
            full_layout_at: None,
            dirty_subtrees: Vec::new(),
            touched: Vec::new(),
            inserted_elements: Vec::new(),
            dirty_controls: Vec::new(),
            paint_dirty: true,
            unseen_until: None,
            layout_ran: false,
            scroll_events: Vec::new(),
            scroll_ended: Vec::new(),
            scroll_focus: None,
            motion: Vec::new(),
            motion_waits: false,
            animated: Vec::new(),
            motion_plan: Default::default(),
            scroll_driven: false,
            link_events: HashSet::new(),
            parser_links,
            patch_roots: None,
            repainted: Vec::new(),
            restyle_all: false,
            containers_changed: false,
            transition: None,
            scroll_boxes: Vec::new(),
            user_scrolled: Vec::new(),
            gliding: Vec::new(),
            scrolled: HashMap::new(),
            placed: HashMap::new(),
            sheets_dirty: false,
            sheets_changed: false,
            adopted_dirty: false,
            title_dirty: false,
            reported_title: parts.reported_title,
            pending: ChangeLog::default(),
            started: HashSet::new(),
            links,
            tasks: VecDeque::new(),
            unreached_tasks: Vec::new(),
            waiting_modules: Vec::new(),
            navigation_timing: None,
            vitals: Vitals::default(),
            smil_seen: 0,
            pointer_lock: None,
            pointer_lock_asked: None,
            full: None,
            picture: None,
            entry: SessionEntry::default(),
            point: None,
            srcdoc: None,
            frame_points: FramePoints::default(),
            scroll_restored: false,
            hash_change: None,
            viewport: parts.viewport,
            user_activation: false,
            forms: FormUi::default(),
            selection: None,
            selection_drag: None,
            file_drag: None,
            dropped: None,
            drag_data: None,
            drag_image: None,
            drag_operation: Default::default(),
            find: None,
            misspelled: None,
            ime: None,
            ime_text: None,
            print_settings: None,
            print_session: None,
            print_after_load: false,
            pdf: None,
            viewer: None,
            icons: crate::icons::Icons::new(),
            layout_epoch: 0,
            revealed: None,
            revealing: false,
            moves: Default::default(),
            geometry_epoch: 0,
            observed: Default::default(),
            sight: None,
            highlight_epoch: 0,
            custom_highlights: Vec::new(),
            text_directives: Vec::new(),
            target_texts: Vec::new(),
            snapped: HashMap::new(),
            snapping: HashMap::new(),
            snap_goals: HashMap::new(),
            snap_settled: None,
            snap_events: Vec::new(),
            highlights_key: None,
            marks: parts.marks,
            loader: Loader::new(parts.fetch, parts.wake.clone()),
            wake: parts.wake,
            place: parts.place,
            engines: parts.engines,
            empty: false,
            written_at: None,
            askers: Vec::new(),
            module_integrity: HashMap::new(),
            written_scripts: HashSet::new(),
            ordered_scripts: VecDeque::new(),
            early_openings: Vec::new(),
            leaving: Default::default(),
            user_activated: false,
            activated_at: None,
            activated_before: false,
            refresh: None,
            refresh_declared: None,
            completely_loaded: false,
            services: parts.services,
            out: parts.out,
            cmds: parts.cmds,
            dialogs: parts.dialogs,
            within: parts.within,
            waker: None,
            child_realms: None,
            frame_starter: None,
            started_frames: Vec::new(),
            discarded_frames: Vec::new(),
            moved_frames: Vec::new(),
            sent_frames: Vec::new(),
            next_window: None,
            frame_specs: Default::default(),
            doc,
        };
        state
            .image_checks
            .retain(|id| !state.images.contains_key(id));
        for id in media_checks {
            state.tasks.push_back(Task::MediaInserted(id));
        }
        // The first styles were computed from exactly these sheets.
        state.flatten_sheets();
        state.sheets_changed = false;
        state
    }

    /// Styles, layout or the frame are out of date.
    pub fn needs_update(&self) -> bool {
        self.layout_dirty
            || self.paint_dirty
            || self.restyle_all
            || self.sheets_dirty
            || !self.pending.is_empty()
            || !self.image_checks.is_empty()
            || !self.svg_checks.is_empty()
            || self.doc.has_changes()
            || self.sheets_changed
            || !self.animated.is_empty()
            || self.motion_waits
            || self
                .transition
                .as_ref()
                .is_some_and(|t| t.is_active() && t.dirty)
    }

    /// New media (viewport, scale, color scheme): full restyle, and
    /// responsive images may pick another source. `scripting` stays the
    /// document's own (fixed when it was built).
    pub fn set_media(&mut self, media: MediaContext) {
        let media = MediaContext {
            scripting: self.media.scripting,
            ..media
        };
        if media == self.media {
            return;
        }
        self.media = media;
        self.restyle_all = true;
        let doc = &self.doc;
        self.image_checks
            .extend(doc.elements_by_tag("img").filter(|&img| {
                doc.element(img).is_some_and(|e| e.has_attr("srcset"))
                    || doc
                        .node(img)
                        .parent()
                        .is_some_and(|p| doc.element(p).is_some_and(|e| e.is("picture")))
            }));
    }

    // --- rendering update (style half) --------------------------------------

    /// Apply all DOM changes: side effects first, then restyle (or a full
    /// style computation after sheet/media changes or log overflow), then
    /// image source selection and the title.
    pub fn update_style(&mut self) {
        let mut laps = Laps::of("styles");
        self.restyle(None);
        Laps::lap(&mut laps, "cascade");
        self.check_images();
        self.check_css_images();
        Laps::lap(&mut laps, "images");
        self.check_svgs();
        Laps::lap(&mut laps, "svg");
        self.check_fonts();
        Laps::lap(&mut laps, "fonts");
        self.check_title();
        self.check_icons();
        self.sync_canvases(false);
    }

    /// The style half of [`DocState::update_style`] for script layout
    /// queries (`getBoundingClientRect`, `getComputedStyle`, scroll
    /// geometry): the image/SVG/font/title scans stay flagged for the next
    /// rendering update, so a script read/write loop does not rescan the
    /// whole document on every read. Running animations keep their values
    /// from the last frame (they advance once per frame, as in the HTML
    /// event loop's "update animations" step).
    pub fn update_style_query(&mut self) {
        self.restyle(Some(Asked::Boxes));
    }

    /// [`Self::update_style_query`] for a question about sizes and scroll
    /// offsets only.
    pub(crate) fn update_style_sizes(&mut self) {
        self.restyle(Some(Asked::Sizes));
    }

    /// [`Self::update_style_query`] for a question about one node.
    fn update_node_style(&mut self, node: NodeId) {
        self.restyle(Some(Asked::Node(node)));
        if self.styles.has_container_queries() {
            // (They ask for the sizes of boxes.)
            self.flush_layout();
        }
    }

    /// The viewport has the size the frame's box has in the parent document,
    /// laid out anew if that changed: script sees at once what its engine
    /// will be told (`EngineCommand::Resize`).
    fn fit_frame(&mut self) {
        let Some(parent) = self.within.as_ref().and_then(|w| w.document.upgrade()) else {
            return;
        };
        let element = self.within.as_ref().expect("checked").element;
        let size = {
            // (Its own script asks through this one: it is being laid out.)
            let Ok(mut parent) = parent.try_borrow_mut() else {
                return;
            };
            parent.update_style_query();
            parent.flush_layout();
            crate::frames::frame_box(&parent, element).map(|rect| rect.size())
        };
        let Some(size) = size.filter(|&size| size != self.viewport.size) else {
            return;
        };
        self.viewport.size = size;
        self.set_media(MediaContext {
            viewport: size,
            ..self.media
        });
        std::sync::Arc::make_mut(&mut self.layout.scroll).viewport = size;
        self.geometry_changed();
    }

    /// `asked`: for a question from script instead of a frame.
    fn restyle(&mut self, asked: Option<Asked>) {
        if self.revealing {
            return;
        }
        if asked.is_some() {
            self.fit_frame();
        }
        if self.at_rest(asked) {
            return;
        }
        self.revealed = None;
        let started = std::time::Instant::now();
        let full = self.restyle_all || self.pending.overflowed || self.sheets_dirty;
        let why = (*crate::engine::TRACE_ENGINE).then(|| {
            self.collect_changes();
            let mut why = format!(
                "sheets {} containers {} changes {}:",
                self.sheets_changed,
                self.containers_changed,
                self.pending.changes.len()
            );
            for change in self.pending.changes.iter().take(6) {
                why.push_str(&format!(" {change:?}"));
            }
            why
        });
        let counted = lumen_common::tally::start();
        self.restyle_inner(asked);
        for _ in 0..4 {
            // Pseudo-elements that are nodes come and go with the styles.
            if !self.fit_boxes() {
                break;
            }
            self.restyle_inner(asked);
        }
        self.settle_top_layer();
        lumen_common::tally::add(counted, 1, || {
            format!("style (full: {full}, for script: {})", asked.is_some())
        });
        if let Some(why) = why
            && started.elapsed().as_millis() >= 20
        {
            eprintln!(
                "lumen-engine: style {} {} ms ({why})",
                if full { "full" } else { "incremental" },
                started.elapsed().as_millis()
            );
        }
    }

    /// Whether every style is what it was after the last update: scripts ask
    /// far more often than anything changes.
    fn at_rest(&mut self, asked: Option<Asked>) -> bool {
        self.collect_changes();
        let changed = self.restyle_all
            || self.sheets_dirty
            || self.sheets_changed
            || self.containers_changed
            || self.pending.overflowed
            || !self.pending.is_empty();
        let waiting = !self.styles.all_taken()
            || !self.animated.is_empty()
            || self.doc.top_layer().iter().any(|e| e.leaves);
        let framed = asked.is_none() && self.viewport.visible;
        !changed && !waiting && self.motion_plan.at_rest(framed)
    }

    /// Count what the next style update is for (`LUMEN_TRACE_IDLE`).
    fn tally_changes(&self) {
        use lumen_common::dom::DomChange as C;
        let name = |n: NodeId| self.name_of(n);
        for change in &self.pending.changes {
            let what = match change {
                C::Children { parent } | C::Texts { parent, .. } => {
                    format!("children of {}", name(*parent))
                }
                C::Inserted { node } => format!("insertion of {}", name(*node)),
                C::Attribute {
                    element, name: a, ..
                } => format!("{a} of {}", name(*element)),
                C::Text { node, .. } => {
                    let parent = self.doc.node(*node).parent();
                    format!("text in {}", parent.map_or(String::new(), name))
                }
                C::State { element, changed } => format!("{changed:?} of {}", name(*element)),
                C::Recycled { .. } | C::Removed { .. } => continue,
            };
            lumen_common::tally::add(lumen_common::tally::start(), 1, || {
                format!("change: {what}")
            });
        }
    }

    /// Tag, id and classes of an element, for traces.
    pub(crate) fn name_of(&self, node: NodeId) -> String {
        self.doc.element(node).map_or(String::new(), |e| {
            let id = e.attr("id").map_or(String::new(), |id| format!("#{id}"));
            let class: String = e.attr("class").unwrap_or("").chars().take(60).collect();
            format!("{}{id}.{class}", e.name)
        })
    }

    /// Closed dialogs and popovers leave the top layer, but for those with a
    /// transition of `overlay`.
    fn settle_top_layer(&mut self) {
        if !self.doc.top_layer().iter().any(|e| e.leaves) {
            return;
        }
        let styles = &self.styles;
        let gone = self.doc.settle_top_layer(|n| {
            styles.get(n).is_some_and(|s| {
                s.display != lumen_common::style::Display::None
                    && s.property_text("overlay").is_some_and(|t| &**t == "auto")
            })
        });
        if gone {
            self.invalidate_layout();
        }
    }

    fn restyle_inner(&mut self, asked: Option<Asked>) {
        self.collect_changes();
        self.update_hidden();
        if std::mem::take(&mut self.sheets_dirty) {
            self.rebuild_sheets();
        }
        if self.pending.overflowed {
            self.restyle_all = true;
        }
        let sheets_changed = std::mem::take(&mut self.sheets_changed);
        let containers_changed = std::mem::take(&mut self.containers_changed);
        self.fonts_scan |= sheets_changed;
        if std::mem::take(&mut self.restyle_all) {
            self.pending = ChangeLog::default();
            // Free the old tree and styles first (the layout holds style
            // `Arc`s) so the peak is one generation, not two; layout is
            // dirty now, so every reader flushes before looking at it.
            // Inner scroll offsets carry over to the next layout (draw.io's
            // centred canvas jumped to 0,0 on every full restyle).
            let scroll = Arc::clone(&self.layout.scroll);
            self.layout = LayoutTree {
                scroll,
                ..LayoutTree::default()
            };
            let old = std::mem::replace(&mut self.styles, StyleMap::new(0));
            let input = StyleInput {
                document: &self.doc,
                author_sheets: &self.sheets,
                scoped_sheets: &self.scoped_sheets,
                container_sizes: &self.used_container_sizes,
                media: &self.media,
                text: self.services.text.as_ref(),
            };
            // (Which keeps of `old` only what runs.)
            self.styles = self.services.style.recompute_styles(&input, old);
            self.scroll_states_due = true;
            self.check_restyled_svgs();
            self.all_restyled();
            self.invalidate_layout();
            self.css_scan = true;
            self.svg_restyled = true;
            self.fonts_scan = true;
            self.motion_plan.stale = true;
            self.queue_unloaded_images();
        } else if sheets_changed || containers_changed || !self.pending.is_empty() {
            if lumen_common::tally::start().is_some() {
                self.tally_changes();
                lumen_common::tally::add(lumen_common::tally::start(), 1, || {
                    format!(
                        "change: sheets {sheets_changed}, containers {containers_changed}, others {}",
                        !self.pending.is_empty()
                    )
                });
            }
            let input = StyleInput {
                document: &self.doc,
                author_sheets: &self.sheets,
                scoped_sheets: &self.scoped_sheets,
                container_sizes: &self.used_container_sizes,
                media: &self.media,
                text: self.services.text.as_ref(),
            };
            let log = std::mem::take(&mut self.pending);
            self.scroll_states_due = true;
            let style = &self.services.style;
            self.styles.record_changes();
            let damage = if sheets_changed {
                style.restyle_sheets(&input, &mut self.styles, &log)
            } else {
                style.restyle(&input, &mut self.styles, &log)
            };
            self.apply_style_damage(damage);
        }
        let now = std::time::Instant::now();
        let mut started = self.styles.take_motion();
        self.name_origins(&mut started);
        // New ones show their first value at once.
        let mut nodes: Vec<NodeId> = started.iter().map(|m| m.node).collect();
        nodes.append(&mut self.animated);
        // Bounded: a page that never runs script must not accumulate.
        self.motion_waits |= !started.is_empty();
        if self.motion.len() < MOTION_LIMIT {
            self.motion.extend(started);
        }
        self.motion_plan.stale |= !nodes.is_empty();
        // Running CSS animations and transitions advance once per frame; the
        // ones nobody sees when script asks for a value that depends on them
        // (once per task, as Chrome's timeline stands still inside one: a
        // read/write loop must not re-cascade each time).
        let visible = self.viewport.visible;
        if asked.is_some() && !visible && self.motion_plan.behind(now) {
            self.motion_plan.settle(now);
            self.tick_motion(None);
            self.motion_plan.ticked(now, false);
            return;
        }
        let mut unseen = false;
        if let Some(asked) = asked {
            nodes.extend(self.motion_plan.settle(now));
            if visible {
                // What shows keeps the values of the last frame.
                unseen = nodes.is_empty();
                nodes.extend(self.motion_plan.take_behind(asked, &self.doc, now));
            }
        } else if visible {
            nodes.extend(self.motion_plan.due(now));
        }
        if !nodes.is_empty() {
            nodes.sort_unstable();
            nodes.dedup();
            let dirty = self.paint_dirty;
            self.tick_motion(Some(&nodes));
            // (The next picture has it; it needs none of its own.)
            self.paint_dirty &= dirty || !unseen;
            if asked.is_none() {
                self.motion_plan.ticked(now, true);
            }
        }
    }

    /// Whose pseudo-elements the nodes of `events` are.
    fn name_origins(&self, events: &mut [lumen_common::style::MotionEvent]) {
        for e in events {
            if let Some(selector) = self.doc.generated_selector(e.node) {
                e.origin = Some((self.doc.originating_element(e.node), selector.into()));
            }
        }
    }

    /// Advance the animations of `nodes` (ascending; `None`: all).
    pub(crate) fn tick_motion(&mut self, nodes: Option<&[NodeId]>) {
        let input = StyleInput {
            document: &self.doc,
            author_sheets: &self.sheets,
            scoped_sheets: &self.scoped_sheets,
            container_sizes: &self.used_container_sizes,
            media: &self.media,
            text: self.services.text.as_ref(),
        };
        let counted = lumen_common::tally::start();
        self.styles.record_changes();
        let damage = self
            .services
            .style
            .tick_motion(&input, &mut self.styles, nodes);
        lumen_common::tally::add(counted, 1, || {
            let nodes = nodes.unwrap_or_default();
            let names: Vec<String> = nodes.iter().take(3).map(|&n| self.name_of(n)).collect();
            format!("animate {} ({damage:?}): {names:?}", nodes.len())
        });
        // (It may be the pass that sees a changed attribute.)
        let mut events = self.styles.take_motion();
        self.name_origins(&mut events);
        self.motion_waits |= !events.is_empty();
        if self.motion.len() < MOTION_LIMIT {
            self.motion.extend(events);
        }
        self.apply_style_damage(damage);
    }

    /// Apply a restyle's damage, change by change: refresh fragments and
    /// repaint for paint-only changes, move transformed boxes, relayout the
    /// changed subtrees otherwise.
    fn apply_style_damage(&mut self, damage: StyleDamage) {
        self.snap_areas.take();
        let Some(mut changes) = self.styles.take_changes() else {
            // A style engine that does not say what changed.
            if damage != StyleDamage::None {
                self.invalidate_layout();
                self.css_scan = true;
                self.check_restyled_svgs();
                self.svg_restyled = true;
                self.fonts_scan = true;
                self.motion_plan.stale = true;
                self.queue_unloaded_images();
            }
            return;
        };
        if changes.is_empty() {
            return;
        }
        self.note_style_scans(&changes);
        self.note_moves(&changes);
        self.take_transition_changes(&mut changes);
        if changes.is_empty() {
            return;
        }
        if damage == StyleDamage::Relayout {
            // Images that were not displayed before may be now.
            let own = changes.iter().filter(|c| c.pseudo.is_none());
            let unloaded: Vec<NodeId> = own.map(|c| c.node).filter(|&n| self.unloaded(n)).collect();
            self.image_checks.extend(unloaded);
        }
        if self.needs_full_layout() {
            return;
        }
        let unseen = !self.paint_dirty && self.changes_unseen(&changes);
        self.refresh_fragments(&changes);
        if changes.iter().any(|c| c.damage != StyleDamage::None) {
            // (What flattens a 3D scene, too, takes no layout.)
            self.geometry = std::mem::take(&mut self.geometry).transformed();
        }
        for c in &changes {
            // The text and parts inside a control have styles derived from
            // the control's by layout.
            let differs = match c.pseudo {
                None => content_paint_differs(c.old.as_deref(), self.styles.get(c.node)),
                Some(_) => true,
            };
            if differs
                && !matches!(c.damage, StyleDamage::None | StyleDamage::Relayout)
                && draws_its_content(&self.doc, c.node)
            {
                self.invalidate_control(c.node);
            }
        }
        if changes.iter().any(|c| c.damage == StyleDamage::Transform) {
            self.layout.resolve_transforms();
            // Transformed boxes count towards the overflow around them.
            let boxes: Vec<NodeId> = changes
                .iter()
                .filter(|c| c.damage == StyleDamage::Transform)
                .map(|c| c.node)
                .collect();
            self.services.layout.refresh_moved_overflow(
                &mut self.layout,
                self.media.viewport,
                &self.geometry,
                &boxes,
            );
            let scrolled = self.clamp_scroll();
            // Only what is inside them is anywhere else now: observers look
            // again if that is a box of theirs, and animations if one runs
            // there.
            let mut moved: Vec<NodeId> = changes
                .iter()
                .filter(|c| c.damage == StyleDamage::Transform && c.pseudo.is_none())
                .map(|c| c.node)
                .collect();
            moved.sort_unstable();
            let inside = |n: NodeId| {
                std::iter::successors(Some(n), |&n| self.doc.flat_parent(n))
                    .any(|n| moved.binary_search(&n).is_ok())
            };
            let seen = self.observed.nodes().any(inside);
            let replan =
                (self.motion_plan.nodes()).any(|n| self.doc.flat_parent(n).is_some_and(inside));
            if self.lazy_images.waits_for(inside) {
                self.lazy_images.moved();
            }
            self.geometry_epoch += u64::from(seen);
            if replan {
                self.motion_plan.moved();
            }
            if scrolled {
                self.geometry_changed();
            }
            // Timelines follow boxes where they are painted.
            self.layout_ran = true;
        }
        // (Nor where they are now.)
        if unseen && self.paint_dirty && self.patch_roots.is_some() && self.changes_unseen(&changes)
        {
            self.paint_dirty = false;
            let then = || std::time::Instant::now() + UNSEEN;
            self.unseen_until.get_or_insert_with(then);
        }
        if damage == StyleDamage::Relayout {
            let (roots, changed) = style_roots(&self.doc, &changes, &self.styles);
            if changed.len() > 64.max(self.layout.fragments.len() / 2) {
                // Next to nothing stays.
                self.invalidate_layout();
            } else {
                self.touched.extend(changed);
                roots.into_iter().for_each(|r| self.invalidate_subtree(r));
            }
        }
    }

    /// Which document-wide scans the changed styles call for.
    fn note_style_scans(&mut self, changes: &[StyleChange]) {
        self.note_windows(changes);
        for c in changes {
            let old = c.old.as_deref();
            let new = match c.pseudo {
                None => self.styles.get(c.node),
                Some(which) => self.styles.pseudo(c.node, which),
            }
            .map(|s| &**s);
            self.fonts_scan |= new.is_some_and(|n| {
                old.is_none_or(|o| {
                    o.font_weight != n.font_weight
                        || o.font_style != n.font_style
                        || (!Arc::ptr_eq(&o.font_family, &n.font_family)
                            && o.font_family != n.font_family)
                })
            });
            self.css_scan |= css_images_differ(old, new);
            if let (Some(o), Some(n)) = (old, new)
                && (o.clip_path != n.clip_path || o.clip != n.clip)
            {
                self.geometry_epoch += 1;
            }
            if c.pseudo.is_none() && !self.svgs.is_empty() {
                self.svg_restyled |= self.svgs.contains_key(&c.node);
                // An image whose content is styled differently (`a:hover path
                // { fill }`) is serialized again.
                if c.damage != StyleDamage::None {
                    let svgs = &self.svgs;
                    self.svg_checks
                        .extend(self.doc.ancestors(c.node).find(|a| svgs.contains_key(a)));
                }
            }
            // Visibility and opacity decide whether an animation shows.
            self.motion_plan.stale |= match (old, new) {
                (Some(o), Some(n)) => {
                    o.visibility != n.visibility
                        || (o.opacity <= 0.0) != (n.opacity <= 0.0)
                        // May have canceled one that was running.
                        || o.transitions != n.transitions
                }
                _ => true,
            };
        }
    }

    /// Refresh the fragments of styles that changed without moving their
    /// boxes and note what paints differently.
    fn refresh_fragments(&mut self, changes: &[StyleChange]) {
        let (painted, everywhere, derived) =
            refresh_fragments(&mut self.layout, &self.doc, changes, &self.styles);
        if everywhere {
            self.repaint_all();
        }
        for el in derived {
            self.invalidate_box(el);
        }
        self.repaint(painted);
    }

    /// Only what `painted` says paints differently.
    pub(crate) fn repaint(&mut self, painted: Vec<Repaint>) {
        self.paint_dirty |= !painted.is_empty();
        for p in painted {
            if !self.repainted.contains(&p) {
                if self.repainted.len() == MAX_REPAINTS {
                    self.repaint_all();
                    break;
                }
                self.repainted.push(p);
            }
        }
    }

    /// Something changed that patching the display list does not cover.
    #[track_caller]
    pub(crate) fn repaint_all(&mut self) {
        self.paint_dirty = true;
        self.rebuild_list();
    }

    /// The next display list is built afresh.
    #[track_caller]
    pub(crate) fn rebuild_list(&mut self) {
        if self.patch_roots.take().is_some() {
            let at = std::panic::Location::caller();
            lumen_common::tally::add(lumen_common::tally::start(), 1, || {
                format!("new list for {}:{}", at.file(), at.line())
            });
        }
    }

    /// Bring layout up to date (after [`Self::update_style`]): incrementally
    /// when only subtrees inside layout boundaries and text controls changed
    /// and layout can patch them, else a full layout (the old tree is freed
    /// first). When styles use `@container` queries, feed the sizes this
    /// layout measured back to the cascade and lay out again (bounded; the
    /// first pass assumes every condition is false, and a second pass
    /// normally converges because containers are size-contained).
    pub fn flush_layout(&mut self) {
        if self.revealing {
            return;
        }
        self.settle_insertions();
        self.adopt_loaded_images();
        if !self.layout_dirty {
            return;
        }
        let anchor = self.find_anchor();
        self.layout_now();
        match anchor {
            Some(anchor) => self.hold_anchor(anchor),
            None => self.moves = Default::default(),
        }
    }

    fn layout_now(&mut self) {
        for pass in 0..CONTAINER_PASSES {
            if !self.layout_dirty {
                return;
            }
            self.layout_pass();
            if self.recheck_svg_sizes() && self.layout_dirty {
                self.layout_pass();
            }
            if !self.styles.has_container_queries()
                || self.layout.container_sizes == self.used_container_sizes
            {
                return;
            }
            if pass + 1 == CONTAINER_PASSES {
                // Circular sizes (or too many passes): keep this layout and
                // record the sizes so no further restyle is attempted.
                self.used_container_sizes = self.layout.container_sizes.clone();
                return;
            }
            self.used_container_sizes = self.layout.container_sizes.clone();
            // The engine restyles the subtrees of the containers whose size
            // changed (a full restyle threw the layout away as well).
            self.containers_changed = true;
            self.update_style();
        }
    }

    /// After a layout: re-serialize the rendered roots without a `viewBox`
    /// whose used size changed (their markup carries it) and lay out again
    /// with the new images. `true` if any changed.
    fn recheck_svg_sizes(&mut self) -> bool {
        let doc = &self.doc;
        let pending: HashSet<NodeId> = self
            .svgs
            .iter()
            .filter(|&(&id, e)| {
                e.key.is_some()
                    && doc
                        .element(id)
                        .is_some_and(|el| el.attr("viewBox").is_none())
            })
            .map(|(&id, _)| id)
            .collect();
        if pending.is_empty() {
            return false;
        }
        // One pass over the fragments for all of them.
        let mut changed: Vec<NodeId> = Vec::new();
        let mut seen: HashSet<NodeId> = HashSet::new();
        for f in &self.layout.fragments {
            if let Some(id) = f.node
                && pending.contains(&id)
                && seen.insert(id)
                && let Some(now) = content_size(f)
                && self.svgs.get(&id).is_some_and(|e| e.size != Some(now))
            {
                changed.push(id);
            }
        }
        if changed.is_empty() {
            return false;
        }
        self.svg_checks.extend(changed);
        self.check_svgs();
        true
    }

    /// One layout computation, incrementally when possible.
    fn layout_pass(&mut self) {
        let started = std::time::Instant::now();
        let why = (*crate::engine::TRACE_ENGINE).then(|| {
            if let (true, Some(at)) = (self.full_layout, self.full_layout_at) {
                return format!("asked for in {}:{}", at.file(), at.line());
            }
            let name = |&n: &NodeId| {
                let e = self.doc.element(n);
                e.map_or(String::new(), |e| {
                    format!("{}.{}", e.name, e.attr("class").unwrap_or(""))
                })
            };
            let roots: Vec<String> = self.dirty_subtrees.iter().map(name).collect();
            format!("roots {roots:?} controls {}", self.dirty_controls.len())
        });
        let counted = lumen_common::tally::start()
            .map(|t| (t, self.full_layout_at, self.dirty_subtrees.clone()));
        let patched = self.layout_pass_inner();
        if let Some((start, at, roots)) = counted {
            let roots: Vec<String> = roots.iter().take(3).map(|&n| self.name_of(n)).collect();
            lumen_common::tally::add(Some(start), 1, || match patched {
                true => format!("layout patch {roots:?}"),
                false => format!("layout full {:?} {roots:?}", at.map(|l| l.line())),
            });
        }
        if let Some(why) = why
            && started.elapsed().as_millis() >= 10
        {
            eprintln!(
                "lumen-engine: layout {} {} ms ({} fragments, {why})",
                if patched { "patch" } else { "full" },
                started.elapsed().as_millis(),
                self.layout.fragments.len()
            );
        }
    }

    /// [`Self::layout_pass`]; `true` when the tree was patched in place.
    fn layout_pass_inner(&mut self) -> bool {
        // Inner scroll offsets survive relayout (and are clamped to the new
        // ranges below).
        let scroll_state = Arc::clone(&self.layout.scroll);
        // (Detached videos keep their surface until script drops the player:
        // canvases draw them, and they may be inserted again.)
        let subtrees = std::mem::take(&mut self.dirty_subtrees);
        let touched = std::mem::take(&mut self.touched);
        let mut controls = std::mem::take(&mut self.dirty_controls);
        let input = LayoutInput {
            document: &self.doc,
            styles: &self.styles,
            viewport: self.media.viewport,
            text: self.services.text.as_ref(),
            images: &self.images,
            css_images: Some(&self.css_images),
            videos: &self.videos,
        };
        let layout = &self.services.layout;
        let mut done = Relayout::Refused;
        let patched = !std::mem::take(&mut self.full_layout)
            && {
                done = if subtrees.is_empty() {
                    Relayout::Within(Vec::new())
                } else {
                    let dirty = LayoutDirty {
                        roots: &subtrees,
                        touched: Some(&touched),
                    };
                    layout.relayout_subtrees(&input, &mut self.layout, dirty)
                };
                done != Relayout::Refused
            }
            && (controls.is_empty() || {
                // Focus moves relayout both ends, even if one was not logged.
                let focused = self
                    .doc
                    .focused()
                    .filter(|&f| forms::is_text_control(&self.doc, f));
                let painted = self.layout.text_control.as_ref().map(|g| g.element);
                for el in [focused, painted].into_iter().flatten() {
                    if focused != painted && !controls.contains(&el) {
                        controls.push(el);
                    }
                }
                layout.relayout_controls(&input, &mut self.layout, &controls)
            });
        if done == Relayout::Same && patched && controls.is_empty() {
            #[cfg(debug_assertions)]
            self.check_layout(&touched);
            self.layout_dirty = false;
            self.geometry.renamed();
            return true;
        }
        self.layout_epoch += 1;
        if patched {
            if !controls.is_empty() {
                // Their fragments were patched in place: refresh the
                // scrollable-overflow rects the page clamps inner offsets
                // against.
                self.services
                    .layout
                    .refresh_scroll_overflow(&mut self.layout, self.media.viewport);
            }
            #[cfg(debug_assertions)]
            self.check_layout(&touched);
            match (done, &mut self.patch_roots) {
                (Relayout::Within(boxes), Some(roots)) => {
                    roots.extend(boxes);
                    roots.extend(controls);
                }
                (Relayout::Same, Some(roots)) => roots.extend(controls),
                _ => self.rebuild_list(),
            }
            // Splicing a grown subtree in doubles the fragment vector (a
            // Wikipedia-sized tree: +3 MB for a suggestion menu); keep at
            // most 1/8 headroom.
            let fragments = &mut self.layout.fragments;
            if fragments.capacity() > fragments.len() + fragments.len() / 4 + 64 {
                fragments.shrink_to(fragments.len() + fragments.len() / 8);
            }
        } else {
            self.rebuild_list();
            self.layout = LayoutTree::default();
            self.layout = layout_page(
                &self.services,
                &self.doc,
                &self.styles,
                &self.images,
                &self.css_images,
                &self.videos,
                self.media.viewport,
            );
        }
        self.layout_dirty = false;
        self.paint_dirty = true;
        self.layout_ran = true;
        self.apply_frame_fragments();
        // Offsets of a fresh tree start empty; restore the page's and clamp
        // them to the new scroll ranges (elements that stopped scrolling or
        // were removed are dropped).
        self.layout.scroll = scroll_state;
        if self.styles.has_scroll_queries() {
            // (Known since the last frame; a layout measures only sizes.)
            for (&n, size) in &self.used_container_sizes {
                if size.scroll != Default::default() {
                    self.layout.container_sizes.entry(n).or_default().scroll = size.scroll;
                }
            }
        }
        self.clamp_scroll();
        self.store_used_scroll();
        self.geometry_changed();
        patched
    }

    /// With `LUMEN_CHECK_LAYOUT` set, an incremental layout must be the one a
    /// full layout gives (whatever the page's script did in between).
    #[cfg(debug_assertions)]
    fn check_layout(&self, touched: &[NodeId]) {
        static CHECK: std::sync::LazyLock<bool> =
            std::sync::LazyLock::new(|| std::env::var_os("LUMEN_CHECK_LAYOUT").is_some());
        if !*CHECK {
            return;
        }
        let full = layout_page(
            &self.services,
            &self.doc,
            &self.styles,
            &self.images,
            &self.css_images,
            &self.videos,
            self.media.viewport,
        );
        let same = |a: &lumen_common::layout::Fragment, b: &lumen_common::layout::Fragment| {
            // (The page says which boxes are frames, later.)
            let mut a = a.clone();
            // (A control tells the states it had when it was laid out:
            // those it shows lay it out again.)
            let control = |k: &FragmentKind| match k {
                FragmentKind::Control(w, _) => Some(*w),
                _ => None,
            };
            if matches!(a.kind, FragmentKind::Frame(_))
                || control(&a.kind).is_some() && control(&a.kind) == control(&b.kind)
            {
                a.kind = b.kind.clone();
            }
            // (Anonymous boxes paint nothing: their inherited colors may be
            // old ones, see `refresh_fragments`.)
            if a.node.is_none() && matches!(a.kind, FragmentKind::Box) {
                a.style = b.style.clone();
            }
            a == *b
        };
        let (a, b) = (&self.layout.fragments, &full.fragments);
        let differs = (0..a.len().max(b.len())).find(|&i| match (a.get(i), b.get(i)) {
            (Some(a), Some(b)) => !same(a, b),
            _ => true,
        });
        if let Some((Some(a), Some(b))) = differs.map(|i| (a.get(i), b.get(i))) {
            let (x, y) = (format!("{a:#?}"), format!("{b:#?}"));
            eprintln!("CHECK {:.300}", format!("{:?}", b.kind));
            for (x, y) in x.lines().zip(y.lines()).filter(|(x, y)| x != y).take(6) {
                eprintln!("CHECK {x}  <>  {y}");
            }
        }
        assert!(
            differs.is_none() && self.layout.document_size == full.document_size,
            "incremental layout differs at {differs:?} (touched {touched:?}):\n {:?}\n {:?}",
            differs.and_then(|i| Some((a.get(i)?.node, a.get(i)?.rect, a.get(i)?.sub, a.len()))),
            differs.and_then(|i| Some((b.get(i)?.node, b.get(i)?.rect, b.get(i)?.sub, b.len()))),
        );
    }

    /// The layout tree's fragments or scroll state changed: derived
    /// geometry is recomputed on the next query.
    pub(crate) fn geometry_changed(&mut self) {
        self.scroll_states_due = true;
        self.geometry = GeometryTables::default();
        self.geometry_epoch += 1;
        self.snap_areas.take();
        self.lazy_images.moved();
        self.motion_plan.stale = true;
    }

    /// Clamp the inner scroll offsets to the fresh layout's ranges and forget
    /// the ones whose element is gone or no longer scrolls.
    /// Whether any moved.
    fn clamp_scroll(&mut self) -> bool {
        let stale: Vec<NodeId> = self
            .layout
            .scroll
            .offsets
            .keys()
            .copied()
            .filter(|&n| !self.doc.is_connected(n) || !self.layout.scroll_overflow.contains_key(&n))
            .collect();
        let ranges: Vec<(NodeId, Point)> = self
            .layout
            .scroll
            .offsets
            .keys()
            .filter_map(|&n| self.layout.scroll_range(n).map(|r| (n, r)))
            .collect();
        let mut moved = !stale.is_empty();
        let scroll = Arc::make_mut(&mut self.layout.scroll);
        for n in stale {
            scroll.offsets.remove(&n);
        }
        for (n, range) in ranges {
            if let Some(offset) = scroll.offsets.get_mut(&n) {
                let to = Point::new(offset.x.clamp(0.0, range.x), offset.y.clamp(0.0, range.y));
                moved |= to != *offset;
                *offset = to;
            }
        }
        moved
    }

    /// Mark the fragments of `<iframe>` elements that have a frame runtime
    /// as [`FragmentKind::Frame`] (paint then emits the child content) and
    /// restore ones whose frame went away. Called after every layout and by
    /// the engine when the frame set changes without a relayout.
    pub fn apply_frame_fragments(&mut self) {
        let none = self.frame_contents.is_empty();
        for fragment in &mut self.layout.fragments {
            if none && !matches!(fragment.kind, FragmentKind::Frame(_)) {
                continue;
            }
            let Some(node) = fragment.node else { continue };
            let is_frame = self.doc.element(node).is_some_and(|e| {
                e.namespace == Namespace::Html
                    && (e.is_frame()
                        || matches!(
                            self.doc.embedded(node),
                            Some(Embedded::Frame(_) | Embedded::Svg(_))
                        ))
            });
            if !is_frame || matches!(fragment.kind, FragmentKind::Text(_)) {
                continue;
            }
            match self.frame_contents.get(&node) {
                Some(content) => fragment.kind = FragmentKind::Frame(content.clone()),
                None if matches!(fragment.kind, FragmentKind::Frame(_)) => {
                    fragment.kind = FragmentKind::Box;
                }
                None => {}
            }
        }
    }

    /// Something beyond confined subtree and text-control changes: full
    /// layout.
    #[track_caller]
    pub fn invalidate_layout(&mut self) {
        if !self.needs_full_layout() {
            self.full_layout_at = Some(std::panic::Location::caller());
        }
        self.layout_dirty = true;
        self.full_layout = true;
        self.dirty_subtrees.clear();
        self.touched.clear();
        self.dirty_controls.clear();
        self.inserted_elements.clear();
    }

    /// Only descendants of `element` changed (children, text, their
    /// attributes or styles): layout may relay out the subtree alone, unless
    /// a full layout is pending anyway. Changes in disconnected trees do not
    /// matter (inserting them is a change of a connected parent).
    pub(crate) fn invalidate_subtree(&mut self, element: NodeId) {
        if self.needs_full_layout() || !self.doc.is_connected(element) {
            return;
        }
        // A shadow tree's content is its host's (flat-tree) content.
        let element = self.doc.shadow_host(element).unwrap_or(element);
        self.touched.push(element);
        if self.doc.element(element).is_none() {
            self.invalidate_layout();
            return;
        }
        let doc = &self.doc;
        let inside = |el: NodeId, root: NodeId| el == root || doc.ancestors(el).any(|a| a == root);
        if self.dirty_subtrees.iter().any(|&r| inside(element, r)) {
            return;
        }
        self.dirty_subtrees.retain(|&r| !inside(r, element));
        let element = if self.dirty_subtrees.len() == MAX_DIRTY_SUBTREES {
            self.dirty_subtrees.clear();
            self.doc.document_element().unwrap_or(element)
        } else {
            element
        };
        self.layout_dirty = true;
        self.dirty_subtrees.push(element);
    }

    /// The size or content of `element`'s own box may have changed.
    fn invalidate_box(&mut self, element: NodeId) {
        if !self.needs_full_layout() {
            self.touched.push(element);
        }
        match self.doc.node(element).parent() {
            Some(parent) => self.invalidate_subtree(parent),
            None => self.invalidate_layout(),
        }
    }

    /// Element `node` was inserted: decided once it is styled
    /// ([`Self::settle_insertions`]).
    fn invalidate_inserted(&mut self, node: NodeId) {
        if self.needs_full_layout() {
            return;
        }
        self.layout_dirty = true;
        self.inserted_elements.push(node);
    }

    /// After the restyle: an inserted element that generates no box (it or
    /// an ancestor is undisplayed, `<script>` included) changes no layout;
    /// any other makes its parent a dirty subtree. Form controls read
    /// their undisplayed options, SVG images their undisplayed content.
    fn settle_insertions(&mut self) {
        if self.inserted_elements.is_empty() {
            return;
        }
        // Styles not brought up to date: assume every insertion shows.
        let styled = self.pending.is_empty() && !self.doc.has_changes();
        for node in std::mem::take(&mut self.inserted_elements) {
            if !self.doc.is_connected(node) {
                // Removed again: the removal invalidated its parent.
                continue;
            }
            let mut hidden = false;
            for a in std::iter::once(node).chain(self.doc.ancestors(node)) {
                let Some(e) = self.doc.element(a) else {
                    continue;
                };
                if e.namespace == Namespace::Svg
                    || (e.namespace == Namespace::Html
                        && matches!(
                            e.name.as_str(),
                            "select" | "datalist" | "optgroup" | "option" | "textarea"
                        ))
                {
                    hidden = false;
                    break;
                }
                hidden |= self
                    .styles
                    .get(a)
                    .is_none_or(|s| s.display == Display::None);
            }
            if !styled || !hidden {
                match self.doc.node(node).parent() {
                    Some(parent) => self.invalidate_subtree(parent),
                    None => self.invalidate_layout(),
                }
            }
        }
        // Only hidden insertions: nothing to lay out (or repaint).
        if !self.full_layout && self.dirty_subtrees.is_empty() && self.dirty_controls.is_empty() {
            self.layout_dirty = false;
        }
    }

    /// Only text control `element`'s value, selection, scroll, focus or
    /// flags changed: its fragments can be relaid out alone, unless a full
    /// layout is pending anyway. Other controls relayout with their parent.
    pub fn invalidate_control(&mut self, element: NodeId) {
        if !forms::is_text_control(&self.doc, element) {
            self.invalidate_box(element);
        } else if !self.needs_full_layout() && !self.dirty_controls.contains(&element) {
            self.layout_dirty = true;
            self.dirty_controls.push(element);
        }
    }

    /// A full layout is pending.
    fn needs_full_layout(&self) -> bool {
        self.layout_dirty && self.full_layout
    }

    /// Drain the change log and run its side effects, accumulating the
    /// entries for the next restyle.
    pub fn collect_changes(&mut self) {
        let started = std::mem::take(&mut lock(&self.marks).started);
        self.started.extend(started);
        // Side effects may record more changes (`:visited`); those have no
        // side effects of their own, so this settles quickly.
        for _ in 0..4 {
            // Form flags first, so the restyle sees them.
            self.sync_forms_pending();
            if !self.doc.has_changes() {
                break;
            }
            self.sync_policies();
            let log = self.doc.take_changes();
            self.forms.log_drained();
            self.process(&log);
            merge_log(&mut self.pending, log);
        }
        // Every `Recycled` entry above is purged: the slots may be reused.
        // A recycled shadow root must leave the scoped sheet list before
        // its id can name a new root.
        if std::mem::take(&mut self.adopted_dirty) {
            self.flatten_sheets();
        }
        self.doc.release_recycled();
        self.check_popup();
        self.autofill_refresh();
    }

    fn process(&mut self, log: &ChangeLog) {
        self.hiding.note_change();
        if log.overflowed {
            self.rescan();
            return;
        }
        let mut roots: HashSet<NodeId> = HashSet::new();
        for (i, change) in log.changes.iter().enumerate() {
            match change {
                DomChange::Children { parent: node }
                | DomChange::Texts { parent: node, .. }
                | DomChange::Attribute { element: node, .. }
                    if self.in_transition(*node) => {}
                DomChange::Children { parent } | DomChange::Texts { parent, .. } => {
                    // An element inserted (by itself) into `parent`: whether
                    // that changes layout depends on its style.
                    match log.changes.get(i + 1) {
                        Some(DomChange::Inserted { node })
                            if self.doc.element(*node).is_some()
                                && self.doc.node(*node).parent() == Some(*parent) =>
                        {
                            self.invalidate_inserted(*node);
                        }
                        _ => self.invalidate_subtree(*parent),
                    }
                    roots.insert(*parent);
                    self.svg_changed(*parent);
                    self.fonts_scan |= self.fonts_skipped;
                }
                DomChange::Text { node, .. } => {
                    if let Some(parent) = self.doc.node(*node).parent() {
                        self.invalidate_subtree(parent);
                        self.content_changed(parent);
                        self.svg_changed(parent);
                    }
                    self.fonts_scan |= self.fonts_skipped;
                }
                DomChange::Attribute { element, name, .. } => {
                    self.svg_changed(*element);
                    self.attribute_changed(*element, name)
                }
                DomChange::State { element, changed } => {
                    let control = forms::kind(&self.doc, *element).is_some();
                    if (control && changed.intersects(LAYOUT_STATES))
                        || (changed.contains(ElementState::FOCUS)
                            && (forms::is_text_control(&self.doc, *element)
                                || forms::kind(&self.doc, *element) == Some(Kind::Select)))
                    {
                        self.invalidate_control(*element);
                    }
                    if changed.contains(ElementState::CHECKED)
                        && self.doc.has_flat_tree()
                        && let Some(select) = forms::option_select(&self.doc, *element)
                        && crate::boxes::is_base_select(&self.doc, select)
                    {
                        self.fit_select(select);
                    }
                    // (Also when only the order in the top layer changed.)
                    if changed.intersects(
                        ElementState::MODAL | ElementState::POPOVER_OPEN | ElementState::FULLSCREEN,
                    ) {
                        self.invalidate_layout();
                    }
                }
                DomChange::Recycled { node } => {
                    // (The next element with its id is another one.)
                    if !self.needs_full_layout() {
                        self.touched.push(*node);
                    }
                    self.purge(*node);
                }
                // Covered by the parent's `Children` entry recorded just before.
                DomChange::Inserted { .. } | DomChange::Removed { .. } => {}
            }
        }
        if roots.is_empty() {
            return;
        }
        // Scripts start in the order they were inserted in, which is not
        // that of the document (loaders put each before the last one).
        for change in &log.changes {
            if let DomChange::Inserted { node } = change
                && self.doc.element(*node).is_some_and(|e| e.is_script())
            {
                self.script_candidate(*node);
            }
        }
        let gone = |f: &FillsScreen| !self.doc.is_connected(f.node);
        if self.full.as_ref().is_some_and(gone) {
            self.full = None;
        }
        if self.pointer_lock.is_some_and(|n| !self.doc.is_connected(n)) {
            self.pointer_lock = None;
            self.out.emit(EngineEvent::PointerLock(None));
        }
        if self
            .sources
            .iter()
            .any(|s| !self.doc.is_connected(s.element))
        {
            self.sheets_dirty = true;
        }
        // An inserted subtree is covered by one entry on its connected parent:
        // walk it (once, skipping roots inside other roots *of the same
        // tree*). `descendants` stays in the light tree, so each walked
        // element's shadow tree is walked too: a shadow root attached and
        // filled in the same batch (`attachShadow` + `<style>`) would
        // otherwise be missed and its sheets never reach the cascade.
        let mut roots: Vec<NodeId> = roots
            .iter()
            .copied()
            .filter(|&r| self.doc.is_connected(r))
            .filter(|&r| {
                let tree = self.doc.root_node(r);
                !self
                    .doc
                    .ancestors(r)
                    .any(|a| roots.contains(&a) && self.doc.root_node(a) == tree)
            })
            .collect();
        roots.sort();
        for root in roots {
            self.content_changed(root);
            let mut stack = vec![root];
            if let Some(shadow) = self.doc.shadow_root(root) {
                stack.push(shadow);
            }
            let mut seen: HashSet<NodeId> = stack.iter().copied().collect();
            while let Some(scope) = stack.pop() {
                let inside: Vec<NodeId> = self.doc.descendants(scope).collect();
                for node in inside {
                    self.inserted(node);
                    if let Some(shadow) = self.doc.shadow_root(node)
                        && seen.insert(shadow)
                    {
                        stack.push(shadow);
                    }
                }
            }
        }
    }

    /// Log overflow: everything may have changed.
    fn rescan(&mut self) {
        self.restyle_all = true;
        self.invalidate_layout();
        self.sheets_dirty = true;
        self.title_dirty = true;
        let all: Vec<NodeId> = self
            .doc
            .shadow_including_descendants(NodeId::ROOT)
            .collect();
        for node in all {
            self.inserted(node);
        }
    }

    /// The children or text of `node` changed.
    fn content_changed(&mut self, node: NodeId) {
        let Some(el) = self.doc.element(node) else {
            if node == NodeId::ROOT {
                self.title_dirty = true;
            }
            return;
        };
        if el.namespace != Namespace::Html {
            self.sheets_dirty |= el.name == "style";
            if el.is_script() {
                self.script_candidate(node);
            }
            return;
        }
        match el.name.as_str() {
            "style" => self.sheets_dirty = true,
            "title" | "head" | "html" => {
                self.title_dirty = true;
                self.icons.dirty |= !el.is("title");
            }
            "script" => self.script_candidate(node),
            "picture" => self.check_picture(node),
            _ => {}
        }
    }

    /// A connected node that may be new.
    fn inserted(&mut self, node: NodeId) {
        self.hiding.note(&self.doc, node);
        let Some(el) = self.doc.element(node) else {
            return;
        };
        if el.namespace == Namespace::Svg {
            if svg::is_outermost_svg(&self.doc, node) {
                self.svg_checks.push(node);
            }
            if images::is_image_element(el) && !self.image_srcs.contains_key(&node) {
                self.image_checks.push(node);
            }
            self.sheets_dirty |= el.name == "style" && !self.has_source(node);
            if el.is_script() {
                self.script_candidate(node);
            } else if el.link_href().is_some() && self.links.insert(node) {
                self.mark_visited(node);
            }
            return;
        }
        if el.namespace != Namespace::Html {
            return;
        }
        match el.name.as_str() {
            "script" => self.script_candidate(node),
            "style" => {
                if !self.has_source(node) {
                    self.sheets_dirty = true;
                }
            }
            "link" => {
                self.icons.dirty = true;
                if !self.has_source(node) && css::stylesheet_link(&self.doc, el).is_some() {
                    self.sheets_dirty = true;
                }
                if css::preload_link(&self.doc, el) {
                    self.preload_loaded(node);
                }
            }
            // (One of a group is open.)
            "details" if el.has_attr("open") && el.attr("name").is_some_and(|n| !n.is_empty()) => {
                if self.details_group(node).next().is_some() {
                    self.doc.remove_attribute(node, "open");
                }
            }
            // Already-known images and links keep their state when moved;
            // their attribute changes are handled in `attribute_changed`.
            "img" | "object" | "embed" | "input" if !self.image_srcs.contains_key(&node) => {
                self.image_checks.push(node);
            }
            "video" => {
                if !self.image_srcs.contains_key(&node) {
                    self.image_checks.push(node);
                }
                self.tasks.push_back(Task::MediaInserted(node));
            }
            "audio" => self.tasks.push_back(Task::MediaInserted(node)),
            "source" | "track" => {
                if let Some(parent) = self.doc.node(node).parent()
                    && self
                        .doc
                        .element(parent)
                        .is_some_and(|e| e.is("video") || e.is("audio"))
                {
                    self.tasks.push_back(Task::MediaInserted(parent));
                }
            }
            "a" | "area" if self.links.insert(node) => self.mark_visited(node),
            "base" => {
                self.doc.vet_base();
                self.recheck_all_images();
            }
            "title" => self.title_dirty = true,
            "meta" => {
                self.meta_policy(node);
                self.meta_inserted(node);
            }
            _ => {}
        }
    }

    fn attribute_changed(&mut self, element: NodeId, name: &str) {
        if matches!(name, "class" | "id" | "href") {
            self.hiding.note(&self.doc, element);
        }
        let relayout = self.doc.element(element).is_some_and(|el| {
            (el.is("progress") || el.is("meter"))
                && matches!(name, "value" | "max" | "min" | "low" | "high" | "optimum")
                || matches!(name, "alt" | "title") && self.doc.image_failed(element) ||
            LAYOUT_ATTRS.contains(&name)
                || (FORM_LAYOUT_ATTRS.contains(&name)
                    && forms::kind_of(el).is_some_and(|k| k != Kind::Form && k != Kind::Fieldset))
                // (Its own text shows and hides with it.)
                || (name == "open"
                    && el.is("details")
                    && self
                        .doc
                        .children(element)
                        .any(|c| self.doc.text(c).is_some_and(|t| !t.trim().is_empty())))
        });
        // The element's own box may change: its parent's content changed.
        if name == "rows" || name == "cols" {
            self.doc.drag_frames(element, None);
        }
        if relayout && self.doc.node(element).parent().is_some() {
            self.invalidate_box(element);
        }
        let Some(el) = self.doc.element(element) else {
            return;
        };
        // (Its script looks at it after the next layout.)
        if el.is("marquee") {
            self.invalidate_subtree(element);
            return;
        }
        // The others of its group close.
        if name == "open"
            && el.is("details")
            && el.has_attr("open")
            && el.attr("name").is_some_and(|n| !n.is_empty())
        {
            let others: Vec<NodeId> = self.details_group(element).collect();
            for other in others {
                self.doc.remove_attribute(other, "open");
            }
        }
        let Some(el) = self.doc.element(element) else {
            return;
        };
        // `<details open>` changed (summary click or script): one queued
        // `toggle` (a ToggleEvent built by script from the current state).
        if name == "open" && el.namespace == Namespace::Html && el.is("details") {
            let pending = self.tasks.iter().any(|t| {
                matches!(t, Task::Event(EventTarget::Node(n), e) if *n == element && e.event_type == "toggle")
            });
            if !pending {
                self.tasks.push_back(Task::Event(
                    EventTarget::Node(element),
                    DomEvent::simple("toggle", false, false),
                ));
            }
        }
        if el.namespace == Namespace::Svg
            && matches!(name, "href" | "xlink:href")
            && images::is_image_element(el)
        {
            self.image_checks.push(element);
        }
        if name == "src" && el.is_frame() {
            self.sent_frames.push(element);
        }
        if el.namespace != Namespace::Html || !self.doc.is_connected(element) {
            return;
        }
        if el.is("link") {
            self.icons.dirty = true;
        }
        match (el.name.as_str(), name) {
            ("img", "src" | "srcset" | "sizes" | "crossorigin" | "loading")
            | ("video", "poster")
            | ("input", "src" | "type")
            | ("object", "data" | "type")
            | ("embed", "src" | "type") => {
                // (Setting an empty source again fails again.)
                if !self.image_srcs.contains_key(&element) {
                    self.doc.set_image_failed(element, false);
                }
                self.image_checks.push(element);
            }
            ("source", "src" | "srcset" | "sizes" | "media" | "type") => {
                if let Some(parent) = self.doc.node(element).parent() {
                    self.check_picture(parent);
                }
            }
            ("source", "width" | "height") => {
                let parent = self.doc.node(element).parent();
                let imgs: Vec<NodeId> = parent
                    .into_iter()
                    .flat_map(|p| self.doc.children(p))
                    .filter(|&c| self.doc.element(c).is_some_and(|e| e.is("img")))
                    .collect();
                for img in imgs {
                    self.doc.touch_attribute(img, "width");
                }
            }
            ("script", "src") => self.script_candidate(element),
            ("style", "media" | "type") => self.sheets_dirty = true,
            ("link", "rel" | "href" | "media" | "type" | "disabled") => {
                self.sheets_dirty = true;
                if name == "rel" || name == "href" {
                    self.link_events.remove(&element);
                    if css::preload_link(&self.doc, el) {
                        self.preload_loaded(element);
                    }
                }
            }
            ("a" | "area", "href") => {
                self.links.insert(element);
                self.mark_visited(element);
            }
            ("base", "href") => {
                self.doc.vet_base();
                self.recheck_all_images();
            }
            ("meta", "content" | "http-equiv" | "name") => self.meta_policy(element),
            _ => {}
        }
    }

    /// A resource hint (`preload`, `modulepreload`, `prefetch`) counts as
    /// loaded when inserted: its `load` fires once (pages chain on it, e.g.
    /// `onload="this.rel='stylesheet'"`); the resource itself is fetched
    /// when used.
    fn preload_loaded(&mut self, link: NodeId) {
        if self.link_events.insert(link) {
            self.tasks.push_back(Task::Event(
                EventTarget::Node(link),
                DomEvent::simple("load", false, false),
            ));
        }
    }

    /// `load`/`error` for the parser's links: their sheets were fetched
    /// before the document's scripts ran, which may listen for them.
    pub(crate) fn queue_parser_link_events(&mut self) {
        for (link, ok) in std::mem::take(&mut self.parser_links) {
            if !self.doc.is_connected(link) {
                continue;
            }
            self.tasks.push_back(Task::Event(
                EventTarget::Node(link),
                DomEvent::simple(if ok { "load" } else { "error" }, false, false),
            ));
        }
        self.queue_hint_events();
    }

    /// `load` for the resource hints there are.
    pub(crate) fn queue_hint_events(&mut self) {
        let hints: Vec<NodeId> = self
            .doc
            .descendants(NodeId::ROOT)
            .filter(|&n| {
                self.doc
                    .element(n)
                    .is_some_and(|e| e.is("link") && css::preload_link(&self.doc, e))
            })
            .collect();
        for link in hints {
            self.preload_loaded(link);
        }
    }

    /// Drop every side-table entry of a recycled node.
    fn purge(&mut self, node: NodeId) {
        if let Some(entry) = self.canvases.remove(&node) {
            self.services.canvas.release(entry.handle);
        }
        self.images.remove(&node);
        self.videos.remove(&node);
        self.image_srcs.remove(&node);
        self.doc.set_image_failed(node, false);
        self.hiding.forget(node);
        self.detached_images.remove(&node);
        self.image_checks.retain(|&n| n != node);
        self.lazy_images.forget(node);
        self.svgs.remove(&node);
        self.svg_checks.retain(|&n| n != node);
        self.sheet_overrides.remove(&node);
        self.disabled_sheets.remove(&node);
        if self.adopted.remove(&node).is_some() {
            self.adopted_dirty = true;
        }
        self.started.remove(&node);
        self.written_scripts.remove(&node);
        self.ordered_scripts.retain(|(n, _)| *n != node);
        self.run_ordered_scripts();
        self.links.remove(&node);
        self.link_events.remove(&node);
        self.forms.purge(node);
        self.waiting_modules.retain(|script| script.node != node);
        self.tasks.retain(|task| match task {
            Task::Event(EventTarget::Node(n), _) => *n != node,
            Task::Script(script) => script.node != node,
            Task::MediaInserted(n) => *n != node,
            Task::Event(EventTarget::Window, _)
            | Task::JavascriptUrl { .. }
            | Task::HashChange(_)
            | Task::Print
            | Task::FontsChanged => true,
        });
    }

    /// `node` (an element or a text's parent) changed: if it is part of an
    /// inline SVG, that `<svg>` is serialized again at the next check.
    fn svg_changed(&mut self, node: NodeId) {
        if let Some(svg) = svg::outermost_svg_of(&self.doc, node)
            && self.doc.is_connected(svg)
        {
            self.svg_checks.push(svg);
        }
    }

    fn has_source(&self, element: NodeId) -> bool {
        self.sources.iter().any(|s| s.element == element)
    }

    fn mark_visited(&mut self, link: NodeId) {
        let visited = self
            .doc
            .element(link)
            .and_then(|e| e.attr("href"))
            .and_then(|href| self.doc.resolve_url(href))
            .is_some_and(|url| self.services.visited.is_visited(&url));
        self.doc
            .set_element_state(link, ElementState::VISITED, visited);
    }

    // --- scripts -------------------------------------------------------------

    fn inserted_by(&self, script: NodeId) -> InsertedBy {
        if self.written_scripts.contains(&script) {
            InsertedBy::Write
        } else {
            InsertedBy::Script
        }
    }

    /// A connected `<script>` that may need to run (inserted, got text or a
    /// `src`): runs as a separate task once its source is available.
    fn script_candidate(&mut self, node: NodeId) {
        if !self.scripting
            || self.error_page
            || self.started.contains(&node)
            || !self.doc.is_connected(node)
        {
            return;
        }
        let Some(el) = self.doc.element(node) else {
            return;
        };
        let Some(kind) = scripts::script_kind(el) else {
            return;
        };
        let src = el.script_src().map(str::to_owned);
        let in_order = !el.has_attr("async") && self.doc.script_in_order(node);
        let nomodule = kind == scripts::ScriptKind::Classic && el.has_attr("nomodule");
        if src.is_none() && self.doc.children(node).next().is_none() {
            // Empty inline script: not started; text inserted later runs it.
            return;
        }
        self.started.insert(node);
        let by = self.inserted_by(node);
        if nomodule {
            return;
        }
        let Some(mut fetch) = scripts::ScriptFetch::of(&self.doc, node, kind, by) else {
            return;
        };
        if kind == scripts::ScriptKind::ImportMap && src.is_some() {
            // External import maps are not supported by any browser.
            self.tasks.push_back(Task::Event(
                EventTarget::Node(node),
                DomEvent::simple("error", false, false),
            ));
            return;
        }
        match src {
            Some(src) => match self
                .doc
                .resolve_url(&src)
                .filter(|_| !src.trim().is_empty())
            {
                Some(url) => {
                    fetch.map_integrity(kind, &url, &self.module_integrity);
                    if in_order {
                        self.ordered_scripts.push_back((node, None));
                    }
                    self.loader.push(
                        Target::Script {
                            node,
                            kind,
                            url: url.clone(),
                        },
                        Work::Script {
                            url,
                            fetch,
                            fallback: self.encoding,
                            classic: kind == scripts::ScriptKind::Classic,
                        },
                    );
                }
                None => self.tasks.push_back(Task::Event(
                    EventTarget::Node(node),
                    DomEvent::simple("error", false, false),
                )),
            },
            None => {
                let source = self.doc.text_content(node);
                if !scripts::inline_allowed(&self.doc, node, &source, by)
                    || self.hiding.drops(&source)
                {
                    return;
                }
                self.tasks.push_back(Task::Script(ReadyScript {
                    node,
                    kind,
                    url: self.doc.url.clone(),
                    source,
                    muted: false,
                    external: false,
                }));
            }
        }
    }

    /// Those of the scripts that run in order whose turn it is.
    fn run_ordered_scripts(&mut self) {
        while let Some((_, Some(_))) = self.ordered_scripts.front() {
            let next = self.ordered_scripts.pop_front();
            self.tasks.extend(next.and_then(|(_, task)| task));
        }
    }

    // --- stylesheets ---------------------------------------------------------

    /// Re-derive the sheet list from the document: unchanged declarations
    /// keep their sheets, new `<style>`s are parsed, new `<link>`s (and
    /// `@import`s of new `<style>`s) load in the background.
    fn rebuild_sheets(&mut self) {
        // CSSOM overrides last while their `<style>`'s text is unchanged.
        let doc = &self.doc;
        self.sheet_overrides
            .retain(|&el, (text, _)| doc.text_content(el) == *text);
        let decls = css::sheet_decls(&self.doc, &self.sheet_overrides, false);
        let base = self.doc.base_url();
        let mut old = std::mem::take(&mut self.sources);
        for decl in decls {
            let (element, key, scope) = (decl.element(), decl.key(), decl.scope());
            if let Some(i) = old
                .iter()
                .position(|s| s.element == element && s.key == key)
            {
                let mut source = old.swap_remove(i);
                // Moved into or out of a shadow tree.
                source.scope = scope;
                self.sources.push(source);
                continue;
            }
            let link = crate::pipeline::decl_link(&decl);
            // Only the `media` of a loaded `<link>` changed (the async-CSS
            // idiom `media="print" onload="this.media='all'"`): its sheet
            // applies under the new media at once, as in Chrome.
            if let (Some(l), SheetDecl::Link { media, .. }) = (link, &decl)
                && let Some(i) = old
                    .iter()
                    .position(|s| s.element == element && s.link == Some(l) && s.sheets.len() == 1)
                && let Some(sheet) = old[i].sheets[0].with_media(&css::media_refs(media))
            {
                old.swap_remove(i);
                self.sources.push(SheetSource {
                    element,
                    scope,
                    key,
                    link,
                    sheets: vec![sheet],
                    failed: false,
                });
                continue;
            }
            let sheets = match decl {
                SheetDecl::Inline { css, media, .. } => {
                    let sheet = self.services.style.parse_stylesheet_quirks(
                        &css,
                        &base,
                        &css::media_refs(&media),
                        self.doc.quirks_mode == lumen_common::dom::QuirksMode::Quirks,
                    );
                    if !sheet.imports().is_empty() {
                        self.loader.push(
                            Target::Sheet {
                                element,
                                key,
                                inline: true,
                            },
                            Work::Imports {
                                sheet: sheet.clone(),
                                media,
                                fallback: self.encoding,
                            },
                        );
                    }
                    vec![sheet]
                }
                SheetDecl::Link {
                    url, media, asker, ..
                } => {
                    self.loader.push(
                        Target::Sheet {
                            element,
                            key,
                            inline: false,
                        },
                        Work::Tree {
                            asker,
                            url,
                            media,
                            fallback: self.encoding,
                        },
                    );
                    Vec::new()
                }
            };
            self.sources.push(SheetSource {
                element,
                scope,
                key,
                link,
                sheets,
                failed: false,
            });
        }
        if let Some(csp) = &self.doc.csp {
            for style in csp.take_refused_styles() {
                self.tasks.push_back(Task::Event(
                    EventTarget::Node(style),
                    DomEvent::simple("error", false, false),
                ));
            }
        }
        self.flatten_sheets();
    }

    /// Derive the cascade's sheet lists from `sources` and the adopted
    /// sheets; any difference from the current lists means `sheets_changed`.
    pub(crate) fn flatten_sheets(&mut self) {
        let (sheets, scoped) =
            cascade_sheets(&self.doc, &self.sources, &self.disabled_sheets, |scope| {
                let registered = (scope == NodeId::ROOT)
                    .then(|| self.constructed.get(&REGISTERED_PROPERTIES_SHEET).cloned())
                    .flatten();
                let tools = self.inspector.as_ref().and_then(|_| {
                    let id = crate::inspect::TOOLS_SHEET - scope.index() as u32;
                    self.constructed.get(&id).cloned()
                });
                self.adopted
                    .get(&scope)
                    .into_iter()
                    .flatten()
                    .filter_map(|id| self.constructed.get(id).cloned())
                    .chain(registered)
                    .chain(tools)
                    .collect()
            });
        let mut sheets = sheets;
        sheets.extend(self.hiding.sheets().iter().cloned());
        sheets.extend(self.transition.as_ref().and_then(|t| t.sheet().cloned()));
        let same_list = |a: &[Arc<dyn Stylesheet>], b: &[Arc<dyn Stylesheet>]| {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| Arc::ptr_eq(a, b))
        };
        let same = same_list(&sheets, &self.sheets)
            && scoped.len() == self.scoped_sheets.len()
            && scoped
                .iter()
                .zip(&self.scoped_sheets)
                .all(|(a, b)| a.scope == b.scope && same_list(&a.sheets, &b.sheets));
        if !same {
            self.sheets = sheets;
            self.scoped_sheets = scoped;
            self.sheets_changed = true;
            self.sheets_epoch += 1;
        }
    }

    /// The author sheets the styles are computed from.
    pub(crate) fn author_sheets(&self) -> (&[Arc<dyn Stylesheet>], &[ScopedSheets]) {
        (&self.sheets, &self.scoped_sheets)
    }

    /// The adopted sheets, and those of the developer tools: scope, number and
    /// sheet.
    pub(crate) fn constructed_sheets(&self) -> Vec<(NodeId, u32, Arc<dyn Stylesheet>)> {
        let mut out = Vec::new();
        for (&scope, ids) in &self.adopted {
            out.extend(
                ids.iter()
                    .filter_map(|id| Some((scope, *id, self.constructed.get(id)?.clone()))),
            );
        }
        for (&id, sheet) in &self.constructed {
            let scope = (crate::inspect::TOOLS_SHEET.saturating_sub(id)) as usize;
            if scope < self.doc.len() {
                out.push((NodeId::from_index(scope), id, sheet.clone()));
            }
        }
        out.sort_by_key(|(scope, id, _)| (*scope, *id));
        out
    }

    /// The CSS of the `<style>` element `owner`.
    pub(crate) fn style_text(&self, owner: NodeId) -> String {
        match self.sheet_overrides.get(&owner) {
            Some((_, css)) => css.clone(),
            None => self.doc.text_content(owner),
        }
    }

    pub(crate) fn sheet_disabled(&self, owner: Option<NodeId>) -> bool {
        owner.is_some_and(|o| self.disabled_sheets.contains(&o))
    }

    // --- background fetches --------------------------------------------------

    /// Apply finished background fetches: images (+ `load`/`error` events),
    /// inserted external scripts (→ tasks) and stylesheets (→ full restyle).
    pub fn poll_loader(&mut self) {
        for (target, payload) in self.loader.drain() {
            let Some((target, payload)) = self.decoded(target, payload) else {
                continue;
            };
            match (target, payload) {
                (Target::Image(source), Payload::Image(image)) => {
                    let mut nodes: Vec<NodeId> = self
                        .image_srcs
                        .iter()
                        .filter(|(_, s)| **s == source)
                        .map(|(n, _)| *n)
                        .collect();
                    nodes.sort();
                    for node in nodes {
                        let event = match &image {
                            Some(image) => {
                                let density = images::element_source(
                                    &self.doc,
                                    node,
                                    &self.media,
                                    self.services.style.as_ref(),
                                )
                                .map_or(1.0, |(_, density)| density);
                                self.doc.set_image_density(node, density);
                                self.images.insert(node, image.clone());
                                self.doc.set_image_failed(node, false);
                                crate::hide::collapse(&mut self.doc, node, false);
                                "load"
                            }
                            None => {
                                self.images.remove(&node);
                                self.doc.set_image_failed(node, true);
                                let blocked = self.loader.cx().was_blocked(&source.url);
                                crate::hide::collapse(&mut self.doc, node, blocked);
                                "error"
                            }
                        };
                        self.image_changed(node);
                        // A poster is not the `<video>`'s resource: no event.
                        // (An SVG document has the event of its frame.)
                        let document = matches!(self.doc.embedded(node), Some(Embedded::Svg(_)));
                        if !document && self.doc.element(node).is_some_and(|e| !e.is("video")) {
                            self.tasks.push_back(Task::Event(
                                EventTarget::Node(node),
                                DomEvent::simple(event, false, false),
                            ));
                        }
                    }
                    // Disconnected images get their event, not the pixels
                    // (those that also have this source as a connected
                    // `<img>` got it above).
                    let loaded = image.is_some();
                    let event = if loaded { "load" } else { "error" };
                    let srcs = &self.image_srcs;
                    let size = image.as_ref().map_or((0, 0), |i| i.natural());
                    let mut detached: Vec<NodeId> = self
                        .detached_images
                        .iter_mut()
                        .filter(|(_, d)| d.loaded.is_none() && d.source.as_ref() == Some(&source))
                        .filter_map(|(n, d)| {
                            d.loaded = Some(loaded);
                            d.size = size;
                            d.image.clone_from(&image);
                            (srcs.get(n) != Some(&source)).then_some(*n)
                        })
                        .collect();
                    detached.sort();
                    if let Some(image) = image.filter(|_| !detached.is_empty()) {
                        self.keep_preloaded(source, image);
                    }
                    for node in detached {
                        self.tasks.push_back(Task::Event(
                            EventTarget::Node(node),
                            DomEvent::simple(event, false, false),
                        ));
                    }
                }
                // Images no element names any more were forgotten meanwhile.
                (Target::CssImage(url), Payload::Image(Some(image)))
                    if self.css_requested.contains(&url) =>
                {
                    // `content: url()` boxes size from the image, so their
                    // subtree must be laid out again; backgrounds just repaint.
                    let content = self.content_image_urls.contains(&url);
                    Arc::make_mut(&mut self.css_images).insert(url, image);
                    self.rebuild_list();
                    self.paint_dirty = true;
                    if content {
                        self.invalidate_layout();
                    }
                }
                (Target::Script { node, kind, url }, Payload::Script(source)) => {
                    let task = match source {
                        Some(source) => Task::Script(ReadyScript {
                            node,
                            kind,
                            url,
                            source: source.text,
                            muted: source.muted,
                            external: true,
                        }),
                        None => Task::Event(
                            EventTarget::Node(node),
                            DomEvent::simple("error", false, false),
                        ),
                    };
                    let mut ordered = self.ordered_scripts.iter_mut();
                    match ordered.find(|(n, _)| *n == node) {
                        Some(waiting) => {
                            waiting.1 = Some(task);
                            self.run_ordered_scripts();
                        }
                        None => self.tasks.push_back(task),
                    }
                }
                (
                    Target::Sheet {
                        element,
                        key,
                        inline,
                    },
                    Payload::Sheets(sheets),
                ) => {
                    let Some(source) = self
                        .sources
                        .iter_mut()
                        .find(|s| s.element == element && s.key == key)
                    else {
                        continue;
                    };
                    if inline {
                        let own = source.sheets.pop();
                        source.sheets = sheets;
                        source.sheets.extend(own);
                    } else {
                        let event = if sheets.is_empty() { "error" } else { "load" };
                        source.failed = sheets.is_empty();
                        source.sheets = sheets;
                        self.tasks.push_back(Task::Event(
                            EventTarget::Node(element),
                            DomEvent::simple(event, false, false),
                        ));
                    }
                    self.flatten_sheets();
                    self.sheets_changed = true;
                }
                (Target::SvgFile(url), Payload::SvgFile(Some(file))) => {
                    self.svg_files.insert(url, Some(file));
                    self.svg_checks.extend(self.svgs_using_others());
                }
                (Target::Icon(url), Payload::Icon(icon)) => self.icon_arrived(&url, icon),
                (Target::Font { face, source }, Payload::Font(data)) => {
                    self.font_arrived(face, source, data)
                }
                _ => {}
            }
        }
    }

    // --- images ----------------------------------------------------------------

    /// A picture that will show near the viewport comes to the page with its
    /// pixels, so drawing it waits for nothing: `None` while they are being
    /// decoded. The others come as files.
    fn decoded(&mut self, target: Target, payload: Payload) -> Option<(Target, Payload)> {
        match payload {
            Payload::Image(Some(image)) => {
                let Some(stored) = image.stored.clone().filter(|s| !s.ready(0)) else {
                    return Some((target, Payload::Image(Some(image))));
                };
                let place = match &target {
                    Target::Image(source) => {
                        let srcs = &self.image_srcs;
                        let shown =
                            |n: Option<NodeId>| n.and_then(|n| srcs.get(&n)) == Some(source);
                        if srcs.values().any(|s| s == source) {
                            self.picture_place(&stored, |f| shown(f.node))
                        } else {
                            Some(Place::Far)
                        }
                    }
                    Target::CssImage(url) => {
                        let place = self
                            .picture_place(&stored, |f| f.style.css_image_urls().any(|u| u == url));
                        // (A background's size is not its box's.)
                        place.map(|p| match p {
                            Place::Near(_) => Place::Near(0),
                            Place::Far => Place::Far,
                        })
                    }
                    _ => Some(Place::Far),
                };
                match place.unwrap_or(Place::Near(0)) {
                    // (A hidden tab draws nothing.)
                    _ if !self.viewport.visible => Some((target, Payload::Image(Some(image)))),
                    Place::Near(level) => {
                        self.loader.decode(target, image, stored, level);
                        None
                    }
                    Place::Far => Some((target, Payload::Image(Some(image)))),
                }
            }
            Payload::Picture(image) => {
                let broken = image.stored.as_ref().is_some_and(|s| s.broken());
                Some((target, Payload::Image((!broken).then_some(image))))
            }
            other => Some((target, other)),
        }
    }

    /// Every picture the document holds.
    pub(crate) fn pictures(&self) -> impl Iterator<Item = &lumen_common::image::ImageRef> {
        self.images
            .values()
            .chain(self.css_images.values())
            .chain(
                self.detached_images
                    .values()
                    .filter_map(|d| d.image.as_ref()),
            )
            .chain(self.preloaded.iter().map(|(_, image)| image))
    }

    fn check_picture(&mut self, picture: NodeId) {
        let imgs: Vec<NodeId> = self
            .doc
            .children(picture)
            .filter(|&c| self.doc.element(c).is_some_and(|e| e.is("img")))
            .collect();
        self.image_checks.extend(imgs);
    }

    /// Every connected `<img>` and `<video>`, shadow trees included.
    fn image_elements(&self) -> impl Iterator<Item = NodeId> + '_ {
        let doc = &self.doc;
        doc.shadow_including_descendants(NodeId::ROOT)
            .filter(|&id| doc.element(id).is_some_and(images::is_image_element))
    }

    fn recheck_all_images(&mut self) {
        let all: Vec<NodeId> = self.image_elements().collect();
        self.image_checks.extend(all);
    }

    /// After a relayout-level restyle: `<img>`s and posters that were not
    /// displayed before may be now.
    fn queue_unloaded_images(&mut self) {
        let all = self.image_elements();
        let unloaded: Vec<NodeId> = all.filter(|&id| self.unloaded(id)).collect();
        self.image_checks.extend(unloaded);
    }

    /// `id` is an image element without a source or picture yet.
    fn unloaded(&self, id: NodeId) -> bool {
        self.doc.element(id).is_some_and(images::is_image_element)
            && !self.image_srcs.contains_key(&id)
            && !self.images.contains_key(&id)
    }

    /// (Re)select the source of queued `<img>`s (`srcset`, `<picture>`) and
    /// start fetches for new choices. Images that are not shown get
    /// theirs last ([`Self::check_hidden_image`]); an image
    /// keeps showing its old bitmap until the new one arrives.
    fn check_images(&mut self) {
        if self.image_checks.is_empty() {
            return;
        }
        let mut checks = std::mem::take(&mut self.image_checks);
        let mut hidden = Vec::new();
        checks.sort();
        checks.dedup();
        for img in checks {
            let Some(el) = self
                .doc
                .element(img)
                .filter(|e| images::is_image_element(e))
            else {
                continue;
            };
            let is_img = el.is("img");
            let is_video = el.is("video");
            let lazy = is_img
                && el
                    .attr("loading")
                    .is_some_and(|v| v.eq_ignore_ascii_case("lazy"));
            if !self.doc.is_connected(img) {
                if is_img {
                    self.check_detached_image(img);
                }
                continue;
            }
            if !self.styles.get(img).is_some_and(|s| s.is_displayed()) {
                // Scripts wait for its `load`, read its size and draw it.
                if is_img && !lazy && self.scripting {
                    hidden.push(img);
                }
                continue;
            }
            let style = self.services.style.as_ref();
            if is_img {
                let source = images::picture_source(&self.doc, img, &self.media, style);
                self.doc.set_size_source(img, source);
            }
            let wanted = images::element_source(&self.doc, img, &self.media, style);
            let earlier = self
                .detached_images
                .remove(&img)
                .filter(|d| d.source.as_ref() == wanted.as_ref().map(|(s, _)| s));
            let Some((source, density)) = wanted else {
                if self.images.remove(&img).is_some() {
                    self.invalidate_layout();
                }
                self.sourceless_image(img, earlier);
                continue;
            };
            if self.image_srcs.get(&img) == Some(&source) {
                if self.doc.set_image_density(img, density) {
                    self.invalidate_box(img);
                }
                continue;
            }
            // It loaded while it was not shown, and had its event.
            if let Some(d) = earlier {
                let failed = d.loaded == Some(false);
                if d.loaded.is_some() {
                    self.image_srcs.insert(img, source);
                    self.doc.set_image_density(img, density);
                    if failed {
                        self.images.remove(&img);
                        self.doc.set_image_failed(img, true);
                    } else if let Some(image) = d.image {
                        self.doc.set_image_failed(img, false);
                        self.images.insert(img, image);
                    }
                    self.invalidate_box(img);
                    continue;
                }
            }
            let shared = self.shared_image(img, &source);
            if lazy && shared.is_none() && self.defer_image(img) {
                continue;
            }
            self.image_srcs.insert(img, source.clone());
            self.doc.set_image_failed(img, false);
            if let Some(image) = shared {
                self.images.insert(img, image);
                self.doc.set_image_density(img, density);
                self.image_changed(img);
                if !is_video && !matches!(self.doc.embedded(img), Some(Embedded::Svg(_))) {
                    self.tasks.push_back(Task::Event(
                        EventTarget::Node(img),
                        DomEvent::simple("load", false, false),
                    ));
                }
            } else if !self.loader.is_loading_image(&source) {
                self.loader
                    .push(Target::Image(source.clone()), Work::Image(source));
            }
        }
        // (After the ones on show.)
        for img in hidden {
            self.check_hidden_image(img);
        }
    }

    /// An `<img>` that loaded before script inserted it has its picture at
    /// once: galleries measure it in the same task.
    fn adopt_loaded_images(&mut self) {
        if self.detached_images.is_empty() || self.image_checks.is_empty() {
            return;
        }
        let ready = |&img: &NodeId| {
            self.detached_images
                .get(&img)
                .is_some_and(|d| d.image.is_some())
                && self.doc.is_connected(img)
                && self.styles.get(img).is_some_and(|s| s.is_displayed())
        };
        let ready: Vec<NodeId> = self.image_checks.iter().copied().filter(ready).collect();
        for img in ready {
            let style = self.services.style.as_ref();
            let source = images::picture_source(&self.doc, img, &self.media, style);
            self.doc.set_size_source(img, source);
            let Some((source, density)) =
                images::element_source(&self.doc, img, &self.media, style)
            else {
                continue;
            };
            let held = self.detached_images.get(&img);
            if held.is_none_or(|d| d.source.as_ref() != Some(&source)) {
                continue;
            }
            if let Some(image) = self.detached_images.remove(&img).and_then(|d| d.image) {
                self.image_srcs.insert(img, source);
                self.images.insert(img, image);
                self.doc.set_image_density(img, density);
                self.doc.set_image_failed(img, false);
                self.invalidate_box(img);
            }
        }
    }

    /// The connected element `img` selects no source: an `<img>` that names
    /// one (`src=""`) fails, once. `earlier`: its load before it was shown
    /// or connected.
    fn sourceless_image(&mut self, img: NodeId, earlier: Option<DetachedImage>) {
        if self.image_srcs.remove(&img).is_some() {
            self.doc.set_image_failed(img, false);
        }
        if !self.names_source(img) {
            self.doc.set_image_failed(img, false);
            return;
        }
        let told = earlier.is_some_and(|d| d.source.is_none() && d.loaded == Some(false));
        let failed = self.doc.set_image_failed(img, true);
        if failed {
            self.invalidate_box(img);
        }
        if failed && !told {
            self.tasks.push_back(Task::Event(
                EventTarget::Node(img),
                DomEvent::simple("error", false, false),
            ));
        }
    }

    /// The other open `<details>` of the group of `details`.
    fn details_group(&self, details: NodeId) -> impl Iterator<Item = NodeId> {
        let name = self.doc.element(details).and_then(|e| e.attr("name"));
        let root = std::iter::once(details)
            .chain(self.doc.ancestors(details))
            .last()
            .unwrap_or(details);
        self.doc.descendants(root).filter(move |&n| {
            n != details
                && self.doc.element(n).is_some_and(|e| {
                    e.is("details") && e.has_attr("open") && e.attr("name") == name
                })
        })
    }

    /// What the element `node` shows came or went.
    fn image_changed(&mut self, node: NodeId) {
        // (An SVG draws its images itself.)
        match svg::outermost_svg_of(&self.doc, node) {
            Some(svg) => self.svg_checks.push(svg),
            None => self.invalidate_box(node),
        }
    }

    /// Whether the `<img>` `img` has a `src`: without one Chromium reports no
    /// missing source, whatever `srcset` and `<picture>` say (lazy loaders
    /// leave those empty, ESPN's by the dozen).
    fn names_source(&self, img: NodeId) -> bool {
        self.doc.element(img).is_some_and(|e| {
            if e.is("object") || e.is("embed") {
                // (A document in it is a frame's business.)
                return (e.has_attr("data") || e.has_attr("src"))
                    && self.doc.embedded_source(img) == Some(Embedded::Nothing);
            }
            (e.is("img") || e.is("input")) && e.has_attr("src")
        })
    }

    /// The image another element shows of `source`.
    fn shared_image(
        &self,
        img: NodeId,
        source: &ImageSource,
    ) -> Option<lumen_common::image::ImageRef> {
        self.image_srcs
            .iter()
            .filter(|(n, s)| **n != img && *s == source)
            .find_map(|(n, _)| self.images.get(n).cloned())
    }

    /// A connected `<img>` without a box loads as a disconnected one does.
    fn check_hidden_image(&mut self, img: NodeId) {
        let source =
            images::element_source(&self.doc, img, &self.media, self.services.style.as_ref())
                .map(|(source, _)| source);
        if self
            .image_srcs
            .get(&img)
            .is_some_and(|s| Some(s) == source.as_ref())
        {
            return;
        }
        let Some(source) = source else {
            self.images.remove(&img);
            let earlier = self.detached_images.remove(&img);
            self.sourceless_image(img, earlier);
            return;
        };
        self.image_srcs.remove(&img);
        self.images.remove(&img);
        self.doc.set_image_failed(img, false);
        let known = self.detached_images.get(&img).map(|d| &d.source);
        if known.is_some_and(|k| k.as_ref() == Some(&source)) {
            return;
        }
        match self.shared_image(img, &source) {
            Some(image) => {
                self.detached_images.insert(
                    img,
                    DetachedImage {
                        source: Some(source),
                        loaded: Some(true),
                        size: image.natural(),
                        image: Some(image),
                    },
                );
                self.tasks.push_back(Task::Event(
                    EventTarget::Node(img),
                    DomEvent::simple("load", false, false),
                ));
            }
            None => self.check_detached_image(img),
        }
    }

    /// The decoded source of a loaded disconnected `<img>`.
    pub(crate) fn detached_images_image(
        &self,
        element: NodeId,
    ) -> Option<lumen_common::image::ImageRef> {
        self.detached_images.get(&element)?.image.clone()
    }

    /// Remember a preload's pixels for a CSS image that may ask for them
    /// next, dropping the oldest beyond [`PRELOAD_KEEP_BYTES`].
    fn keep_preloaded(&mut self, source: ImageSource, image: lumen_common::image::ImageRef) {
        if image.byte_size() > PRELOAD_KEEP_BYTES {
            return;
        }
        self.preloaded.retain(|(s, _)| *s != source);
        self.preloaded.push((source, image));
        let mut total: usize = self.preloaded.iter().map(|(_, i)| i.byte_size()).sum();
        while total > PRELOAD_KEEP_BYTES {
            total -= self.preloaded.remove(0).1.byte_size();
        }
    }

    /// A disconnected `<img>` (`new Image()`, `img.src = …` before insertion)
    /// fetches its source like a browser does, so scripts waiting for its
    /// `load` (e.g. Wikipedia's search-suggestion thumbnails, shown only
    /// after a preload) proceed. Every source change gets exactly one
    /// `load`/`error` (lumen-script keeps the element alive until then): no
    /// usable source fires `error`, a source already fetched for this
    /// element fires its outcome again, one still loading fires on arrival.
    fn check_detached_image(&mut self, img: NodeId) {
        self.sync_policies();
        let source =
            images::element_source(&self.doc, img, &self.media, self.services.style.as_ref());
        let density = source.as_ref().map_or(1.0, |(_, density)| *density);
        self.doc.set_image_density(img, density);
        let source = source.map(|(source, _)| source);
        let known = self
            .detached_images
            .get(&img)
            .filter(|d| d.source == source)
            .map(|d| d.loaded);
        let fire = match (&source, known) {
            // Arrives with the fetch already running for it.
            (Some(_), Some(None)) => return,
            (Some(_), Some(Some(loaded))) => Some(loaded),
            (Some(source), None) => {
                if !self.loader.is_loading_image(source) {
                    self.loader
                        .push(Target::Image(source.clone()), Work::Image(source.clone()));
                }
                None
            }
            (None, _) => self.names_source(img).then_some(false),
        };
        if let Some(loaded) = fire {
            self.tasks.push_back(Task::Event(
                EventTarget::Node(img),
                DomEvent::simple(if loaded { "load" } else { "error" }, false, false),
            ));
        }
        let (image, size) = self
            .detached_images
            .remove(&img)
            .filter(|d| d.source == source)
            .map_or((None, (0, 0)), |d| (d.image, d.size));
        self.detached_images.insert(
            img,
            DetachedImage {
                source,
                loaded: fire,
                image,
                size,
            },
        );
    }

    /// Start fetches for the CSS image URLs of displayed elements and their
    /// pseudo-elements that were not requested yet, and forget the images
    /// no element's style names any more (removed search suggestions'
    /// thumbnails would otherwise stay decoded for the document's life).
    fn check_css_images(&mut self) {
        if !std::mem::take(&mut self.css_scan) {
            return;
        }
        let styles = &self.styles;
        let mut used: HashSet<&Url> = HashSet::new();
        let mut content_urls: HashSet<Url> = HashSet::new();
        let mut resized = false;
        for id in self.doc.shadow_including_descendants(NodeId::ROOT) {
            if !self.doc.node(id).is_element() {
                continue;
            }
            let Some(style) = styles.get(id) else {
                continue;
            };
            let displayed = style.is_displayed();
            let pseudos = styles
                .has_pseudo(id)
                .then_some(PSEUDOS)
                .into_iter()
                .flatten()
                .filter_map(|which| styles.pseudo(id, which));
            for s in std::iter::once(style).chain(pseudos) {
                // `content: url()` boxes size from the image (a background
                // image never changes layout).
                for url in s.content_image().into_iter().chain(s.marker_image()) {
                    content_urls.insert(url.clone());
                }
                for url in s.css_image_urls() {
                    used.insert(url);
                    if displayed && !self.css_requested.contains(url) {
                        self.css_requested.insert(url.clone());
                        // Just preloaded by a disconnected `<img>` (Wikipedia's
                        // thumbnails): no second fetch and decode.
                        match self.preloaded.iter().position(|(s, _)| s.url == *url) {
                            Some(i) => {
                                let (ImageSource { url, .. }, image) =
                                    self.preloaded.swap_remove(i);
                                resized |= content_urls.contains(&url);
                                Arc::make_mut(&mut self.css_images).insert(url, image);
                                self.patch_roots = None;
                                self.paint_dirty = true;
                            }
                            None => self.loader.push(
                                Target::CssImage(url.clone()),
                                Work::Image(ImageSource::no_cors(url.clone())),
                            ),
                        }
                    }
                }
            }
        }
        self.content_image_urls = content_urls;
        self.css_requested.retain(|url| used.contains(url));
        if self.css_images.keys().any(|url| !used.contains(url)) {
            Arc::make_mut(&mut self.css_images).retain(|url, _| used.contains(url));
        }
        if resized {
            self.invalidate_layout();
        }
    }

    // --- inline SVG ----------------------------------------------------------

    /// After every style was computed afresh: each image's content may be
    /// styled differently.
    fn check_restyled_svgs(&mut self) {
        self.svg_checks.extend(self.svgs.keys().copied());
    }

    /// The images that draw content of other `<svg>`s (`<use>`).
    pub(crate) fn svgs_using_others(&self) -> Vec<NodeId> {
        let svgs = self.svgs.iter().filter(|(_, e)| e.external_refs);
        svgs.map(|(&id, _)| id).collect()
    }

    /// The `<svg>` element `svg` as a document of its own.
    fn svg_markup(
        &self,
        svg: NodeId,
        color: Color,
        size: Option<(f32, f32)>,
        undisplayed: &svg::Undisplayed,
    ) -> svg::Markup {
        let vars = |element: NodeId, name: &str| {
            let engine = &self.services.style;
            engine.custom_property(&self.doc, &self.styles, element, name)
        };
        svg::markup(
            &self.doc,
            svg,
            color,
            size,
            &self.styles,
            undisplayed,
            &self.images,
            &self.svg_files,
            &vars,
        )
    }

    /// The style of an element inside `display: none`.
    pub(crate) fn undisplayed_style(&mut self, element: NodeId) -> Option<Arc<ComputedStyle>> {
        if !self.doc.node(element).is_element() {
            return None;
        }
        let input = StyleInput {
            document: &self.doc,
            author_sheets: &self.sheets,
            scoped_sheets: &self.scoped_sheets,
            container_sizes: &self.used_container_sizes,
            media: &self.media,
            text: self.services.text.as_ref(),
        };
        let engine = &self.services.style;
        engine.undisplayed_style(&input, &mut self.styles, element)
    }

    /// Serialize and decode the outermost `<svg>`s whose subtree changed and,
    /// after a restyle, those whose display or `color` changed; the image
    /// goes into `images` under the `<svg>` (layout draws it as the
    /// replaced box's content). Identical markup decodes once.
    fn check_svgs(&mut self) {
        let restyled = std::mem::take(&mut self.svg_restyled) && !self.svgs.is_empty();
        if self.svg_checks.is_empty() && !restyled {
            return;
        }
        let mut forced: Vec<NodeId> = std::mem::take(&mut self.svg_checks);
        if !forced.is_empty() {
            // Icons drawing `<use>` targets elsewhere (sprites) follow them.
            forced.extend(
                self.svgs
                    .iter()
                    .filter(|(_, e)| e.external_refs)
                    .map(|(&id, _)| id),
            );
        }
        forced.sort();
        forced.dedup();
        let mut candidates = forced.clone();
        if restyled {
            candidates.extend(self.svgs.keys().copied());
            candidates.sort();
            candidates.dedup();
        }
        for svg in candidates {
            if !self.doc.is_connected(svg) || !svg::is_outermost_svg(&self.doc, svg) {
                if self.svgs.remove(&svg).is_some_and(|e| e.key.is_some()) {
                    self.images.remove(&svg);
                }
                continue;
            }
            let style = self.styles.get(svg).filter(|s| s.is_displayed());
            let entry = self.svgs.entry(svg).or_default();
            let Some(color) = style.map(|s| s.color) else {
                // Not rendered: nothing to decode (until it is displayed).
                entry.key = None;
                self.images.remove(&svg);
                continue;
            };
            if entry.key.is_some() && entry.color == color && forced.binary_search(&svg).is_err() {
                continue;
            }
            let size = unscaled_svg_size(&self.doc, &self.layout, svg);
            let mut laps = Laps::of("svg");
            let mut undisplayed = svg::Undisplayed::new();
            let mut markup = self.svg_markup(svg, color, size, &undisplayed);
            if !markup.unstyled.is_empty() {
                for id in std::mem::take(&mut markup.unstyled) {
                    if let Some(style) = self.undisplayed_style(id) {
                        undisplayed.insert(id, style);
                    }
                }
                markup = self.svg_markup(svg, color, size, &undisplayed);
            }
            for url in std::mem::take(&mut markup.wanted) {
                self.svg_files.insert(url.clone(), None);
                self.loader
                    .push(Target::SvgFile(url.clone()), Work::SvgFile(url));
            }
            let entry = self.svgs.entry(svg).or_default();
            entry.color = color;
            entry.size = size;
            entry.external_refs = markup.external_refs;
            if entry.key == Some(markup.key) {
                continue;
            }
            entry.key = Some(markup.key);
            entry.sources.clone_from(&markup.sources);
            Laps::lap(&mut laps, "markup");
            let decoder = &self.services.images;
            let image = self
                .svg_cache
                .entry(markup.key)
                .or_insert_with(|| {
                    decoder
                        .decode(markup.inlined().as_bytes(), Some("image/svg+xml"))
                        .ok()
                        .map(Arc::new)
                })
                .clone();
            Laps::lap(&mut laps, "decoding");
            match image {
                Some(image) => {
                    let size = |i: &DecodedImage| (i.width, i.height, i.natural_size);
                    let old = self.images.insert(svg, image.clone());
                    if old.is_some_and(|old| size(&old) == size(&image))
                        && self.show_image(svg, &image)
                    {
                        self.repaint(vec![Repaint {
                            node: svg,
                            restacked: false,
                            own: true,
                        }]);
                        continue;
                    }
                }
                None => {
                    self.images.remove(&svg);
                }
            }
            self.invalidate_box(svg);
            self.rebuild_list();
        }
        let used: HashSet<u64> = self.svgs.values().filter_map(|e| e.key).collect();
        self.svg_cache.retain(|key, _| used.contains(key));
    }

    // --- web fonts -------------------------------------------------------------

    /// Start fetches for the document's `@font-face` rules whose family some
    /// element uses and whose `unicode-range` covers a character of the
    /// document (Google Fonts subsets), once per rule. Costs one pass over
    /// the sheets on pages without web fonts.
    fn check_fonts(&mut self) {
        if !std::mem::take(&mut self.fonts_scan) || self.doc.font_scope == FontScope::NONE {
            return;
        }
        let mut seen: HashSet<u64> = HashSet::new();
        let mut candidates: Vec<(u64, &FontFace)> = Vec::new();
        for face in self.sheets.iter().flat_map(|s| s.font_faces()) {
            let key = face_key(face);
            if !face.sources.is_empty()
                && !self.fonts_requested.contains_key(&key)
                && seen.insert(key)
            {
                candidates.push((key, face));
            }
        }
        if candidates.is_empty() {
            self.fonts_skipped = false;
            return;
        }
        // Only what font matching selects for some element: a page declaring
        // nine weights and using two loads two.
        let used = self.styles.used_fonts();
        let declared: Vec<&FontFace> = self.sheets.iter().flat_map(|s| s.font_faces()).collect();
        candidates.retain(|(_, face)| font_matters(face, &declared, &used));
        let covered = faces_covering(&self.doc, &candidates);
        self.fonts_skipped = covered.iter().any(|c| !c);
        let jobs: Vec<(u64, FontFace)> = candidates
            .iter()
            .zip(covered)
            .filter(|(_, covered)| *covered)
            .map(|((key, face), _)| (*key, (*face).clone()))
            .collect();
        for (key, face) in jobs {
            self.set_font_status(key, FontStatus::Loading);
            self.load_font(face, 0);
        }
    }

    /// Load `face` from its first source from `source` on that may work:
    /// installed fonts (`local()`) at once, others from the network.
    fn load_font(&mut self, mut face: FontFace, mut source: usize) {
        face.order = self.font_order(&face);
        while let Some(from) = face.sources.get(source) {
            match from {
                FontSource::Local(name) => {
                    let text = &self.services.text;
                    if text.register_local_font(self.doc.font_scope, &face, name) {
                        self.font_registered(face);
                        return;
                    }
                }
                FontSource::Url { url, .. } => {
                    let work = Work::Font(url.clone());
                    self.loader.push(Target::Font { face, source }, work);
                    return;
                }
            }
            source += 1;
        }
        self.font_settled(&face, FontStatus::Failed);
    }

    fn set_font_status(&mut self, key: u64, status: FontStatus) {
        self.fonts_requested.insert(key, status);
        self.fonts_epoch += 1;
    }

    fn font_settled(&mut self, face: &FontFace, status: FontStatus) {
        self.set_font_status(face_key(face), status);
        if self.scripting {
            self.tasks.push_back(Task::FontsChanged);
        }
    }

    /// Source `source` of `face` was fetched (`None`: failed): register it
    /// for this document and relayout, else try the next source.
    fn font_arrived(&mut self, mut face: FontFace, source: usize, data: Option<Vec<u8>>) {
        face.order = self.font_order(&face);
        let scope = self.doc.font_scope;
        let registered = data.is_some_and(|data| {
            self.services
                .text
                .register_web_font(scope, &face, data)
                .is_ok()
        });
        if registered {
            self.font_registered(face);
        } else {
            self.load_font(face, source + 1);
        }
    }

    /// Where the rule of `face` stands among those of the document.
    fn font_order(&self, face: &FontFace) -> u32 {
        let key = face_key(face);
        let rules = self.sheets.iter().flat_map(|s| s.font_faces());
        let after = rules.zip(1..).filter(|(f, _)| face_key(f) == key);
        after.last().map_or(0, |(_, n)| n)
    }

    /// `face` can draw text now, which changes where it is the best match.
    fn font_registered(&mut self, face: FontFace) {
        let loaded: Vec<&FontFace> = self.fonts_loaded.iter().collect();
        if font_matters(&face, &loaded, &self.styles.used_fonts()) {
            self.web_font_registered();
        }
        self.font_settled(&face, FontStatus::Loaded);
        self.fonts_loaded.push(face);
    }

    /// A web font was registered: text using it relays out.
    fn web_font_registered(&mut self) {
        // `font-display: swap` for all: the fallback rendered so far.
        // Lengths in `ch`/`ex` were computed with the fallback's metrics
        // (stripe.com's `max-width: 32ch` heading).
        if self.styles.uses_font_metrics() {
            self.restyle_all = true;
        }
        self.invalidate_layout();
        self.rebuild_list();
    }

    /// Report a changed `document.title`; a title that went away is
    /// reported as `""` (the shell then shows the URL).
    fn check_title(&mut self) {
        if !std::mem::take(&mut self.title_dirty) || self.error_page {
            return;
        }
        let title = self.doc.title();
        if title != self.reported_title {
            self.out
                .emit(EngineEvent::TitleChanged(title.clone().unwrap_or_default()));
            self.reported_title = title;
        }
    }

    // --- declarative refresh -------------------------------------------------

    /// After the document was installed: the `Refresh` response header, then
    /// the parser-inserted `<meta http-equiv=refresh>` elements in tree order
    /// (see [`Self::declare_refresh`] for several).
    pub fn scan_refresh(&mut self, header: Option<&str>) {
        if let Some(content) = header {
            self.declare_refresh(content);
        }
        let metas: Vec<NodeId> = self.doc.elements_by_tag("meta").collect();
        for meta in metas {
            self.doc.declare_meta_policy(meta, true);
            self.meta_inserted(meta);
        }
    }

    /// A connected `<meta>` (parsed or inserted by script).
    fn meta_inserted(&mut self, meta: NodeId) {
        if self.error_page {
            return;
        }
        let Some(el) = self.doc.element(meta) else {
            return;
        };
        if el.namespace != Namespace::Html
            || !el
                .attr("http-equiv")
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("refresh"))
        {
            return;
        }
        if let Some(content) = el.attr("content").map(str::to_owned) {
            self.declare_refresh(&content);
        }
    }

    /// A `<meta>` script inserted or changed may carry a content security
    /// policy.
    fn meta_policy(&mut self, meta: NodeId) {
        if !self.error_page {
            self.doc.declare_meta_policy(meta, false);
            self.sync_policies();
        }
    }

    /// The document has the policies of new `<meta>`s, which script may have
    /// inserted since the last look: the loader's requests obey them.
    fn sync_policies(&mut self) {
        let own = self.doc.csp.as_ref();
        let known = self.loader.cx().client.csp.as_ref();
        let same = match (own, known) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        };
        if !same || self.loader.cx().client.referrer_policy != self.referrer_policy() {
            self.policies_changed();
            self.watch_policies();
        }
    }

    fn referrer_policy(&self) -> lumen_common::net::ReferrerPolicy {
        crate::pipeline::referrer_policy(&self.doc, self.place.is_frame())
    }

    /// A violation wakes the event loop, whoever found it.
    pub(crate) fn watch_policies(&self) {
        if let Some(csp) = &self.doc.csp {
            let wake = self.wake.clone();
            csp.set_waker(Arc::new(move || wake.wake()));
        }
    }

    /// `upgrade-insecure-requests` also covers navigations to the document's
    /// own host.
    fn upgraded_navigation(&self, mut event: EngineEvent) -> EngineEvent {
        if let Some(csp) = &self.doc.csp
            && let EngineEvent::OpenUrl { url, .. } = &mut event
            && url.host() == self.doc.url.host()
            && let Some(secure) = csp.upgraded(url)
        {
            *url = secure;
        }
        event
    }

    /// The document got (more) content security policies: its fetches from
    /// now on carry them.
    pub(crate) fn policies_changed(&mut self) {
        let mut client = self.loader.cx().client.clone();
        client.set_policies(self.doc.csp.clone());
        client.set_referrer(client.url.clone(), self.referrer_policy());
        self.loader.set_client(client);
    }

    fn declare_refresh(&mut self, content: &str) {
        let Some(mut refresh) = crate::refresh::parse(content, &self.doc.url, &self.doc.base_url())
        else {
            return;
        };
        // (A later one counts unless it would come after the earlier.)
        if self.refresh_declared.is_some_and(|d| refresh.delay > d) {
            return;
        }
        self.refresh_declared = Some(refresh.delay);
        if self.completely_loaded {
            refresh.arm(std::time::Instant::now());
        }
        self.refresh = Some(refresh);
    }

    /// The document fired `load`: a declared refresh starts its timer.
    pub fn completely_loaded(&mut self, now: std::time::Instant) {
        self.completely_loaded = true;
        if let Some(refresh) = &mut self.refresh {
            refresh.arm(now);
        }
    }

    /// The pending refresh, if it is due at `now` (taken).
    pub fn due_refresh(&mut self, now: std::time::Instant) -> Option<Url> {
        if self.refresh.as_ref()?.at? > now {
            return None;
        }
        self.refresh.take().map(|r| r.url)
    }

    // --- events ------------------------------------------------------------------

    /// Whether an inline `on<type>` handler could see `event` at `target`
    /// (inclusive ancestors for bubbling events; `<body>` carries the
    /// window's handlers).
    pub fn has_inline_handler(&self, target: EventTarget, event: &DomEvent) -> bool {
        if !self.scripting {
            return false;
        }
        let attr = format!("on{}", event.event_type.to_ascii_lowercase());
        let has = |n: NodeId| self.doc.element(n).is_some_and(|e| e.has_attr(&attr));
        match target {
            EventTarget::Window => self.doc.body().is_some_and(has),
            EventTarget::Node(node) => {
                if node.index() >= self.doc.len() {
                    return false;
                }
                has(node)
                    || (event.bubbles
                        && (self.doc.ancestors(node).any(has) || self.doc.body().is_some_and(has)))
            }
        }
    }
}

/// The `scroll-margin` or `scroll-padding` (`kind`) of a box, percentages
/// of the scrollport `port`.
pub(crate) fn scroll_sides(s: &ComputedStyle, kind: &str, port: Size) -> EdgeSizes {
    let side = |physical: &str, logical: &str, whole: f32| {
        [physical, logical]
            .iter()
            .find_map(|side| {
                let v = s.property_text(&format!("scroll-{kind}-{side}"))?;
                let one = |v: &str| match v.strip_suffix('%') {
                    Some(p) => p.parse::<f32>().ok().map(|p| p / 100.0 * whole),
                    None => v.strip_suffix("px")?.parse().ok(),
                };
                // (As computed: `calc(50% - 560px)`.)
                let Some(sum) = v.strip_prefix("calc(").and_then(|v| v.strip_suffix(')')) else {
                    return one(v);
                };
                let mut words = sum.split(' ');
                let (a, sign, b) = (one(words.next()?)?, words.next()?, one(words.next()?)?);
                Some(if sign == "-" { a - b } else { a + b })
            })
            .unwrap_or(0.0)
    };
    if s.texts.is_none() {
        return EdgeSizes::default();
    }
    EdgeSizes {
        top: side("top", "block-start", port.height),
        right: side("right", "inline-end", port.width),
        bottom: side("bottom", "block-end", port.height),
        left: side("left", "inline-start", port.width),
    }
}

/// Where `pos`/`len` (an element in a scroll container's content
/// coordinates) should scroll to so the element is visible in a `view` px
/// client area (CSSOM View `scrollIntoView` alignment as Chrome computes
/// it, clamped to the container's range).
fn align_scroll(
    pos: f32,
    len: f32,
    view: f32,
    current: f32,
    max: f32,
    align: ScrollAlignment,
) -> f32 {
    let target = match align {
        ScrollAlignment::Start => pos,
        ScrollAlignment::Center => pos - (view - len) / 2.0,
        ScrollAlignment::End => pos + len - view,
        // Between "start edge at the start" and "end edge at the end"
        // (whichever comes first) nothing needs to move.
        ScrollAlignment::Nearest => {
            let (start, end) = (pos, pos + len - view);
            current.clamp(start.min(end), start.max(end))
        }
        ScrollAlignment::CenterIfNeeded => {
            let shown = pos - current;
            let hidden = shown + len.max(1.0) <= 0.0 || shown >= view;
            let align = if hidden {
                ScrollAlignment::Center
            } else {
                ScrollAlignment::Nearest
            };
            return align_scroll(pos, len, view, current, max, align);
        }
    };
    target.clamp(0.0, max.max(0.0))
}

impl DocState {
    /// The node under `point` (with the shell scroll `scroll`) as
    /// [`LayoutTree::hit_test_at`] finds it, except that a hit on an inline
    /// `<svg>` lands on the shape painted there (Chrome targets the
    /// `<path>`/`<circle>`/`<use>` under the pointer; the `<svg>` only where
    /// nothing is painted).
    pub(crate) fn hit_node(&self, point: Point, scroll: Point) -> Option<NodeId> {
        if self.transition_hit(Point::new(point.x - scroll.x, point.y - scroll.y)) {
            return self.doc.document_element();
        }
        let hit = self.layout.hit_test_detail(point, scroll, &self.geometry)?;
        if let Some(area) = self.map_area_at(&hit) {
            return Some(area);
        }
        Some(self.svg_shape_at(hit).unwrap_or(hit.node))
    }

    /// The `<area>` at a place in an image with a `usemap`.
    fn map_area_at(&self, hit: &FragmentHit) -> Option<NodeId> {
        let el = self.doc.element(hit.node)?;
        if !el.is("img") && !el.is("object") {
            return None;
        }
        let name = el.attr("usemap")?.split_once('#')?.1;
        if name.is_empty() {
            return None;
        }
        let map = self.doc.descendants(NodeId::ROOT).find(|&n| {
            self.doc.element(n).is_some_and(|e| {
                e.is("map") && (e.attr("name") == Some(name) || e.id() == Some(name))
            })
        })?;
        let content = self
            .layout
            .fragments
            .get(hit.fragment.index())?
            .content_box();
        let (x, y) = (hit.local.x - content.x, hit.local.y - content.y);
        self.doc.descendants(map).find(|&n| {
            self.doc
                .element(n)
                .is_some_and(|e| e.is("area") && images::area_contains(e, x, y))
        })
    }

    fn svg_shape_at(&self, hit: FragmentHit) -> Option<NodeId> {
        let f = self.layout.fragments.get(hit.fragment.index())?;
        let FragmentKind::Image(image) = &f.kind else {
            return None;
        };
        let vector = image.vector.as_ref()?;
        if !crate::svg::is_outermost_svg(&self.doc, hit.node) {
            return None;
        }
        let content = f.content_box();
        let hits = vector.hit_test(
            content.width,
            content.height,
            hit.local.x - content.x,
            hit.local.y - content.y,
        );
        // The first that takes the pointer; with none it is the `<svg>`'s.
        hits.iter().find_map(|h| {
            let (shape, target) = crate::svg::hit_target(&self.doc, hit.node, &h.ids)?;
            let taken = self
                .styles
                .get(shape)
                .is_none_or(|s| crate::svg::takes_pointer(s, h));
            taken.then_some(target)
        })
    }

    /// The viewport's used overflow (CSS Overflow 3 §3.3): the root
    /// element's, or the body's when the root's is `visible` on both axes.
    pub fn viewport_overflow(&self) -> (Overflow, Overflow) {
        let visible = (Overflow::Visible, Overflow::Visible);
        let Some(root) = self.doc.document_element() else {
            return visible;
        };
        let of = |id: NodeId| self.styles.get(id).map(|s| (s.overflow_x, s.overflow_y));
        let root_overflow = of(root).unwrap_or(visible);
        if root_overflow != visible {
            return root_overflow;
        }
        self.doc
            .children(root)
            .find(|&c| {
                self.doc
                    .element(c)
                    .is_some_and(|e| e.namespace == Namespace::Html && e.is("body"))
            })
            .and_then(of)
            .unwrap_or(visible)
    }

    /// Inner-scroll geometry of `element` (flush first); `None` when it is
    /// not an inner scroll container.
    pub fn scroll_info(&mut self, element: NodeId) -> Option<ElementScroll> {
        // Most elements asked about do not scroll, whatever moves inside.
        self.update_node_style(element);
        self.flush_layout();
        if let Some(field) = self.field_scroll(element) {
            return Some(field);
        }
        self.layout.scroll_extent_in(element, &self.geometry)?;
        self.update_style_query();
        self.flush_layout();
        let (scroll, client) = self.layout.scroll_extent_in(element, &self.geometry)?;
        Some(ElementScroll {
            offset: self.layout.scroll.offset(element),
            scroll,
            client,
        })
    }

    /// How far the text of the `<textarea>` `element` is scrolled in the
    /// current layout.
    fn field_scroll(&self, element: NodeId) -> Option<ElementScroll> {
        if !self.doc.element(element)?.is("textarea") {
            return None;
        }
        let f = self.layout.first_fragment_for(element)?;
        let FragmentKind::Control(Widget::Lines { height, scroll }, _) = f.kind else {
            return None;
        };
        let client = f.padding_box().size();
        let all = f.padding.top + height + f.padding.bottom;
        Some(ElementScroll {
            offset: Point::new(0.0, scroll),
            scroll: Size::new(client.width, client.height.max(all)),
            client,
        })
    }

    /// Set inner scroll offsets of `element` (clamped to its range); records
    /// the element's `scroll` event. `None` when it does not scroll.
    pub fn set_scroll_offset(&mut self, element: NodeId, to: Point) -> Option<Point> {
        self.update_style_query();
        self.flush_layout();
        if let Some(field) = self.field_scroll(element) {
            let range = field.scroll.height - field.client.height;
            let to = Point::new(0.0, to.y.clamp(0.0, range));
            if to != field.offset {
                let len = forms::raw_value(&self.doc, element).len() as u32;
                let control = self.doc.control_mut(element);
                control.scroll.y = to.y;
                control.scrolled_at = Some((control.selection, len));
                self.invalidate_control(element);
                if !self.scroll_events.contains(&element) {
                    self.scroll_events.push(element);
                }
            }
            return Some(to);
        }
        let range = self.layout.scroll_range_in(element, &self.geometry)?;
        let to = Point::new(to.x.clamp(0.0, range.x), to.y.clamp(0.0, range.y));
        let current = self.layout.scroll.offset(element);
        if to == current {
            return Some(to);
        }
        self.paint_dirty |= self.scroll_driven;
        Arc::make_mut(&mut self.layout.scroll)
            .offsets
            .insert(element, to);
        self.geometry_changed();
        self.repaint_all();
        if !self.scroll_events.contains(&element) {
            self.scroll_events.push(element);
        }
        Some(to)
    }

    /// The raw (unscrolled, untransformed) border box of `element`'s
    /// fragments, unioned.
    pub(crate) fn raw_rect(&self, element: NodeId) -> Option<Rect> {
        let mut out: Option<Rect> = None;
        for f in self
            .layout
            .fragments
            .iter()
            .filter(|f| f.node == Some(element))
        {
            out = Some(match out {
                Some(r) => r.union(&f.rect),
                None => f.rect,
            });
        }
        out
    }

    /// Scroll `from`'s nearest scroll-container ancestors by `(dx, dy)`,
    /// innermost first (overscroll chaining; `overscroll-behavior:
    /// contain|none` stops it). Returns the part no scroller applied.
    pub fn scroll_chain(&mut self, from: NodeId, dx: f32, dy: f32) -> (f32, f32) {
        if dx == 0.0 && dy == 0.0 {
            return (0.0, 0.0);
        }
        self.scroll_chain_by(from, |_| (dx, dy))
    }

    /// [`Self::scroll_chain`] by what `step` says for a container of this
    /// height (`None`: the document, what is returned).
    pub fn scroll_chain_by(
        &mut self,
        from: NodeId,
        step: impl Fn(Option<f32>) -> (f32, f32),
    ) -> (f32, f32) {
        self.update_style_query();
        self.flush_layout();
        let (mut stopped_x, mut stopped_y) = (false, false);
        let masked = |(dx, dy): (f32, f32), stopped_x, stopped_y| {
            (
                if stopped_x { 0.0 } else { dx },
                if stopped_y { 0.0 } else { dy },
            )
        };
        let chain: Vec<NodeId> = crate::input::event_path(&self.doc, from)
            .filter(|&n| self.doc.node(n).is_element())
            .collect();
        for el in chain {
            if let Some(field) = self.field_scroll(el) {
                let hidden = self.styles.get(el).is_some_and(|s| {
                    use lumen_common::style::Overflow::{Clip, Hidden};
                    matches!(s.overflow_y, Clip | Hidden)
                });
                let (_, dy) = masked(step(Some(field.client.height)), stopped_x, stopped_y);
                if !hidden
                    && let Some(to) =
                        self.set_scroll_offset(el, Point::new(0.0, field.offset.y + dy))
                    && to != field.offset
                {
                    self.user_scrolled.push(el);
                    return (0.0, 0.0);
                }
                continue;
            }
            if !self.layout.scroll_overflow.contains_key(&el) {
                continue;
            }
            let Some(range) = self.layout.scroll_range_in(el, &self.geometry) else {
                continue;
            };
            // `overflow: hidden` scrolls only programmatically (CSS Overflow
            // 3), `clip` not at all: user scrolling passes through.
            let (user_x, user_y, stop_x, stop_y) =
                self.styles.get(el).map_or((true, true, false, false), |s| {
                    let scrollable = |o: lumen_common::style::Overflow| {
                        matches!(
                            o,
                            lumen_common::style::Overflow::Auto
                                | lumen_common::style::Overflow::Scroll
                        )
                    };
                    (
                        scrollable(s.overflow_x),
                        scrollable(s.overflow_y),
                        s.overscroll_x.stops_chaining(),
                        s.overscroll_y.stops_chaining(),
                    )
                });
            // A non-user-scrollable axis consumes nothing: the delta passes
            // on to the outer scrollers and the document.
            let height = self.layout.scroll_extent_in(el, &self.geometry);
            let height = height.map(|(_, c)| c.height);
            let (dx, dy) = masked(step(height), stopped_x, stopped_y);
            let offset = self.layout.scroll.offset(el);
            let nx = if user_x {
                (offset.x + dx).clamp(0.0, range.x)
            } else {
                offset.x
            };
            let ny = if user_y {
                (offset.y + dy).clamp(0.0, range.y)
            } else {
                offset.y
            };
            if nx != offset.x || ny != offset.y {
                self.set_scroll_offset(el, Point::new(nx, ny));
                self.user_scrolled.push(el);
                self.gliding.push(el);
                // Chrome latches a scroll to the scroller that moved: the
                // part past its end does not chain to outer scrollers (a
                // popup's list does not scroll the page below it).
                return (0.0, 0.0);
            }
            stopped_x |= stop_x;
            stopped_y |= stop_y;
        }
        masked(step(None), stopped_x, stopped_y)
    }

    /// The scroll containers that move `element` (innermost first): those
    /// on its containing-block chain, so an absolutely positioned box skips
    /// the ones below its containing block, and a box fixed to the viewport
    /// only has the ones inside the fixed box. The flag: the document
    /// scrolls it too.
    fn containing_scrollers(&self, element: NodeId) -> Option<(Vec<NodeId>, bool)> {
        let fragments = &self.layout.fragments;
        let first = |node: NodeId| fragments.iter().position(|f| f.node == Some(node));
        // (A link around nothing but blocks has no fragment of its own.)
        let own = first(element).or_else(|| {
            let blocks = self.blocks_in_inline(element);
            blocks.into_iter().find_map(first)
        })?;
        let mut parent = vec![usize::MAX; fragments.len()];
        for (i, f) in fragments.iter().enumerate() {
            for c in f.children.iter().filter(|c| c.index() > i) {
                if let Some(p) = parent.get_mut(c.index()) {
                    *p = i;
                }
            }
        }
        // Top-layer boxes are laid out against the viewport.
        for root in &self.layout.top_layer {
            if let Some(p) = parent.get_mut(root.index()) {
                *p = usize::MAX;
            }
        }
        let mut scrollers = Vec::new();
        // The position whose containing block is being looked for.
        let mut position = Position::Static;
        let mut i = own;
        loop {
            let f = &fragments[i];
            let is_box = !matches!(f.kind, FragmentKind::Text(_));
            let transformed = is_box && f.style.contains_out_of_flow();
            let contains = i != own
                && match position {
                    Position::Fixed => transformed,
                    Position::Absolute => {
                        transformed || (is_box && f.style.position != Position::Static)
                    }
                    _ => true,
                };
            if contains && let Some(node) = self.layout.scroll_container(i) {
                scrollers.push(node);
            }
            if (contains || i == own) && is_box {
                position = f.style.position;
            }
            if parent[i] == usize::MAX {
                return Some((scrollers, position != Position::Fixed));
            }
            i = parent[i];
        }
    }

    /// `scrollIntoView` of `element`: scrolls the scroll containers that
    /// move it (nearest first), then returns the document viewport target
    /// the engine must emit as `ScrollTo` (`None`: not rendered, or fixed
    /// to the viewport).
    pub fn scroll_into_view_all(
        &mut self,
        element: NodeId,
        block: ScrollAlignment,
        inline: ScrollAlignment,
    ) -> Option<Point> {
        self.update_style_query();
        self.flush_layout();
        // As painted: every inner scroll moves it for the next one.
        let margin = self
            .styles
            .get(element)
            .map(|s| scroll_sides(s, "margin", Size::ZERO))
            .unwrap_or_default();
        let mut boxes = vec![element];
        boxes.extend(self.blocks_in_inline(element));
        let painted = |st: &DocState| {
            let rects = boxes.iter().flat_map(|&b| st.layout.visual_rects(b));
            rects.reduce(|a, b| a.union(&b)).map(|r| r.inflate(&margin))
        };
        let (scrollers, document) = self.containing_scrollers(element)?;
        for el in scrollers {
            let (Some((_, client)), Some(range), Some(port), Some(rect)) = (
                self.layout.scroll_extent_in(el, &self.geometry),
                self.layout.scroll_range_in(el, &self.geometry),
                self.layout.visual_rect(el),
                painted(self),
            ) else {
                continue;
            };
            let border = self.layout.first_fragment_for(el).map_or(Point::ZERO, |f| {
                let padding = f.padding_box();
                Point::new(padding.x - f.rect.x, padding.y - f.rect.y)
            });
            let offset = self.layout.scroll.offset(el);
            let pad = self
                .styles
                .get(el)
                .map(|s| scroll_sides(s, "padding", client))
                .unwrap_or_default();
            let x = align_scroll(
                rect.x - port.x - border.x + offset.x - pad.left,
                rect.width,
                client.width - pad.left - pad.right,
                offset.x,
                range.x,
                inline,
            );
            let y = align_scroll(
                rect.y - port.y - border.y + offset.y - pad.top,
                rect.height,
                client.height - pad.top - pad.bottom,
                offset.y,
                range.y,
                block,
            );
            self.set_scroll_offset(el, Point::new(x, y));
        }
        if !document {
            return None;
        }
        // The document viewport scrolls last.
        let rect = painted(self)?;
        let view = self.viewport.size;
        let scroll = self.viewport.scroll;
        let max = self.layout.document_size;
        // The root element's `scroll-padding` is the viewport's.
        let pad = self
            .doc
            .document_element()
            .and_then(|r| self.styles.get(r))
            .map(|s| scroll_sides(s, "padding", view))
            .unwrap_or_default();
        let x = align_scroll(
            rect.x - pad.left,
            rect.width,
            view.width - pad.left - pad.right,
            scroll.x,
            (max.width - view.width).max(0.0),
            inline,
        );
        let y = align_scroll(
            rect.y - pad.top,
            rect.height,
            view.height - pad.top - pad.bottom,
            scroll.y,
            (max.height - view.height).max(0.0),
            block,
        );
        Some(Point::new(x, y))
    }

    /// Remember which scroll container keyboard scrolling should target for
    /// `element` (its innermost scroll-container ancestor, or itself).
    pub fn note_scroll_focus(&mut self, element: NodeId) {
        self.update_style_query();
        self.flush_layout();
        self.scroll_focus = crate::input::event_path(&self.doc, element)
            .filter(|&n| self.doc.node(n).is_element())
            .find(|&n| self.layout.scroll_overflow.contains_key(&n));
    }
}

impl ScriptHost for DocState {
    fn waker(&self) -> Option<Arc<dyn Fn() + Send + Sync>> {
        self.waker.clone()
    }

    fn tab(&self) -> Option<lumen_common::msg::TabId> {
        Some(self.out.tab_id())
    }

    /// Prompts go to the shell (frames forward theirs).
    fn can_prompt(&self) -> bool {
        true
    }

    fn document(&self) -> &Document {
        &self.doc
    }

    fn document_mut(&mut self) -> &mut Document {
        &mut self.doc
    }

    fn parser_script(&self) -> bool {
        lock(&self.marks).writer
    }

    fn detached_image_changed(&mut self, element: NodeId) {
        if self.doc.element(element).is_some_and(|e| e.is("img")) {
            self.image_checks.push(element);
        }
    }

    fn detached_sources(&mut self, element: NodeId) {
        self.tasks.push_back(Task::MediaInserted(element));
    }

    fn source_repeated(&mut self, element: NodeId) {
        if self.doc.element(element).is_some_and(|e| e.is_frame()) {
            self.sent_frames.push(element);
            return;
        }
        let hidden = self.detached_images.get(&element);
        if self.images.contains_key(&element) || hidden.is_some_and(|d| d.loaded == Some(true)) {
            self.tasks.push_back(Task::Event(
                EventTarget::Node(element),
                DomEvent::simple("load", false, false),
            ));
        } else if !self.image_srcs.contains_key(&element) {
            self.detached_images.remove(&element);
            self.doc.set_image_failed(element, false);
            self.image_checks.push(element);
        }
    }

    fn scripts_written(&mut self, nodes: &[NodeId]) {
        let script = |n: &NodeId| self.doc.element(*n).is_some_and(|e| e.is_script());
        self.written_scripts
            .extend(nodes.iter().copied().filter(script));
    }

    fn start_inserted_scripts(&mut self, roots: &[NodeId]) -> Vec<(NodeId, String)> {
        if !self.scripting || self.error_page {
            return Vec::new();
        }
        // Scripts `innerHTML` & co. created since the last change drain are
        // "already started" (a subtree built that way and then inserted).
        let inert = std::mem::take(&mut lock(&self.marks).started);
        self.started.extend(inert);
        let mut ready = Vec::new();
        for &node in roots {
            let Some(el) = self.doc.element(node) else {
                continue;
            };
            // `script_candidate` handles the rest when the change log is
            // processed (and skips what started here).
            if !el.is_script()
                || el.script_src().is_some()
                || el.has_attr("nomodule")
                || scripts::script_kind(el) != Some(scripts::ScriptKind::Classic)
                || self.started.contains(&node)
                || !self.doc.is_connected(node)
                || self.doc.children(node).next().is_none()
            {
                continue;
            }
            self.started.insert(node);
            let source = self.doc.text_content(node);
            if scripts::inline_allowed(&self.doc, node, &source, self.inserted_by(node)) {
                ready.push((node, source));
            }
        }
        ready
    }

    fn canvas_element(
        &mut self,
        element: NodeId,
        width: u32,
        height: u32,
        alpha: bool,
    ) -> Option<u32> {
        DocState::canvas_element(self, element, width, height, alpha)
    }

    fn canvas_reset(&mut self, element: NodeId, width: u32, height: u32) -> Option<u32> {
        DocState::canvas_reset(self, element, width, height)
    }

    fn image_state(&mut self, element: NodeId) -> (u32, u32, ImageState) {
        // Cheap (no restyle): scripts poll `complete` in loops. A source not
        // looked at yet counts as loading.
        let density = self.doc.image_density(element);
        // (An `unsigned long`: 66.67 px are 66, but 99.9999 are 100.)
        let natural = |(w, h): (u32, u32)| {
            let px = |v: u32| (v as f32 / density + 0.01) as u32;
            (px(w), px(h), ImageState::Loaded)
        };
        if let Some(image) = self.images.get(&element) {
            return natural(image.natural());
        }
        if let Some(d) = self.detached_images.get(&element) {
            return match (&d.source, d.loaded) {
                (None, _) => (0, 0, ImageState::Empty),
                (Some(_), None) => (0, 0, ImageState::Loading),
                (Some(_), Some(true)) => natural(d.size),
                (Some(_), Some(false)) => (0, 0, ImageState::Broken),
            };
        }
        if self.doc.image_failed(element) {
            return (0, 0, ImageState::Broken);
        }
        let has_source = self.doc.element(element).is_some_and(|e| {
            e.attr("src").is_some_and(|v| !v.trim().is_empty())
                || e.attr("srcset").is_some_and(|v| !v.trim().is_empty())
        });
        if self.image_srcs.contains_key(&element) || has_source {
            return (0, 0, ImageState::Loading);
        }
        (0, 0, ImageState::Empty)
    }

    fn image_source(&mut self, element: NodeId) -> Option<String> {
        images::element_source(
            &self.doc,
            element,
            &self.media,
            self.services.style.as_ref(),
        )
        .map(|(source, _)| source.url.to_string())
    }

    fn image_pixels(&mut self, element: NodeId) -> Option<lumen_common::canvas::ElementImage> {
        self.pictures_used = true;
        DocState::image_pixels(self, element)
    }

    fn image_info(&mut self, element: NodeId) -> Option<(u32, u32, bool)> {
        DocState::image_info(self, element)
    }

    fn media_surface_changed(&mut self, element: NodeId, surface: Option<VideoSurfaceRef>) {
        match surface {
            Some(surface) => {
                self.videos.insert(element, surface);
                self.tell_captions(element);
            }
            None => {
                self.videos.remove(&element);
            }
        }
        // The replaced box's intrinsic size (or the frame) may have changed.
        self.invalidate_box(element);
    }

    fn media_cues_changed(&mut self, element: NodeId, cues: lumen_common::webvtt::Shown) {
        self.set_cues(element, cues);
    }

    fn computed_style(
        &mut self,
        element: NodeId,
        pseudo: Option<PseudoElement>,
    ) -> Option<Arc<ComputedStyle>> {
        self.update_node_style(element);
        if !self.doc.is_connected(element) {
            return None;
        }
        let style = match pseudo {
            None => match self.styles.get(element) {
                Some(style) if !self.doc.in_closed_details(element) => Some(style.clone()),
                // Inside `display: none`: computed on demand, like Chrome.
                _ => self.undisplayed_style(element),
            },
            Some(which) => self.styles.pseudo(element, which).cloned(),
        }?;
        // (Not which links were visited.)
        Some(style.unvisited.as_ref().unwrap_or(&style).plain_arc())
    }

    fn zoom(&mut self, element: NodeId, pseudo: Option<PseudoElement>) -> f32 {
        let boxed =
            |s: &&Arc<ComputedStyle>| !matches!(s.display, Display::None | Display::Contents);
        let style = match pseudo {
            None => self.styles.get(element),
            Some(which) => self.styles.pseudo(element, which),
        };
        if let Some(style) = style.filter(boxed) {
            return style.zoom();
        }
        let hidden = pseudo.is_none() && self.concealer(element).is_some();
        let style = hidden.then(|| self.undisplayed_style(element)).flatten();
        style.as_ref().filter(boxed).map_or(1.0, |s| s.zoom())
    }

    fn view_transition(
        &mut self,
        step: lumen_common::script::TransitionStep,
    ) -> Result<(), String> {
        DocState::view_transition(self, step)
    }

    fn transition_places(&mut self, group: NodeId) -> Vec<String> {
        DocState::transition_places(self, group)
    }

    fn layout_rects(&mut self, node: NodeId) -> Vec<Rect> {
        self.update_node_style(node);
        if self.in_transition(node) {
            return self.layout_box(node).into_iter().collect();
        }
        self.flush_layout();
        let rects = self.rects_now(node);
        if !rects.is_empty() {
            return rects;
        }
        let Some(mut rects) = self.revealed(node, |st| Some(st.rects_now(node))) else {
            return rects;
        };
        let moved = self.concealer_moved(node);
        for r in &mut rects {
            (r.x, r.y) = (r.x + moved.x, r.y + moved.y);
        }
        rects
    }

    fn concealed(&mut self, node: NodeId) -> bool {
        self.update_node_style(node);
        self.concealer(node).is_some()
    }

    fn text_rects(&mut self, node: NodeId, bytes: std::ops::Range<usize>) -> Vec<Rect> {
        self.update_node_style(node);
        self.flush_layout();
        let scroll = self.viewport.scroll;
        let ask = |st: &DocState| {
            st.layout
                .document_text_rects(node, bytes.clone(), scroll, &st.geometry)
        };
        let rects = ask(self);
        if !rects.is_empty() {
            return rects;
        }
        let Some(mut rects) = self.revealed(node, |st| Some(ask(st))) else {
            return rects;
        };
        let moved = self.concealer_moved(node);
        for r in &mut rects {
            (r.x, r.y) = (r.x + moved.x, r.y + moved.y);
        }
        rects
    }

    fn layout_edges(
        &mut self,
        node: NodeId,
    ) -> Option<(lumen_common::geom::EdgeSizes, lumen_common::geom::EdgeSizes)> {
        self.update_node_style(node);
        self.flush_layout();
        let ask = |st: &mut DocState| {
            st.layout
                .used_edges(node, st.styles.get(node), &st.geometry)
        };
        ask(self).or_else(|| self.revealed(node, ask))
    }

    fn layout_box(&mut self, node: NodeId) -> Option<Rect> {
        self.update_node_style(node);
        if self.in_transition(node) {
            let style = self.styles.get(node).cloned();
            let tree = self.transition_layout()?;
            let i = tree.own_fragment(node, style.as_ref(), &GeometryTables::default())?;
            return Some(tree.element_rect(i));
        }
        self.flush_layout();
        let ask = |st: &mut DocState| {
            let i = (st.layout).own_fragment(node, st.styles.get(node), &st.geometry)?;
            Some(st.layout.element_rect(i))
        };
        ask(self).or_else(|| self.revealed(node, ask))
    }

    fn offset_box(&mut self, node: NodeId) -> Option<(Rect, Rect)> {
        self.update_node_style(node);
        self.flush_layout();
        let style = self.styles.get(node);
        let found = self.layout.own_fragment(node, style, &self.geometry);
        // (Whole px are those of the element itself.)
        let zoom = style.map_or(1.0, |s| s.zoom());
        let whole = |r: Rect| if zoom == 1.0 { r.snapped() } else { r };
        let is_inline = found.is_none_or(|i| {
            let f = &self.layout.fragments[i];
            f.style.display == Display::Inline && matches!(f.kind, FragmentKind::Box)
        });
        // An inline element is all its boxes, block-level children included.
        let boxes = if is_inline {
            self.layout_rects(node).into_iter().map(whole).collect()
        } else {
            Vec::new()
        };
        let all = boxes.iter().copied().reduce(|a, b| a.union(&b));
        let Some(first) = found else {
            let Some(all) = all else {
                return self.revealed(node, |st| st.offset_box(node));
            };
            let rect = Rect::new(boxes[0].x, boxes[0].y, all.width, all.height);
            return Some((rect, rect));
        };
        let f = &self.layout.fragments[first];
        let mut rect = whole(self.layout.element_rect(first));
        let mut padding = rect.deflate(&f.border);
        if let Some(all) = all {
            (rect.width, rect.height) = (all.width, all.height);
        }
        let moved = self.layout.sticky_offset(first, &self.geometry);
        for r in [&mut rect, &mut padding] {
            r.x += moved.x;
            r.y += moved.y;
        }
        Some((rect, padding))
    }

    fn box_sizes(&mut self, nodes: &[NodeId]) -> Vec<lumen_common::sight::BoxSizes> {
        self.observed_sizes(nodes)
    }

    fn sights(
        &mut self,
        query: &lumen_common::sight::SightQuery<'_>,
    ) -> Vec<lumen_common::sight::Sight> {
        self.observed_sights(query)
    }

    fn geometry_epochs(&self) -> (u64, u64) {
        (self.layout_epoch, self.geometry_epoch)
    }

    fn overflow_size(&mut self, node: NodeId) -> Option<Size> {
        self.update_style_query();
        self.flush_layout();
        let ask = |st: &mut DocState| st.layout.overflow_size(node, &st.geometry);
        ask(self).or_else(|| self.revealed(node, ask))
    }

    fn focus_target(&mut self, node: NodeId, kind: bool) -> Option<NodeId> {
        self.update_style_query();
        // Whatever the user can scroll takes focus (Chrome).
        let kind = kind || {
            let user = |o| matches!(o, Overflow::Auto | Overflow::Scroll);
            let may = self
                .styles
                .get(node)
                .is_some_and(|s| user(s.overflow_x) || user(s.overflow_y));
            if may {
                self.flush_layout();
            }
            may && self.is_scroller(node)
        };
        crate::input::focus_target(&self.doc, &self.styles, node, kind)
    }

    fn frame_takes_focus(&mut self, element: NodeId) -> bool {
        self.update_style_query();
        crate::input::frame_takes_focus(&self.doc, &self.styles, element)
    }

    fn set_animation(&mut self, animation: lumen_common::style::ScriptAnimation) {
        if self.styles.engine_data_ref().is_none() {
            // Nothing was styled yet.
            self.update_style_query();
        }
        self.animated.push(animation.node);
        let base = self.doc.base_url();
        self.services
            .style
            .set_animation(&mut self.styles, &base, animation);
    }

    fn remove_animation(
        &mut self,
        node: NodeId,
        pseudo: Option<lumen_common::style::PseudoElement>,
        id: u32,
    ) {
        self.animated.push(node);
        self.services
            .style
            .remove_animation(&mut self.styles, node, pseudo, id);
    }

    fn control_motion(
        &mut self,
        node: NodeId,
        pseudo: Option<lumen_common::style::PseudoElement>,
        name: &str,
        transition: bool,
        control: lumen_common::style::MotionControl,
    ) {
        self.animated.push(node);
        self.services.style.control_motion(
            &mut self.styles,
            node,
            pseudo,
            name,
            transition,
            control,
        );
    }

    fn take_motion(&mut self) -> Vec<lumen_common::style::MotionEvent> {
        self.update_style_sizes();
        std::mem::take(&mut self.motion)
    }

    fn svg_transform(&mut self, node: NodeId) -> Option<lumen_common::geom::Affine> {
        self.update_node_style(node);
        self.flush_layout();
        let svg = svg::outermost_svg_of(&self.doc, node).filter(|&s| s != node)?;
        let size = unscaled_svg_size(&self.doc, &self.layout, svg);
        svg::own_transform(&self.doc, &self.styles, node, size)
    }

    fn layout_insets(&mut self, node: NodeId) -> Option<lumen_common::geom::Edges<Option<f32>>> {
        self.update_node_style(node);
        self.flush_layout();
        self.layout.resolved_insets(node)
    }

    fn add_font_face(&mut self, mut face: FontFace, data: Vec<u8>) -> bool {
        let scope = self.doc.font_scope;
        // Script's faces come after the rules.
        face.order = u32::MAX;
        if scope == FontScope::NONE
            || self
                .services
                .text
                .register_web_font(scope, &face, data)
                .is_err()
        {
            return false;
        }
        self.fonts_loaded.push(face);
        self.web_font_registered();
        true
    }

    fn css_fonts_version(&mut self) -> u64 {
        self.update_style_query();
        self.check_fonts();
        // (Neither ever gets smaller.)
        self.sheets_epoch + self.fonts_epoch
    }

    fn css_font_faces(&mut self) -> Vec<(FontFace, FontStatus)> {
        self.update_style_query();
        self.check_fonts();
        let status = |f| self.fonts_requested.get(&face_key(f)).copied();
        self.sheets
            .iter()
            .flat_map(|s| s.font_faces())
            .map(|f| (f.clone(), status(f).unwrap_or_default()))
            .collect()
    }

    fn match_font_faces(
        &mut self,
        families: &[String],
        weight: FontWeight,
        style: FontStyle,
        text: &str,
        load: bool,
    ) -> Vec<usize> {
        if self.sheets_dirty {
            self.update_style_query();
        }
        let faces: Vec<&FontFace> = self.sheets.iter().flat_map(|s| s.font_faces()).collect();
        let mut found = Vec::new();
        for family in families {
            let of_family = |f: &&FontFace| f.family.to_lowercase() == *family;
            let ranks = faces.iter().copied().filter(of_family);
            let best = ranks.filter_map(|f| f.rank(style, weight)).min();
            found.extend((0..faces.len()).filter(|&i| {
                let face = faces[i];
                of_family(&face)
                    && face.rank(style, weight).is_none_or(|r| Some(r) == best)
                    && text.chars().any(|c| face.covers(c))
            }));
        }
        if load {
            let jobs: Vec<FontFace> = found
                .iter()
                .map(|&i| faces[i])
                .filter(|f| !self.fonts_requested.contains_key(&face_key(f)))
                .cloned()
                .collect();
            for face in jobs {
                let key = face_key(&face);
                self.set_font_status(key, FontStatus::Loading);
                self.load_font(face, 0);
            }
        }
        found
    }

    fn set_document_selection(&mut self, selection: Option<(NodeId, u32, NodeId, u32)>) {
        let selection = selection.and_then(|(a, ao, f, fo)| {
            let ok = |n: NodeId| n.index() < self.doc.len() && self.doc.is_connected(n);
            (ok(a) && ok(f)).then_some(crate::selection::PageSelection {
                anchor: crate::selection::Boundary {
                    node: a,
                    offset: ao,
                },
                focus: crate::selection::Boundary {
                    node: f,
                    offset: fo,
                },
            })
        });
        self.selection_drag = None;
        self.set_page_selection(selection);
    }

    fn document_selection_text(&mut self) -> Option<String> {
        self.update_style_query();
        self.flush_layout();
        Some(self.selection_text())
    }

    fn modify_selection(
        &mut self,
        extend: bool,
        forward: bool,
        granularity: &str,
    ) -> Option<(NodeId, u32, NodeId, u32)> {
        self.update_style_query();
        self.flush_layout();
        let next = self.modified_selection(extend, forward, granularity)?;
        Some((
            next.anchor.node,
            next.anchor.offset,
            next.focus.node,
            next.focus.offset,
        ))
    }

    fn grid_tracks(&mut self, node: NodeId) -> Option<lumen_common::layout::GridTracks> {
        self.update_node_style(node);
        self.flush_layout();
        self.layout.grid_tracks.get(&node).cloned()
    }

    fn pseudo_rect(
        &mut self,
        element: NodeId,
        pseudo: lumen_common::style::PseudoElement,
    ) -> Option<Rect> {
        self.update_style_query();
        self.flush_layout();
        let style = self.styles.pseudo(element, pseudo)?.clone();
        self.layout
            .document_rect_of_style(element, &style, self.viewport.scroll)
    }

    fn hit_test(&mut self, point: Point) -> Option<NodeId> {
        self.update_style_query();
        // (Its shapes as they are now, not as last painted.)
        self.check_svgs();
        self.flush_layout();
        let node = self.hit_node(point, self.viewport.scroll)?;
        Some(self.doc.originating_element(node))
    }

    fn caret_at(&mut self, point: Point) -> Option<(NodeId, u32)> {
        self.update_style_query();
        self.flush_layout();
        let at = DocState::caret_at(self, point, self.viewport.scroll)?;
        self.doc
            .text(at.node)
            .is_some()
            .then_some((at.node, at.offset))
    }

    fn element_scroll(&mut self, element: NodeId) -> Option<ElementScroll> {
        self.scroll_info(element)
    }

    fn snap_target(
        &mut self,
        scroller: Option<NodeId>,
        to: Point,
        relative: bool,
    ) -> Option<Point> {
        let end = DocState::snap_target(self, scroller, to);
        if let Some(end) = end
            && let Some(node) = scroller.or_else(|| self.doc.document_element())
        {
            self.snap_goals.insert(node, end);
            self.note_snap(node, false);
        }
        if !relative && self.styles.has_scroll_queries() {
            self.placed(scroller, end.unwrap_or(to));
        }
        end
    }

    fn set_element_scroll(&mut self, element: NodeId, x: f32, y: f32) -> Option<Point> {
        self.set_scroll_offset(element, Point::new(x, y))
    }

    fn scroll_element_into_view(
        &mut self,
        element: NodeId,
        block: ScrollAlignment,
        inline: ScrollAlignment,
    ) -> Option<Point> {
        self.scroll_into_view_all(element, block, inline)
    }

    fn navigation_timing(&self) -> Option<NavigationTiming> {
        self.navigation_timing.clone()
    }

    fn set_highlights(&mut self, highlights: Vec<CustomHighlight>) {
        if self.custom_highlights != highlights {
            self.custom_highlights = highlights;
            self.highlights_changed();
        }
    }

    fn observe_layout_shifts(&mut self) {
        self.vitals.shifts = true;
    }

    fn animation_timeline(
        &mut self,
        node: NodeId,
        name: &str,
    ) -> Option<lumen_common::timeline::Watched> {
        self.update_style();
        self.flush_layout();
        let driven = self.services.style.driven_animations(&self.styles);
        let d = driven.iter().find(|d| d.node == node && &*d.name == name)?;
        self.watched(node, &d.drive.timeline)
    }

    fn timeline_position(
        &mut self,
        watched: &lumen_common::timeline::Watched,
    ) -> Option<lumen_common::timeline::Position> {
        self.update_style();
        self.flush_layout();
        DocState::timeline_position(self, watched)
    }

    fn scroller_of(&mut self, node: NodeId) -> Option<NodeId> {
        self.update_style();
        self.flush_layout();
        DocState::scroller_of(self, node)
    }

    fn lock_pointer(&mut self, node: Option<NodeId>, unadjusted: bool) {
        self.pointer_lock_asked = node;
        self.out
            .emit(EngineEvent::PointerLock(node.map(|_| unadjusted)));
    }

    fn ask_fullscreen(&mut self, node: Option<NodeId>) -> bool {
        match node {
            Some(node) => {
                self.fill_screen(node);
                self.out.emit(EngineEvent::Fullscreen(true));
            }
            None => self.out.emit(EngineEvent::Fullscreen(false)),
        }
        true
    }

    fn picture_in_picture(&mut self, node: Option<NodeId>) -> bool {
        let Some(node) = node else {
            // (The end is told as it goes.)
            self.picture = None;
            return true;
        };
        let found = self.videos.get(&node).cloned();
        let Some((surface, size)) = found.and_then(|s| Some((s.clone(), s.video_size()?))) else {
            return false;
        };
        if let Some(before) = &mut self.picture {
            before.passed_on = true;
        }
        self.picture = Some(Pictured {
            surface: surface.clone(),
            out: self.out.clone(),
            passed_on: false,
        });
        let wanted = PictureInPicture { surface, size };
        self.out.emit(EngineEvent::PictureInPicture(Some(wanted)));
        true
    }

    fn observe_element_paints(&mut self) {
        self.vitals.elements = true;
    }

    fn session_entry(&self) -> SessionEntry {
        SessionEntry {
            length: self.place.history_length(),
            ..self.entry.clone()
        }
    }

    fn set_session_entry(&mut self, entry: SessionEntry) {
        self.entry = entry;
    }

    fn navigate_fragment(&mut self, url: &Url, replace: bool) -> bool {
        self.commit_fragment(url, replace)
    }

    fn fragment_target(&self) -> Option<NodeId> {
        crate::session::fragment_element(&self.doc)
    }

    fn fragment_point(&mut self) -> Option<Point> {
        self.url_fragment_point()
    }

    fn hash_change(&self) -> Option<(Url, Url)> {
        self.hash_change.clone()
    }

    fn focus_scroll_container(&mut self, element: NodeId) {
        self.note_scroll_focus(element);
    }

    fn custom_property(&mut self, element: NodeId, name: &str) -> Option<String> {
        self.update_node_style(element);
        if !self.doc.is_connected(element) {
            return None;
        }
        let style = std::sync::Arc::clone(&self.services.style);
        style.custom_property(&self.doc, &self.styles, element, name)
    }

    fn document_size(&mut self) -> Size {
        self.update_style_query();
        self.flush_layout();
        self.layout.document_size
    }

    fn client(&self) -> Client {
        let mut client = self.loader.cx().client.clone();
        // `pushState` and fragments change the URL within the document
        // (one at an `about:` URL keeps its creator's).
        if self.doc.url.scheme() != "about" {
            client.url = crate::session::without_fragment(&self.doc.url);
        }
        client.set_referrer(client.url.clone(), self.referrer_policy());
        // (A policy script just inserted applies at once.)
        if client.csp != self.doc.csp {
            client.set_policies(self.doc.csp.clone());
        }
        if let Initiator::Origin(source) = &mut client.initiator {
            source.gesture = self.activation();
        }
        client
    }

    fn viewport(&self) -> ViewportInfo {
        self.viewport
    }

    fn settle_viewport(&mut self) {
        self.fit_frame();
        // (A layout may scroll along with what it moves, see `anchoring`.)
        if self.viewport.scroll.y > 0.0 {
            self.update_style_sizes();
            self.flush_layout();
        }
    }

    fn next_window(&mut self, name: &str, shape: Option<PopupShape>) {
        self.next_window = Some((name.to_owned(), shape));
    }

    fn window_place(&self) -> WindowPlace {
        self.place.window()
    }

    fn corner(&self) -> Point {
        self.place.corner()
    }

    fn place_window(&mut self, place: WindowPlace) {
        self.place.set_window(place);
        self.out.emit(EngineEvent::PlaceWindow(place));
    }

    fn emit(&mut self, event: EngineEvent) {
        let next_window = self.next_window.take();
        if self.departs(&event) {
            return;
        }
        let external = matches!(
            &event,
            EngineEvent::OpenUrl { url, .. } if external::is_external(url)
        );
        match &event {
            EngineEvent::HistoryUpdate { replace, .. } => self.note_entry(!replace),
            EngineEvent::HistoryTraverse(0) => self.note_agreed(None),
            // A `javascript:` URL runs in the document that asked, never in
            // whichever one the tab or frame shows once the message is back.
            EngineEvent::OpenUrl {
                url,
                disposition: Disposition::CurrentTab | Disposition::CurrentTabReplace,
                ..
            } if url.scheme() == "javascript" => {
                let url = url.clone();
                self.queue_script_url(url);
                return;
            }
            // Script sees its own scroll at once (fixed and sticky boxes,
            // `scrollIntoView`, hit tests); the shell confirms it later with
            // `ScrollPosition`, which queues the event and the repaint.
            EngineEvent::ScrollTo(p) => {
                self.viewport.scroll = *p;
                std::sync::Arc::make_mut(&mut self.layout.scroll).document = *p;
                self.geometry_changed();
            }
            // A script navigation replaces the document: no refresh after it.
            EngineEvent::OpenUrl {
                disposition: Disposition::CurrentTab | Disposition::CurrentTabReplace,
                ..
            } => self.refresh = None,
            EngineEvent::OpenUrl {
                url,
                disposition: Disposition::NewBackgroundTab | Disposition::NewForegroundTab,
                ..
            } if !self.activation() => {
                self.out.emit(EngineEvent::Console(ConsoleMessage {
                    level: ConsoleLevel::Warn,
                    text: format!(
                        "Blocked a popup to {url} (not triggered by a click or key press)"
                    ),
                    source: None,
                }));
                return;
            }
            _ => {}
        }
        let opens = matches!(
            &event,
            EngineEvent::OpenUrl {
                disposition: Disposition::NewBackgroundTab | Disposition::NewForegroundTab,
                ..
            }
        );
        let event = if opens {
            let Some(event) = self.sandboxed_popup(event) else {
                return;
            };
            if let Some((name, shape)) = next_window {
                self.out.emit(EngineEvent::NextWindow { name, shape });
            }
            event
        } else {
            self.upgraded_navigation(event)
        };
        if let EngineEvent::OpenUrl {
            url,
            disposition: Disposition::CurrentTab | Disposition::CurrentTabReplace,
            ..
        } = &event
        {
            self.note_agreed(Some(url));
        }
        if external {
            // (One gesture opens one program; `Source::gesture` tells.)
            self.consume_activation();
        }
        self.out.emit(event);
    }

    fn navigate_target(
        &mut self,
        url: Option<Url>,
        target: &str,
    ) -> lumen_common::script::Targeted {
        self.navigate_named(url, target)
    }

    fn link_sheet(&mut self, link: NodeId) -> Option<bool> {
        let source = self.sources.iter().find(|s| s.element == link)?;
        if source.failed {
            // (Any other failure leaves a sheet nobody may read.)
            let checked = self
                .doc
                .element(link)
                .is_some_and(|e| e.has_attr("integrity"));
            return checked.then_some(false);
        }
        (!source.sheets.is_empty()).then_some(true)
    }

    fn context(&self) -> u32 {
        self.place.id()
    }

    fn context_info(&self, id: u32) -> Option<lumen_common::script::ContextInfo> {
        self.place.info(id)
    }

    fn context_closed(&self, id: u32) -> bool {
        self.place.closed(id)
    }

    fn context_starter(&self) -> Option<Rc<dyn Fn(u32) -> bool>> {
        let (engines, origin) = (Rc::clone(&self.engines), self.doc.origin());
        Some(Rc::new(move |id| engines.start(id, &origin)))
    }

    fn open_window(
        &mut self,
        url: Option<Url>,
        name: &str,
        shape: Option<PopupShape>,
        base: Option<Url>,
    ) -> Option<u32> {
        let initiator = self.client().initiator;
        self.new_window(url, None, name, initiator, shape, base)
    }

    fn navigate_context(&mut self, id: u32, url: Url, replace: bool) -> bool {
        self.navigate_other(id, url, replace)
    }

    fn may_close(&mut self, id: u32) -> bool {
        if self.dismissed() {
            return false;
        }
        let may = self
            .place
            .may_close(id, &self.doc.origin(), self.doc.sandbox());
        if let Err(why) = may {
            if !why.is_empty() {
                self.out.emit(EngineEvent::Console(ConsoleMessage {
                    level: ConsoleLevel::Warn,
                    text: why,
                    source: None,
                }));
            }
            return false;
        }
        true
    }

    fn close_context(&mut self, id: u32, asked: bool) {
        self.place.close(id, asked);
    }

    fn focus_own_frame(&mut self) {
        if self.frame_bridge.is_frame() {
            self.out.emit(EngineEvent::FrameFocused);
        }
    }

    fn unfocus_frame(&mut self, element: NodeId) {
        self.frame_bridge.unfocus(element);
    }

    fn focus_context(&mut self, id: u32) {
        self.place.focus(id, self.activation());
    }

    fn disown_opener(&mut self) {
        self.place.disown_opener();
    }

    fn detach_frames(&mut self, nodes: &[NodeId]) {
        self.detach_contexts(nodes);
    }

    fn document_written(&mut self, open: bool) {
        self.empty = false;
        self.completely_loaded = !open;
        if open {
            self.written_at = Some(std::time::Instant::now());
        } else if std::mem::take(&mut self.print_after_load) {
            self.tasks.push_back(Task::Print);
            self.wake.wake();
        }
    }

    fn contexts_below(&self) -> Vec<u32> {
        self.place.below(self.engines.link())
    }

    fn post_to_context(&mut self, to: u32, message: PostedMessage, target_origin: &str) {
        self.place
            .post(to, message, &self.doc.origin(), target_origin);
    }

    fn set_window_name(&mut self, name: &str) {
        self.place.set_name(name);
    }

    fn activated_before(&self) -> bool {
        let policy = self.doc.security.as_ref().map(|s| &s.policy);
        self.activated_before
            || policy.and_then(|p| p.allows_feature("autoplay")) == Some(true)
                && self.place.used_around()
    }

    fn session_storage(&self) -> lumen_common::web_storage::SessionStorage {
        self.place.session_storage()
    }

    fn presses_itself(&self) -> bool {
        self.cookie_windows.pressing
    }

    fn user_activated(&self) -> bool {
        self.user_activated
    }

    fn departing(&mut self, step: lumen_common::script::Departure) {
        self.depart(step);
    }

    fn ask_frames(&mut self) -> Vec<std::sync::mpsc::Receiver<bool>> {
        let mut askers = self.askers.clone();
        askers.push(self.engines.link().clone());
        self.frame_bridge.ask(&self.place, &askers)
    }

    fn activated_at(&self) -> Option<std::time::Instant> {
        self.activated_at
    }

    fn gesture_used(&self, at: std::time::Instant) -> bool {
        self.place.gesture_used(at)
    }

    fn consume_activation(&mut self) {
        self.place.use_gesture();
        self.user_activation = false;
        self.activated_at = None;
    }

    fn dialog(&mut self, request: DialogRequest) -> DialogReply {
        let (out, cmds) = &self.dialogs;
        if cmds.cancel_pending() {
            return DialogReply::default();
        }
        out.emit(EngineEvent::Dialog(request));
        cmds.wait_dialog_reply()
    }

    fn print(&mut self, step: lumen_common::script::PrintStep) -> bool {
        use lumen_common::script::PrintStep;
        match step {
            PrintStep::Settings => self.print_begin(),
            PrintStep::Media => {
                self.print_media();
                true
            }
            PrintStep::Pages => {
                self.print_pages();
                true
            }
        }
    }

    fn form_sync(&mut self) {
        self.sync_forms_pending();
    }

    fn internals_changed(&mut self) {
        self.sync_forms_flags();
    }

    fn set_form_entries(
        &mut self,
        form: NodeId,
        entries: Vec<(String, lumen_common::forms::EntryValue)>,
    ) {
        self.forms.entries = Some((form, entries));
    }

    fn form_sync_around(&mut self, element: NodeId) {
        self.sync_forms_around(element);
    }

    fn control_value(&mut self, element: NodeId) -> Option<String> {
        self.sync_forms_around(element);
        forms::value(&self.doc, element)
    }

    fn set_control_value(&mut self, element: NodeId, value: &str) -> bool {
        let changed = self.script_set_value(element, value);
        if crate::boxes::is_base_select(&self.doc, element) {
            self.fit_select(element);
        }
        changed
    }

    fn edit_control(&mut self, element: NodeId, command: &str, text: &str) -> bool {
        use crate::controls::{deletion, insertion, max_length};
        self.sync_forms_around(element);
        // (Script may have focused it only now; a change event some other
        // control is owed waits for the end of the task.)
        let session = self.forms.session.as_ref();
        if self.doc.focused() == Some(element)
            && session.is_none_or(|s| s.element != element && !s.edited)
        {
            self.reconcile_focus();
        }
        if !self.is_editable_text(element) {
            return false;
        }
        let (value, sel) = self.text_state(element);
        let edit = match command {
            "historyUndo" => return self.step_history(element, false),
            "historyRedo" => return self.step_history(element, true),
            "deleteContentBackward" => deletion(&value, sel, true, false),
            "deleteContentForward" => deletion(&value, sel, false, false),
            _ => {
                let text = text.replace("\r\n", "\n");
                let text = match self.doc.element(element).is_some_and(|e| e.is("textarea")) {
                    true => text,
                    false => text.replace(['\r', '\n'], " "),
                };
                insertion(max_length(self, element), text)(&value, sel)
            }
        };
        let Some((range, text)) = edit else {
            return false;
        };
        self.apply_edit(element, range, &text, false);
        true
    }

    fn control_edits(&mut self, element: NodeId) -> [bool; 3] {
        self.sync_forms_around(element);
        let step = |redo| self.can_step_history(element, redo);
        match self.is_editable_text(element) {
            true => [true, step(false), step(true)],
            false => [false; 3],
        }
    }

    fn set_checked(&mut self, element: NodeId, checked: bool) {
        self.sync_forms_around(element);
        forms::set_checked(&mut self.doc, element, checked);
        self.sync_forms_flags();
        if let Some(select) = forms::option_select(&self.doc, element)
            && crate::boxes::is_base_select(&self.doc, select)
        {
            self.fit_select(select);
        }
    }

    fn selection(&mut self, element: NodeId) -> Option<TextSelection> {
        self.text_selection(element)
    }

    fn set_selection(&mut self, element: NodeId, selection: TextSelection) {
        if forms::is_text_control(&self.doc, element) {
            self.select_text(element, selection);
        }
    }

    fn pattern_misses(&mut self, element: NodeId) -> Vec<(String, String)> {
        if !self
            .doc
            .element(element)
            .is_some_and(|e| e.has_attr("pattern"))
        {
            return Vec::new();
        }
        self.sync_forms_around(element);
        let mut misses = Vec::new();
        forms::validity(&self.doc, element, &self.forms.patterns, &mut misses);
        misses.into_iter().map(|(_, p, v)| (p, v)).collect()
    }

    fn pattern_result(
        &mut self,
        element: NodeId,
        pattern: String,
        value: String,
        matches: Option<bool>,
    ) {
        self.forms.patterns.store(element, pattern, value, matches);
        self.sync_forms_flags();
    }

    fn validity(&mut self, element: NodeId) -> Validity {
        self.sync_forms_around(element);
        let mut misses = Vec::new();
        let validity = forms::validity(&self.doc, element, &self.forms.patterns, &mut misses);
        self.forms.pattern_misses.extend(misses);
        validity
    }

    fn set_custom_validity(&mut self, element: NodeId, message: &str) {
        self.custom_validity(element, message);
    }

    fn show_validation_message(&mut self, element: NodeId) {
        self.host_show_validation(element);
    }

    fn form_owner(&mut self, element: NodeId) -> Option<NodeId> {
        forms::form_owner(&self.doc, element)
    }

    fn form_elements(&mut self, form: NodeId) -> Vec<NodeId> {
        forms::form_elements(&self.doc, form)
    }

    fn form_entries(
        &mut self,
        form: NodeId,
        submitter: Option<NodeId>,
    ) -> Vec<(String, lumen_common::forms::EntryValue)> {
        self.sync_forms_pending();
        forms::entry_list(&self.doc, form, submitter, (0, 0))
    }

    fn selected_files(&mut self, element: NodeId) -> Vec<lumen_common::forms::SelectedFile> {
        forms::files(&self.doc, element).to_vec()
    }

    fn set_selected_files(
        &mut self,
        element: NodeId,
        files: Vec<lumen_common::forms::SelectedFile>,
    ) {
        if forms::kind(&self.doc, element) == Some(Kind::Input(InputType::File)) {
            forms::set_files(&mut self.doc, element, files);
            self.sync_control(element);
        }
    }

    fn open_file_chooser(&mut self, element: NodeId) -> bool {
        self.request_files(element)
    }

    fn open_picker(&mut self, element: NodeId) -> bool {
        if self.doc.element(element).is_some_and(|e| e.is("select")) {
            // (A list box shows its options already.)
            if !crate::forms::is_dropdown(&self.doc, element) {
                return false;
            }
            if crate::boxes::is_base_select(&self.doc, element) {
                self.set_base_picker(element, true);
                return true;
            }
            let popup = self.open_popup(element);
            let open = popup.is_some();
            if open {
                self.out.emit(EngineEvent::SelectPopup(popup));
            }
            return open;
        }
        DocState::open_picker(self, element)
    }

    fn drag_files(&self) -> Vec<lumen_common::forms::SelectedFile> {
        self.dropped
            .as_ref()
            .map_or_else(Vec::new, |d| d.files.clone())
    }

    fn drag_file_types(&self) -> Vec<String> {
        self.file_drag.as_ref().map_or_else(Vec::new, |d| {
            // (A folder is one of them, without a type.)
            let mut folders = HashSet::new();
            let types = d
                .files
                .iter()
                .filter_map(|f| match f.relative_path.split_once('/') {
                    None => Some(f.mime.clone()),
                    Some((folder, _)) => folders.insert(folder).then(String::new),
                });
            types.collect()
        })
    }

    fn drag_data(&self) -> Option<Arc<lumen_common::msg::DragData>> {
        if let Some(dropped) = &self.dropped {
            return dropped.data.clone();
        }
        let data = self.file_drag.as_ref()?.data.as_ref()?;
        Some(Arc::new(data.before_drop()))
    }

    fn set_drag_data(&mut self, data: lumen_common::msg::DragData) {
        self.drag_data = Some(Arc::new(data));
    }

    fn set_drag_image(&mut self, element: NodeId, hotspot: Point) {
        self.drag_image = Some((element, hotspot));
    }

    fn set_drag_operation(&mut self, operation: lumen_common::script::DragOperation) {
        self.drag_operation = operation;
    }

    fn takes_dropped_text(&mut self, element: NodeId) -> bool {
        self.text_drop_target(element).is_some()
    }

    fn submit_form(&mut self, form: NodeId, submitter: Option<NodeId>) {
        if self.forms.submitting == Some(form) {
            // `form.submit()` inside its own `submit` event: one submission,
            // after the event.
            self.forms.deferred_submit = true;
            return;
        }
        self.sync_forms_pending();
        self.submit_now(form, submitter, (0, 0));
    }

    fn reset_form(&mut self, form: NodeId) {
        self.reset_now(form);
    }

    fn clipboard_text(&self) -> Option<String> {
        self.forms.clipboard.clone()
    }

    fn event_text(&self) -> Option<String> {
        self.ime_text.clone()
    }

    fn composing(&self) -> bool {
        self.ime.is_some()
    }

    fn set_sheet_override(&mut self, owner: NodeId, css: &str) {
        let text = self.doc.text_content(owner);
        self.sheet_overrides.insert(owner, (text, css.to_owned()));
        self.sheets_dirty = true;
    }

    fn set_sheet_disabled(&mut self, owner: NodeId, disabled: bool) {
        let changed = if disabled {
            self.disabled_sheets.insert(owner)
        } else {
            self.disabled_sheets.remove(&owner)
        };
        if changed {
            self.flatten_sheets();
        }
    }

    fn set_constructed_sheet(&mut self, sheet: u32, css: &str) {
        if let Some(tools) = &self.inspector
            && let Ok(mut tools) = tools.try_borrow_mut()
        {
            tools.styles.constructed.insert(sheet, css.into());
        }
        let base = self.doc.base_url();
        let parsed = self.services.style.parse_stylesheet_quirks(
            css,
            &base,
            &[],
            self.doc.quirks_mode == lumen_common::dom::QuirksMode::Quirks,
        );
        self.constructed.insert(sheet, parsed);
        if sheet == REGISTERED_PROPERTIES_SHEET
            || self.adopted.values().any(|ids| ids.contains(&sheet))
        {
            self.flatten_sheets();
        }
    }

    fn drop_constructed_sheet(&mut self, sheet: u32) {
        self.constructed.remove(&sheet);
        for ids in self.adopted.values_mut() {
            ids.retain(|&id| id != sheet);
        }
        self.flatten_sheets();
    }

    fn set_adopted_sheets(&mut self, scope: NodeId, sheets: &[u32]) {
        if sheets.is_empty() {
            self.adopted.remove(&scope);
        } else {
            self.adopted.insert(scope, sheets.to_vec());
        }
        self.flatten_sheets();
    }

    fn frame_list(&mut self) -> Vec<lumen_common::script::FrameInfo> {
        let mut out = self.frame_bridge.list();
        let own = self.doc.origin();
        let sandbox = self
            .doc
            .security
            .as_ref()
            .map_or(Sandbox::NONE, |s| s.sandbox);
        // Frames whose runtime the engine has not created yet still have a
        // WindowProxy (`contentWindow` right after appendChild); synthesize
        // their entry from the element.
        for id in self.doc.frame_elements() {
            if out.iter().any(|f| f.element == id) {
                continue;
            }
            let Some(el) = self.doc.element(id) else {
                continue;
            };
            if el.namespace != Namespace::Html || !el.is_frame() {
                continue;
            }
            let srcdoc = el.has_attr("srcdoc");
            let src = el.attr("src").unwrap_or("").trim().to_owned();
            // `about:blank` (and a `javascript:` src, which leaves it)
            // inherits the parent's origin.
            let javascript = src
                .get(..11)
                .is_some_and(|s| s.eq_ignore_ascii_case("javascript:"));
            let (url, same_origin) = if srcdoc {
                (
                    Url::parse("about:srcdoc").unwrap_or_else(|_| self.doc.url.clone()),
                    true,
                )
            } else if src.is_empty() || src.starts_with("about:blank") || javascript {
                (
                    Url::parse("about:blank").unwrap_or_else(|_| self.doc.url.clone()),
                    true,
                )
            } else {
                let url = self
                    .doc
                    .resolve_url(&src)
                    .unwrap_or_else(|| self.doc.url.clone());
                (url.clone(), url.origin() == own)
            };
            let opaque = sandbox.contains(Sandbox::ORIGIN)
                || el
                    .attr("sandbox")
                    .is_some_and(|s| Sandbox::parse(s).contains(Sandbox::ORIGIN));
            let same_origin = same_origin && !opaque;
            out.push(lumen_common::script::FrameInfo {
                element: id,
                name: el.attr("name").unwrap_or("").to_owned(),
                origin: if opaque {
                    "null".to_owned()
                } else if same_origin {
                    own.ascii_serialization()
                } else {
                    url.origin().ascii_serialization()
                },
                url,
                same_origin,
                loaded: false,
                context: None,
            });
        }
        out
    }

    fn frame_starter(&self) -> Option<Rc<dyn Fn(NodeId, bool) -> bool>> {
        self.frame_starter.clone()
    }
}

impl Drop for DocState {
    /// The document's web fonts and canvas bitmaps go with it.
    fn drop(&mut self) {
        if self.doc.font_scope != FontScope::NONE {
            self.services.text.drop_font_scope(self.doc.font_scope);
        }
        for entry in self.canvases.drain() {
            self.services.canvas.release(entry.1.handle);
        }
    }
}

/// The used content-box size of `svg` in `layout` when it has no `viewBox`
/// (then its user units are CSS px and the markup carries the size).
fn unscaled_svg_size(doc: &Document, layout: &LayoutTree, svg: NodeId) -> Option<(f32, f32)> {
    if doc.element(svg)?.attr("viewBox").is_some() {
        return None;
    }
    content_size(layout.first_fragment_for(svg)?)
}

/// `f`'s content-box size before zooming, in 1/64 px steps; `None` when empty.
fn content_size(f: &lumen_common::layout::Fragment) -> Option<(f32, f32)> {
    let zoom = f.style.zoom();
    let snap = |v: f32| (v / zoom * 64.0).round() / 64.0;
    let w = snap(f.rect.width - f.border.left - f.border.right - f.padding.left - f.padding.right);
    let h = snap(f.rect.height - f.border.top - f.border.bottom - f.padding.top - f.padding.bottom);
    (w > 0.0 && h > 0.0).then_some((w, h))
}

/// What an inline `<svg>`'s current image was made from.
#[derive(Default)]
struct SvgEntry {
    /// The computed `color` it was serialized with.
    color: Color,
    /// The used content-box size written into the markup of a root without
    /// a `viewBox` (whose user units are CSS px); `None` with a `viewBox`
    /// or before its first layout.
    size: Option<(f32, f32)>,
    /// Markup hash (`svg_cache` key); `None` = not rendered (not displayed).
    key: Option<u64>,
    /// It copies `<use>` targets from elsewhere in the document.
    external_refs: bool,
    /// The images in it ([`svg::Markup::sources`]).
    sources: Vec<lumen_common::image::ImageRef>,
}

/// Constructed-sheet id the script engine keeps `CSS.registerProperty`
/// registrations in (as `@property` rules; constructed sheets count from
/// 1). It applies to the whole document after its adopted sheets, so a
/// registration wins over `@property` rules of the same name.
const REGISTERED_PROPERTIES_SHEET: u32 = 0;

/// The cascade's sheet lists from `sources` (tree order) plus each scope's
/// adopted sheets (`adopted`): the document's author sheets, and per shadow
/// root (by id) that has any, its own list. Disconnected roots are included
/// too: a component may adopt its sheets before it is inserted, and the
/// list must already be current when its subtree is first styled.
pub(crate) fn cascade_sheets(
    doc: &Document,
    sources: &[SheetSource],
    disabled: &HashSet<NodeId>,
    adopted: impl Fn(NodeId) -> Vec<Arc<dyn Stylesheet>>,
) -> (Vec<Arc<dyn Stylesheet>>, Vec<ScopedSheets>) {
    let list = |scope: NodeId| -> Vec<Arc<dyn Stylesheet>> {
        sources
            .iter()
            .filter(|s| s.scope == scope && !disabled.contains(&s.element))
            .flat_map(|s| s.sheets.iter().cloned())
            .chain(adopted(scope))
            .collect()
    };
    let sheets = list(NodeId::ROOT);
    let mut scoped: Vec<ScopedSheets> = Vec::new();
    if doc.has_shadow_roots() {
        let mut roots: Vec<NodeId> = doc.shadow_roots().map(|(_, root)| root).collect();
        roots.sort();
        for scope in roots {
            let sheets = list(scope);
            if !sheets.is_empty() {
                scoped.push(ScopedSheets { scope, sheets });
            }
        }
    }
    (sheets, scoped)
}

/// Identity of an `@font-face` rule (equal rules in two sheets fetch once).
fn face_key(face: &FontFace) -> u64 {
    let mut hasher = DefaultHasher::new();
    face.family.hash(&mut hasher);
    for source in face.sources.iter() {
        match source {
            FontSource::Local(name) => name.hash(&mut hasher),
            FontSource::Url { url, .. } => url.as_str().hash(&mut hasher),
        }
    }
    face.unicode_range.hash(&mut hasher);
    format!("{:?}{:?}{:?}", face.weight, face.style, face.overrides).hash(&mut hasher);
    hasher.finish()
}

/// Whether font matching prefers `face` for some request of its family over
/// (or as much as) every one of `others`, so that it draws text.
fn font_matters(
    face: &FontFace,
    others: &[&FontFace],
    used: &HashMap<String, Vec<(FontStyle, FontWeight)>>,
) -> bool {
    let family = face.family.to_lowercase();
    let Some(requests) = used.get(&family) else {
        return false;
    };
    requests.iter().any(|&(style, weight)| {
        let Some(own) = face.rank(style, weight) else {
            return true;
        };
        // A face whose weights are not known yet decides nothing.
        !others
            .iter()
            .filter(|f| f.family.to_lowercase() == family)
            .filter_map(|f| f.rank(style, weight))
            .any(|rank| rank < own)
    })
}

/// For each face, whether its `unicode-range` covers some character of the
/// document's text (light DOM and shadow trees). One pass over the text,
/// only when some face has a range.
fn faces_covering(doc: &Document, faces: &[(u64, &FontFace)]) -> Vec<bool> {
    let mut covered: Vec<bool> = faces
        .iter()
        .map(|(_, f)| f.unicode_range.is_empty())
        .collect();
    if covered.iter().all(|&c| c) {
        return covered;
    }
    let mut ascii = [false; 128];
    let mut other: HashSet<char> = HashSet::new();
    let roots = std::iter::once(NodeId::ROOT).chain(
        doc.shadow_roots()
            .map(|(_, root)| root)
            .filter(|&root| doc.is_connected(root)),
    );
    for root in roots {
        for id in doc.descendants(root) {
            for c in doc.text(id).unwrap_or_default().chars() {
                match ascii.get_mut(c as usize) {
                    Some(seen) => *seen = true,
                    None => {
                        other.insert(c);
                    }
                }
            }
        }
    }
    let chars = (0u8..128)
        .filter(|&b| ascii[usize::from(b)])
        .map(char::from)
        .chain(other);
    for c in chars {
        for (i, (_, face)) in faces.iter().enumerate() {
            covered[i] |= face.covers(c);
        }
    }
    covered
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Append `log` to `into`, collapsing to "overflowed" past the bound.
fn merge_log(into: &mut ChangeLog, log: ChangeLog) {
    if into.overflowed {
        return;
    }
    if log.overflowed || into.changes.len() + log.changes.len() > MAX_TRACKED_CHANGES {
        into.changes = Vec::new();
        into.overflowed = true;
    } else {
        into.changes.extend(log.changes);
    }
}

/// Point fragments at the successors of styles that changed without
/// moving their boxes, and note what paints differently. Text fragments
/// share their parent's `Arc`, so they follow too. Anonymous boxes keep
/// their (inherited, unpainted) style. Returns the nodes that paint
/// differently, whether something else must be painted afresh too, and the
/// elements whose box has a style that layout made from theirs (tables):
/// they are laid out again.
fn refresh_fragments(
    layout: &mut LayoutTree,
    doc: &Document,
    changes: &[StyleChange],
    styles: &StyleMap,
) -> (Vec<Repaint>, bool, Vec<NodeId>) {
    // Keyed by `(element, old style pointer)`: many elements share one
    // computed style `Arc` (identical list items), and a restyle changes
    // only some of them (`:hover`).
    /// The new style and, if it paints differently: whether the stacking
    /// changed, and whether only the own box and text do.
    type Successor = (Arc<ComputedStyle>, Option<(bool, bool)>);
    let mut remap: HashMap<(NodeId, usize), Successor> = HashMap::new();
    let mut everywhere = false;
    // One bit per node index: has an entry.
    let mut owners = vec![0u64; doc.len() / 64 + 1];
    for c in changes {
        let new = match c.pseudo {
            None => styles.get(c.node),
            Some(which) => styles.pseudo(c.node, which),
        };
        let (Some(old), Some(new)) = (&c.old, new) else {
            continue;
        };
        if c.damage == StyleDamage::Relayout {
            continue;
        }
        if c.damage != StyleDamage::None
            && (old.mix_blend_mode != new.mix_blend_mode
                || !matches!(
                    c.pseudo,
                    None | Some(
                        PseudoElement::Before | PseudoElement::After | PseudoElement::Marker
                    )
                ))
        {
            // Blending isolates an ancestor's painting; the other
            // pseudo-elements style parts without fragments of their own.
            everywhere = true;
        }
        let restacked = stacks(old) != stacks(new);
        let own = paints_itself_only(old, new);
        remap.insert(
            (c.node, Arc::as_ptr(old) as usize),
            (
                new.clone(),
                (c.damage != StyleDamage::None).then_some((restacked, own)),
            ),
        );
        owners[c.node.index() / 64] |= 1 << (c.node.index() % 64);
    }
    // The symbols of list markers are boxes in the color of the marker's
    // style: `(old, new)`, by list item.
    let mut symbols: HashMap<NodeId, (Color, Color)> = HashMap::new();
    for c in changes {
        let (new, marker) = match c.pseudo {
            None => (styles.get(c.node), false),
            Some(PseudoElement::Marker) => (styles.pseudo(c.node, PseudoElement::Marker), true),
            _ => continue,
        };
        let (Some(old), Some(new)) = (&c.old, new) else {
            continue;
        };
        let item = marker
            || new.display == Display::ListItem
                && styles.pseudo(c.node, PseudoElement::Marker).is_none();
        if item && c.damage != StyleDamage::Relayout && old.color != new.color {
            symbols.insert(c.node, (old.color, new.color));
        }
    }
    let mut painted: Vec<Repaint> = Vec::new();
    if remap.is_empty() {
        return (painted, everywhere, Vec::new());
    }
    let mut matched: HashSet<NodeId> = HashSet::new();
    let mut derived: Vec<NodeId> = Vec::new();
    for fragment in &mut layout.fragments {
        // A fragment's style is its element's; a text fragment's is its
        // parent element's. Generated content and list rows carry the
        // originating element in `node` as well.
        let Some(node) = fragment.node else {
            continue;
        };
        let Some(id) = doc.element(node).map(|_| node).or_else(|| {
            doc.node(node)
                .parent()
                .filter(|&p| doc.element(p).is_some())
        }) else {
            continue;
        };
        if owners[id.index() / 64] >> (id.index() % 64) & 1 == 0 {
            continue;
        }
        if let Some((style, paint)) = remap.get(&(id, Arc::as_ptr(&fragment.style) as usize)) {
            fragment.style = style.clone();
            matched.insert(id);
            if let Some((restacked, own)) = *paint {
                let text = matches!(fragment.kind, FragmentKind::Text(_));
                painted.push(Repaint {
                    node,
                    restacked: restacked && !text,
                    own,
                });
            }
        } else if let Some(&(old, new)) = symbols.get(&id)
            && matches!(fragment.kind, FragmentKind::Box)
            && ![PseudoElement::Before, PseudoElement::After]
                .into_iter()
                .filter_map(|p| styles.pseudo(id, p))
                .any(|s| Arc::ptr_eq(s, &fragment.style))
        {
            let mut style = (*fragment.style).clone();
            if style.background_color == old {
                style.background_color = new;
            }
            style.border_color = style.border_color.map(|c| if c == old { new } else { c });
            style.color = new;
            fragment.style = Arc::new(style);
            painted.push(Repaint {
                node,
                restacked: false,
                own: false,
            });
        } else if node == id && !matched.contains(&id) && matches!(fragment.kind, FragmentKind::Box)
        {
            derived.push(id);
        }
    }
    let changed = |id: &NodeId| {
        let own = changes.iter().find(|c| c.node == *id && c.pseudo.is_none());
        own.is_some_and(|c| !matches!(c.damage, StyleDamage::None | StyleDamage::Relayout))
    };
    derived.retain(|id| !matched.contains(id) && changed(id));
    derived.dedup();
    (painted, everywhere, derived)
}

/// `node` is a form control whose text or parts layout makes from its
/// value, not from child elements.
fn draws_its_content(doc: &Document, node: NodeId) -> bool {
    matches!(
        forms::kind(doc, node),
        Some(
            Kind::Input(_)
                | Kind::Textarea
                | Kind::Select
                | Kind::OptionEl
                | Kind::Optgroup
                | Kind::Progress
        )
    )
}

/// The styles differ in how the text and parts inside a control paint.
fn content_paint_differs(old: Option<&ComputedStyle>, new: Option<&Arc<ComputedStyle>>) -> bool {
    let (Some(old), Some(new)) = (old, new) else {
        return false;
    };
    old.color != new.color
        || old.text_fill_color != new.text_fill_color
        || old.text_shadow != new.text_shadow
        || old.visibility != new.visibility
        || old.decorations != new.decorations
        || old.color_scheme != new.color_scheme
        || old.accent_color != new.accent_color
}

/// The styles differ only in the colors, shadows and outline the element's
/// own boxes and text paint with.
fn paints_itself_only(old: &ComputedStyle, new: &ComputedStyle) -> bool {
    let mut t = new.clone();
    t.color = old.color;
    t.text_fill_color = old.text_fill_color;
    t.background_color = old.background_color;
    t.border_color = old.border_color;
    t.outline_color = old.outline_color;
    t.outline_style = old.outline_style;
    t.outline_width = old.outline_width;
    t.outline_offset = old.outline_offset;
    t.text_decoration_color = old.text_decoration_color;
    t.box_shadow.clone_from(&old.box_shadow);
    t.text_shadow.clone_from(&old.text_shadow);
    t.decorations.clone_from(&old.decorations);
    t.caret_color = old.caret_color;
    t.texts.clone_from(&old.texts);
    t == *old
}

/// The style makes its box a stacking context (apart from properties that
/// layout depends on).
fn stacks(s: &ComputedStyle) -> bool {
    s.opacity < 1.0
        || !s.mask_image.is_none()
        || s.transform.is_some()
        || s.space.is_some()
        || !s.filter.is_empty()
        || s.clip_path.is_some()
        || s.isolate
}

/// Whether a style change needs [`DocState::check_css_images`].
fn css_images_differ(old: Option<&ComputedStyle>, new: Option<&ComputedStyle>) -> bool {
    let any = |s: Option<&ComputedStyle>| s.is_some_and(|s| s.css_image_urls().next().is_some());
    match (old, new) {
        (Some(o), Some(n)) => {
            !o.css_image_urls().eq(n.css_image_urls())
                || o.content_image() != n.content_image()
                || (o.is_displayed() != n.is_displayed() && any(new))
        }
        _ => any(old) || any(new),
    }
}

/// After a restyle: the `relayout_subtrees` roots covering every connected
/// element whose computed style changed in a way layout depends on (its
/// parent: the element's own box may change) or whose pseudo-element styles
/// did (the element); and the changed elements themselves. Removed nodes are
/// not looked at: the removal itself invalidated their parent.
fn style_roots(
    doc: &Document,
    changes: &[StyleChange],
    new: &StyleMap,
) -> (Vec<NodeId>, Vec<NodeId>) {
    let mut changed: HashSet<NodeId> = HashSet::new();
    let mut touched = Vec::new();
    for c in changes {
        let id = c.node;
        if doc.element(id).is_none() {
            continue;
        }
        if c.pseudo.is_none() && c.old.is_none() {
            // Hidden and shown again since the last layout, it may have
            // another style than its fragments.
            touched.push(id);
        }
        if c.damage != StyleDamage::Relayout {
            continue;
        }
        let own = c.pseudo.is_none();
        if !doc.is_connected(id) {
            continue;
        }
        // No box before or after (a new `<script>`, content of a hidden
        // container): nothing to lay out. Form controls read their
        // undisplayed options.
        let boxless = |s: Option<&Arc<ComputedStyle>>| s.is_none_or(|s| s.display == Display::None);
        let before = if own { c.old.as_ref() } else { new.get(id) };
        if boxless(before)
            && boxless(new.get(id))
            && !std::iter::once(id).chain(doc.ancestors(id)).any(|a| {
                doc.element(a).is_some_and(|e| {
                    e.namespace == Namespace::Html
                        && matches!(
                            e.name.as_str(),
                            "select" | "datalist" | "optgroup" | "option" | "textarea"
                        )
                })
            })
        {
            continue;
        }
        touched.push(id);
        let around = doc.node(id).parent().filter(|_| own);
        let around = around.map(|p| doc.shadow_host(p).unwrap_or(p));
        changed.insert(around.filter(|&p| doc.element(p).is_some()).unwrap_or(id));
    }
    // A re-rendered subtree changes many nested elements: keep the outermost.
    let mut roots: Vec<NodeId> = changed
        .iter()
        .copied()
        .filter(|&r| !doc.ancestors(r).any(|a| changed.contains(&a)))
        .collect();
    if roots.len() > MAX_DIRTY_SUBTREES {
        roots = doc.document_element().into_iter().collect();
    }
    roots.sort();
    (roots, touched)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_common::fakes::DocBuilder;
    use lumen_common::geom::EdgeSizes;
    use lumen_common::layout::{Fragment, FragmentKind};

    fn frag(node: NodeId, style: &Arc<ComputedStyle>) -> Fragment {
        Fragment {
            node: Some(node),
            style: style.clone(),
            rect: Rect::new(0.0, 0.0, 100.0, 20.0),
            border: EdgeSizes::ZERO,
            padding: EdgeSizes::ZERO,
            kind: FragmentKind::Box,
            margin: EdgeSizes::ZERO,
            sub: [0; 4],
            children: Vec::new(),
        }
    }

    /// Only the faces CSS font matching picks for the weights and styles in
    /// use are fetched, and only they change the layout when they arrive.
    #[test]
    fn only_matching_font_faces_matter() {
        let face = |family: &str, weight: Option<u16>, style| FontFace {
            family: family.into(),
            sources: Vec::new().into(),
            weight: weight.map(|w| (FontWeight(w), FontWeight(w))),
            style,
            unicode_range: Vec::new().into(),
            display: Default::default(),
            overrides: Default::default(),
            settings: None,
            order: 0,
        };
        let (normal, italic) = (FontStyle::Normal, FontStyle::Italic);
        let faces: Vec<FontFace> = [300, 400, 700, 800]
            .into_iter()
            .map(|w| face("Reith", Some(w), normal))
            .chain([face("Reith", Some(400), italic)])
            .collect();
        let all: Vec<&FontFace> = faces.iter().collect();
        let used = |requests: &[(FontStyle, u16)]| {
            HashMap::from([(
                "reith".to_owned(),
                requests.iter().map(|&(s, w)| (s, FontWeight(w))).collect(),
            )])
        };
        let picked = |requests: &[(FontStyle, u16)]| -> Vec<usize> {
            let used = used(requests);
            (0..faces.len())
                .filter(|&i| font_matters(&faces[i], &all, &used))
                .collect()
        };
        assert_eq!(picked(&[(normal, 400)]), [1]);
        assert_eq!(picked(&[(normal, 500), (normal, 600)]), [1, 2]);
        assert_eq!(picked(&[(normal, 900), (italic, 700)]), [3, 4]);
        // Nothing better has arrived yet: it stands in.
        let used = used(&[(normal, 400)]);
        assert!(font_matters(&faces[0], &[], &used));
        assert!(font_matters(&faces[0], &all[2..3], &used));
        assert!(!font_matters(&faces[0], &all[1..3], &used));
        // Weights unknown until loaded; another family.
        assert!(font_matters(&face("reith", None, normal), &all, &used));
        assert!(!font_matters(&face("Other", Some(400), normal), &[], &used));
    }

    /// A repaint restyle changes one element of a group that shares one
    /// computed style (`:hover` on identical list items): only that element's
    /// fragments may take the new style, never its siblings'.
    #[test]
    fn repaint_restyle_keeps_a_shared_style_on_unchanged_siblings() {
        let doc = DocBuilder::new("https://e.test/")
            .open("html", &[])
            .open("body", &[])
            .open("a", &[("id", "a1")])
            .text("one")
            .close()
            .open("a", &[("id", "a2")])
            .text("two")
            .close()
            .open("a", &[("id", "a3")])
            .text("three")
            .close()
            .close()
            .close()
            .finish();
        let a1 = doc.element_by_id("a1").unwrap();
        let a2 = doc.element_by_id("a2").unwrap();
        let a3 = doc.element_by_id("a3").unwrap();
        let shared = Arc::new(ComputedStyle::default());
        let hovered = Arc::new(ComputedStyle::default());
        let pshared = Arc::new(ComputedStyle::default());
        let pnew = Arc::new(ComputedStyle::default());
        let mut old = StyleMap::new(doc.len());
        for a in [a1, a2, a3] {
            old.set(a, shared.clone());
            old.set_pseudo(a, PseudoElement::Marker, pshared.clone());
        }
        let mut new = old.clone();
        new.record_changes();
        new.replace(a2, hovered.clone(), StyleDamage::Repaint);
        new.replace_pseudo(
            a2,
            PseudoElement::Marker,
            pnew.clone(),
            StyleDamage::Repaint,
        );
        let changes = new.take_changes().expect("recorded");

        let mut layout = LayoutTree::default();
        for a in [a1, a2, a3] {
            layout.fragments.push(frag(a, &shared));
            layout
                .fragments
                .push(frag(doc.children(a).next().unwrap(), &shared));
            layout.fragments.push(frag(a, &pshared));
        }
        let (painted, everywhere, _) = refresh_fragments(&mut layout, &doc, &changes, &new);
        let text = doc.children(a2).next();
        assert!(!everywhere);
        assert!(painted.iter().all(|p| p.node == a2 || Some(p.node) == text));

        let style = |node: NodeId, pat: &Arc<ComputedStyle>| {
            layout
                .fragments
                .iter()
                .filter(|f| f.node == Some(node) && Arc::ptr_eq(&f.style, pat))
                .count()
        };
        // The hovered element and its text take the new style...
        assert_eq!(style(a2, &hovered), 1, "hovered box");
        assert_eq!(
            style(doc.children(a2).next().unwrap(), &hovered),
            1,
            "hovered text"
        );
        assert_eq!(style(a2, &pnew), 1, "hovered marker");
        // ...and every sibling keeps the one it had.
        for a in [a1, a3] {
            assert_eq!(style(a, &shared), 1, "sibling box");
            assert_eq!(style(a, &pshared), 1, "sibling marker");
            assert_eq!(style(a, &hovered) + style(a, &pnew), 0, "no leak");
        }
    }
}
