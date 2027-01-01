//! The box tree and its taffy integration (low-level taffy API: we own the
//! tree, taffy runs block/flex/grid, our inline layout runs for inline
//! formatting contexts, our table layout runs for tables).

use std::collections::HashMap;
use std::sync::Arc;

use lumen_common::dom::NodeId as DomId;
use lumen_common::image::ImageRef;
use lumen_common::media::VideoSurfaceRef;
use lumen_common::style::{CalcLength, ComputedStyle, LengthPercentageAuto, ListStyleType};
use lumen_common::text::ShapedText;
use taffy::{
    AvailableSpace, BlockContext, Cache, CacheTree, CalcHandle, CoreStyle, Layout,
    LayoutBlockContainer, LayoutContainingBlock, LayoutFlexboxContainer, LayoutGridContainer,
    LayoutOutput, LayoutPartialTree, MaybeMath, MaybeResolve, NodeId, ResolveOrZero, RunMode,
    SizingMode, TraversePartialTree, compute_block_layout, compute_cached_layout,
    compute_flexbox_layout, compute_grid_layout, compute_oof_layout,
};

use crate::control::{self, ControlBox};
use crate::inline::{self, InlineContent};
use crate::memo::Floats;
use crate::table::{self, TableData};

pub(crate) type TaffyInput = taffy::LayoutInput;

/// A replaced element's intrinsic data.
#[derive(Debug)]
pub(crate) struct Replaced {
    /// The decoded image, if any (`<img>`, `<video>` poster or inline
    /// `<svg>` with an `ImageMap` entry).
    pub image: Option<ImageRef>,
    /// Natural size in CSS px (image size, or a UA default for other replaced elements).
    pub natural: Option<(f32, f32)>,
    /// Natural aspect ratio (width / height) when it doesn't follow from
    /// `natural` (an `<svg>` `viewBox`); 0 when there is none (a frame).
    pub ratio: Option<f32>,
    /// The playback surface of a `<video>`/`<audio>` element, if the page
    /// attached one; its frame fills the content box.
    pub video: Option<VideoSurfaceRef>,
    /// The element has the `controls` attribute (native bar is drawn).
    pub controls: lumen_common::media::ControlsBar,
}

impl Replaced {
    /// By the element's `zoom`.
    pub fn grow(&mut self, zoom: f32) {
        self.natural = self.natural.map(|(w, h)| (w * zoom, h * zoom));
    }

    /// Natural aspect ratio (width / height), if there is one.
    pub fn natural_ratio(&self) -> Option<f32> {
        self.ratio
            .or_else(|| {
                let (w, h) = self.natural?;
                (h > 0.0).then(|| w / h)
            })
            .filter(|&r| r > 0.0)
    }
}

/// An outside list marker, positioned beside the list item's first line.
#[derive(Debug)]
pub(crate) struct Marker {
    /// The shaped marker text; no glyphs for a [`Marker::symbol`] (only
    /// the font metrics).
    pub shaped: ShapedText,
    pub line_height: f32,
    /// The marker's style (`::marker` style or the list item's own).
    pub style: Arc<ComputedStyle>,
    /// A default `disc`/`circle`/`square` marker: drawn as a shape with
    /// Chromium's geometry (size and gap from the font ascent) instead of
    /// the bullet glyph.
    pub symbol: Option<ListStyleType>,
}

#[derive(Debug)]
pub(crate) enum BoxKind {
    /// Block container whose children are block-level boxes (taffy block layout).
    Block,
    /// Block container establishing an inline formatting context (our inline layout).
    Inline(Box<InlineContent>),
    Flex,
    Grid,
    Replaced(Replaced),
    /// Form control (`<input>` except `hidden`, `<textarea>`, `<select>`):
    /// an atomic, replaced-like box with an anonymous inner text box.
    Control(Box<ControlBox>),
    /// A `<math>`, laid out already ([`crate::math`]).
    Math(Box<crate::math::MathBox>),
    /// Table wrapper box: captions plus the table grid box (our table layout).
    TableWrapper,
    /// Table grid box: row groups → rows → cells (our table layout).
    Table(Box<TableData>),
    /// Multi-column container: anonymous per-group wrappers (laid out at the
    /// column width) and `column-span: all` boxes, fragmented into columns.
    Columns(Box<crate::columns::ColumnData>),
    /// Row group or row: positioned by the table layout of its table.
    TablePart,
    /// A box in another writing mode, laid out in a tree of its own.
    Turned(Box<crate::turn::Turned>),
    /// The box of an element that is as it was in the layout before.
    Kept(crate::keep::Kept),
}

/// How a ruby base with its annotation sits in the line.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RubyColumn {
    pub under: bool,
    /// The line may break before and after it.
    pub break_before: bool,
    pub break_after: bool,
}

/// A box's taffy style. Boxes with the same computed style share one until
/// something about one of them is changed.
#[derive(Clone, Debug)]
pub(crate) struct BoxStyle(std::rc::Rc<taffy::Style>);

impl From<taffy::Style> for BoxStyle {
    fn from(style: taffy::Style) -> BoxStyle {
        BoxStyle(std::rc::Rc::new(style))
    }
}

impl std::ops::Deref for BoxStyle {
    type Target = taffy::Style;

    fn deref(&self) -> &taffy::Style {
        &self.0
    }
}

impl std::ops::DerefMut for BoxStyle {
    fn deref_mut(&mut self) -> &mut taffy::Style {
        std::rc::Rc::make_mut(&mut self.0)
    }
}

/// What a box is asked for while a grid sizes its tracks with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Sizing {
    /// How wide it wants to be; heights do not matter.
    Columns,
    /// How large it gets, but not where its contents go.
    Rows,
}

#[derive(Debug)]
pub(crate) struct BoxNode {
    pub kind: BoxKind,
    /// Originating element; `None` for anonymous boxes.
    pub dom: Option<DomId>,
    pub style: Arc<ComputedStyle>,
    pub taffy: BoxStyle,
    pub children: Vec<NodeId>,
    pub marker: Option<Box<Marker>>,
    /// Open popover / modal dialog: its fragment roots the top layer.
    pub top_layer: bool,
    /// Top-layer element's `::backdrop` style, and whether it is a modal
    /// dialog (its backdrop makes the rest of the document inert).
    pub backdrop: Option<(Arc<ComputedStyle>, bool)>,
    /// (Not for boxes that answer without it.)
    cache: Option<Box<Cache>>,
    pub layout: Layout,
    pub hoisted: Vec<NodeId>,
    /// First baseline (from the border-box top) of the last full layout.
    pub first_baseline: Option<f32>,
    /// A `<button>`: in-flow content shorter than the content box is
    /// centered vertically in it ([`crate::emit::content_shift`]).
    pub center_content: bool,
    /// An element's box: its first and last computation in
    /// [`BoxTree::calls`] ([`NO_CALL`] if none), for [`crate::memo`].
    pub calls: (u32, u32),
    /// Laid out at least once inside its parent's block formatting context
    /// (margins and that context's floats cross its edges).
    pub in_context: bool,
    /// Some computation returned out-of-flow descendants it does not
    /// contain: never recorded.
    pub escapes: bool,
    /// The tracks of a grid are being sized with it ([`crate::subgrid`]).
    pub sizing: Option<Sizing>,
    /// A ruby column: the annotation is its first child, or its last one
    /// under the base.
    pub ruby: Option<RubyColumn>,
    /// An element box whose subtree used a counter instance created before
    /// it, or that created one in scope after it, or that found none: never
    /// laid out alone.
    pub counters_cross: bool,
    /// The wrapper box of this table element (whose own box is the grid).
    pub table: Option<DomId>,
    /// [`crate::keep::flags`] of its own.
    pub flags: u16,
    /// Its number in the list, if its marker shows one.
    pub ordinal: i32,
    /// The last values of the counters it resets.
    pub ends: crate::generated::Ends,
}

impl BoxNode {
    pub fn new(
        kind: BoxKind,
        dom: Option<DomId>,
        style: Arc<ComputedStyle>,
        taffy: impl Into<BoxStyle>,
    ) -> BoxNode {
        BoxNode {
            kind,
            dom,
            style,
            taffy: taffy.into(),
            children: Vec::new(),
            marker: None,
            top_layer: false,
            backdrop: None,
            cache: None,
            layout: Layout::with_order(0),
            hoisted: Vec::new(),
            first_baseline: None,
            center_content: false,
            calls: (NO_CALL, NO_CALL),
            in_context: false,
            escapes: false,
            sizing: None,
            ruby: None,
            counters_cross: false,
            table: None,
            flags: 0,
            ordinal: 0,
            ends: Default::default(),
        }
    }
}

/// No (further) computation in [`BoxTree::calls`].
pub(crate) const NO_CALL: u32 = u32::MAX;

/// What a box's layout computation returns that its parent reads:
/// [`LayoutOutput`] without the scrollable overflow (nothing in layout
/// reads it), the out-of-flow candidates (recorded only when empty) and
/// the positioning area (used by the box's own out-of-flow pass only).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Outcome {
    size: taffy::Size<f32>,
    baselines: taffy::Baselines,
    top_margin: taffy::CollapsibleMarginSet,
    bottom_margin: taffy::CollapsibleMarginSet,
    collapse_through: bool,
}

impl Outcome {
    pub fn output(&self) -> LayoutOutput {
        LayoutOutput {
            size: self.size,
            baselines: self.baselines,
            top_margin: self.top_margin,
            bottom_margin: self.bottom_margin,
            margins_can_collapse_through: self.collapse_through,
            ..LayoutOutput::HIDDEN
        }
    }

    pub fn of(o: &LayoutOutput) -> Outcome {
        Outcome {
            size: o.size,
            baselines: o.baselines,
            top_margin: o.top_margin,
            bottom_margin: o.bottom_margin,
            collapse_through: o.margins_can_collapse_through,
        }
    }
}

/// One recorded layout computation of an element box (a cache miss), and
/// the box's next one.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Call {
    pub inputs: TaffyInput,
    /// Run inside the parent's block formatting context: the floats there.
    pub floats: Option<Floats>,
    pub outcome: Outcome,
    pub next: u32,
}

#[derive(Debug, Default)]
pub(crate) struct BoxTree {
    pub nodes: Vec<BoxNode>,
    /// `calc()` values referenced by [`CalcHandle`]s in the taffy styles
    /// (handle bits = `(index + 1) << 3`).
    pub calcs: Vec<CalcLength>,
    /// The layout computations of element boxes, in order, each box's
    /// linked from [`BoxNode::calls`] ([`crate::memo`]).
    pub calls: Vec<Call>,
    /// The grid algorithm's last track sizing per grid container box: out
    /// of flow boxes resolve their grid areas from it, emission serializes
    /// it for `getComputedStyle` ([`lumen_common::layout::GridTracks`]).
    pub grids: HashMap<NodeId, taffy::DetailedLayoutInfo<String>>,
    /// Anchor positioning state; `None` when no box uses anchor
    /// positioning ([`crate::anchor`]).
    pub anchors: Option<Box<crate::anchor::Anchors>>,
    /// The root of a [`crate::turn::Turned`] box: the containing block of
    /// everything out of flow in it.
    pub holds_all: Option<NodeId>,
    /// The box whose own size `calc-size()` is being asked for.
    measuring: Option<NodeId>,
    /// Boxes whose `max-width` depends on their contents, until it is known.
    limited: Vec<NodeId>,
    /// Some `text-box-trim` trims a line inside a descendant block: how
    /// that block lays out depends on its ancestors.
    pub trims_across: bool,
    /// The computations of the layout before, which [`BoxKind::Kept`] boxes
    /// answer from.
    pub recorded: Option<Arc<Vec<Call>>>,
    /// Elements that cannot be kept after all.
    pub faults: Vec<DomId>,
}

/// Register a mixed length so taffy can resolve it exactly through
/// [`LayoutPartialTree::resolve_calc_value`].
pub(crate) fn calc_handle(calcs: &mut Vec<CalcLength>, c: CalcLength) -> CalcHandle {
    calcs.push(c);
    CalcHandle::from_bits((calcs.len() as u64) << 3)
}

/// A size that is that of the content.
fn keyword(v: LengthPercentageAuto) -> bool {
    matches!(
        v,
        LengthPercentageAuto::MinContent
            | LengthPercentageAuto::MaxContent
            | LengthPercentageAuto::FitContent
    )
}

impl BoxTree {
    pub fn push(&mut self, node: BoxNode) -> NodeId {
        let limited = keyword(node.style.max_width) || Self::least_is_measured(&node);
        self.nodes.push(node);
        let id = NodeId::from(self.nodes.len() - 1);
        if limited {
            self.limited.push(id);
        }
        id
    }

    /// Whether `min-width` is a keyword that is no `width` of taffy's already
    /// ([`crate::convert`]).
    fn least_is_measured(node: &BoxNode) -> bool {
        keyword(node.style.min_width)
            && (!node.style.width.is_auto() || node.taffy.size.width.is_auto())
    }

    /// `min-width: fit-content`, `max-width: max-content` and the like, which
    /// taffy does not have: measured before anything is laid out.
    fn measure_limits(&mut self) {
        // (Those inside first.)
        for id in std::mem::take(&mut self.limited).into_iter().rev() {
            let node = self.node_mut(id);
            let width = std::mem::replace(&mut node.taffy.size.width, taffy::Dimension::auto());
            let wanted = [
                (node.style.min_width, Self::least_is_measured(node)),
                (node.style.max_width, keyword(node.style.max_width)),
            ];
            let calc = |v, b| self.resolve_calc_value(v, b);
            let t = &self.node(id).taffy;
            let sides = t.padding.resolve_or_zero(None, calc).horizontal_axis_sum()
                + t.border.resolve_or_zero(None, calc).horizontal_axis_sum();
            let margins = t.margin.resolve_or_zero(None, calc).horizontal_axis_sum();
            let less = match t.box_sizing {
                taffy::BoxSizing::ContentBox => sides,
                taffy::BoxSizing::BorderBox => 0.0,
            };
            // (Each size once.)
            let mut sizes: [Option<f32>; 2] = [None; 2];
            let mut size = |tree: &mut BoxTree, least: bool| {
                if let Some(size) = sizes[usize::from(least)] {
                    return size;
                }
                let inputs = TaffyInput {
                    run_mode: RunMode::ComputeSize,
                    sizing_mode: taffy::SizingMode::InherentSize,
                    axis: taffy::RequestedAxis::Horizontal,
                    known_dimensions: taffy::Size::NONE,
                    parent_size: taffy::Size::NONE,
                    available_space: taffy::Size {
                        width: if least {
                            AvailableSpace::MinContent
                        } else {
                            AvailableSpace::MaxContent
                        },
                        height: AvailableSpace::MaxContent,
                    },
                    ..TaffyInput::HIDDEN
                };
                let width = tree.compute_node(id, inputs, None).size.width;
                let width = (width - less).max(0.0);
                sizes[usize::from(least)] = Some(width);
                width
            };
            let found = wanted.map(|(keyword, wanted)| {
                use LengthPercentageAuto as L;
                wanted.then(|| match keyword {
                    L::MinContent => taffy::LengthPercentageAuto::length(size(self, true)),
                    L::MaxContent => taffy::LengthPercentageAuto::length(size(self, false)),
                    // As much as there is, between the two.
                    _ => {
                        let least = size(self, true);
                        let fit = CalcLength {
                            px: -(margins + less),
                            percent: 1.0,
                            min_px: least,
                            max_px: size(self, false).max(least),
                        };
                        taffy::LengthPercentageAuto::calc(calc_handle(&mut self.calcs, fit))
                    }
                })
            });
            let node = self.node_mut(id);
            node.taffy.size.width = width;
            let [min, max] = found;
            if let Some(min) = min {
                node.taffy.min_size.width = min;
            }
            if let Some(max) = max {
                node.taffy.max_size.width = max;
            }
            self.clear_layout_cache(id);
        }
    }

    #[inline]
    pub fn node(&self, id: NodeId) -> &BoxNode {
        &self.nodes[usize::from(id)]
    }

    #[inline]
    pub fn node_mut(&mut self, id: NodeId) -> &mut BoxNode {
        &mut self.nodes[usize::from(id)]
    }

    /// `calc-size()`: the automatic or intrinsic size as it would be, and
    /// what the function makes of it.
    fn calculated_size(&mut self, id: NodeId, inputs: &mut TaffyInput) {
        let of = |v: LengthPercentageAuto, known: Option<f32>| match v {
            LengthPercentageAuto::Size(_, f) if known.is_none() => Some(f),
            _ => None,
        };
        let style = &self.nodes[usize::from(id)].style;
        let known = inputs.known_dimensions;
        let (w, h) = (of(style.width, known.width), of(style.height, known.height));
        if w.is_none() && h.is_none() {
            return;
        }
        let node = &self.nodes[usize::from(id)].taffy;
        let calc = |v, b| self.resolve_calc_value(v, b);
        let parent = inputs.parent_size.width;
        let around = (node.padding.resolve_or_zero(parent, calc)
            + node.border.resolve_or_zero(parent, calc))
        .sum_axes();
        let content = node.box_sizing == taffy::BoxSizing::ContentBox;
        let apply = |f: CalcLength, size: f32, around: f32| {
            let less = if content { around } else { 0.0 };
            (f.resolve(size - less) + less).max(around)
        };
        let outer = self.measuring.replace(id);
        let mut probe = TaffyInput {
            run_mode: RunMode::ComputeSize,
            ..*inputs
        };
        if let Some(f) = w {
            let own = self.compute_node(id, probe, None).size.width;
            probe.known_dimensions.width = Some(apply(f, own, around.width));
        }
        if let Some(f) = h {
            let own = self.compute_node(id, probe, None).size.height;
            probe.known_dimensions.height = Some(apply(f, own, around.height));
        }
        self.measuring = outer;
        inputs.known_dimensions = probe.known_dimensions;
    }

    /// Forget a box's cached layout (its style changed between passes).
    pub(crate) fn clear_layout_cache(&mut self, id: NodeId) {
        self.node_mut(id).cache = None;
    }

    /// Layout entry point for every node (with an optional block formatting
    /// context for children of block containers).
    pub fn compute_node(
        &mut self,
        id: NodeId,
        inputs: TaffyInput,
        ctx: Option<&mut BlockContext<'_>>,
    ) -> LayoutOutput {
        if inputs.run_mode == RunMode::PerformHiddenLayout {
            return taffy::compute_hidden_layout(self, id);
        }
        if !self.limited.is_empty() {
            self.measure_limits();
        }
        let mut inputs = inputs;
        // Inline-size containment (`container-type: inline-size`):
        // the box's min/max-content width ignores its contents (CSS
        // Containment §3.2), so a query container never widens the track
        // or shrink-to-fit box it sits in (tailwindcss.com's code panel
        // widened its whole grid column to 1544 px).
        if inputs.known_dimensions.width.is_none()
            && self.nodes[usize::from(id)].style.containment.inline_size
            && !self.nodes[usize::from(id)].style.containment.size
            && (self.nodes[usize::from(id)].taffy.size.width)
                .maybe_resolve(inputs.parent_size.width, |v, b| {
                    self.resolve_calc_value(v, b)
                })
                .is_none()
        {
            let style = &self.nodes[usize::from(id)].taffy;
            let parent = inputs.parent_size.width;
            let calc = |v, b| self.resolve_calc_value(v, b);
            let pb = style
                .padding
                .resolve_or_zero(parent, calc)
                .horizontal_axis_sum()
                + style
                    .border
                    .resolve_or_zero(parent, calc)
                    .horizontal_axis_sum();
            inputs.known_dimensions.width = Some(pb);
        }
        let style = &self.nodes[usize::from(id)].style;
        if let (LengthPercentageAuto::Size(..), _) | (_, LengthPercentageAuto::Size(..)) =
            (style.width, style.height)
            && self.measuring != Some(id)
        {
            self.calculated_size(id, &mut inputs);
        }
        // Size containment (`contain: size`, `container-type: size`): the box
        // is as large as an empty one with its `contain-intrinsic-size`; a
        // size container never depends on its contents (one style pass per
        // layout iteration). Then the contents are laid out inside.
        let node = &self.nodes[usize::from(id)];
        if node.style.containment.size
            && (inputs.known_dimensions.width.is_none() || inputs.known_dimensions.height.is_none())
            && matches!(
                node.kind,
                BoxKind::Block
                    | BoxKind::Flex
                    | BoxKind::Grid
                    | BoxKind::Inline(_)
                    | BoxKind::Columns(_)
                    | BoxKind::Kept(_)
            )
        {
            let (w, h) = node.style.containment.intrinsic;
            let calc = |v, b| self.resolve_calc_value(v, b);
            let own =
                taffy::compute_leaf_layout(inputs, &*node.taffy, calc, |known, _| taffy::Size {
                    width: known.width.unwrap_or(w),
                    height: known.height.unwrap_or(h),
                });
            inputs.known_dimensions = inputs.known_dimensions.or(own.size.map(Some));
            if inputs.run_mode == RunMode::ComputeSize {
                return LayoutOutput::from_outer_size(own.size);
            }
        }
        match node.sizing {
            Some(Sizing::Columns) if let Some(width) = inputs.known_dimensions.width => {
                let height = inputs.known_dimensions.height.unwrap_or(0.0);
                return LayoutOutput::from_outer_size(taffy::Size { width, height });
            }
            Some(_) => inputs.run_mode = RunMode::ComputeSize,
            None => {}
        }
        let mut ctx = ctx;
        let floats = ctx.as_deref().map(Floats::around);
        compute_cached_layout(self, id, inputs, |tree, id, inputs| {
            let idx = usize::from(id);
            if let BoxKind::Kept(kept) = &tree.nodes[idx].kind {
                return match crate::keep::answer(tree, kept, &inputs, floats) {
                    Some(outcome) => outcome.output(),
                    None => {
                        let el = kept.el;
                        tree.faults.push(el);
                        LayoutOutput::HIDDEN
                    }
                };
            }
            let mark = ctx.as_deref().map(BlockContext::float_mark);
            let mut output = match &tree.nodes[idx].kind {
                BoxKind::Block | BoxKind::TablePart => {
                    compute_block_layout(tree, id, inputs, ctx.as_deref_mut())
                }
                BoxKind::Flex => {
                    let mut out = fit_content(tree, id, inputs, compute_flexbox_layout);
                    // (A slider the page draws; see `compute_replaced`.)
                    let style = &tree.node(id).taffy;
                    let width = style.size.width.into_raw().tag();
                    if style.item_is_compressible_replaced
                        && inputs.available_space.width == AvailableSpace::MinContent
                        && inputs.known_dimensions.width.is_none()
                        && width & taffy::style::CompactLength::PERCENTAGE_BIT != 0
                    {
                        out.size.width = 0.0;
                    }
                    out
                }
                BoxKind::Grid => compute_grid(tree, id, inputs),
                BoxKind::Inline(_) => inline::compute_inline(tree, id, inputs, ctx.as_deref_mut()),
                BoxKind::Replaced(_) => compute_replaced(tree, id, inputs),
                BoxKind::Control(_) => control::compute_control(tree, id, inputs),
                BoxKind::Math(_) => compute_math(tree, id, inputs),
                BoxKind::TableWrapper => table::compute_wrapper(tree, id, inputs),
                BoxKind::Table(_) => table::compute_table(tree, id, inputs),
                BoxKind::Columns(_) => {
                    crate::columns::compute_columns(tree, id, inputs, ctx.as_deref_mut())
                }
                BoxKind::Turned(_) => {
                    let taken = std::mem::replace(&mut tree.nodes[idx].kind, BoxKind::Block);
                    let BoxKind::Turned(mut turned) = taken else {
                        unreachable!("just matched")
                    };
                    let out = turned.compute(inputs);
                    tree.nodes[idx].kind = BoxKind::Turned(turned);
                    out
                }
                BoxKind::Kept(_) => unreachable!("answered above"),
            };
            // Its floats are placed among those around it.
            let floats = match (floats, ctx.as_deref().map(BlockContext::float_mark)) {
                (Some(_), after) if after != mark => Some(Floats::Beside),
                (floats, _) => floats,
            };
            if tree.nodes[idx].style.containment.layout {
                // Layout containment: the box has no baseline, the ones around
                // it use its border edge.
                output.baselines = taffy::Baselines::NONE;
            }
            if inputs.run_mode == RunMode::PerformLayout {
                tree.nodes[idx].first_baseline = output.baselines.first;
                if tree.nodes[idx].center_content && output.baselines != taffy::Baselines::NONE {
                    // Its text moves down with its content.
                    let style = &tree.nodes[idx].taffy;
                    let calc = |v, b| tree.resolve_calc_value(v, b);
                    let parent = inputs.parent_size.width;
                    let border = style.border.resolve_or_zero(parent, calc);
                    let padding = style.padding.resolve_or_zero(parent, calc);
                    let down =
                        crate::emit::centering(tree, id, output.size.height, border, padding);
                    for at in [&mut output.baselines.first, &mut output.baselines.last] {
                        *at = at.map(|b| b + down);
                    }
                }
                compute_oof_layout(tree, id, &mut output);
                // Boxes positioned against inline containing blocks inside this IFC.
                if let BoxKind::Inline(ic) = &tree.nodes[idx].kind
                    && let Some(r) = &ic.result
                    && !r.inline_hoisted.is_empty()
                {
                    let extra = r.inline_hoisted.clone();
                    tree.nodes[idx].hoisted.extend(extra);
                }
            }
            let node = &mut tree.nodes[idx];
            node.in_context |= floats.is_some();
            // Replaced boxes have no descendants that could change (and so
            // are never relaid out on their own).
            if (node.dom.is_some() || node.table.is_some())
                && !node.escapes
                && !matches!(node.kind, BoxKind::Replaced(_) | BoxKind::Table(_))
            {
                if output.oof_candidates.is_empty() {
                    let at = tree.calls.len() as u32;
                    tree.calls.push(Call {
                        inputs,
                        floats,
                        outcome: Outcome::of(&output),
                        next: NO_CALL,
                    });
                    let node = &mut tree.nodes[idx];
                    match node.calls {
                        (NO_CALL, _) => node.calls = (at, at),
                        (first, last) => {
                            tree.calls[last as usize].next = at;
                            node.calls = (first, at);
                        }
                    }
                } else {
                    node.escapes = true;
                }
            }
            output
        })
    }
}

/// The box of a formula: as large as that, unless its style says otherwise.
fn compute_math(tree: &mut BoxTree, id: NodeId, inputs: TaffyInput) -> LayoutOutput {
    let node = tree.node(id);
    let BoxKind::Math(math) = &node.kind else {
        unreachable!("compute_math on another box")
    };
    let calc = |v, b| tree.resolve_calc_value(v, b);
    let mut out = taffy::compute_leaf_layout(inputs, &*node.taffy, calc, |known, _| taffy::Size {
        width: known.width.unwrap_or(math.width),
        height: known.height.unwrap_or(math.ascent + math.descent),
    });
    let basis = inputs.parent_size.width;
    let above = node.taffy.border.resolve_or_zero(basis, calc).top
        + node.taffy.padding.resolve_or_zero(basis, calc).top;
    out.baselines.first = Some(above + math.ascent);
    out
}

/// Sizing of replaced elements (CSS 2.2 §10.3.2 / §10.6.2 with the §10.4 constraints).
fn compute_replaced(tree: &mut BoxTree, id: NodeId, inputs: TaffyInput) -> LayoutOutput {
    let BoxKind::Replaced(r) = &tree.node(id).kind else {
        unreachable!("compute_replaced on a non-replaced box")
    };
    replaced_size(tree, id, inputs, r.natural, r.natural_ratio())
}

/// Replaced-element sizing of box `id` with content-box size `natural`
/// and natural aspect ratio `natural_ratio` (images and
/// SVGs; `None` for form controls). Without a natural size, a ratio sizes
/// the box from the available width (none when that is indefinite).
pub(crate) fn replaced_size(
    tree: &BoxTree,
    id: NodeId,
    inputs: TaffyInput,
    natural: Option<(f32, f32)>,
    natural_ratio: Option<f32>,
) -> LayoutOutput {
    let t = tree;
    let node = t.node(id);
    let style = &node.taffy;
    let parent = inputs.parent_size;
    let calc = |v, b| t.resolve_calc_value(v, b);
    let padding = style.padding.resolve_or_zero(parent.width, calc);
    let border = style.border.resolve_or_zero(parent.width, calc);
    let pb = (padding + border).sum_axes();
    // Work in content-box sizes.
    let border_box = style.box_sizing == taffy::BoxSizing::BorderBox;
    let bb_adj = |v: Option<f32>, pb: f32| -> Option<f32> {
        if border_box {
            v.map(|v| (v - pb).max(0.0))
        } else {
            v
        }
    };
    let (spec, min, max) = if inputs.sizing_mode == SizingMode::InherentSize {
        let s = style.size.maybe_resolve(parent, calc);
        let mn = style.min_size.maybe_resolve(parent, calc);
        let mx = style.max_size.maybe_resolve(parent, calc);
        (
            taffy::Size {
                width: bb_adj(s.width, pb.width),
                height: bb_adj(s.height, pb.height),
            },
            taffy::Size {
                width: bb_adj(mn.width, pb.width),
                height: bb_adj(mn.height, pb.height),
            },
            taffy::Size {
                width: bb_adj(mx.width, pb.width),
                height: bb_adj(mx.height, pb.height),
            },
        )
    } else {
        (taffy::Size::NONE, taffy::Size::NONE, taffy::Size::NONE)
    };
    let known = taffy::Size {
        width: inputs
            .known_dimensions
            .width
            .map(|w| (w - pb.width).max(0.0)),
        height: inputs
            .known_dimensions
            .height
            .map(|h| (h - pb.height).max(0.0)),
    };
    let ratio = style.aspect_ratio.or(natural_ratio);
    let fills = natural.is_none();
    let natural = natural.unwrap_or((0.0, 0.0));
    // Compressible replaced elements (CSS Sizing 3 §5.2.2): a percentage
    // `width`/`max-width` makes the min-content contribution zero, so a
    // huge logo at `width: 50%` cannot force its container wide.
    let pct = |tag: usize| tag & taffy::style::CompactLength::PERCENTAGE_BIT != 0;
    if inputs.available_space.width == AvailableSpace::MinContent
        && known.width.is_none()
        && (pct(style.size.width.into_raw().tag()) || pct(style.max_size.width.into_raw().tag()))
    {
        let h = known
            .height
            .unwrap_or(if ratio.is_some() { 0.0 } else { natural.1 });
        return LayoutOutput::from_outer_size(taffy::Size {
            width: pb.width,
            height: h + pb.height,
        });
    }
    let clamp_w = |w: f32| w.maybe_min(max.width).maybe_max(min.width);
    let clamp_h = |h: f32| h.maybe_min(max.height).maybe_max(min.height);

    let w_spec = known.width.or(spec.width);
    let h_spec = known.height.or(spec.height);
    let (w, h) = match (w_spec, h_spec) {
        (Some(w), Some(h)) => (
            if known.width.is_some() { w } else { clamp_w(w) },
            if known.height.is_some() {
                h
            } else {
                clamp_h(h)
            },
        ),
        (Some(w), None) => {
            let w = if known.width.is_some() { w } else { clamp_w(w) };
            (w, clamp_h(ratio.map_or(natural.1, |r| w / r)))
        }
        (None, Some(h)) => {
            let h = if known.height.is_some() {
                h
            } else {
                clamp_h(h)
            };
            (clamp_w(ratio.map_or(natural.0, |r| h * r)), h)
        }
        (None, None) => {
            let (mut w, mut h) = natural;
            if fills {
                // No natural size: honour a lone aspect ratio against the
                // available width. A natural ratio alone (an `<svg>` with
                // just a `viewBox`) contributes no width of its own (as a
                // flex item it starts from the container's:
                // `item_fills_available`).
                match (
                    style.aspect_ratio,
                    natural_ratio,
                    inputs.available_space.width,
                ) {
                    (Some(r), _, AvailableSpace::Definite(avail))
                    | (None, Some(r), AvailableSpace::Definite(avail)) => {
                        w = (avail - pb.width).max(0.0);
                        h = w / r;
                    }
                    // (`width: 100%` of what is as wide as this is: the
                    // sponsors' logos of tailwindcss.com.)
                    (None, Some(r), AvailableSpace::MaxContent)
                        if r > 0.0 && pct(style.size.width.into_raw().tag()) =>
                    {
                        w = 300.0;
                        h = w / r;
                    }
                    _ => {}
                }
            }
            let cw = clamp_w(w);
            if cw != w {
                if let Some(r) = ratio {
                    h = cw / r;
                }
                w = cw;
            }
            let ch = clamp_h(h);
            if ch != h {
                if let Some(r) = ratio {
                    w = clamp_w(ch * r);
                }
                h = ch;
            }
            (w, h)
        }
    };
    LayoutOutput::from_outer_size(taffy::Size {
        width: w + pb.width,
        height: h + pb.height,
    })
}

fn compute_grid(tree: &mut BoxTree, id: NodeId, inputs: TaffyInput) -> LayoutOutput {
    if let Some(out) = crate::subgrid::compute(tree, id, inputs) {
        return out;
    }
    fit_content(tree, id, inputs, compute_grid_layout)
}

/// `layout` of a flex or grid container with the shrink-to-fit width CSS asks
/// for: taffy gives one without a width its max-content one (which `fr`
/// tracks can make far wider than any item), however little space is
/// available.
pub(crate) fn fit_content(
    tree: &mut BoxTree,
    id: NodeId,
    mut inputs: TaffyInput,
    layout: fn(&mut BoxTree, NodeId, TaffyInput) -> LayoutOutput,
) -> LayoutOutput {
    let out = layout(tree, id, inputs);
    let AvailableSpace::Definite(available) = inputs.available_space.width else {
        return out;
    };
    if inputs.known_dimensions.width.is_some()
        || !(tree.node(id).taffy.size.width.is_auto()
            || tree.node(id).taffy.size.width.is_sizing_keyword())
        || out.size.width <= available + 0.01
    {
        return out;
    }
    let mut narrow = inputs;
    narrow.run_mode = RunMode::ComputeSize;
    narrow.available_space.width = AvailableSpace::MinContent;
    let min = layout(tree, id, narrow).size.width;
    let width = available.max(min);
    if width >= out.size.width {
        return out;
    }
    inputs.known_dimensions.width = Some(width);
    layout(tree, id, inputs)
}

// --- taffy trait plumbing ----------------------------------------------------

pub(crate) struct ChildIter<'a>(std::slice::Iter<'a, NodeId>);

impl Iterator for ChildIter<'_> {
    type Item = NodeId;
    fn next(&mut self) -> Option<NodeId> {
        self.0.next().copied()
    }
}

impl TraversePartialTree for BoxTree {
    type ChildIter<'a> = ChildIter<'a>;

    fn child_ids(&self, parent: NodeId) -> ChildIter<'_> {
        ChildIter(self.node(parent).children.iter())
    }

    fn child_count(&self, parent: NodeId) -> usize {
        self.node(parent).children.len()
    }

    fn get_child_id(&self, parent: NodeId, index: usize) -> NodeId {
        self.node(parent).children[index]
    }
}

impl LayoutPartialTree for BoxTree {
    type CoreContainerStyle<'a> = ContainerStyle<'a>;
    type CustomIdent = String;

    fn get_core_container_style(&self, id: NodeId) -> ContainerStyle<'_> {
        let node = self.node(id);
        ContainerStyle {
            style: &node.taffy,
            transformed: node.style.contains_out_of_flow() || self.holds_all == Some(id),
        }
    }

    fn resolve_calc_value(&self, val: CalcHandle, basis: f32) -> f32 {
        let index = (val.to_bits() >> 3) as usize;
        self.calcs
            .get(index.wrapping_sub(1))
            .map_or(0.0, |c| c.resolve(basis))
    }

    fn set_unrounded_layout(&mut self, id: NodeId, layout: &Layout) {
        self.node_mut(id).layout = *layout;
    }

    fn compute_child_layout(&mut self, id: NodeId, inputs: TaffyInput) -> LayoutOutput {
        self.compute_node(id, inputs, None)
    }
}

/// A box's taffy style as a containing block: a transformed box (CSS
/// Transforms §2), and one with a `filter`, `contain: paint` or the like, is the containing block of its absolutely positioned and
/// fixed descendants. Everything else is the taffy style's.
#[derive(Clone, Copy)]
pub(crate) struct ContainerStyle<'a> {
    style: &'a taffy::Style,
    transformed: bool,
}

impl CoreStyle for ContainerStyle<'_> {
    type CustomIdent = String;

    fn is_containing_block(&self) -> taffy::ContainingBlockClaims {
        if self.transformed {
            taffy::ContainingBlockClaims::ALL
        } else {
            self.style.is_containing_block()
        }
    }

    fn box_generation_mode(&self) -> taffy::BoxGenerationMode {
        self.style.box_generation_mode()
    }
    fn is_block(&self) -> bool {
        self.style.is_block()
    }
    fn is_compressible_replaced(&self) -> bool {
        self.style.is_compressible_replaced()
    }
    fn is_replaced(&self) -> bool {
        self.style.is_replaced()
    }
    fn fills_available(&self) -> bool {
        self.style.fills_available()
    }
    fn ratio_of_content(&self) -> bool {
        self.style.ratio_of_content()
    }
    fn automatic_minimum(&self) -> taffy::Size<Option<f32>> {
        self.style.automatic_minimum()
    }
    fn box_sizing(&self) -> taffy::BoxSizing {
        self.style.box_sizing()
    }
    fn direction(&self) -> taffy::Direction {
        self.style.direction()
    }
    fn overflow(&self) -> taffy::Point<taffy::Overflow> {
        self.style.overflow()
    }
    fn scrollbar_width(&self) -> f32 {
        self.style.scrollbar_width()
    }
    fn position(&self) -> taffy::Position {
        self.style.position()
    }
    fn inset(&self) -> taffy::Rect<taffy::LengthPercentageAuto> {
        self.style.inset()
    }
    fn size(&self) -> taffy::Size<taffy::Dimension> {
        self.style.size()
    }
    fn min_size(&self) -> taffy::Size<taffy::LengthPercentageAuto> {
        self.style.min_size()
    }
    fn max_size(&self) -> taffy::Size<taffy::LengthPercentageAuto> {
        self.style.max_size()
    }
    fn aspect_ratio(&self) -> Option<f32> {
        self.style.aspect_ratio()
    }
    fn margin(&self) -> taffy::Rect<taffy::LengthPercentageAuto> {
        self.style.margin()
    }
    fn padding(&self) -> taffy::Rect<taffy::LengthPercentage> {
        self.style.padding()
    }
    fn border(&self) -> taffy::Rect<taffy::LengthPercentage> {
        self.style.border()
    }
    fn contain(&self) -> taffy::Contain {
        self.style.contain()
    }
}

impl LayoutContainingBlock for BoxTree {
    type OofItemStyle<'a> = &'a taffy::Style;

    fn get_oof_item_style(&self, id: NodeId) -> &taffy::Style {
        &self.node(id).taffy
    }

    fn clear_hoisted_children(&mut self, id: NodeId) {
        self.node_mut(id).hoisted.clear();
    }

    fn add_hoisted_children(&mut self, id: NodeId, hoisted: &[NodeId]) {
        self.node_mut(id).hoisted.extend_from_slice(hoisted);
    }

    fn get_detailed_layout_info(&self, id: NodeId) -> &taffy::DetailedLayoutInfo<String> {
        self.grids
            .get(&id)
            .unwrap_or(&taffy::DetailedLayoutInfo::None)
    }

    fn prepare_anchored(
        &mut self,
        id: NodeId,
        owner: NodeId,
        option: usize,
        area: taffy::OofPositioningArea,
    ) -> Option<taffy::AnchoredSetup> {
        crate::anchor::prepare(self, id, owner, option, area)
    }

    fn anchored_fits(&mut self, id: NodeId, layout: &Layout) -> bool {
        crate::anchor::fits(self, id, layout)
    }
}

impl CacheTree for BoxTree {
    fn cache_get(&self, id: NodeId, inputs: &TaffyInput) -> Option<LayoutOutput> {
        self.node(id).cache.as_ref()?.get(inputs)
    }

    fn cache_store(&mut self, id: NodeId, inputs: &TaffyInput, output: LayoutOutput) {
        let node = self.node_mut(id);
        if !matches!(node.kind, BoxKind::Kept(_)) {
            let cache = node.cache.get_or_insert_with(|| Box::new(Cache::new()));
            cache.store(inputs, output);
        }
    }

    fn cache_clear(&mut self, id: NodeId) {
        self.node_mut(id).cache = None;
    }
}

impl LayoutBlockContainer for BoxTree {
    type BlockContainerStyle<'a> = &'a taffy::Style;
    type BlockItemStyle<'a> = &'a taffy::Style;

    fn get_block_container_style(&self, id: NodeId) -> &taffy::Style {
        &self.node(id).taffy
    }

    fn get_block_child_style(&self, id: NodeId) -> &taffy::Style {
        &self.node(id).taffy
    }

    fn compute_block_child_layout(
        &mut self,
        id: NodeId,
        inputs: TaffyInput,
        ctx: Option<&mut BlockContext<'_>>,
    ) -> LayoutOutput {
        self.compute_node(id, inputs, ctx)
    }
}

impl LayoutFlexboxContainer for BoxTree {
    type FlexboxContainerStyle<'a> = &'a taffy::Style;
    type FlexboxItemStyle<'a> = &'a taffy::Style;

    fn get_flexbox_container_style(&self, id: NodeId) -> &taffy::Style {
        &self.node(id).taffy
    }

    fn get_flexbox_child_style(&self, id: NodeId) -> &taffy::Style {
        &self.node(id).taffy
    }
}

impl LayoutGridContainer for BoxTree {
    type GridContainerStyle<'a> = &'a taffy::Style;
    type GridItemStyle<'a> = &'a taffy::Style;

    fn get_grid_container_style(&self, id: NodeId) -> &taffy::Style {
        &self.node(id).taffy
    }

    fn get_grid_child_style(&self, id: NodeId) -> &taffy::Style {
        &self.node(id).taffy
    }

    fn set_detailed_grid_info(&mut self, id: NodeId, info: taffy::DetailedGridInfo<String>) {
        self.grids
            .insert(id, taffy::DetailedLayoutInfo::Grid(Box::new(info)));
    }
}

/// Resolve a `position: relative` offset for box `id` placed by our own
/// layout (inline or table) inside a containing block of this content size;
/// percentages of an indefinite height are `auto`.
pub(crate) fn relative_offset(
    tree: &BoxTree,
    id: NodeId,
    width: f32,
    height: Option<f32>,
) -> taffy::Point<f32> {
    let style = &tree.node(id).taffy;
    if style.position != taffy::Position::Relative {
        return taffy::Point::ZERO;
    }
    let calc = |v, b| tree.resolve_calc_value(v, b);
    let left = style.inset.left.maybe_resolve(Some(width), calc);
    let right = style.inset.right.maybe_resolve(Some(width), calc);
    let top = style.inset.top.maybe_resolve(height, calc);
    let bottom = style.inset.bottom.maybe_resolve(height, calc);
    taffy::Point {
        x: left.or(right.map(|r| -r)).unwrap_or(0.0),
        y: top.or(bottom.map(|b| -b)).unwrap_or(0.0),
    }
}

/// Whether taffy treats this box as out of flow (absolute/fixed).
pub(crate) fn is_out_of_flow(style: &taffy::Style) -> bool {
    style.position().is_out_of_flow()
}
