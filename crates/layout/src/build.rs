//! Box tree construction from `Document` + `StyleMap`.
//!
//! * `display: none` subtrees generate nothing; `display: contents` elements
//!   are replaced by their children.
//! * Block containers with only inline-level content become inline
//!   formatting contexts; mixed content gets anonymous block wrappers, and
//!   block-level boxes inside inline elements split those elements.
//! * Flex/grid children are blockified; runs of text become anonymous items.
//! * Floats and absolutely positioned boxes are blockified.
//! * Pseudo-elements: `::before`/`::after` boxes as first/last children,
//!   `::marker` replacing the default marker, `::first-line` restyling the
//!   first formatted line, `::first-letter` boxes; counters and quotes are
//!   resolved in tree order (`generated`).
//! * Tables: wrapper + grid boxes with anonymous table objects, the slot
//!   grid (`colspan`/`rowspan`) and collapsed borders (`table`).

use std::collections::HashSet;
use std::sync::Arc;

use crate::turn::{Turned, TurnedStyles};
use lumen_common::dom::{
    Document, ElementData, ElementState, Namespace, NodeData, NodeId as DomId,
};
use lumen_common::embed::Embedded;
use lumen_common::flow::WritingMode;
use lumen_common::forms::InputType;
use lumen_common::geom::Edges;
use lumen_common::image::DecodedImage;
use lumen_common::layout::{BarFill, CssImageMap, ImageMap};
use lumen_common::media::VideoMap;
use lumen_common::style::{
    Appearance, BorderCollapse, BorderImageSource, BorderStyle, BoxSizing, CalcLength, Color,
    ComputedStyle, Content, CornerRadius, Direction, Display, Float, GradientLayer, LayerGeometry,
    LengthPercentage, LengthPercentageAuto, LineHeight, ListStylePosition, ListStyleType, Overflow,
    Position, PseudoElement, StyleMap, TableLayout, TextAlign, TextBoxTrim, WhiteSpace,
};
use lumen_common::text::{FontDescriptor, FontMetrics, ShapedText, TextSystem};
use taffy::NodeId;

use crate::anchor::Named;
use crate::control::{self, AvgCharCache, ControlKind};
use crate::convert::{self, Conv, Inner, Role};
use crate::fallback::{self, Fallback};
use crate::generated::{Generated, marker_text};
use crate::inline_build::{RunBuilder, first_letter_range};
use crate::keep::{Keeper, Kept, Outside, flags};
use crate::subtree;
use crate::table::{self, CellInfo, RowInfo, TableData};
use lumen_common::media::ControlsBar;

use crate::tree::{BoxKind, BoxNode, BoxStyle, BoxTree, Marker, Replaced};

/// How the parent lays out the box being built.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ParentKind {
    /// A block container (block or inline formatting context), or the root.
    Flow,
    /// A flex or grid container (or a table part).
    Item,
}

/// A pending `::first-line`/`::first-letter` that the next formatted line
/// (in the same flow) consumes. `token` identifies the block that set it.
#[derive(Clone)]
struct Pending {
    token: u32,
    element: DomId,
    style: Arc<ComputedStyle>,
}

/// A computed style, what it was converted for and what came of it.
type Converted = (Arc<ComputedStyle>, (Inner, bool, bool), BoxStyle);

/// How many converted styles a [`Builder`] remembers.
const RECENT: usize = 61;

pub(crate) struct Builder<'a> {
    doc: &'a Document,
    styles: &'a StyleMap,
    text: &'a dyn TextSystem,
    images: &'a ImageMap,
    css_images: Option<&'a CssImageMap>,
    videos: &'a VideoMap,
    pub tree: BoxTree,
    counters: Generated,
    /// The next box to build with this element is its fieldset's legend.
    legend: Option<DomId>,
    first_line: Option<Pending>,
    first_letter: Option<Pending>,
    next_token: u32,
    /// How far an `initial-letter` rises above the first line of its block.
    raised: f32,
    /// Average character widths for control sizing (this layout only).
    avg: AvgCharCache,
    /// The writing mode the tree is laid out in: `styles` are turned from
    /// it to horizontal text ([`crate::turn`]).
    mode: WritingMode,
    /// The styles as computed.
    physical: &'a StyleMap,
    viewport: lumen_common::geom::Size,
    /// Top-layer elements in top-layer order: their boxes are children of
    /// the root box, not of their parent's (CSS Positioned Layout 4 §3), so
    /// positioned, transformed or clipping ancestors do not affect them.
    hoisted: Vec<DomId>,
    /// The boxes of the layout before that can stay ([`crate::keep`]).
    keep: Option<&'a Keeper<'a>>,
    /// The `<details>` whose contents are wanted though it is closed.
    opened: Option<DomId>,
    /// The element whose box is wanted: built in any case.
    wanted: Option<DomId>,
    /// The last converted styles, by address.
    recent: Vec<Option<Converted>>,
    /// Quotes start again in the box being built.
    quotes_restart: bool,
    /// Elements whose place among others decides margins in them
    /// ([`Self::quirky_margin`]).
    edged: HashSet<DomId>,
}

/// Children being collected for a block container.
struct Flow<'t> {
    container: Arc<ComputedStyle>,
    blocks: Vec<NodeId>,
    run: Option<RunBuilder<'t>>,
    /// Inline elements currently open (outermost first), for re-opening after a split.
    open: Vec<(DomId, Arc<ComputedStyle>)>,
    /// Inherited style for anonymous wrappers (created lazily).
    anon: Option<Arc<ComputedStyle>>,
}

/// Borders and padding above and below a box (percentages count as none).
fn vertical_edges(style: &ComputedStyle) -> f32 {
    style.padding.top.resolve(0.0)
        + style.padding.bottom.resolve(0.0)
        + style.border_width.top
        + style.border_width.bottom
}

/// Open popovers and open `<dialog>`s are painted in the top layer.
fn is_top_layer(doc: &Document, id: DomId, e: &ElementData) -> bool {
    if doc.leaves_top_layer(id) {
        return true;
    }
    if e.namespace == Namespace::Html
        && e.name == "dialog"
        && e.attr("open").is_some()
        && doc.element_state(id).contains(ElementState::MODAL)
    {
        return true;
    }
    if doc.element_state(id).contains(ElementState::FULLSCREEN) {
        // (The root element fills the viewport where it is.)
        return doc.document_element() != Some(id);
    }
    e.attr("popover").is_some() && doc.element_state(id).contains(ElementState::POPOVER_OPEN)
}

/// From where to where the glyphs of `text` have ink.
fn ink_span(
    system: &dyn TextSystem,
    text: &lumen_common::text::ShapedText,
    size: f32,
) -> Option<(f32, f32)> {
    let mut span: Option<(f32, f32)> = None;
    let mut pen = 0.0;
    for g in &text.glyphs {
        let outline = system.glyph_outline(g.font, g.glyph_id)?;
        let scale = size / outline.units_per_em.max(1.0);
        for &(x, _) in &outline.points {
            let x = pen + g.x_offset + x * scale;
            span = Some(span.map_or((x, x), |(a, b)| (a.min(x), b.max(x))));
        }
        pen += g.x_advance;
    }
    span
}

fn is_out_of_flow(style: &ComputedStyle) -> bool {
    matches!(style.position, Position::Absolute | Position::Fixed) || style.float != Float::None
}

/// Whether `id` is a part of a table (a replaced element never is: it stays
/// the block it would be alone, as in Chrome).
fn is_table_part(doc: &Document, id: DomId, display: Display) -> bool {
    matches!(
        display,
        Display::TableRowGroup | Display::TableRow | Display::TableCell | Display::TableCaption
    ) && !doc.is_replaced(id)
}

fn is_whitespace(t: &str) -> bool {
    t.chars().all(|c| c.is_ascii_whitespace())
}

/// Parse an HTML dimension attribute (`"120"`, `"50%"`, `"80px"`).
fn parse_dimension(v: &str) -> Option<taffy::Dimension> {
    let v = v.trim();
    let end = v
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(v.len());
    let n: f32 = v[..end].parse().ok()?;
    if !n.is_finite() || n < 0.0 {
        return None;
    }
    Some(if v[end..].starts_with('%') {
        taffy::Dimension::percent(n / 100.0)
    } else {
        taffy::Dimension::length(n)
    })
}

/// A non-negative integer attribute (`colspan`, `rowspan`, `span`).
fn attr_int(e: &ElementData, name: &str) -> Option<u32> {
    let v = e.attr(name)?.trim();
    let end = v.find(|c: char| !c.is_ascii_digit()).unwrap_or(v.len());
    v[..end].parse().ok()
}

/// The `viewBox` aspect ratio (width / height) of an `<svg>` element.
fn view_box_ratio(e: &ElementData) -> Option<f32> {
    let mut nums = e
        .attr("viewBox")?
        .split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .skip(2)
        .map(|s| s.parse::<f32>().ok());
    let (w, h) = (nums.next()??, nums.next()??);
    (w > 0.0 && h > 0.0 && w.is_finite() && h.is_finite()).then_some(w / h)
}

/// An SVG length attribute (`24`, `1.5em`, `2rem`, `12pt`, `50%`): outer
/// `<svg>` `width`/`height` are presentation attributes taking CSS lengths
/// (icon sets use `1em`). `font`/`root_font` resolve `em`/`ex`/`rem`;
/// unknown units → `None`. `Err(p)` is a percentage `p` (0–1).
fn svg_length(v: &str, font: f32, root_font: f32) -> Option<Result<f32, f32>> {
    let v = v.trim();
    let end = v
        .find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '+'))
        .unwrap_or(v.len());
    let n: f32 = v[..end].parse().ok()?;
    if !n.is_finite() || n < 0.0 {
        return None;
    }
    let unit = v[end..].trim().to_ascii_lowercase();
    let scale = match unit.as_str() {
        "%" => return Some(Err(n / 100.0)),
        "" | "px" => 1.0,
        "em" => font,
        "ex" | "ch" => font / 2.0,
        "rem" => root_font,
        "pt" => 4.0 / 3.0,
        "pc" => 16.0,
        "in" => 96.0,
        "cm" => 96.0 / 2.54,
        "mm" => 96.0 / 25.4,
        "q" => 96.0 / 101.6,
        _ => return None,
    };
    Some(Ok(n * scale))
}

/// The ratio that the `width` and `height` attributes of a picture or film
/// give until it is in: HTML maps them to `aspect-ratio: auto w / h`.
fn stated_ratio(e: &ElementData) -> Option<f32> {
    let side = |name: &str| {
        let side = e.attr(name)?.trim().parse::<f32>().ok();
        side.filter(|side| *side > 0.0)
    };
    Some(side("width")? / side("height")?)
}

/// An outer `<svg>`'s replaced box (SVG 2 §8.2 / CSS 2.2 §10.3.2): the
/// natural size from absolute `width`/`height` attributes, the missing one
/// from the `viewBox` ratio; with only a `viewBox` it has just a ratio (it
/// fills the available width); with neither, 300×150. `image` is the
/// subtree serialized and decoded by the page (keyed by the element).
fn svg_replaced(
    e: &ElementData,
    image: Option<lumen_common::image::ImageRef>,
    font: f32,
    root_font: f32,
) -> Replaced {
    let ratio = view_box_ratio(e);
    let px = |name: &str| svg_length(e.attr(name)?, font, root_font)?.ok();
    let (w, h) = (px("width"), px("height"));
    let natural = match (w, h, ratio) {
        (Some(w), Some(h), _) => Some((w, h)),
        (Some(w), None, Some(r)) => Some((w, w / r)),
        (None, Some(h), Some(r)) => Some((h * r, h)),
        (None, None, Some(_)) => None,
        (w, h, None) => Some((w.unwrap_or(300.0), h.unwrap_or(150.0))),
    };
    // (The size of one without a `viewBox` is no ratio, unless it is whole.)
    let ratio = ratio.or((w.is_none() || h.is_none()).then_some(0.0));
    Replaced {
        image,
        natural,
        ratio,
        video: None,
        controls: ControlsBar::None,
    }
}

/// `<canvas>` intrinsic size: `width`/`height` content attributes parsed as
/// non-negative integers (default 300×150), capped to the browser maximum
/// dimension (the bitmap itself is capped by the canvas store).
fn canvas_dim(e: &ElementData, name: &str, default: f32) -> f32 {
    let Some(raw) = e.attr(name) else {
        return default;
    };
    let raw = raw.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let mut value: u64 = 0;
    let mut digits = 0;
    for b in raw.bytes() {
        if !b.is_ascii_digit() {
            break;
        }
        value = value.saturating_mul(10).saturating_add(u64::from(b - b'0'));
        digits += 1;
        if digits > 12 {
            break;
        }
    }
    if digits == 0 {
        default
    } else {
        value.min(65535) as f32
    }
}

/// An anonymous box style inheriting from `parent` with `display`.
/// Whether `display` is `value`, one the layout has no own type for.
fn is_display(style: &ComputedStyle, value: &str) -> bool {
    style
        .property_text("display")
        .is_some_and(|d| &**d == value)
}

fn anon_style(parent: &ComputedStyle, display: Display) -> Arc<ComputedStyle> {
    let mut s = ComputedStyle::inherit_from(parent);
    s.display = display;
    Arc::new(s)
}

/// A list item's marker in its first line.
enum InsideMarker {
    Text(String, Arc<ComputedStyle>),
    Image(NodeId),
}

impl InsideMarker {
    /// Begin the line of the list item `id` with it.
    fn start(self, id: DomId, run: &mut RunBuilder<'_>) {
        match self {
            InsideMarker::Text(text, style) => {
                run.open_box(id, &style, true);
                run.push_generated(id, &text, &style);
                run.close_box();
            }
            InsideMarker::Image(node) => run.push_atomic(node),
        }
    }
}

/// A row group / row under construction.
struct GroupB {
    node: NodeId,
    /// 0 = header, 1 = body, 2 = footer.
    kind: u8,
    rows: Vec<RowB>,
}

struct RowB {
    node: NodeId,
    height: LengthPercentageAuto,
    /// `(cell, colspan, rowspan)`; rowspan 0 = to the end of the group.
    cells: Vec<(NodeId, u32, u32)>,
}

/// The node [`Builder::build_overlay`] lays out apart from the document.
const VIEW_TRANSITION: &str = "::view-transition";

impl<'a> Builder<'a> {
    /// The run's inline content, marked for the quirks-mode line height
    /// rules of the document.
    fn finish_run(&self, run: RunBuilder<'_>) -> crate::inline::InlineContent {
        let list_item = run.container().display == Display::ListItem;
        let mut content = run.finish();
        content.list_item = list_item;
        // (Limited quirks mode is this quirk.)
        content.quirks = self.doc.quirks_mode != lumen_common::dom::QuirksMode::NoQuirks;
        content
    }

    pub fn new(
        doc: &'a Document,
        styles: &'a StyleMap,
        text: &'a dyn TextSystem,
        images: &'a ImageMap,
        css_images: Option<&'a CssImageMap>,
        videos: &'a VideoMap,
        viewport: lumen_common::geom::Size,
    ) -> Builder<'a> {
        Builder {
            doc,
            styles,
            text,
            images,
            css_images,
            videos,
            tree: BoxTree::default(),
            counters: Generated::default(),
            legend: None,
            first_line: None,
            first_letter: None,
            next_token: 0,
            raised: 0.0,
            avg: AvgCharCache::default(),
            mode: WritingMode::HorizontalTb,
            physical: styles,
            viewport,
            hoisted: Vec::new(),
            keep: None,
            opened: None,
            wanted: None,
            recent: Vec::new(),
            quotes_restart: false,
            edged: HashSet::new(),
        }
    }

    /// Keep the boxes `keeper` has instead of building them.
    pub fn keep_with(&mut self, keeper: Option<&'a Keeper<'a>>) {
        self.keep = keeper;
        self.tree.recorded = keeper.map(|k| k.memo.calls.clone());
    }

    /// The box of `id` is the one of the layout before: a leaf in its
    /// place, with the style `ts` its parent lays it out by.
    fn keep_box(
        &mut self,
        id: DomId,
        style: &Arc<ComputedStyle>,
        parent: ParentKind,
        ordinal: Option<i32>,
        ts: &BoxStyle,
    ) -> Option<NodeId> {
        let record = self.keep?.record(id)?;
        let mut like = if parent == ParentKind::Item {
            flags::ITEM
        } else {
            0
        };
        if self.quotes_restart {
            like |= flags::CANDIDATE;
        }
        if record.flags & (flags::ITEM | flags::CANDIDATE) != like
            || ordinal != Some(record.ordinal)
            || self.wanted == Some(id)
            || self.first_line.is_some()
            || self.first_letter.is_some()
        {
            return None;
        }
        self.counters.skip_content(record.ends);
        let is_button = |e: &ElementData| e.namespace == Namespace::Html && e.name == "button";
        Some(self.tree.push(BoxNode::new(
            BoxKind::Kept(Kept {
                el: id,
                first: record.first,
                flags: record.flags,
                outside: record.outside,
                button: record.outside == Outside::Block
                    && self.doc.element(id).is_some_and(is_button),
            }),
            Some(id),
            style.clone(),
            ts.clone(),
        )))
    }

    /// The number the marker of list item `id` shows (0: none does); `None`
    /// when it depends on more than that.
    fn ordinal(&mut self, id: DomId, style: &ComputedStyle) -> Option<i32> {
        if style.display != Display::ListItem && !style.inline_list_item {
            return Some(0);
        }
        let pseudo = self.pseudo(id, PseudoElement::Marker);
        let ms = pseudo.as_deref().unwrap_or(style);
        match pseudo.as_ref().map(|p| &p.content) {
            Some(Content::None) => Some(0),
            Some(Content::Items(_)) => None,
            _ if matches!(
                ms.list_style_type,
                ListStyleType::None
                    | ListStyleType::Disc
                    | ListStyleType::Circle
                    | ListStyleType::Square
                    | ListStyleType::DisclosureOpen
                    | ListStyleType::DisclosureClosed
            ) =>
            {
                Some(0)
            }
            _ => Some(self.counters.list_item()),
        }
    }

    /// Build the box of `el` in an empty block that fills the viewport
    /// ([`lumen_common::layout::LayoutEngine::layout_overlay`]).
    pub fn build_overlay(&mut self, el: DomId) -> Option<NodeId> {
        let style = self.styles.get(el)?.clone();
        if !style.is_displayed() {
            return None;
        }
        self.opened = Some(el);
        let around = Arc::new(ComputedStyle {
            display: Display::Block,
            position: Position::Relative,
            width: LengthPercentageAuto::Px(self.viewport.width),
            height: LengthPercentageAuto::Px(self.viewport.height),
            ..ComputedStyle::default()
        });
        let role = Role {
            in_flow_parent: false,
            replaced: false,
        };
        let ts = self.taffy_style(&around, Inner::Flow, role);
        let root = self
            .tree
            .push(BoxNode::new(BoxKind::Block, None, around, ts));
        let b = self.build_box(el, &style, ParentKind::Flow);
        self.tree.node_mut(root).children.push(b);
        Some(root)
    }

    /// Build the root element's box (always block-level).
    pub fn build_root(&mut self) -> Option<NodeId> {
        let html = self.doc.document_element()?;
        let style = self.styles.get(html)?.clone();
        if !style.is_displayed() {
            return None;
        }
        if matches!(
            style.display,
            Display::Block | Display::Flex | Display::Grid
        ) {
            self.hoisted = self.top_layer();
        }
        let root = self.build_box(html, &style, ParentKind::Flow);
        for el in self.hoisted.clone() {
            // (Top-layer descendants of its own are skipped too.)
            let Some(style) = self.styles.get(el).cloned() else {
                continue;
            };
            let b = self.build_box(el, &style, ParentKind::Flow);
            // The static position of a top-layer box is the origin of the
            // initial containing block.
            let inset = &mut self.tree.node_mut(b).taffy.inset;
            if inset.left.is_auto() && inset.right.is_auto() {
                inset.left = taffy::LengthPercentageAuto::length(0.0);
            }
            if inset.top.is_auto() && inset.bottom.is_auto() {
                inset.top = taffy::LengthPercentageAuto::length(0.0);
            }
            self.tree.node_mut(root).children.push(b);
        }
        self.hoisted = Vec::new();
        Some(root)
    }

    /// The rendered elements of the top layer that are out of flow, unless
    /// the root is one.
    fn top_layer(&self) -> Vec<DomId> {
        let shown = |n: DomId| {
            self.styles
                .get(n)
                .is_some_and(|s| s.display != Display::None)
        };
        self.doc
            .top_layer()
            .iter()
            .map(|e| e.node)
            .filter(|&n| {
                self.doc.is_connected(n)
                    && self
                        .doc
                        .element(n)
                        .is_some_and(|e| is_top_layer(self.doc, n, e))
                    && self.styles.get(n).is_some_and(|s| {
                        s.is_displayed()
                            && !s.anchor_positioned()
                            && matches!(s.position, Position::Absolute | Position::Fixed)
                    })
                    && std::iter::successors(Some(n), |&n| self.doc.flat_parent(n))
                        .filter(|&n| self.doc.element(n).is_some())
                        .all(shown)
            })
            .collect()
    }

    /// Build the box of `el`, an out-of-flow element whose parent is a
    /// block container, as the root of its own tree: the same box full
    /// layout builds for it when no counter is in scope at `el` and no
    /// quote is used (see [`crate::subtree`]).
    pub fn build_subtree(&mut self, el: DomId, style: &Arc<ComputedStyle>) -> NodeId {
        self.wanted = Some(el);
        self.build_box(el, style, ParentKind::Flow)
    }

    /// Build the box of `el` as the root of its own tree, the way its
    /// parent builds it in a full layout: as an item of a flex or grid
    /// container with style `item_of`, else in a block container. The same
    /// box when no counter crosses its edge ([`Self::counters_missed`],
    /// [`BoxNode::counters_cross`], which quotes inside set as well) and no
    /// ancestor's `::first-line`/`::first-letter` is pending (see
    /// [`crate::memo`]).
    pub fn build_element(
        &mut self,
        el: DomId,
        style: &Arc<ComputedStyle>,
        item_of: Option<&ComputedStyle>,
    ) -> NodeId {
        self.wanted = Some(el);
        match item_of {
            None => self.build_box(el, style, ParentKind::Flow),
            Some(_) => self.build_box(el, style, ParentKind::Item),
        }
    }

    /// Some counter operation found no instance in scope (in a box built
    /// on its own, an outer one could have been).
    pub fn counters_missed(&self) -> bool {
        self.counters.missed
    }

    fn style(&self, id: DomId) -> Option<Arc<ComputedStyle>> {
        if self.hoisted.contains(&id)
            || self.doc.is_generated(id)
                && self
                    .doc
                    .element(id)
                    .is_some_and(|e| e.name == VIEW_TRANSITION)
        {
            return None;
        }
        // (With scripting on it holds raw text.)
        if self.doc.scripting && self.doc.element(id).is_some_and(|e| e.is("noscript")) {
            return None;
        }
        self.styles.get(id).cloned()
    }

    fn pseudo(&self, id: DomId, which: PseudoElement) -> Option<Arc<ComputedStyle>> {
        if !self.styles.has_pseudo_styles() {
            return None;
        }
        self.styles.pseudo(id, which).cloned()
    }

    fn taffy_style(&mut self, style: &ComputedStyle, inner: Inner, role: Role) -> BoxStyle {
        convert::taffy_style(style, inner, role, &mut self.tree.calcs).into()
    }

    /// [`Self::taffy_style`] of a style that others may have too.
    fn shared_taffy_style(
        &mut self,
        style: &Arc<ComputedStyle>,
        inner: Inner,
        role: Role,
    ) -> BoxStyle {
        let slot = (Arc::as_ptr(style) as usize >> 4) % RECENT;
        let kind = (inner, role.in_flow_parent, role.replaced);
        if let Some(Some((of, k, ts))) = self.recent.get(slot)
            && *k == kind
            && Arc::ptr_eq(of, style)
        {
            return ts.clone();
        }
        let ts = self.taffy_style(style, inner, role);
        if self.recent.is_empty() {
            self.recent.resize_with(RECENT, || None);
        }
        self.recent[slot] = Some((style.clone(), kind, ts.clone()));
        ts
    }

    /// `font-size` of `id` and of the root element (for `em`/`rem` in SVG
    /// length attributes).
    fn svg_fonts(&self, id: DomId) -> (f32, f32) {
        let font = |n: Option<DomId>| {
            n.and_then(|n| self.styles.get(n))
                .map_or(16.0, |s| s.plain().font_size)
        };
        (font(Some(id)), font(self.doc.document_element()))
    }

    /// Intrinsic data for replaced elements; `None` for normal elements
    /// (form controls are [`control`] boxes, except `<input type=image>`
    /// with a decoded image).
    fn replaced(&self, id: DomId, e: &ElementData, style: &Arc<ComputedStyle>) -> Option<Replaced> {
        if e.namespace == Namespace::Svg && e.name == "svg" {
            let (font, root_font) = self.svg_fonts(id);
            return Some(svg_replaced(
                e,
                self.images.get(&id).cloned(),
                font,
                root_font,
            ));
        }
        if e.namespace != Namespace::Html {
            return None;
        }
        // `content: url()` makes the element a replaced box showing that
        // image, whatever it is (`<i>`, `<div>`); its children are dropped.
        if let Some(url) = style.content_image() {
            return Some(self.content_replaced(url));
        }
        let natural = match e.name.as_str() {
            "img" => {
                let mut image = self.images.get(&id).cloned();
                if style
                    .property_text("image-orientation")
                    .is_some_and(|o| &**o == "none")
                {
                    image = image.map(|i| DecodedImage::as_stored(&i));
                }
                // An SVG with only a viewBox has a ratio but no natural size;
                // an image that is not in yet is empty.
                let density = self.doc.image_density(id);
                let natural = image.as_ref().map_or(Some((0.0, 0.0)), |i| {
                    i.natural_size
                        .then_some((i.width as f32 / density, i.height as f32 / density))
                });
                let own_ratio = image
                    .as_ref()
                    .filter(|i| !i.natural_size && i.height > 0)
                    .map(|i| i.width as f32 / i.height as f32);
                // Until the image is in, its attributes give the ratio.
                let stated = || stated_ratio(self.doc.element(self.doc.size_source(id))?);
                let ratio = match &image {
                    None => stated(),
                    Some(_) => own_ratio,
                };
                let natural = natural.map(|size| {
                    let part = lumen_common::shape::view_box(style, size);
                    part.map_or(size, |r| (r.width, r.height))
                });
                return Some(Replaced {
                    image,
                    natural,
                    ratio,
                    video: None,
                    controls: ControlsBar::None,
                });
            }
            "input" if InputType::of(e) == Some(InputType::Image) => {
                let image = self.images.get(&id).cloned();
                let natural = image
                    .as_ref()
                    .map_or((0.0, 0.0), |i| (i.width as f32, i.height as f32));
                return Some(Replaced {
                    ratio: image
                        .as_ref()
                        .filter(|i| !i.natural_size && i.height > 0)
                        .map(|i| i.width as f32 / i.height as f32),
                    natural: image
                        .as_ref()
                        .is_none_or(|i| i.natural_size)
                        .then_some(natural),
                    image,
                    video: None,
                    controls: ControlsBar::None,
                });
            }
            // A video's natural size is its surface's once metadata is known
            // (the page attaches it), else its poster's, else 300×150.
            "video" => {
                let image = self.images.get(&id).cloned();
                let video = self.videos.get(&id).cloned();
                let natural = video
                    .as_ref()
                    .and_then(|v| v.video_size())
                    .map(|(w, h)| (w as f32, h as f32))
                    .or_else(|| image.as_ref().map(|i| (i.width as f32, i.height as f32)));
                return Some(Replaced {
                    image,
                    // (The 300×150 have no ratio.)
                    ratio: natural.is_none().then(|| stated_ratio(e).unwrap_or(0.0)),
                    natural: natural.or(Some((300.0, 150.0))),
                    video: video
                        .or_else(|| e.has_attr("controls").then(lumen_common::media::no_source)),
                    controls: match e.attr("controls") {
                        Some(_) => ControlsBar::of(self.doc, id),
                        None => ControlsBar::None,
                    },
                });
            }
            // An audio element with controls paints its surface (there is no
            // frame; the native bar is all that shows). Without controls the
            // UA hides it (`audio:not([controls]){display:none}`), so it
            // generates no box.
            "audio" => {
                let video = self.videos.get(&id).cloned();
                return Some(Replaced {
                    image: None,
                    natural: Some((300.0, 54.0)),
                    ratio: Some(0.0),
                    video: Some(video.unwrap_or_else(lumen_common::media::no_source)),
                    controls: ControlsBar::of(self.doc, id),
                });
            }
            // A canvas is a replaced box showing its bitmap (put in the
            // image map by the page) at the width/height attribute size.
            "canvas" => {
                let image = self.images.get(&id).cloned();
                let natural = (
                    canvas_dim(e, "width", 300.0),
                    canvas_dim(e, "height", 150.0),
                );
                return Some(Replaced {
                    image,
                    natural: Some(natural),
                    ratio: None,
                    video: None,
                    controls: ControlsBar::None,
                });
            }
            "embed" | "object" => match self.doc.embedded(id) {
                Some(Embedded::Nothing) if e.is("object") => return None,
                Some(Embedded::Nothing) => (0.0, 0.0),
                Some(kind @ (Embedded::Image(_) | Embedded::Svg(_))) => {
                    let image = self.images.get(&id).cloned();
                    let framed = matches!(kind, Embedded::Svg(_));
                    let natural = image.as_ref().map_or(Some((0.0, 0.0)), |i| {
                        i.natural_size.then_some((i.width as f32, i.height as f32))
                    });
                    let ratio = image
                        .as_ref()
                        .filter(|i| !i.natural_size && i.height > 0)
                        .map(|i| i.width as f32 / i.height as f32);
                    return Some(Replaced {
                        // (Its frame draws it.)
                        image: image.filter(|_| !framed),
                        natural,
                        ratio,
                        video: None,
                        controls: ControlsBar::None,
                    });
                }
                _ => (300.0, 150.0),
            },
            "iframe" | "frame" => (300.0, 150.0),
            // The snapshots of a view transition.
            "::view-transition-old" | "::view-transition-new" => {
                let image = self.images.get(&id).cloned();
                let density = self.doc.image_density(id);
                let natural = image.as_ref().map_or((0.0, 0.0), |i| match i.inner {
                    Some(r) => (r.width / density, r.height / density),
                    None => (i.width as f32 / density, i.height as f32 / density),
                });
                return Some(Replaced {
                    image,
                    natural: Some(natural),
                    ratio: None,
                    video: None,
                    controls: ControlsBar::None,
                });
            }
            _ => return None,
        };
        Some(Replaced {
            image: None,
            natural: Some(natural),
            ratio: Some(0.0),
            video: None,
            controls: ControlsBar::None,
        })
    }

    /// A `<progress>` or `<meter>` styled by the page: a bar in a bar.
    fn build_bar(
        &mut self,
        id: DomId,
        e: &ElementData,
        style: &Arc<ComputedStyle>,
        parent: ParentKind,
    ) -> NodeId {
        let (from, to, fill) = control::bar(e);
        let value = match fill {
            BarFill::Accent | BarFill::Busy | BarFill::Good => PseudoElement::BarValue,
            BarFill::Fair => PseudoElement::BarFair,
            BarFill::Poor => PseudoElement::BarPoor,
        };
        let part = |b: &Self, which: PseudoElement, color: Color| {
            let mut s = match b.pseudo(id, which) {
                Some(s) => (*s).clone(),
                None => {
                    let mut s = ComputedStyle::inherit_from(style);
                    s.background_color = color;
                    s
                }
            };
            if s.is_displayed() {
                s.display = Display::Block;
            }
            s.box_sizing = BoxSizing::BorderBox;
            s
        };
        let whole = LengthPercentageAuto::Percent(1.0);
        let mut bar = part(self, PseudoElement::Bar, Color::rgb(0x80, 0x80, 0x80));
        if bar.height.is_auto() {
            bar.height = whole;
        }
        let mut filled = part(self, value, Color::rgb(0, 0x80, 0));
        filled.width = LengthPercentageAuto::Percent(to - from);
        filled.margin.left = LengthPercentageAuto::Percent(if style.direction == Direction::Rtl {
            1.0 - to
        } else {
            from
        });
        if filled.height.is_auto() {
            filled.height = whole;
        }
        let role = Role {
            in_flow_parent: true,
            replaced: false,
        };
        let mut children = Vec::new();
        for s in [Arc::new(filled), Arc::new(bar)] {
            if s.display == Display::None {
                continue;
            }
            let ts = self.taffy_style(&s, Inner::Flow, role);
            let mut node = BoxNode::new(BoxKind::Block, None, s, ts);
            node.children = std::mem::take(&mut children);
            children.push(self.tree.push(node));
        }
        let role = Role {
            in_flow_parent: parent == ParentKind::Flow,
            replaced: true,
        };
        let ts = self.taffy_style(style, Inner::Flow, role);
        let mut node = BoxNode::new(BoxKind::Block, Some(id), style.clone(), ts);
        node.children = children;
        self.tree.push(node)
    }

    /// An `<input type=range>` styled by the page: a thumb in a track,
    /// which is centred in the control.
    fn build_slider(
        &mut self,
        id: DomId,
        e: &ElementData,
        style: &Arc<ComputedStyle>,
        parent: ParentKind,
    ) -> NodeId {
        let value = control::slider_fraction(self.doc, id, e);
        let range = control::RANGE_SIZE.0 * style.zoom();
        let part = |b: &Self, which: PseudoElement| match b.pseudo(id, which) {
            Some(s) => (*s).clone(),
            None => ComputedStyle {
                display: Display::Block,
                box_sizing: BoxSizing::BorderBox,
                ..ComputedStyle::inherit_from(style)
            },
        };
        let own = |b: &Self| b.pseudo(id, PseudoElement::SliderThumb);
        let mut thumb = match own(self).filter(|s| s.appearance != Appearance::Auto) {
            Some(s) => (*s).clone(),
            // Chrome's own, at the size the page gives it.
            None => {
                let mut s = part(self, PseudoElement::SliderThumb);
                if own(self).is_none() {
                    let side = control::SLIDER_THUMB * style.zoom();
                    s.width = LengthPercentageAuto::Px(side);
                    s.height = LengthPercentageAuto::Px(side);
                }
                s.background_color = control::slider_accent(self.doc, id, style);
                s.background_gradients = Arc::from([]);
                s.background_layers = Arc::from([]);
                s.background_image = None;
                s.border_width = Edges::all(0.0);
                let round = LengthPercentage::Percent(0.5);
                s.border_radius = [CornerRadius { x: round, y: round }; 4];
                s
            }
        };
        // The thumb travels the track's width less its own.
        let along = match style.direction {
            Direction::Rtl => 1.0 - value,
            Direction::Ltr => value,
        };
        let (px, percent) = match thumb.width {
            LengthPercentageAuto::Px(w) => (w, 0.0),
            LengthPercentageAuto::Percent(p) => (0.0, p),
            _ => (0.0, 1.0),
        };
        let gone = |part: f32| {
            LengthPercentageAuto::Calc(CalcLength::linear(-part * px, part * (1.0 - percent)))
        };
        thumb.margin.left = gone(along);
        thumb.margin.right = gone(1.0 - along);
        let track = part(self, PseudoElement::SliderTrack);
        let role = Role {
            in_flow_parent: true,
            replaced: false,
        };
        let mut children = Vec::new();
        for (s, stretched) in [(thumb, false), (track, true)] {
            if s.display == Display::None {
                continue;
            }
            let s = Arc::new(s);
            let mut ts = self.taffy_style(&s, Inner::Flow, role);
            if stretched {
                ts.flex_grow = 1.0;
                ts.flex_basis = taffy::Dimension::length(0.0);
                ts.min_size.width = taffy::LengthPercentageAuto::length(0.0);
                // What a slider of a percentage width asks its parent for.
                ts.size.width = taffy::Dimension::length(range);
                // (Margins of the thumb stay inside.)
                ts.contain = taffy::Contain::LAYOUT;
            }
            let mut node = BoxNode::new(BoxKind::Block, None, s, ts);
            node.children = std::mem::take(&mut children);
            children.push(self.tree.push(node));
        }
        let role = Role {
            in_flow_parent: parent == ParentKind::Flow,
            replaced: true,
        };
        let mut ts = self.taffy_style(style, Inner::Flex, role);
        ts.flex_direction = taffy::FlexDirection::Row;
        ts.flex_wrap = taffy::FlexWrap::NoWrap;
        ts.align_items = taffy::AlignItems::CENTER;
        ts.automatic_minimum = ControlKind::Range.automatic_minimum(style);
        ts.item_is_replaced = false;
        ts.item_is_compressible_replaced = !is_out_of_flow(style);
        if style.width.is_auto() {
            let sides = match style.box_sizing {
                BoxSizing::ContentBox => 0.0,
                BoxSizing::BorderBox => style.border_width.left + style.border_width.right,
            };
            ts.size.width = taffy::Dimension::length(range + sides);
        }
        let mut node = BoxNode::new(BoxKind::Flex, Some(id), style.clone(), ts);
        node.children = children;
        self.tree.push(node)
    }

    /// What an image that did not load shows in its place.
    fn build_fallback(
        &mut self,
        id: DomId,
        style: &Arc<ComputedStyle>,
        parent: ParentKind,
        what: Fallback,
    ) -> NodeId {
        let is_img = self.doc.element(id).is_some_and(|e| e.is("img"));
        let side = fallback::ICON_SIZE * style.zoom();
        let mut s = (**style).clone();
        let icon = |b: &mut Self| {
            let ts = b.taffy_style(
                &anon_style(style, Display::InlineBlock),
                Inner::Flow,
                Role {
                    in_flow_parent: false,
                    replaced: true,
                },
            );
            b.tree.push(BoxNode::new(
                BoxKind::Replaced(Replaced {
                    image: Some(fallback::icon()),
                    natural: Some((side, side)),
                    ratio: None,
                    video: None,
                    controls: ControlsBar::None,
                }),
                None,
                anon_style(style, Display::InlineBlock),
                ts,
            ))
        };
        let mut run = None;
        let mut children = Vec::new();
        match what {
            Fallback::Text(text) => {
                if s.display == Display::Inline {
                    s.display = Display::InlineBlock;
                    if is_img {
                        // It flows like text: the size stated for the
                        // picture does not count.
                        s.width = LengthPercentageAuto::Auto;
                        s.height = LengthPercentageAuto::Auto;
                    }
                }
                let inner = anon_style(&s, Display::Inline);
                let mut r = RunBuilder::new(self.text, &inner);
                let icon = icon(self);
                r.push_float(icon);
                r.push_generated(id, &text, &inner);
                run = Some(r);
            }
            Fallback::Icon => {
                s.width = LengthPercentageAuto::Auto;
                s.height = LengthPercentageAuto::Auto;
                let role = Role {
                    in_flow_parent: parent == ParentKind::Flow,
                    replaced: true,
                };
                let ts = self.taffy_style(&s, Inner::Flow, role);
                let kind = BoxKind::Replaced(Replaced {
                    image: Some(fallback::icon()),
                    natural: Some((side, side)),
                    ratio: None,
                    video: None,
                    controls: ControlsBar::None,
                });
                return self
                    .tree
                    .push(BoxNode::new(kind, Some(id), Arc::new(s), ts));
            }
            Fallback::Frame => {
                if s.display == Display::Inline {
                    s.display = Display::InlineBlock;
                }
                s.overflow_x = Overflow::Hidden;
                s.overflow_y = Overflow::Hidden;
                let mut frame = ComputedStyle::inherit_from(&s);
                frame.display = Display::Block;
                frame.box_sizing = BoxSizing::BorderBox;
                frame.width = LengthPercentageAuto::Percent(1.0);
                frame.height = LengthPercentageAuto::Percent(1.0);
                frame.line_height = LineHeight::Px(0.0);
                let line = Color::rgb(0xC0, 0xC0, 0xC0);
                frame.border_width = lumen_common::geom::Edges::all(1.0);
                frame.border_style = lumen_common::geom::Edges::all(BorderStyle::Solid);
                frame.border_color = lumen_common::geom::Edges::all(line);
                frame.padding = lumen_common::geom::Edges::all(LengthPercentage::Px(1.0));
                frame.overflow_x = Overflow::Hidden;
                frame.overflow_y = Overflow::Hidden;
                let frame = Arc::new(frame);
                let role = Role {
                    in_flow_parent: true,
                    replaced: false,
                };
                let ts = self.taffy_style(&frame, Inner::Flow, role);
                let picture = icon(self);
                let mut node = BoxNode::new(BoxKind::Block, None, frame, ts);
                node.children = vec![picture];
                children.push(self.tree.push(node));
            }
            Fallback::Nothing => {
                s.display = Display::InlineBlock;
                s.width = LengthPercentageAuto::Px(0.0);
                s.height = LengthPercentageAuto::Px(0.0);
            }
        }
        let role = Role {
            in_flow_parent: parent == ParentKind::Flow,
            replaced: false,
        };
        let ts = self.taffy_style(&s, Inner::Flow, role);
        let kind = match run {
            Some(run) => {
                let content = self.finish_run(run);
                children.extend(inline_children(&content));
                BoxKind::Inline(Box::new(content))
            }
            None => BoxKind::Block,
        };
        let mut node = BoxNode::new(kind, Some(id), Arc::new(s), ts);
        node.children = children;
        self.tree.push(node)
    }

    /// The replaced content of a `content: url()` box: the decoded image
    /// (empty until it arrives) with its intrinsic size and ratio, exactly
    /// like an `<img>` with that `src`.
    fn content_replaced(&self, url: &lumen_common::Url) -> Replaced {
        let image = self.css_images.and_then(|images| images.get(url)).cloned();
        let natural = image
            .as_ref()
            .filter(|i| i.natural_size)
            .map(|i| (i.width as f32, i.height as f32));
        let ratio = image
            .as_ref()
            .filter(|i| !i.natural_size && i.height > 0)
            .map(|i| i.width as f32 / i.height as f32);
        Replaced {
            image,
            natural,
            ratio,
            video: None,
            controls: ControlsBar::None,
        }
    }

    /// A box for `style`'s `content: url()` image, used for pseudo-elements
    /// (an element's own content image goes through `replaced` instead).
    fn content_box(
        &mut self,
        el: DomId,
        style: &Arc<ComputedStyle>,
        url: &lumen_common::Url,
        parent: ParentKind,
    ) -> NodeId {
        let role = Role {
            in_flow_parent: parent == ParentKind::Flow,
            replaced: true,
        };
        let ts = self.taffy_style(style, Inner::Flow, role);
        let mut rep = self.content_replaced(url);
        rep.grow(style.zoom());
        self.tree.push(BoxNode::new(
            BoxKind::Replaced(rep),
            Some(el),
            style.clone(),
            ts,
        ))
    }

    /// Build the box generated by element `id` (which must generate one),
    /// applying its counters in tree order.
    fn build_box(&mut self, id: DomId, style: &Arc<ComputedStyle>, parent: ParentKind) -> NodeId {
        let doc = self.doc;
        let e = doc.element(id).expect("boxes are built for elements");
        let dom_parent = doc.flat_parent(id).unwrap_or(id);
        // CSS Overflow 3 §3.3: with a `visible` root, the body's overflow
        // applies to the viewport and the body box itself uses `visible`.
        let propagated;
        let style = if e.namespace == lumen_common::dom::Namespace::Html
            && e.is("body")
            && (style.overflow_x != Overflow::Visible || style.overflow_y != Overflow::Visible)
            && doc.document_element() == Some(dom_parent)
            && self.styles.get(dom_parent).is_some_and(|root| {
                root.overflow_x == Overflow::Visible && root.overflow_y == Overflow::Visible
            }) {
            let mut used = (**style).clone();
            used.overflow_x = Overflow::Visible;
            used.overflow_y = Overflow::Visible;
            propagated = Arc::new(used);
            &propagated
        } else if (style.overflow_x != Overflow::Visible || style.overflow_y != Overflow::Visible)
            && doc.document_element() == Some(id)
        {
            // The root's overflow applies to the viewport (overlay
            // scrollbars, see `viewport_overflow` in lumen-page); the root
            // box itself uses `visible`: no gutter for `scroll` (Sky's
            // `position: fixed` 100% consent overlay kept 15 px short) and
            // no clip to a `height: 100%` root (`html { overflow-x: hidden;
            // height: 100% }` painted nothing below the first screen).
            let mut used = (**style).clone();
            used.overflow_x = Overflow::Visible;
            used.overflow_y = Overflow::Visible;
            propagated = Arc::new(used);
            &propagated
        } else if e.is("frame") || e.is("frameset") {
            propagated = self.framed(id, e, style);
            &propagated
        } else {
            style
        };
        self.counters.open_box();
        self.counters.enter(e, style, dom_parent);
        // Boxes outside the parent's flow (floats, abspos, atomic inlines,
        // flex/grid items) never hold the parent's first formatted line.
        let own_flow = parent == ParentKind::Flow
            && !is_out_of_flow(style)
            && !style.display.is_inline_level();
        let stash = if own_flow {
            None
        } else {
            Some((self.first_line.take(), self.first_letter.take()))
        };
        // Quote nesting neither enters nor leaves a layout boundary, so its
        // content can be laid out on its own (`crate::subtree`).
        let quotes = subtree::is_candidate(doc, self.styles, id, style)
            .then(|| self.counters.enter_boundary());
        // Anchor positioning: named boxes in tree order (a slot taken
        // before the descendants are built).
        let named = style.anchor.as_ref().and_then(|a| {
            let st = self.tree.anchors.get_or_insert_default();
            if st.invokers.is_empty() {
                st.invokers.extend(
                    doc.top_layer()
                        .iter()
                        .filter_map(|e| Some((e.node, e.invoker?))),
                );
            }
            (!a.names.is_empty()).then(|| {
                st.named.push(Named::Box(NodeId::from(usize::MAX)));
                st.named.len() - 1
            })
        });
        self.quotes_restart = quotes.is_some();
        let keep = self.keep;
        if keep.is_some_and(|k| k.is_cold(id)) {
            self.keep = None;
        }
        let node = self.build_box_inner(id, e, style, parent);
        self.keep = keep;
        if (e.is("frame") || e.is("frameset"))
            && let Some(cell) = lumen_common::frameset::place(doc, id, self.viewport)
        {
            // (Its style does not say so: script finds the box by that.)
            let taffy = &mut self.tree.node_mut(node).taffy;
            taffy.position = taffy::Position::Absolute;
            taffy.inset.left = taffy::LengthPercentageAuto::length(cell.x);
            taffy.inset.top = taffy::LengthPercentageAuto::length(cell.y);
        }
        if let Some(slot) = named
            && let Some(st) = self.tree.anchors.as_mut()
        {
            st.named[slot] = Named::Box(node);
        }
        if is_top_layer(doc, id, e) {
            let backdrop = self.styles.pseudo(id, PseudoElement::Backdrop).map(|ps| {
                let modal = doc.element_state(id).contains(ElementState::MODAL);
                (ps.clone(), modal)
            });
            let n = self.tree.node_mut(node);
            n.top_layer = true;
            n.backdrop = backdrop;
        }
        if let Some(outer) = quotes {
            self.counters.leave_boundary(outer);
        }
        if let Some((fl, fle)) = stash {
            self.first_line = fl;
            self.first_letter = fle;
        }
        self.counters.leave(id);
        let crossing = self.counters.close_box();
        let n = self.tree.node_mut(node);
        n.counters_cross = crossing.any || crossing.missed;
        n.ends = crossing.ends;
        if parent == ParentKind::Item {
            n.flags |= flags::ITEM;
        }
        if quotes.is_some() {
            n.flags |= flags::CANDIDATE;
        }
        if crossing.inside || self.edged.remove(&id) {
            n.flags |= flags::TIED;
        }
        node
    }

    /// The used style of a frame or frameset: its cell in the frameset
    /// around it (nothing outside of one), and the borders between frames:
    /// the frameset shows through, edged by the frames.
    fn framed(&self, id: DomId, e: &ElementData, style: &Arc<ComputedStyle>) -> Arc<ComputedStyle> {
        use lumen_common::frameset::{Grid, place};
        use lumen_common::style::LengthPercentageAuto as L;
        let mut used = (**style).clone();
        let Some(cell) = place(self.doc, id, self.viewport) else {
            return style.clone();
        };
        used.width = L::Px(cell.width);
        used.height = L::Px(cell.height);
        used.overflow_x = Overflow::Clip;
        used.overflow_y = Overflow::Clip;
        if e.is("frameset") {
            let grid = Grid::of(self.doc, id, cell.size());
            if grid.border > 0.0 {
                used.background_color = grid.color.unwrap_or(Color::rgb(208, 208, 208));
            }
            return Arc::new(used);
        }
        let border = self.doc.node(id).parent().map_or(0.0, |p| {
            Grid::of(self.doc, p, lumen_common::geom::Size::default()).border
        });
        if used.background_color.a == 0 {
            // (Not the frameset's: that is for the borders.)
            used.background_color = Color::rgb(255, 255, 255);
        }
        if border >= 3.0 {
            let edge = |x: f32, y: f32, color| lumen_common::style::BoxShadow {
                offset_x: x,
                offset_y: y,
                blur: 0.0,
                spread: 0.0,
                color,
                inset: false,
            };
            let (light, dark) = (Color::rgb(170, 170, 170), Color::rgb(0, 0, 0));
            used.box_shadow = Arc::new([
                edge(1.0, 0.0, light),
                edge(0.0, 1.0, light),
                edge(-1.0, 0.0, dark),
                edge(0.0, -1.0, dark),
            ]);
            used.overflow_x = Overflow::Visible;
            used.overflow_y = Overflow::Visible;
        }
        Arc::new(used)
    }

    /// Build `id` as text in `mode` in a tree of its own ([`crate::turn`]).
    fn build_turned(
        &mut self,
        id: DomId,
        e: &ElementData,
        style: &Arc<ComputedStyle>,
        parent: ParentKind,
        mode: WritingMode,
    ) -> NodeId {
        let styles = TurnedStyles::new(self.doc, self.physical, id, mode);
        let own = styles.map.get(id).cloned();
        let mut inner = Builder {
            mode,
            physical: self.physical,
            counters: std::mem::take(&mut self.counters),
            legend: None,
            ..Builder::new(
                self.doc,
                &styles.map,
                self.text,
                self.images,
                self.css_images,
                self.videos,
                self.viewport,
            )
        };
        let root = inner.build_box_inner(id, e, own.as_ref().unwrap_or(style), ParentKind::Item);
        self.counters = std::mem::take(&mut inner.counters);
        self.hoisted.append(&mut inner.hoisted);
        let mut tree = inner.tree;
        tree.holds_all = Some(root);
        let ts = &mut tree.node_mut(root).taffy;
        ts.position = taffy::Position::Relative;
        ts.float = taffy::Float::None;
        ts.inset = taffy::Rect::auto();
        ts.margin = taffy::Rect::zero();
        let turned = Turned::new(tree, root, styles, mode, self.mode, self.viewport.height);
        let role = Role {
            in_flow_parent: parent == ParentKind::Flow,
            replaced: false,
        };
        let mut ts = self.taffy_style(style, Inner::Flow, role);
        if self.doc.document_element() == Some(id) {
            ts.min_size.width = taffy::LengthPercentageAuto::percent(1.0);
        }
        if role.in_flow_parent && style.width == LengthPercentageAuto::Auto {
            // Its width is its block size: as much as the lines take.
            ts.size.width = taffy::Dimension::fit_content();
        }
        self.tree.push(BoxNode::new(
            BoxKind::Turned(Box::new(turned)),
            Some(id),
            style.clone(),
            ts,
        ))
    }

    /// The writing mode of `id`'s contents: the root's comes from the body
    /// (CSS Writing Modes 4 §8.1).
    fn mode_of(&self, id: DomId, e: &ElementData, style: &ComputedStyle) -> WritingMode {
        if style.writing_mode.is_vertical() || !e.is("html") {
            return style.writing_mode;
        }
        let doc = self.doc;
        let body = doc
            .flat_children(id)
            .find(|&c| doc.element(c).is_some_and(|e| e.is("body")))
            .filter(|_| doc.document_element() == Some(id));
        let mode = body
            .and_then(|b| self.physical.get(b))
            .map(|s| s.writing_mode);
        mode.unwrap_or(style.writing_mode)
    }

    /// The text of a pseudo-element that is a node.
    fn own_text(&mut self, id: DomId, style: &Arc<ComputedStyle>) -> Option<String> {
        if !self.doc.is_generated(id) {
            return None;
        }
        let text = match &style.content {
            Content::Items(items) => {
                let items = items.clone();
                self.counters.content_text(&items)
            }
            _ => self.doc.element(id)?.attr("text")?.to_owned(),
        };
        (!text.is_empty()).then_some(text)
    }

    /// The form control `id` is drawn as.
    fn control(&self, e: &ElementData, style: &ComputedStyle) -> Option<control::ControlKind> {
        if style.appearance == Appearance::Base && e.is("select") {
            return None;
        }
        control::control_kind(e, style)
    }

    fn build_box_inner(
        &mut self,
        id: DomId,
        e: &ElementData,
        style: &Arc<ComputedStyle>,
        parent: ParentKind,
    ) -> NodeId {
        let mode = self.mode_of(id, e, style);
        if mode != self.mode {
            self.first_line = None;
            self.first_letter = None;
            return self.build_turned(id, e, style, parent, mode);
        }
        if e.is("input")
            && InputType::of(e) == Some(InputType::Range)
            && (style.appearance != Appearance::Auto
                || self.pseudo(id, PseudoElement::SliderTrack).is_some())
        {
            return self.build_slider(id, e, style, parent);
        }
        if let Some(kind) = self.control(e, style) {
            self.first_line = None;
            self.first_letter = None;
            let role = Role {
                in_flow_parent: parent == ParentKind::Flow,
                replaced: true,
            };
            let mut ts = self.taffy_style(style, Inner::Flow, role);
            // A positioned control is as tall and wide as its insets say, one
            // in a grid fills its area (since Chromium 150).
            ts.item_is_replaced = false;
            ts.item_is_compressible_replaced = !is_out_of_flow(style);
            // It does not take its own width from an aspect ratio.
            if !is_out_of_flow(style)
                && style.width == LengthPercentageAuto::Auto
                && style.height != LengthPercentageAuto::Auto
            {
                ts.aspect_ratio = None;
            }
            ts.automatic_minimum = kind.automatic_minimum(style);
            let mut cx = control::Ctx {
                doc: self.doc,
                styles: self.styles,
                text: self.text,
                avg: &mut self.avg,
                tree: &mut self.tree,
            };
            return control::build(&mut cx, id, e, style, kind, (*ts).clone());
        }
        if crate::math::is_math(e) {
            self.first_line = None;
            self.first_letter = None;
            let role = Role {
                in_flow_parent: parent == ParentKind::Flow,
                replaced: false,
            };
            let ts = self.taffy_style(style, Inner::Flow, role);
            let math = crate::math::Math {
                doc: self.doc,
                style: &|id| self.style(id),
                text: self.text,
            };
            let kind = BoxKind::Math(Box::new(math.layout(id, e, style)));
            return self
                .tree
                .push(BoxNode::new(kind, Some(id), style.clone(), ts));
        }
        if (e.is("progress") || e.is("meter")) && e.namespace == Namespace::Html {
            return self.build_bar(id, e, style, parent);
        }
        if (e.is("img") || e.is("input"))
            && e.namespace == Namespace::Html
            && style.content_image().is_none()
            && !self.images.contains_key(&id)
            && let Some(f) = fallback::fallback(self.doc, id, e, style)
        {
            return self.build_fallback(id, style, parent, f);
        }
        if let Some(mut rep) = self.replaced(id, e, style) {
            rep.grow(style.zoom());
            if self.mode.is_vertical() {
                rep.natural = rep.natural.map(|(w, h)| (h, w));
                rep.ratio = rep.ratio.map(|r| 1.0 / r);
            }
            self.first_line = None;
            self.first_letter = None;
            let role = Role {
                in_flow_parent: parent == ParentKind::Flow,
                replaced: true,
            };
            let mut ts = self.taffy_style(style, Inner::Flow, role);
            ts.item_fills_available = rep.natural.is_none() && rep.ratio.is_some();
            // A limited height limits the width of a flex item too.
            if !style.min_height.is_auto() || !style.max_height.is_auto() {
                ts.ratio_of_content = ts.aspect_ratio.is_none();
                ts.aspect_ratio = ts.aspect_ratio.or(rep.natural_ratio());
            }
            let (font, root_font) = self.svg_fonts(id);
            let attr_dim = |name: &str| {
                let v = e.attr(name)?;
                if e.namespace == Namespace::Svg {
                    Some(match svg_length(v, font, root_font)? {
                        Ok(px) => taffy::Dimension::length(px * style.zoom()),
                        Err(p) => taffy::Dimension::percent(p),
                    })
                } else {
                    parse_dimension(v)
                }
            };
            // HTML `width`/`height` of these and an `<svg>`'s are
            // presentational hints in the cascade already (an explicit
            // `width: auto` must beat them); other replaced elements size
            // from the attributes here. `content: url()` ignores the
            // element's attributes (they are not image size hints).
            let hinted = match e.namespace {
                Namespace::Html => matches!(
                    e.name.as_str(),
                    "img" | "video" | "canvas" | "iframe" | "frame" | "embed" | "object"
                ),
                Namespace::Svg => e.name == "svg",
                _ => false,
            } || style.content_image().is_some();
            if !hinted
                && style.width.is_auto()
                && let Some(w) = attr_dim("width")
            {
                ts.size.width = w;
            }
            if !hinted
                && style.height.is_auto()
                && let Some(h) = attr_dim("height")
            {
                ts.size.height = h;
            }
            let quirky = self.quirky_height(id, style);
            if let Some(height) = quirky {
                ts.size.height = taffy::Dimension::length(height);
            }
            let node = self.tree.push(BoxNode::new(
                BoxKind::Replaced(rep),
                Some(id),
                style.clone(),
                ts,
            ));
            if quirky.is_some() {
                self.tree.node_mut(node).flags |= flags::STUCK;
            }
            return node;
        }
        let inner = convert::inner_display(style);
        if inner == Inner::Table {
            self.first_line = None;
            self.first_letter = None;
            self.counters.enter_content();
            let children: Vec<DomId> = self.doc.layout_children(id).collect();
            return self.build_table(Some(id), style, parent, &children);
        }
        let role = Role {
            in_flow_parent: parent == ParentKind::Flow,
            replaced: false,
        };
        let mut ts = self.shared_taffy_style(style, inner, role);
        // (It depends on boxes further out than its parent.)
        let mut far = false;
        if self.doc.quirks_mode == lumen_common::dom::QuirksMode::Quirks {
            if let Some(height) = self.quirky_height(id, style) {
                ts.size.height = taffy::Dimension::length(height);
                far = true;
            }
            if e.is("body")
                && style.min_height.resolve(0.0).is_none_or(|h| h == 0.0)
                && self.quirky_way(style)
                && let Some(rest) = self.content_height(id)
            {
                // The body fills the window.
                let own = match style.box_sizing {
                    BoxSizing::BorderBox => vertical_edges(style),
                    _ => 0.0,
                };
                ts.min_size.height = taffy::LengthPercentageAuto::length(rest + own);
                far = true;
            }
            if self.quirky_margin(id, style, true) {
                ts.margin.top = taffy::LengthPercentageAuto::length(0.0);
            }
            if self.quirky_margin(id, style, false) {
                ts.margin.bottom = taffy::LengthPercentageAuto::length(0.0);
            }
        }
        if self.legend == Some(id) {
            self.legend = None;
            self.fit_legend(id, style, &mut ts);
        }
        if e.has_attr("contenteditable")
            && self.doc.node(id).first_child().is_none()
            && !e
                .attr("contenteditable")
                .is_some_and(|v| v.eq_ignore_ascii_case("false"))
            && !style.display.is_inline_level()
            && matches!(style.min_height, LengthPercentageAuto::Auto)
        {
            // A line to write in.
            let metrics = self.text.font_metrics(&FontDescriptor::from_style(style));
            let mut line = style.line_height_with(&metrics);
            if style.box_sizing == BoxSizing::BorderBox {
                line += style.padding.top.resolve(0.0)
                    + style.padding.bottom.resolve(0.0)
                    + style.border_width.top
                    + style.border_width.bottom;
            }
            ts.min_size.height = taffy::LengthPercentageAuto::length(line);
        }
        let button = e.namespace == Namespace::Html && e.name == "button";
        if button
            && role.in_flow_parent
            && style.width == LengthPercentageAuto::Auto
            && !matches!(style.position, Position::Absolute | Position::Fixed)
        {
            // A block-level button is a widget: `width: auto` shrink-wraps
            // its content instead of filling the line (Photopea's
            // `display: block; margin: 30px auto` buttons are centred pills).
            ts.size.width = taffy::Dimension::fit_content();
        }
        let ordinal = self.ordinal(id, style);
        self.counters.enter_content();
        if let Some(kept) = self.keep_box(id, style, parent, ordinal, &ts) {
            return kept;
        }
        let node = self
            .tree
            .push(BoxNode::new(BoxKind::Block, Some(id), style.clone(), ts));
        let n = self.tree.node_mut(node);
        match ordinal {
            Some(v) => n.ordinal = v,
            None => n.flags |= flags::STUCK,
        }
        if far {
            n.flags |= flags::STUCK;
        }
        if inner == Inner::Flow && button {
            self.tree.node_mut(node).center_content = true;
        }

        let mut legend = None;
        if e.is("fieldset") && e.namespace == Namespace::Html && inner != Inner::Table {
            legend = self.doc.flat_children(id).find(|&c| {
                self.doc.element(c).is_some_and(|e| e.is("legend"))
                    && self
                        .style(c)
                        .is_some_and(|s| s.display != Display::None && !is_out_of_flow(&s))
            });
            self.legend = legend;
            if legend.is_some() {
                // The legend takes the place of the upper border.
                let n = self.tree.node_mut(node);
                n.taffy.border.top = taffy::LengthPercentage::length(0.0);
                n.taffy.padding.top = taffy::LengthPercentage::length(0.0);
                n.style = Arc::new(ComputedStyle {
                    has_legend: true,
                    ..(**style).clone()
                });
            }
        }
        let mut inside_marker = None;
        if style.display == Display::ListItem || style.inline_list_item {
            inside_marker = self.marker(id, node, style);
            self.counters.enter_content();
        }

        match inner {
            Inner::Flow => {
                // This block's own first line/letter pseudo-elements take
                // precedence over an ancestor's pending ones.
                let token = self.next_token;
                self.next_token += 1;
                let saved_line = self.first_line.clone();
                let saved_letter = self.first_letter.clone();
                if let Some(s) = self.pseudo(id, PseudoElement::FirstLine) {
                    self.first_line = Some(Pending {
                        token,
                        element: id,
                        style: s,
                    });
                }
                if let Some(s) = self.pseudo(id, PseudoElement::FirstLetter) {
                    self.first_letter = Some(Pending {
                        token,
                        element: id,
                        style: s,
                    });
                }
                if crate::columns::is_multicol(style) {
                    // (The fragments in columns are cut and moved around.)
                    let keep = self.keep.take();
                    self.build_columns_children(node, id, style, inside_marker);
                    self.keep = keep;
                } else {
                    self.build_flow_children(node, id, style, inside_marker);
                }
                let raised = std::mem::take(&mut self.raised);
                if raised > 0.0 {
                    let above = match style.padding.top {
                        LengthPercentage::Px(v) => v,
                        _ => 0.0,
                    };
                    let n = self.tree.node_mut(node);
                    n.taffy.padding.top = taffy::LengthPercentage::length(above + raised);
                    // (Its content decides how its parent sees it.)
                    n.flags |= flags::STUCK;
                }
                let lines = convert::line_clamp(style);
                if lines > 0 {
                    self.clamp_only_block(node, lines);
                }
                let trim = style.text_box_trim;
                if trim != TextBoxTrim::None {
                    self.trim_text_box(node, trim.start(), trim.end());
                }
                // Unconsumed (no line inside): an ancestor's pending pseudo-element
                // still applies to whatever line comes next.
                if self.first_line.as_ref().is_some_and(|p| p.token == token) {
                    self.first_line = saved_line;
                }
                if self.first_letter.as_ref().is_some_and(|p| p.token == token) {
                    self.first_letter = saved_letter;
                }
            }
            Inner::Flex | Inner::Grid | Inner::Table => {
                self.first_line = None;
                self.first_letter = None;
                let mut children = self.build_item_children(id, style);
                let kind = if inner == Inner::Grid {
                    BoxKind::Grid
                } else {
                    BoxKind::Flex
                };
                let at = legend.and_then(|legend| {
                    let is = |&c: &NodeId| self.tree.node(c).dom == Some(legend);
                    children.iter().position(is)
                });
                let n = self.tree.node_mut(node);
                if let Some(at) = at {
                    // The legend is no item: those are in a box below it.
                    let legend = children.remove(at);
                    let items = taffy::Style {
                        size: taffy::Size::auto(),
                        min_size: taffy::Size::auto(),
                        max_size: taffy::Size::auto(),
                        aspect_ratio: None,
                        margin: taffy::Rect::zero(),
                        padding: taffy::Rect::zero(),
                        border: taffy::Rect::zero(),
                        position: taffy::Position::Relative,
                        inset: taffy::Rect::auto(),
                        float: taffy::Float::None,
                        overflow: Default::default(),
                        ..(*n.taffy).clone()
                    };
                    n.taffy.display = taffy::Display::Block;
                    let below = anon_style(style, style.display);
                    let below = self.tree.push(BoxNode::new(kind, None, below, items));
                    self.tree.node_mut(below).children = children;
                    self.tree.node_mut(node).children = vec![legend, below];
                } else {
                    n.kind = kind;
                    n.children = children;
                }
            }
        }
        node
    }

    /// The lines `line-clamp` counts in `node` are those of its only block
    /// too, and of the only one in that (IMDb's reviews).
    fn clamp_only_block(&mut self, node: NodeId, lines: u16) {
        let mut at = node;
        loop {
            let n = self.tree.node(at);
            let mut blocks = n
                .children
                .iter()
                .filter(|c| !is_out_of_flow(&self.tree.node(**c).style));
            let (Some(&only), None) = (blocks.next(), blocks.next()) else {
                return;
            };
            let text = self.text;
            let inner = self.tree.node_mut(only);
            match &mut inner.kind {
                BoxKind::Inline(ic) => {
                    if ic.line_clamp == 0 {
                        let font = FontDescriptor::from_style(&inner.style);
                        ic.line_clamp = lines;
                        ic.ellipsis = Some(text.shape("…", &font));
                    }
                    return;
                }
                BoxKind::Block => at = only,
                BoxKind::Kept(k) => {
                    let el = k.el;
                    self.tree.faults.push(el);
                    return;
                }
                _ => return,
            }
        }
    }

    /// Trim the first (`start`) and last (`end`) formatted line in block
    /// container `node` (CSS Inline 3 §5.2): its own lines, or those of its
    /// first/last in-flow block without padding or border on that side.
    fn trim_text_box(&mut self, node: NodeId, start: bool, end: bool) {
        for (side, wanted) in [(0, start), (1, end)] {
            if !wanted {
                continue;
            }
            let mut at = node;
            loop {
                let n = self.tree.node_mut(at);
                match &mut n.kind {
                    BoxKind::Inline(ic) => {
                        if side == 0 {
                            ic.trim.0 = true;
                        } else {
                            ic.trim.1 = true;
                        }
                        break;
                    }
                    BoxKind::Block | BoxKind::Columns(_) => {}
                    BoxKind::Kept(k) => {
                        let el = k.el;
                        self.tree.faults.push(el);
                        break;
                    }
                    _ => break,
                }
                let in_flow = |c: &&NodeId| !is_out_of_flow(&self.tree.node(**c).style);
                let children = &self.tree.node(at).children;
                let next = if side == 0 {
                    children.iter().find(in_flow)
                } else {
                    children.iter().rev().find(in_flow)
                };
                let Some(&next) = next else { break };
                let child = self.tree.node(next);
                let s = &child.style;
                let (padding, border) = if side == 0 {
                    (s.padding.top, s.border_width.top)
                } else {
                    (s.padding.bottom, s.border_width.bottom)
                };
                if child.dom.is_some() {
                    if padding != LengthPercentage::ZERO || border != 0.0 {
                        break;
                    }
                    self.tree.trims_across = true;
                }
                at = next;
            }
        }
    }

    /// Whether `id` is more than white space and inline boxes around it.
    fn shows(&self, id: DomId) -> bool {
        if let Some(text) = self.doc.text(id) {
            return !text.trim_ascii().is_empty();
        }
        match self.style(id).map(|s| s.display) {
            None | Some(Display::None) => false,
            Some(Display::Inline)
                if !self
                    .doc
                    .element(id)
                    .is_some_and(|e| e.is("img") || e.is("br")) =>
            {
                self.doc.children(id).any(|c| self.shows(c))
            }
            Some(_) => true,
        }
    }

    /// In quirks mode a percentage of a box whose height its content decides
    /// is one of the next box around it with a height of its own, at last of
    /// the window: that height, as `height` states it.
    fn quirky_height(&self, id: DomId, style: &ComputedStyle) -> Option<f32> {
        if self.doc.quirks_mode != lumen_common::dom::QuirksMode::Quirks {
            return None;
        }
        let LengthPercentageAuto::Percent(part) = style.height else {
            return None;
        };
        let up = self.doc.flat_parent(id)?;
        let around = self.styles.get(up)?;
        let out_of_flow = matches!(style.position, Position::Absolute | Position::Fixed);
        if out_of_flow || !self.quirky_way(around) {
            return None;
        }
        Some(part * self.content_height(up)?)
    }

    /// Whether percentages look for a height beyond a box of this style.
    fn quirky_way(&self, style: &ComputedStyle) -> bool {
        style.height.is_auto()
            && !matches!(style.position, Position::Absolute | Position::Fixed)
            && matches!(style.display, Display::Block | Display::ListItem)
    }

    /// The height of the content of `id`, as far as styles tell.
    fn content_height(&self, id: DomId) -> Option<f32> {
        let mut inside = 0.0;
        let mut part = 1.0;
        let mut at = id;
        loop {
            let style = self.styles.get(at)?;
            let edges = vertical_edges(style);
            let own = match style.box_sizing {
                BoxSizing::BorderBox => edges,
                _ => 0.0,
            };
            let up = self.doc.flat_parent(at);
            let root = self.doc.document_element() == Some(at);
            let height = match style.height {
                LengthPercentageAuto::Px(height) => Some(height),
                LengthPercentageAuto::Percent(p) if root => Some(p * self.viewport.height),
                LengthPercentageAuto::Percent(p) => {
                    inside += part * own;
                    part *= p;
                    at = up?;
                    continue;
                }
                _ if !self.quirky_way(style) => return None,
                _ => None,
            };
            if let Some(height) = height {
                return Some((part * (height - own) - inside).max(0.0));
            }
            // (Only the outermost two leave room for their edges.)
            if root || self.doc.element(at).is_some_and(|e| e.is("body")) {
                let margin = |m: LengthPercentageAuto| m.resolve(0.0).unwrap_or(0.0);
                inside += part * (edges + margin(style.margin.top) + margin(style.margin.bottom));
            }
            if root {
                return Some((part * self.viewport.height - inside).max(0.0));
            }
            at = up?;
        }
    }

    /// In quirks mode the margin the style sheet of the browser gives to
    /// paragraphs, lists and headings is none at the top of the page and of a
    /// table cell, nor (`start` false) that of a paragraph at the bottom of a
    /// cell.
    fn quirky_margin(&mut self, id: DomId, style: &ComputedStyle, start: bool) -> bool {
        let html = |id| {
            self.doc
                .element(id)
                .filter(|e| e.namespace == Namespace::Html)
        };
        let Some(e) = html(id) else { return false };
        let em = match &*e.name {
            "p" => 1.0,
            _ if !start => return false,
            "ul" | "ol" | "dl" | "menu" | "dir" | "blockquote" | "pre" | "listing"
            | "plaintext" | "xmp" | "h3" => 1.0,
            "h1" => 0.67,
            "h2" => 0.83,
            "h4" => 1.33,
            "h5" => 1.67,
            "h6" => 2.33,
            _ => return false,
        };
        let margin = if start {
            style.margin.top
        } else {
            style.margin.bottom
        };
        if !matches!(margin, LengthPercentageAuto::Px(v) if (v - em * style.font_size).abs() < 0.01)
        {
            return false;
        }
        let mut at = id;
        loop {
            let mut beside = at;
            while let Some(next) = if start {
                self.doc.node(beside).prev_sibling()
            } else {
                self.doc.node(beside).next_sibling()
            } {
                beside = next;
                if self.shows(beside) {
                    return false;
                }
            }
            let Some(up) = self.doc.node(at).parent() else {
                return false;
            };
            let Some(e) = html(up) else { return false };
            match &*e.name {
                "td" | "th" => return true,
                "body" => return start,
                _ => {}
            }
            let Some(style) = self.style(up) else {
                return false;
            };
            let (border, padding) = if start {
                (style.border_width.top, style.padding.top)
            } else {
                (style.border_width.bottom, style.padding.bottom)
            };
            let through = style.display.is_inline_level() || style.display == Display::Block;
            if !through || border != 0.0 || padding.resolve(1.0) != 0.0 {
                return false;
            }
            // (What is in `up` depends on what is around it.)
            self.edged.insert(up);
            at = up;
        }
    }

    /// `ts` for the `<legend>` `id` of a fieldset: as wide as its content, at
    /// the place `text-align` names, and the fieldset's padding below it.
    fn fit_legend(&mut self, id: DomId, style: &ComputedStyle, ts: &mut taffy::Style) {
        if style.width.is_auto() {
            ts.size.width = taffy::Dimension::fit_content();
        }
        let auto = taffy::LengthPercentageAuto::auto();
        match style.text_align {
            TextAlign::Center | TextAlign::WebkitCenter => {
                (ts.margin.left, ts.margin.right) = (auto, auto);
            }
            TextAlign::Right | TextAlign::WebkitRight => ts.margin.left = auto,
            _ if style.direction == Direction::Rtl => ts.margin.left = auto,
            _ => {}
        }
        let below = self.doc.flat_parent(id).and_then(|p| self.styles.get(p));
        if let Some(LengthPercentage::Px(v)) = below.map(|p| p.padding.top) {
            let own = style.margin.bottom.resolve(0.0).unwrap_or(0.0);
            ts.margin.bottom = taffy::LengthPercentageAuto::length(own + v);
        }
    }

    /// The list item's marker: an outside marker is attached to `node`; an
    /// inside marker is returned as generated text to put in the first line.
    fn marker(
        &mut self,
        id: DomId,
        node: NodeId,
        style: &Arc<ComputedStyle>,
    ) -> Option<InsideMarker> {
        let pseudo = self.pseudo(id, PseudoElement::Marker);
        let ms = pseudo.clone().unwrap_or_else(|| style.clone());
        // An inline-level list item's marker is always inside.
        let outside =
            style.list_style_position == ListStylePosition::Outside && !style.inline_list_item;
        let generated = matches!(
            pseudo.as_ref().map(|p| &p.content),
            Some(Content::None | Content::Items(_))
        );
        if !generated && let Some(image) = self.marker_image(style, &ms, outside) {
            self.counters.list_item();
            return Some(InsideMarker::Image(image));
        }
        if outside
            && !generated
            && matches!(
                ms.list_style_type,
                ListStyleType::Disc | ListStyleType::Circle | ListStyleType::Square
            )
        {
            let metrics = self.text.font_metrics(&FontDescriptor::from_style(&ms));
            self.tree.node_mut(node).marker = Some(Box::new(Marker {
                shaped: ShapedText {
                    metrics,
                    ..ShapedText::default()
                },
                line_height: ms.line_height_with(&metrics),
                symbol: Some(ms.list_style_type),
                style: ms,
            }));
            return None;
        }
        let (text, mut ms) = self.marker_text(id, style)?;
        if !outside {
            if matches!(
                ms.list_style_type,
                ListStyleType::DisclosureOpen | ListStyleType::DisclosureClosed
            ) && !generated
            {
                // (Its symbol is no taller than the text.)
                let metrics = self.text.font_metrics(&FontDescriptor::from_style(&ms));
                let line = ms.line_height_with(&metrics);
                Arc::make_mut(&mut ms).line_height = LineHeight::Px(line);
            }
            return Some(InsideMarker::Text(text, ms));
        }
        let shaped = self.text.shape(&text, &FontDescriptor::from_style(&ms));
        let line_height = ms.line_height_with(&shaped.metrics);
        self.tree.node_mut(node).marker = Some(Box::new(Marker {
            shaped,
            line_height,
            style: ms,
            symbol: None,
        }));
        None
    }

    /// The box of a `list-style-image`, for the item's first line: an outside
    /// one hangs before its start. `None` without a picture.
    fn marker_image(
        &mut self,
        style: &ComputedStyle,
        marker: &Arc<ComputedStyle>,
        outside: bool,
    ) -> Option<NodeId> {
        let mut s = ComputedStyle::inherit_from(marker);
        s.display = Display::InlineBlock;
        let (w, h) = match style.list_style_image.as_deref()? {
            BorderImageSource::Url(url, density) => {
                let image = self.css_images?.get(url)?;
                s.background_image = Some(url.clone());
                (image.width as f32 / density, image.height as f32 / density)
            }
            BorderImageSource::Gradient(gradient) => {
                s.background_gradients = Arc::from([Arc::new(GradientLayer {
                    gradient: gradient.clone(),
                    geometry: LayerGeometry::default(),
                    urls_above: 0,
                })]);
                // (Half the ascent, as a default object size.)
                let metrics = self.text.font_metrics(&FontDescriptor::from_style(marker));
                let side = metrics.ascent / 2.0;
                (side, side)
            }
        };
        s.background_geometry = None;
        s.width = LengthPercentageAuto::Px(w);
        s.height = LengthPercentageAuto::Px(h);
        // Chrome's distance to the text.
        let gap = 7.0 * style.zoom();
        let before = LengthPercentageAuto::Px(if outside { -(w + gap) } else { 0.0 });
        let after = LengthPercentageAuto::Px(gap);
        (s.margin.left, s.margin.right) = match style.direction {
            Direction::Ltr => (before, after),
            Direction::Rtl => (after, before),
        };
        let role = Role {
            in_flow_parent: false,
            replaced: true,
        };
        let ts = self.taffy_style(&s, Inner::Flow, role);
        let kind = BoxKind::Replaced(Replaced {
            image: None,
            natural: Some((w, h)),
            ratio: None,
            video: None,
            controls: ControlsBar::None,
        });
        Some(self.tree.push(BoxNode::new(kind, None, Arc::new(s), ts)))
    }

    /// The marker's text and style; `None` when it has none.
    fn marker_text(
        &mut self,
        id: DomId,
        style: &Arc<ComputedStyle>,
    ) -> Option<(String, Arc<ComputedStyle>)> {
        let pseudo = self.pseudo(id, PseudoElement::Marker);
        let ms = pseudo.clone().unwrap_or_else(|| style.clone());
        let text = match pseudo.as_ref().map(|p| &p.content) {
            Some(Content::None) => None,
            Some(Content::Items(items)) => {
                let items = items.clone();
                self.counters.enter_pseudo(&ms, id);
                Some(self.counters.content_text(&items))
            }
            _ => marker_text(ms.list_style_type, self.counters.list_item()),
        }
        .filter(|t| !t.is_empty())?;
        Some((text, ms))
    }

    fn build_flow_children(
        &mut self,
        node: NodeId,
        id: DomId,
        style: &Arc<ComputedStyle>,
        inside_marker: Option<InsideMarker>,
    ) {
        let text = self.text;
        let mut flow = Flow {
            container: style.clone(),
            blocks: Vec::new(),
            run: None,
            open: Vec::new(),
            anon: None,
        };
        if let Some(marker) = inside_marker {
            let run = flow.run.get_or_insert_with(|| RunBuilder::new(text, style));
            marker.start(id, run);
        }
        if let Some(e) = self.doc.element(id)
            && e.is("details")
            && !self
                .doc
                .children(id)
                .any(|c| self.doc.element(c).is_some_and(|c| c.is("summary")))
        {
            // The summary it shows without one of its own.
            let mut run = RunBuilder::new(text, style);
            let kind = if e.has_attr("open") {
                ListStyleType::DisclosureOpen
            } else {
                ListStyleType::DisclosureClosed
            };
            let label = marker_text(kind, 0).unwrap_or_default() + "Details";
            let metrics = text.font_metrics(&FontDescriptor::from_style(style));
            let mut s = (**style).clone();
            s.line_height = LineHeight::Px(style.line_height_with(&metrics));
            run.push_generated(id, &label, &Arc::new(s));
            self.close_run(&mut flow, run);
        }
        self.collect_pseudo(id, PseudoElement::Before, &mut flow);
        self.collect_children(id, style, &mut flow);
        self.collect_pseudo(id, PseudoElement::After, &mut flow);
        self.finish_flow(node, flow);
    }

    /// A direct child that is a `column-span: all` box.
    fn is_span_child(&self, child: DomId) -> bool {
        self.style(child).is_some_and(|s| {
            s.column_span_all
                && !s.display.is_inline_level()
                && !matches!(s.display, Display::None | Display::Contents)
                && !is_out_of_flow(&s)
        })
    }

    /// Build a multi-column container's children: per-group anonymous
    /// wrappers (laid out at the column width) interleaved with its
    /// `column-span: all` boxes.
    fn build_columns_children(
        &mut self,
        node: NodeId,
        id: DomId,
        style: &Arc<ComputedStyle>,
        inside_marker: Option<InsideMarker>,
    ) {
        let children: Vec<DomId> = self.doc.layout_children(id).collect();
        let mut data = crate::columns::ColumnData::new(style);
        let mut boxes: Vec<NodeId> = Vec::new();
        let mut marker = inside_marker;
        let mut start = 0usize;
        let mut first = true;
        for i in 0..children.len() {
            if !self.is_span_child(children[i]) {
                continue;
            }
            self.build_column_group(
                id,
                style,
                &children[start..i],
                first,
                false,
                marker.take(),
                &mut boxes,
                &mut data,
            );
            first = false;
            if let Some(s) = self.style(children[i]) {
                let b = self.build_box(children[i], &s, ParentKind::Flow);
                boxes.push(b);
            }
            start = i + 1;
        }
        self.build_column_group(
            id,
            style,
            &children[start..],
            first,
            true,
            marker.take(),
            &mut boxes,
            &mut data,
        );
        let n = self.tree.node_mut(node);
        n.kind = BoxKind::Columns(Box::new(data));
        n.children = boxes;
    }

    /// One column group: an anonymous block wrapper holding the content
    /// between two spanning boxes (laid out at the used column width).
    #[allow(clippy::too_many_arguments)]
    fn build_column_group(
        &mut self,
        id: DomId,
        style: &Arc<ComputedStyle>,
        children: &[DomId],
        before: bool,
        after: bool,
        inside_marker: Option<InsideMarker>,
        boxes: &mut Vec<NodeId>,
        data: &mut crate::columns::ColumnData,
    ) {
        let mut flow = Flow {
            container: style.clone(),
            blocks: Vec::new(),
            run: None,
            open: Vec::new(),
            anon: None,
        };
        if let Some(marker) = inside_marker {
            let run = flow
                .run
                .get_or_insert_with(|| RunBuilder::new(self.text, style));
            marker.start(id, run);
        }
        if before {
            self.collect_pseudo(id, PseudoElement::Before, &mut flow);
        }
        self.collect_child_list(id, style, &mut flow, children);
        if after {
            self.collect_pseudo(id, PseudoElement::After, &mut flow);
        }
        if flow.blocks.is_empty() && flow.run.as_ref().is_none_or(|r| !r.significant) {
            return;
        }
        let wrapper_style = anon_style(style, Display::Block);
        let wrapper = self.tree.push(BoxNode::new(
            BoxKind::Block,
            None,
            wrapper_style,
            convert::anonymous_block(),
        ));
        self.finish_flow(wrapper, flow);
        data.groups.push(crate::columns::ColumnGroup {
            wrapper,
            breaks: vec![0.0],
            lifts: vec![0.0],
            height: 0.0,
        });
        boxes.push(wrapper);
    }

    /// Turn collected flow content into the container's children (or its
    /// own inline formatting context).
    fn finish_flow(&mut self, node: NodeId, mut flow: Flow<'_>) {
        let Some(mut run) = flow.run.take() else {
            self.tree.node_mut(node).children = flow.blocks;
            return;
        };
        if flow.blocks.is_empty() && run.has_place() {
            // The container itself establishes the inline formatting context.
            if run.significant {
                self.attach_first_line(&mut run);
            }
            let content = self.finish_run(run);
            let children = inline_children(&content);
            let n = self.tree.node_mut(node);
            n.kind = BoxKind::Inline(Box::new(content));
            n.children = children;
        } else {
            self.close_run(&mut flow, run);
            self.tree.node_mut(node).children = flow.blocks;
        }
    }

    /// A finished, significant run holds the next formatted line.
    fn attach_first_line(&mut self, run: &mut RunBuilder<'_>) {
        if let Some(p) = self.first_line.take() {
            run.set_first_line(p.style);
        }
    }

    /// Wrap a finished run in an anonymous block (or drop it if it has no line content).
    fn close_run(&mut self, flow: &mut Flow<'_>, mut run: RunBuilder<'_>) {
        if !run.has_place() {
            // Where `text-align` puts the start of the empty line.
            let rtl = flow.container.direction == Direction::Rtl;
            let part = match flow.container.text_align {
                TextAlign::Center | TextAlign::WebkitCenter => Some(0.5),
                TextAlign::Left | TextAlign::WebkitLeft if rtl => Some(0.0),
                TextAlign::Right | TextAlign::WebkitRight if !rtl => Some(1.0),
                TextAlign::End => Some(if rtl { 0.0 } else { 1.0 }),
                _ => None,
            };
            for &b in &run.out_of_flow {
                let n = self.tree.node_mut(b);
                if part.is_some() && n.style.float == Float::None && !n.style.block_origin {
                    n.taffy.item_static_align = part;
                }
            }
            flow.blocks.append(&mut run.out_of_flow);
            return;
        }
        run.set_indent_applies(flow.blocks.is_empty());
        if run.significant {
            self.attach_first_line(&mut run);
        }
        let content = self.finish_run(run);
        let children = inline_children(&content);
        let anon = flow
            .anon
            .get_or_insert_with(|| anon_style(&flow.container, Display::Block))
            .clone();
        let mut n = BoxNode::new(
            BoxKind::Inline(Box::new(content)),
            None,
            anon,
            convert::anonymous_lines(),
        );
        n.children = children;
        let id = self.tree.push(n);
        flow.blocks.push(id);
    }

    /// Collect the children of `parent`, wrapping runs of misparented table
    /// parts in anonymous tables.
    fn collect_children(
        &mut self,
        parent: DomId,
        parent_style: &Arc<ComputedStyle>,
        flow: &mut Flow<'a>,
    ) {
        if parent_style.containment.skips_contents {
            return;
        }
        if let Some(text) = self.own_text(parent, parent_style) {
            let system = self.text;
            flow.run
                .get_or_insert_with(|| RunBuilder::new(system, &flow.container))
                .push_generated(parent, &text, parent_style);
        }
        let children: Vec<DomId> = self.doc.layout_children(parent).collect();
        self.collect_child_list(parent, parent_style, flow, &children);
    }

    /// [`Self::collect_children`] over an explicit child range (multi-column
    /// groups split the children at `column-span: all` boxes).
    fn collect_child_list(
        &mut self,
        _parent: DomId,
        parent_style: &Arc<ComputedStyle>,
        flow: &mut Flow<'a>,
        children: &[DomId],
    ) {
        let doc = self.doc;
        let mut parts: Vec<DomId> = Vec::new();
        for &child in children {
            match self.style(child) {
                Some(s) if is_table_part(doc, child, s.display) => {
                    parts.push(child);
                    continue;
                }
                _ => {}
            }
            if !parts.is_empty() {
                if doc.text(child).is_some_and(is_whitespace) {
                    parts.push(child);
                    continue;
                }
                // Comments and undisplayed elements generate no box: they
                // do not end the run (GitHub's cookie banner puts a comment
                // between its icon and text cells).
                let boxless = match doc.element(child) {
                    Some(_) => self.style(child).is_none_or(|s| s.display == Display::None),
                    None => doc.text(child).is_none(),
                };
                if boxless {
                    continue;
                }
                self.flush_anon_table(&mut parts, parent_style, flow);
            }
            self.collect(child, parent_style, flow);
        }
        if !parts.is_empty() {
            self.flush_anon_table(&mut parts, parent_style, flow);
        }
    }

    fn flush_anon_table(
        &mut self,
        parts: &mut Vec<DomId>,
        parent_style: &Arc<ComputedStyle>,
        flow: &mut Flow<'a>,
    ) {
        let style = anon_style(parent_style, Display::Table);
        let nodes = std::mem::take(parts);
        // Preceding inline content comes first (it may hold the first line).
        if let Some(run) = flow.run.take() {
            self.close_run(flow, run);
        }
        let b = self.build_table(None, &style, ParentKind::Flow, &nodes);
        self.place_box(b, &style, flow);
    }

    /// Place a built box in the flow according to its outer display.
    fn place_box(&mut self, b: NodeId, style: &Arc<ComputedStyle>, flow: &mut Flow<'a>) {
        let text = self.text;
        if is_out_of_flow(style) {
            // An inline-level box stands on the line, though nothing may
            // follow to make it one; a block-level one after such stays
            // behind it (boxes are positioned in the order of the document,
            // which anchors rely on).
            let line = flow.run.as_ref();
            let on_line = style.float == Float::None
                && (!style.block_origin || line.is_some_and(|r| !r.out_of_flow.is_empty()));
            match flow.run.as_mut() {
                Some(run) if run.significant => {
                    if style.float != Float::None
                        && !matches!(style.position, Position::Absolute | Position::Fixed)
                    {
                        run.push_float(b);
                    } else {
                        run.push_abs(b);
                    }
                }
                _ if on_line => flow
                    .run
                    .get_or_insert_with(|| RunBuilder::new(text, &flow.container))
                    .push_abs(b),
                _ => flow.blocks.push(b),
            }
            return;
        }
        if style.display.is_inline_level() {
            self.first_letter = None;
            flow.run
                .get_or_insert_with(|| RunBuilder::new(text, &flow.container))
                .push_atomic(b);
            return;
        }
        // Block-level: split any open run.
        if let Some(run) = flow.run.take() {
            self.close_run(flow, run);
        }
        flow.blocks.push(b);
        if !flow.open.is_empty() {
            let mut run = RunBuilder::new(text, &flow.container);
            for (d, s) in &flow.open {
                run.open_box(*d, s, false);
            }
            flow.run = Some(run);
        }
    }

    /// `::before`/`::after` of `el` as a child of the current flow.
    fn collect_pseudo(&mut self, el: DomId, which: PseudoElement, flow: &mut Flow<'a>) {
        let Some(ps) = self.pseudo(el, which) else {
            return;
        };
        let Content::Items(items) = &ps.content else {
            return;
        };
        if !ps.is_displayed() {
            return;
        }
        self.counters.enter_pseudo(&ps, el);
        let content = self.counters.content_text(items);
        let image = ps.content_image().cloned();
        if ps.display == Display::Inline && !is_out_of_flow(&ps) {
            let text = self.text;
            let run = flow
                .run
                .get_or_insert_with(|| RunBuilder::new(text, &flow.container));
            run.open_box(el, &ps, true);
            match &image {
                Some(url) => {
                    let b = self.content_box(el, &ps, url, ParentKind::Flow);
                    run.push_atomic(b);
                }
                None if !content.is_empty() => run.push_generated(el, &content, &ps),
                None => {}
            }
            run.close_box();
            return;
        }
        let b = self.build_pseudo_box(el, &ps, &content, ParentKind::Flow);
        self.place_box(b, &ps, flow);
    }

    /// A block-level, atomic or out-of-flow generated box with its text.
    fn build_pseudo_box(
        &mut self,
        el: DomId,
        ps: &Arc<ComputedStyle>,
        content: &str,
        parent: ParentKind,
    ) -> NodeId {
        if let Some(url) = ps.content_image() {
            return self.content_box(el, ps, url, parent);
        }
        let role = Role {
            in_flow_parent: parent == ParentKind::Flow,
            replaced: false,
        };
        let inner = convert::inner_display(ps);
        let mut ts = self.taffy_style(ps, inner, role);
        if inner == Inner::Table && role.in_flow_parent {
            // No margin collapses through it, even when it is empty (the
            // classic clearfix).
            ts.overflow = taffy::Point {
                x: taffy::Overflow::Hidden,
                y: taffy::Overflow::Clip,
            };
        }
        // In a flex or grid container the text is an anonymous item.
        let items = matches!(inner, Inner::Flex | Inner::Grid);
        let style = if items {
            anon_style(ps, Display::Block)
        } else {
            ps.clone()
        };
        let mut run = RunBuilder::new(self.text, &style);
        if !content.is_empty() {
            run.push_generated(el, content, &style);
        }
        let mut kind = if run.significant {
            BoxKind::Inline(Box::new(self.finish_run(run)))
        } else {
            BoxKind::Block
        };
        let mut children = Vec::new();
        if items {
            if matches!(kind, BoxKind::Inline(_)) {
                let ts = convert::anonymous_block();
                children.push(self.tree.push(BoxNode::new(kind, None, style, ts)));
            }
            kind = if inner == Inner::Grid {
                BoxKind::Grid
            } else {
                BoxKind::Flex
            };
        }
        let mut node = BoxNode::new(kind, Some(el), ps.clone(), ts);
        node.children = children;
        self.tree.push(node)
    }

    fn collect(&mut self, child: DomId, parent_style: &Arc<ComputedStyle>, flow: &mut Flow<'a>) {
        let doc = self.doc;
        let text = self.text;
        match &doc.node(child).data {
            // (Its elements are hidden by the user agent sheet.)
            NodeData::Text(_)
                if doc.node(child).parent() != self.opened
                    && doc
                        .node(child)
                        .parent()
                        .and_then(|p| doc.element(p))
                        .is_some_and(|p| p.is("details") && !p.has_attr("open")) => {}
            NodeData::Text(t) => {
                if let Some(p) = self.first_letter.clone()
                    && flow.run.as_ref().is_none_or(RunBuilder::is_empty)
                {
                    match first_letter_range(t) {
                        Some((s, e)) => {
                            self.first_letter = None;
                            self.push_first_letter(child, t, s, e, &p, parent_style, flow);
                            return;
                        }
                        None if is_whitespace(t) => {}
                        None => self.first_letter = None,
                    }
                }
                flow.run
                    .get_or_insert_with(|| RunBuilder::new(text, &flow.container))
                    .push_text(child, t, 0, parent_style, false);
            }
            NodeData::Element(e) => {
                let Some(style) = self.style(child) else {
                    return;
                };
                match style.display {
                    Display::None | Display::TableColumn => return,
                    Display::Contents => {
                        self.counters
                            .enter(e, &style, doc.flat_parent(child).unwrap_or(child));
                        self.collect_pseudo(child, PseudoElement::Before, flow);
                        self.collect_children(child, &style, flow);
                        self.collect_pseudo(child, PseudoElement::After, flow);
                        self.counters.leave(child);
                        return;
                    }
                    _ => {}
                }
                if e.is("br") {
                    self.first_letter = None;
                    flow.run
                        .get_or_insert_with(|| RunBuilder::new(text, &flow.container))
                        .push_br(child, &style);
                    return;
                }
                let replaced = crate::math::is_math(e)
                    || self.replaced(child, e, &style).is_some()
                    || self.control(e, &style).is_some()
                    || e.namespace == Namespace::Html && (e.is("progress") || e.is("meter"));
                if style.display == Display::Inline && !replaced && !is_out_of_flow(&style) {
                    self.counters
                        .enter(e, &style, doc.flat_parent(child).unwrap_or(child));
                    flow.run
                        .get_or_insert_with(|| RunBuilder::new(text, &flow.container))
                        .open_box(child, &style, true);
                    if let Some(a) = &style.anchor {
                        let st = self.tree.anchors.get_or_insert_default();
                        if !a.names.is_empty() {
                            st.named.push(Named::Inline(child));
                        }
                    }
                    flow.open.push((child, style.clone()));
                    if style.inline_list_item
                        && let Some((marker, ms)) = self.marker_text(child, &style)
                        && let Some(run) = flow.run.as_mut()
                    {
                        run.open_box(child, &ms, true);
                        run.push_generated(child, &marker, &ms);
                        run.close_box();
                    }
                    self.collect_pseudo(child, PseudoElement::Before, flow);
                    if is_display(&style, "ruby") {
                        self.collect_ruby(child, &style, flow);
                    } else {
                        self.collect_children(child, &style, flow);
                    }
                    self.collect_pseudo(child, PseudoElement::After, flow);
                    flow.open.pop();
                    if let Some(run) = flow.run.as_mut() {
                        run.close_box();
                    }
                    self.counters.leave(child);
                    return;
                }
                // A block-level box splits the run *before* it is built, so the
                // preceding inline content keeps the container's first line.
                if !is_out_of_flow(&style)
                    && !style.display.is_inline_level()
                    && let Some(run) = flow.run.take()
                {
                    self.close_run(flow, run);
                }
                let b = self.build_box(child, &style, ParentKind::Flow);
                self.place_box(b, &style, flow);
            }
            _ => {}
        }
    }

    /// The children of a `<ruby>`: each annotation with the base before it.
    fn collect_ruby(&mut self, id: DomId, style: &Arc<ComputedStyle>, flow: &mut Flow<'a>) {
        let doc = self.doc;
        // The character at the inner side of a neighbour.
        let edge = |nodes: &[DomId], last: bool| -> Option<char> {
            let mut text = String::new();
            for &n in nodes {
                match doc.text(n) {
                    Some(t) => text.push_str(t),
                    None => text.push_str(&doc.text_content(n)),
                }
            }
            if last {
                text.chars().next_back()
            } else {
                text.chars().next()
            }
        };
        let siblings: Vec<DomId> = doc
            .flat_parent(id)
            .map(|p| doc.flat_children(p).collect())
            .unwrap_or_default();
        let at = siblings.iter().position(|&n| n == id);
        let outside = |step: isize| {
            let i = at?.checked_add_signed(step)?;
            edge(&[*siblings.get(i)?], step < 0)
        };
        let mut previous = outside(-1);
        let children: Vec<DomId> = doc
            .flat_children(id)
            .filter(|&c| match doc.element(c) {
                Some(_) => self.style(c).is_some_and(|s| s.display != Display::None),
                None => doc.text(c).is_some(),
            })
            .collect();
        let is_text = |c: DomId| {
            self.style(c)
                .is_some_and(|s| is_display(&s, "ruby-text") && !is_out_of_flow(&s))
        };
        let ends: Vec<usize> = (0..children.len())
            .filter(|&i| doc.element(children[i]).is_some() && is_text(children[i]))
            .collect();
        let mut start = 0;
        for &end in &ends {
            let base = &children[start..end];
            start = end + 1;
            let next = match children.get(start) {
                Some(&n) => edge(&[n], false),
                None => outside(1),
            };
            let breaks = |a: Option<char>, b: Option<char>| match (a, b) {
                (Some(a), Some(b)) => {
                    let pair = String::from_iter([a, b]);
                    self.text
                        .shape(&pair, &FontDescriptor::from_style(style))
                        .breaks
                        .iter()
                        .any(|at| at.offset == a.len_utf8())
                }
                _ => true,
            };
            let column = crate::tree::RubyColumn {
                under: style
                    .property_text("ruby-position")
                    .is_some_and(|p| &**p == "under"),
                break_before: breaks(previous, edge(base, false)),
                break_after: breaks(edge(base, true), next),
            };
            previous = edge(base, true);
            let b = self.ruby_column(style, base, children[end], column);
            flow.run
                .get_or_insert_with(|| RunBuilder::new(self.text, &flow.container))
                .push_atomic(b);
        }
        self.collect_child_list(id, style, flow, &children[start..]);
    }

    /// The box of the ruby base `base` with the annotation `rt`.
    fn ruby_column(
        &mut self,
        style: &Arc<ComputedStyle>,
        base: &[DomId],
        rt: DomId,
        column: crate::tree::RubyColumn,
    ) -> NodeId {
        let doc = self.doc;
        let mut above = (*self.style(rt).expect("an annotation has a style")).clone();
        above.display = Display::Block;
        let mut below = ComputedStyle::inherit_from(style);
        below.display = Display::Block;
        let metrics = self.text.font_metrics(&FontDescriptor::from_style(style));
        below.line_height = LineHeight::Px(metrics.ascent.round() + metrics.descent.round());
        let align = style
            .property_text("ruby-align")
            .map_or("space-around", |a| &**a);
        let widths = [
            self.plain_width(base, &below),
            self.plain_width(&doc.flat_children(rt).collect::<Vec<_>>(), &above),
        ];
        let widest = widths[0].0.max(widths[1].0);
        for (s, (width, count)) in [&mut below, &mut above].into_iter().zip(widths) {
            s.text_align = match align {
                "start" => TextAlign::Start,
                _ => TextAlign::Center,
            };
            // Ideographs spread over the free space.
            let free = widest - width;
            if count > 0 && free > 0.0 {
                let (gap, indent) = match align {
                    "space-around" => (free / count as f32, free / count as f32 / 2.0),
                    "space-between" if count > 1 => (free / (count - 1) as f32, 0.0),
                    _ => continue,
                };
                s.text_align = TextAlign::Start;
                s.letter_spacing += gap;
                s.text_indent = LengthPercentage::Px(indent);
                // (The gap after the last one needs no room.)
                s.white_space = WhiteSpace::Nowrap;
            }
        }
        if above.line_height == LineHeight::Normal {
            let metrics = self.text.font_metrics(&FontDescriptor::from_style(&above));
            above.line_height = LineHeight::Px(metrics.ascent.round() + metrics.descent.round());
        }
        // The room after the last ideograph takes no space.
        let trailing = -below.text_indent.resolve(0.0);
        above.margin.right = LengthPercentageAuto::Px(-above.text_indent.resolve(0.0));
        let below = Arc::new(below);
        let mut flow = Flow {
            container: below.clone(),
            blocks: Vec::new(),
            run: None,
            open: Vec::new(),
            anon: None,
        };
        self.collect_child_list(rt, &below, &mut flow, base);
        if let Some(run) = flow.run.take() {
            self.close_run(&mut flow, run);
        }
        let mut block = BoxNode::new(BoxKind::Block, None, below, convert::anonymous_block());
        for &line in &flow.blocks {
            if let BoxKind::Inline(ic) = &mut self.tree.node_mut(line).kind {
                ic.tight = true;
                for b in &mut ic.boxes {
                    b.font = b.font.tight();
                }
            }
        }
        block.taffy.margin.right = taffy::LengthPercentageAuto::length(trailing);
        block.children = flow.blocks;
        let block = self.tree.push(block);
        let annotation = self.build_box(rt, &Arc::new(above), ParentKind::Flow);
        let outer = anon_style(style, Display::InlineBlock);
        let role = Role {
            in_flow_parent: false,
            replaced: false,
        };
        let ts = self.taffy_style(&outer, Inner::Flow, role);
        let mut node = BoxNode::new(BoxKind::Block, None, outer, ts);
        node.children = if column.under {
            vec![block, annotation]
        } else {
            vec![annotation, block]
        };
        node.ruby = Some(column);
        self.tree.push(node)
    }

    /// The width of the text `nodes`, and its number of characters when all
    /// of them are ideographs or kana (0 otherwise).
    fn plain_width(&self, nodes: &[DomId], style: &ComputedStyle) -> (f32, usize) {
        let mut text = String::new();
        let mut plain = true;
        for &n in nodes {
            match self.doc.text(n) {
                Some(t) => text.push_str(t),
                None => {
                    plain = false;
                    text.push_str(&self.doc.text_content(n));
                }
            }
        }
        let text = text.trim();
        let cjk = |c: char| matches!(c, '\u{3005}'..='\u{3007}' | '\u{3041}'..='\u{30FF}' | '\u{3400}'..='\u{9FFF}' | '\u{F900}'..='\u{FAFF}' | '\u{20000}'..='\u{3FFFF}');
        let count = if plain && text.chars().all(cjk) {
            text.chars().count()
        } else {
            0
        };
        let width = self
            .text
            .shape(text, &FontDescriptor::from_style(style))
            .width;
        (
            width + style.letter_spacing * text.chars().count() as f32,
            count,
        )
    }

    /// Split a text node for `::first-letter` (range `s..e` of `t`).
    #[allow(clippy::too_many_arguments)]
    fn push_first_letter(
        &mut self,
        node: DomId,
        t: &str,
        s: usize,
        e: usize,
        p: &Pending,
        parent_style: &Arc<ComputedStyle>,
        flow: &mut Flow<'a>,
    ) {
        let text = self.text;
        let initial = self.initial_letter(&p.style, parent_style, &t[s..e]);
        let ls = initial.as_ref().unwrap_or(&p.style);
        if ls.float != Float::None {
            let ts = self.taffy_style(
                ls,
                Inner::Flow,
                Role {
                    in_flow_parent: true,
                    replaced: false,
                },
            );
            let mut letter = RunBuilder::new(text, ls);
            letter.push_text(node, &t[s..e], s, ls, false);
            let content = self.finish_run(letter);
            let b = self.tree.push(BoxNode::new(
                BoxKind::Inline(Box::new(content)),
                Some(p.element),
                ls.clone(),
                ts,
            ));
            let run = flow
                .run
                .get_or_insert_with(|| RunBuilder::new(text, &flow.container));
            run.push_text(node, &t[..s], 0, parent_style, false);
            // Make the float part of the line content's run.
            run.push_float(b);
        } else {
            let run = flow
                .run
                .get_or_insert_with(|| RunBuilder::new(text, &flow.container));
            run.push_text(node, &t[..s], 0, parent_style, false);
            run.open_box(p.element, ls, true);
            run.push_text(node, &t[s..e], s, ls, false);
            run.close_box();
        }
        flow.run
            .get_or_insert_with(|| RunBuilder::new(text, &flow.container))
            .push_text(node, &t[e..], e, parent_style, false);
    }

    /// The style of an `initial-letter`: a float as high as its lines, from
    /// the height of capitals on the first to the baseline of the last, and
    /// as wide as its ink.
    fn initial_letter(
        &mut self,
        style: &Arc<ComputedStyle>,
        around: &ComputedStyle,
        letter: &str,
    ) -> Option<Arc<ComputedStyle>> {
        let value = style.property_text("initial-letter")?;
        let mut words = value.split(' ');
        let size: f32 = words.next()?.parse().ok()?;
        let sink = match words.next() {
            Some("raise") => 1.0,
            None | Some("drop") => size.floor(),
            Some(n) => n.parse().ok()?,
        };
        let metrics = self.text.font_metrics(&FontDescriptor::from_style(around));
        let line = around.line_height_with(&metrics);
        let (ascent, descent) = (metrics.ascent.round(), metrics.descent.round());
        let baseline = ((line - ascent - descent) / 2.0).floor() + ascent;
        let cap = |m: &FontMetrics, size: f32| match m.cap_height {
            c if c > 0.0 => c,
            _ => size * 0.7,
        };
        let height = (size - 1.0) * line + cap(&metrics, around.font_size).ceil();
        // The font whose capitals are that high.
        let own = self.text.font_metrics(&FontDescriptor::from_style(style));
        let mut s = (**style).clone();
        s.font_size = style.font_size * height / cap(&own, style.font_size).max(0.01);
        let font = FontDescriptor::from_style(&s);
        let m = self.text.font_metrics(&font);
        s.line_height =
            LineHeight::Px((2.0 * height - m.ascent.round() + m.descent.round()).max(0.0));
        s.height = LengthPercentageAuto::Px(height);
        s.box_sizing = BoxSizing::ContentBox;
        s.float = match around.direction {
            Direction::Ltr => Float::Left,
            Direction::Rtl => Float::Right,
        };
        let raised = (size - sink) * line;
        let px = |v: LengthPercentageAuto| match v {
            LengthPercentageAuto::Px(v) => v,
            _ => 0.0,
        };
        let top = baseline - cap(&metrics, around.font_size).ceil();
        s.margin.top = LengthPercentageAuto::Px(px(s.margin.top) + top - raised);
        let shaped = self.text.shape(letter, &font);
        if let Some((from, to)) = ink_span(self.text, &shaped, s.font_size) {
            s.width = LengthPercentageAuto::Px(to.ceil() - from.floor());
            s.text_indent = LengthPercentage::Px(-from.floor());
        }
        s.white_space = WhiteSpace::Pre;
        self.raised = self.raised.max(raised.max(0.0));
        Some(Arc::new(s))
    }

    /// Children of a flex/grid container (blockified; text runs become anonymous items).
    fn build_item_children(&mut self, id: DomId, style: &Arc<ComputedStyle>) -> Vec<NodeId> {
        let mut items: Vec<(i32, NodeId)> = Vec::new();
        let mut run: Option<RunBuilder<'a>> = None;
        let mut anon: Option<Arc<ComputedStyle>> = None;
        self.pseudo_item(
            id,
            PseudoElement::Before,
            style,
            &mut items,
            &mut run,
            &mut anon,
        );
        self.collect_items(id, style, style, &mut items, &mut run, &mut anon);
        self.pseudo_item(
            id,
            PseudoElement::After,
            style,
            &mut items,
            &mut run,
            &mut anon,
        );
        self.flush_item_run(style, &mut items, &mut run, &mut anon);
        items.sort_by_key(|&(order, _)| order);
        if matches!(style.display, Display::Flex | Display::InlineFlex) {
            for &(_, item) in &items {
                self.calculated_basis(item, style);
            }
        }
        items.into_iter().map(|(_, n)| n).collect()
    }

    /// `flex-basis: calc-size()`: the main size of `item` is that (its own
    /// `width` or `height` does not count then), where the flex layout asks
    /// for the size of its contents.
    fn calculated_basis(&mut self, item: NodeId, parent: &ComputedStyle) {
        let node = self.tree.node_mut(item);
        let basis = node.style.flex_basis;
        if !matches!(basis, LengthPercentageAuto::Size(..)) {
            return;
        }
        let row = matches!(
            parent.flex_direction,
            lumen_common::style::FlexDirection::Row
                | lumen_common::style::FlexDirection::RowReverse
        );
        let mut style = (*node.style).clone();
        // (Chrome: the function of an automatic basis does not count.)
        if matches!(
            basis,
            LengthPercentageAuto::Size(lumen_common::style::SizeBasis::Auto, _)
        ) {
            node.taffy.flex_basis = taffy::Dimension::auto();
            return;
        }
        if row != parent.writing_mode.is_vertical() {
            style.width = basis;
            node.taffy.size.width = taffy::Dimension::auto();
        } else {
            style.height = basis;
            node.taffy.size.height = taffy::Dimension::auto();
        }
        node.style = Arc::new(style);
        node.taffy.flex_basis = taffy::Dimension::auto();
    }

    fn pseudo_item(
        &mut self,
        el: DomId,
        which: PseudoElement,
        container: &Arc<ComputedStyle>,
        items: &mut Vec<(i32, NodeId)>,
        run: &mut Option<RunBuilder<'a>>,
        anon: &mut Option<Arc<ComputedStyle>>,
    ) {
        let Some(ps) = self.pseudo(el, which) else {
            return;
        };
        let Content::Items(list) = &ps.content else {
            return;
        };
        if !ps.is_displayed() {
            return;
        }
        self.flush_item_run(container, items, run, anon);
        self.counters.enter_pseudo(&ps, el);
        let content = self.counters.content_text(list);
        let b = self.build_pseudo_box(el, &ps, &content, ParentKind::Item);
        items.push((ps.order, b));
    }

    fn collect_items(
        &mut self,
        parent: DomId,
        container: &Arc<ComputedStyle>,
        parent_style: &Arc<ComputedStyle>,
        items: &mut Vec<(i32, NodeId)>,
        run: &mut Option<RunBuilder<'a>>,
        anon: &mut Option<Arc<ComputedStyle>>,
    ) {
        if parent_style.containment.skips_contents {
            return;
        }
        let doc = self.doc;
        if let Some(text) = self.own_text(parent, parent_style) {
            let anon_style = anon
                .get_or_insert_with(|| anon_style(container, Display::Block))
                .clone();
            run.get_or_insert_with(|| RunBuilder::new(self.text, &anon_style))
                .push_generated(parent, &text, &anon_style);
        }
        let mut parts: Vec<DomId> = Vec::new();
        for child in doc.layout_children(parent) {
            if let Some(s) = self.style(child)
                && is_table_part(doc, child, s.display)
            {
                parts.push(child);
                continue;
            }
            if !parts.is_empty() {
                if doc.text(child).is_some_and(is_whitespace) {
                    continue;
                }
                self.flush_item_run(container, items, run, anon);
                let style = anon_style(container, Display::Table);
                let nodes = std::mem::take(&mut parts);
                let b = self.build_table(None, &style, ParentKind::Item, &nodes);
                items.push((0, b));
            }
            match &doc.node(child).data {
                NodeData::Text(t) => {
                    if run.is_none() && is_whitespace(t) {
                        continue;
                    }
                    let anon_style = anon
                        .get_or_insert_with(|| anon_style(container, Display::Block))
                        .clone();
                    run.get_or_insert_with(|| RunBuilder::new(self.text, &anon_style))
                        .push_text(child, t, 0, parent_style, false);
                }
                NodeData::Element(e) => {
                    let Some(style) = self.style(child) else {
                        continue;
                    };
                    match style.display {
                        Display::None | Display::TableColumn => continue,
                        Display::Contents => {
                            self.counters.enter(e, &style, parent);
                            self.pseudo_item(
                                child,
                                PseudoElement::Before,
                                container,
                                items,
                                run,
                                anon,
                            );
                            self.collect_items(child, container, &style, items, run, anon);
                            self.pseudo_item(
                                child,
                                PseudoElement::After,
                                container,
                                items,
                                run,
                                anon,
                            );
                            self.counters.leave(child);
                            continue;
                        }
                        _ => {}
                    }
                    if e.is("br") {
                        // Part of the text around it, not an item.
                        let anon_style = anon
                            .get_or_insert_with(|| anon_style(container, Display::Block))
                            .clone();
                        run.get_or_insert_with(|| RunBuilder::new(self.text, &anon_style))
                            .push_br(child, &style);
                        continue;
                    }
                    self.flush_item_run(container, items, run, anon);
                    let order = if matches!(style.position, Position::Absolute | Position::Fixed) {
                        0
                    } else {
                        style.order
                    };
                    let b = self.build_box(child, &style, ParentKind::Item);
                    items.push((order, b));
                }
                _ => {}
            }
        }
        if !parts.is_empty() {
            self.flush_item_run(container, items, run, anon);
            let style = anon_style(container, Display::Table);
            let b = self.build_table(None, &style, ParentKind::Item, &parts);
            items.push((0, b));
        }
    }

    fn flush_item_run(
        &mut self,
        container: &Arc<ComputedStyle>,
        items: &mut Vec<(i32, NodeId)>,
        run: &mut Option<RunBuilder<'a>>,
        anon: &mut Option<Arc<ComputedStyle>>,
    ) {
        let Some(r) = run.take() else { return };
        if !r.significant {
            return;
        }
        let content = self.finish_run(r);
        let style = anon.clone().unwrap_or_else(|| container.clone());
        let mut n = BoxNode::new(
            BoxKind::Inline(Box::new(content)),
            None,
            style,
            convert::anonymous_block(),
        );
        if let BoxKind::Inline(c) = &n.kind {
            n.children = inline_children(c);
        }
        let id = self.tree.push(n);
        items.push((0, id));
    }

    // --- tables ------------------------------------------------------------------

    /// `children` with `display: contents` elements replaced by their
    /// children and undisplayed elements dropped.
    fn flatten(&mut self, children: &[DomId], out: &mut Vec<DomId>) {
        for &c in children {
            match self.style(c) {
                Some(s) if s.display == Display::Contents => {
                    let grand: Vec<DomId> = self.doc.layout_children(c).collect();
                    self.flatten(&grand, out);
                }
                Some(s) if s.display == Display::None => {}
                Some(_) => out.push(c),
                None if self.doc.text(c).is_some() => out.push(c),
                None => {}
            }
        }
    }

    /// Build a table wrapper + grid for `dom` (`None`: anonymous table) whose
    /// content is `children`.
    fn build_table(
        &mut self,
        dom: Option<DomId>,
        style: &Arc<ComputedStyle>,
        parent: ParentKind,
        children: &[DomId],
    ) -> NodeId {
        // Wrapper: margins, position, float, width; paints nothing itself.
        let role = Role {
            in_flow_parent: parent == ParentKind::Flow,
            replaced: false,
        };
        let mut wts = self.taffy_style(style, Inner::Table, role);
        wts.padding = taffy::Rect::zero();
        wts.border = taffy::Rect::zero();
        wts.box_sizing = taffy::BoxSizing::BorderBox;
        wts.size.height = taffy::Dimension::auto();
        wts.min_size.height = taffy::LengthPercentageAuto::auto();
        wts.max_size.height = taffy::LengthPercentageAuto::auto();
        if let Some(id) = dom
            && let Some(kept) = self.keep_box(id, style, parent, Some(0), &wts)
        {
            return kept;
        }
        let mut ws = (**style).clone();
        ws.background_color = Color::TRANSPARENT;
        ws.background_image = None;
        ws.background_layers = Arc::from([]);
        ws.background_gradients = Arc::from([]);
        ws.border_width = lumen_common::geom::Edges::all(0.0);
        ws.border_style = lumen_common::geom::Edges::all(BorderStyle::None);
        ws.padding = lumen_common::geom::Edges::all(LengthPercentage::ZERO);
        ws.overflow_x = Overflow::Visible;
        ws.overflow_y = Overflow::Visible;
        let wrapper = self
            .tree
            .push(BoxNode::new(BoxKind::TableWrapper, None, Arc::new(ws), wts));
        self.tree.node_mut(wrapper).table = dom;

        // Grid: borders, padding, background; the table's `height` is its minimum.
        let mut gs = (**style).clone();
        gs.position = Position::Static;
        gs.z_index = None;
        gs.float = Float::None;
        gs.inset = lumen_common::geom::Edges::all(LengthPercentageAuto::Auto);
        gs.margin = lumen_common::geom::Edges::all(LengthPercentageAuto::ZERO);
        gs.opacity = 1.0;
        // The mask applies once, to the wrapper (table + captions).
        gs.mask_image = lumen_common::style::MaskImage::None;
        let gs = Arc::new(gs);
        let mut gts = self.taffy_style(&gs, Inner::Flow, Role::default());
        gts.size = taffy::Size::auto();
        gts.max_size = taffy::Size::auto();
        gts.min_size = taffy::Size {
            width: taffy::LengthPercentageAuto::auto(),
            height: Conv {
                calcs: &mut self.tree.calcs,
            }
            .lpa(style.height),
        };
        gts.item_is_table = false;
        let collapse = style.border_collapse == BorderCollapse::Collapse;
        let grid = self
            .tree
            .push(BoxNode::new(BoxKind::Block, dom, gs.clone(), gts));

        let mut flat = Vec::with_capacity(children.len());
        self.flatten(children, &mut flat);
        let mut captions: Vec<NodeId> = Vec::new();
        let mut groups: Vec<GroupB> = Vec::new();
        let mut col_widths: Vec<LengthPercentageAuto> = Vec::new();
        let mut column_boxes = Vec::new();
        // Consecutive rows / stray content outside row groups.
        let mut stray_rows: Vec<RowB> = Vec::new();
        let mut stray_cells: Vec<DomId> = Vec::new();
        let doc = self.doc;
        let parent_dom = dom
            .or_else(|| children.first().and_then(|&c| doc.flat_parent(c)))
            .unwrap_or_else(|| doc.root());
        if let Some(el) = dom {
            stray_rows.extend(self.generated_row(el, &gs, PseudoElement::Before));
        }
        for &c in &flat {
            let s = self.style(c);
            let display = s.as_ref().map(|s| s.display);
            match display {
                Some(Display::TableCaption) => {
                    self.flush_stray(
                        &gs,
                        &mut stray_rows,
                        &mut stray_cells,
                        parent_dom,
                        &mut groups,
                    );
                    let s = s.expect("styled");
                    let b = self.build_box(c, &s, ParentKind::Item);
                    captions.push(b);
                }
                Some(Display::TableColumn) => {
                    self.columns(c, &mut col_widths, &mut column_boxes);
                }
                Some(Display::TableRowGroup) => {
                    self.flush_stray(
                        &gs,
                        &mut stray_rows,
                        &mut stray_cells,
                        parent_dom,
                        &mut groups,
                    );
                    let s = s.expect("styled");
                    let g = self.build_group(c, &s);
                    groups.push(g);
                }
                Some(Display::TableRow) => {
                    if !stray_cells.is_empty() {
                        let cells = std::mem::take(&mut stray_cells);
                        let r = self.anon_row(&gs, &cells, parent_dom);
                        stray_rows.push(r);
                    }
                    let s = s.expect("styled");
                    let r = self.build_row(c, &s);
                    stray_rows.push(r);
                }
                _ => {
                    if doc.text(c).is_some_and(is_whitespace) {
                        continue;
                    }
                    stray_cells.push(c);
                }
            }
        }
        if let Some(row) = dom.and_then(|el| self.generated_row(el, &gs, PseudoElement::After)) {
            if !stray_cells.is_empty() {
                let cells = std::mem::take(&mut stray_cells);
                let r = self.anon_row(&gs, &cells, parent_dom);
                stray_rows.push(r);
            }
            stray_rows.push(row);
        }
        self.flush_stray(
            &gs,
            &mut stray_rows,
            &mut stray_cells,
            parent_dom,
            &mut groups,
        );

        // Visual group order: first header, bodies, first footer.
        let head = groups.iter().position(|g| g.kind == 0);
        let foot = groups.iter().position(|g| g.kind == 2);
        let mut order: Vec<usize> = Vec::with_capacity(groups.len());
        order.extend(head);
        order.extend((0..groups.len()).filter(|&i| Some(i) != head && Some(i) != foot));
        order.extend(foot);

        // Slot grid.
        let mut data = TableData {
            hspacing: if collapse {
                0.0
            } else {
                style.border_spacing.width
            },
            vspacing: if collapse {
                0.0
            } else {
                style.border_spacing.height
            },
            fixed: style.table_layout == TableLayout::Fixed && !style.width.is_auto(),
            quirks: self.doc.quirks_mode == lumen_common::dom::QuirksMode::Quirks,
            fills: style.table_layout == TableLayout::Fixed
                && matches!(style.width, LengthPercentageAuto::Percent(_)),
            rtl: style.direction == Direction::Rtl,
            ..TableData::default()
        };
        let mut occupied: Vec<Vec<bool>> = Vec::new();
        let mut cols = col_widths.len() as u32;
        let mut group_nodes = Vec::with_capacity(groups.len());
        for (gi, &g) in order.iter().enumerate() {
            let group = &groups[g];
            group_nodes.push(group.node);
            let first = data.rows.len();
            let last = first + group.rows.len();
            for (ri, row) in group.rows.iter().enumerate() {
                let r = first + ri;
                data.rows.push(RowInfo {
                    node: row.node,
                    group: gi as u32,
                    height: row.height,
                });
                if occupied.len() <= r {
                    occupied.resize(r + 1, Vec::new());
                }
                let mut col = 0usize;
                for &(cell, colspan, rowspan) in &row.cells {
                    while occupied[r].get(col).copied().unwrap_or(false) {
                        col += 1;
                    }
                    let rowspan = if rowspan == 0 {
                        last - r
                    } else {
                        (rowspan as usize).min(last - r)
                    };
                    let colspan = colspan as usize;
                    for rr in r..r + rowspan {
                        if occupied.len() <= rr {
                            occupied.resize(rr + 1, Vec::new());
                        }
                        let o = &mut occupied[rr];
                        if o.len() < col + colspan {
                            o.resize(col + colspan, false);
                        }
                        for slot in &mut o[col..col + colspan] {
                            *slot = true;
                        }
                    }
                    let n = self.tree.node(cell);
                    data.cells.push(CellInfo {
                        node: cell,
                        row: r as u32,
                        col: col as u32,
                        rowspan: rowspan as u32,
                        colspan: colspan as u32,
                        width: n.style.width,
                        height: n.style.height,
                        padding_top: n.taffy.padding.top,
                        padded: false,
                    });
                    col += colspan;
                    cols = cols.max(col as u32);
                }
            }
        }
        data.cols = cols;
        col_widths.resize(cols as usize, LengthPercentageAuto::Auto);
        data.col_widths = col_widths;
        data.groups = group_nodes.clone();
        data.columns = column_boxes;
        // (Behind the rows.)
        let columns = data.columns.iter().map(|c| c.2);
        self.tree.node_mut(grid).children = columns.chain(group_nodes).collect();
        self.tree.node_mut(grid).kind = BoxKind::Table(Box::new(data));
        if collapse {
            table::collapse_borders(&mut self.tree, grid, self.styles, self.keep);
        } else {
            self.tree.uncollapsed(grid);
        }

        let (top, bottom): (Vec<NodeId>, Vec<NodeId>) = captions.into_iter().partition(|&c| {
            self.tree.node(c).style.caption_side == lumen_common::style::CaptionSide::Top
        });
        let mut wchildren = top;
        wchildren.push(grid);
        wchildren.extend(bottom);
        self.tree.node_mut(wrapper).children = wchildren;
        wrapper
    }

    /// Record `<col>`/`<colgroup>` widths (`span` attributes) and boxes.
    fn columns(
        &mut self,
        el: DomId,
        out: &mut Vec<LengthPercentageAuto>,
        boxes: &mut Vec<(u32, u32, NodeId)>,
    ) {
        let doc = self.doc;
        let Some(e) = doc.element(el) else { return };
        let Some(style) = self.style(el) else { return };
        let cols: Vec<DomId> = doc
            .flat_children(el)
            .filter(|&c| {
                self.style(c)
                    .is_some_and(|s| s.display == Display::TableColumn)
            })
            .collect();
        let mut column = |tree: &mut BoxTree,
                          el: DomId,
                          style: &Arc<ComputedStyle>,
                          first: usize,
                          end: usize| {
            let node = BoxNode::new(
                BoxKind::TablePart,
                Some(el),
                style.clone(),
                convert::anonymous_block(),
            );
            boxes.push((first as u32, (end - first) as u32, tree.push(node)));
        };
        let first = out.len();
        if e.is("colgroup") && !cols.is_empty() {
            let end: usize = cols
                .iter()
                .filter_map(|&c| doc.element(c))
                .map(|c| attr_int(c, "span").unwrap_or(1).clamp(1, 1000) as usize)
                .sum();
            column(&mut self.tree, el, &style, first, first + end);
            for c in cols {
                let (Some(ce), Some(cs)) = (doc.element(c), self.style(c)) else {
                    continue;
                };
                let span = attr_int(ce, "span").unwrap_or(1).clamp(1, 1000);
                let w = if cs.width.is_auto() {
                    style.width
                } else {
                    cs.width
                };
                column(&mut self.tree, c, &cs, out.len(), out.len() + span as usize);
                out.extend(std::iter::repeat_n(w, span as usize));
            }
        } else {
            let span = attr_int(e, "span").unwrap_or(1).clamp(1, 1000);
            column(&mut self.tree, el, &style, first, first + span as usize);
            out.extend(std::iter::repeat_n(style.width, span as usize));
        }
    }

    /// Rows/stray cells collected outside a row group → an anonymous group.
    fn flush_stray(
        &mut self,
        table_style: &Arc<ComputedStyle>,
        rows: &mut Vec<RowB>,
        cells: &mut Vec<DomId>,
        parent_dom: DomId,
        groups: &mut Vec<GroupB>,
    ) {
        if !cells.is_empty() {
            let c = std::mem::take(cells);
            let r = self.anon_row(table_style, &c, parent_dom);
            rows.push(r);
        }
        if rows.is_empty() {
            return;
        }
        let style = anon_style(table_style, Display::TableRowGroup);
        let mut n = BoxNode::new(BoxKind::TablePart, None, style, convert::anonymous_block());
        let rows = std::mem::take(rows);
        n.children = rows.iter().map(|r| r.node).collect();
        let node = self.tree.push(n);
        groups.push(GroupB {
            node,
            kind: 1,
            rows,
        });
    }

    fn build_group(&mut self, el: DomId, style: &Arc<ComputedStyle>) -> GroupB {
        let doc = self.doc;
        let e = doc.element(el).expect("element");
        self.counters
            .enter(e, style, doc.flat_parent(el).unwrap_or(el));
        let kind = match e.name.as_str() {
            "thead" => 0,
            "tfoot" => 2,
            _ => 1,
        };
        let node = self.tree.push(BoxNode::new(
            BoxKind::TablePart,
            Some(el),
            style.clone(),
            convert::anonymous_block(),
        ));
        let children: Vec<DomId> = doc.layout_children(el).collect();
        let mut flat = Vec::new();
        self.flatten(&children, &mut flat);
        let mut rows = Vec::from_iter(self.generated_row(el, style, PseudoElement::Before));
        let mut stray: Vec<DomId> = Vec::new();
        for c in flat {
            match self.style(c) {
                Some(s) if s.display == Display::TableRow => {
                    if !stray.is_empty() {
                        let cells = std::mem::take(&mut stray);
                        let r = self.anon_row(style, &cells, el);
                        rows.push(r);
                    }
                    let r = self.build_row(c, &s);
                    rows.push(r);
                }
                Some(s) if s.display == Display::TableColumn => {}
                _ if doc.text(c).is_some_and(is_whitespace) => {}
                _ => stray.push(c),
            }
        }
        if !stray.is_empty() {
            let r = self.anon_row(style, &stray, el);
            rows.push(r);
        }
        rows.extend(self.generated_row(el, style, PseudoElement::After));
        self.tree.node_mut(node).children = rows.iter().map(|r| r.node).collect();
        self.counters.leave(el);
        GroupB { node, kind, rows }
    }

    fn build_row(&mut self, el: DomId, style: &Arc<ComputedStyle>) -> RowB {
        let doc = self.doc;
        let e = doc.element(el).expect("element");
        self.counters
            .enter(e, style, doc.flat_parent(el).unwrap_or(el));
        let node = self.tree.push(BoxNode::new(
            BoxKind::TablePart,
            Some(el),
            style.clone(),
            convert::anonymous_block(),
        ));
        let children: Vec<DomId> = doc.layout_children(el).collect();
        let mut cells = Vec::from_iter(self.generated_cell(el, style, PseudoElement::Before));
        cells.extend(self.row_cells(style, &children, el));
        cells.extend(self.generated_cell(el, style, PseudoElement::After));
        self.tree.node_mut(node).children = cells.iter().map(|c| c.0).collect();
        self.counters.leave(el);
        RowB {
            node,
            height: style.height,
            cells,
        }
    }

    /// An anonymous row around stray content.
    fn anon_row(
        &mut self,
        parent: &Arc<ComputedStyle>,
        content: &[DomId],
        dom_parent: DomId,
    ) -> RowB {
        let style = anon_style(parent, Display::TableRow);
        let node = self.tree.push(BoxNode::new(
            BoxKind::TablePart,
            None,
            style.clone(),
            convert::anonymous_block(),
        ));
        let cells = self.row_cells(&style, content, dom_parent);
        self.tree.node_mut(node).children = cells.iter().map(|c| c.0).collect();
        RowB {
            node,
            height: LengthPercentageAuto::Auto,
            cells,
        }
    }

    /// The row of the `::before` or `::after` of a table or row group `el`
    /// (space above the rows).
    fn generated_row(
        &mut self,
        el: DomId,
        style: &Arc<ComputedStyle>,
        which: PseudoElement,
    ) -> Option<RowB> {
        let ps = self.pseudo(el, which)?;
        let Content::Items(items) = &ps.content else {
            return None;
        };
        let (row_style, height, cell) = match ps.display {
            Display::None | Display::TableCaption | Display::TableColumn => return None,
            Display::TableRow => {
                self.counters.enter_pseudo(&ps, el);
                let content = self.counters.content_text(items);
                let cs = anon_style(&ps, Display::TableCell);
                let cell = self.build_pseudo_box(el, &cs, &content, ParentKind::Item);
                self.prepare_cell(cell);
                (ps.clone(), ps.height, (cell, 1, 1))
            }
            _ => (
                anon_style(style, Display::TableRow),
                LengthPercentageAuto::Auto,
                self.generated_cell(el, style, which)?,
            ),
        };
        let mut row = BoxNode::new(
            BoxKind::TablePart,
            None,
            row_style,
            convert::anonymous_block(),
        );
        row.children = vec![cell.0];
        Some(RowB {
            node: self.tree.push(row),
            height,
            cells: vec![cell],
        })
    }

    /// The cell of the `::before` or `::after` of a row (Wikipedia numbers
    /// rows with one).
    fn generated_cell(
        &mut self,
        row: DomId,
        style: &Arc<ComputedStyle>,
        which: PseudoElement,
    ) -> Option<(NodeId, u32, u32)> {
        let ps = self.pseudo(row, which)?;
        let Content::Items(items) = &ps.content else {
            return None;
        };
        if !ps.is_displayed() {
            return None;
        }
        if ps.display == Display::TableCell {
            self.counters.enter_pseudo(&ps, row);
            let content = self.counters.content_text(items);
            let cell = self.build_pseudo_box(row, &ps, &content, ParentKind::Item);
            self.prepare_cell(cell);
            return Some((cell, 1, 1));
        }
        let (node, mut flow) = self.empty_cell(style);
        self.collect_pseudo(row, which, &mut flow);
        self.finish_flow(node, flow);
        Some((node, 1, 1))
    }

    /// Cells of a row: cell elements, and anonymous cells around other content.
    fn row_cells(
        &mut self,
        row_style: &Arc<ComputedStyle>,
        children: &[DomId],
        dom_parent: DomId,
    ) -> Vec<(NodeId, u32, u32)> {
        let doc = self.doc;
        let mut flat = Vec::new();
        self.flatten(children, &mut flat);
        let mut cells = Vec::new();
        let mut stray: Vec<DomId> = Vec::new();
        for c in flat {
            match self.style(c) {
                Some(s) if s.display == Display::TableCell => {
                    if !stray.is_empty() {
                        let st = std::mem::take(&mut stray);
                        cells.push(self.anon_cell(row_style, &st, dom_parent));
                    }
                    let e = doc.element(c).expect("element");
                    let colspan = attr_int(e, "colspan").unwrap_or(1).clamp(1, 1000);
                    let rowspan = attr_int(e, "rowspan").unwrap_or(1).min(65534);
                    let b = self.build_box(c, &s, ParentKind::Item);
                    self.prepare_cell(b);
                    cells.push((b, colspan, rowspan));
                }
                Some(s) if s.display == Display::TableColumn => {}
                _ if doc.text(c).is_some_and(is_whitespace) && stray.is_empty() => {}
                _ => stray.push(c),
            }
        }
        if !stray.is_empty() {
            cells.push(self.anon_cell(row_style, &stray, dom_parent));
        }
        cells
    }

    /// Cells are sized by the table: their own sizes and margins are ignored by taffy.
    fn prepare_cell(&mut self, b: NodeId) {
        let ts = &mut self.tree.node_mut(b).taffy;
        ts.size = taffy::Size::auto();
        ts.min_size = taffy::Size::auto();
        ts.max_size = taffy::Size::auto();
        ts.margin = taffy::Rect::zero();
        if ts.position != taffy::Position::Relative {
            ts.position = taffy::Position::Static;
        }
        ts.float = taffy::Float::None;
    }

    fn anon_cell(
        &mut self,
        parent: &Arc<ComputedStyle>,
        content: &[DomId],
        dom_parent: DomId,
    ) -> (NodeId, u32, u32) {
        let (node, mut flow) = self.empty_cell(parent);
        let style = flow.container.clone();
        let parent_style = self.style(dom_parent).unwrap_or(style);
        for &c in content {
            self.collect(c, &parent_style, &mut flow);
        }
        self.finish_flow(node, flow);
        (node, 1, 1)
    }

    /// An anonymous cell in a row of style `parent`, to be filled.
    fn empty_cell(&mut self, parent: &ComputedStyle) -> (NodeId, Flow<'a>) {
        let style = anon_style(parent, Display::TableCell);
        let node = self.tree.push(BoxNode::new(
            BoxKind::Block,
            None,
            style.clone(),
            convert::anonymous_block(),
        ));
        let flow = Flow {
            container: style,
            blocks: Vec::new(),
            run: None,
            open: Vec::new(),
            anon: None,
        };
        (node, flow)
    }
}

/// Taffy children of an IFC: its atomics, floats and abspos boxes in order.
fn inline_children(content: &crate::inline::InlineContent) -> Vec<NodeId> {
    use crate::inline::Item;
    content
        .items
        .iter()
        .filter_map(|it| match *it {
            Item::Atomic { node, .. } | Item::Float { node, .. } | Item::Abs { node, .. } => {
                Some(node)
            }
            _ => None,
        })
        .collect()
}
