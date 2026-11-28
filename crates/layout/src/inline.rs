//! Inline formatting contexts: line breaking, alignment and baselines.
//!
//! An IFC is a taffy node whose layout is computed here. Its taffy children
//! are the atomic inlines (`<img>`, inline-block, …), floats and absolutely
//! positioned boxes that occur in its inline content; everything else (text,
//! inline boxes, `<br>`) lives in [`InlineContent`].

use std::sync::Arc;

use lumen_common::dom::NodeId as DomId;
use lumen_common::style::{ComputedStyle, LengthPercentage, TextAlign, VerticalAlign, WhiteSpace};
use lumen_common::text::{FontMetrics, ShapedGlyph};
use taffy::{
    AvailableSpace, AxisStaticEdge, AxisStaticPosition, Baselines, BlockContext,
    BlockFormattingContext, CollapsibleMarginSet, FloatInsets, Layout, LayoutOutput,
    LayoutPartialTree, MaybeMath, MaybeResolve, NodeId, OofCandidate, OofCandidates,
    OofPositioningArea, RequestedAxis, ResolveOrZero, RunMode, ScrollableOverflow, SizingMode,
};

use crate::tree::{BoxKind, BoxTree, TaffyInput, relative_offset};

/// Tolerance for "fits on the line" comparisons.
const EPS: f32 = 0.01;

/// Vertical font data used for line-box construction.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct FontInfo {
    pub ascent: f32,
    pub descent: f32,
    pub x_height: f32,
    pub font_size: f32,
    pub line_height: f32,
}

impl FontInfo {
    pub fn new(m: &FontMetrics, style: &ComputedStyle) -> FontInfo {
        FontInfo {
            ascent: m.ascent,
            descent: m.descent,
            x_height: m.x_height,
            font_size: style.font_size,
            line_height: style.line_height_px(),
        }
    }

    fn half_leading(&self) -> f32 {
        (self.line_height - (self.ascent + self.descent)) / 2.0
    }

    /// Extent above the baseline of this font's inline box (incl. half-leading).
    pub fn above(&self) -> f32 {
        self.ascent + self.half_leading()
    }

    /// Extent below the baseline (incl. half-leading).
    pub fn below(&self) -> f32 {
        self.descent + self.half_leading()
    }
}

/// A non-atomic inline box (`<span>`, `<a>`, …).
#[derive(Debug)]
pub(crate) struct InlineBox {
    pub dom: DomId,
    pub style: Arc<ComputedStyle>,
    pub parent: Option<u32>,
    /// Has its start (left) edges in this IFC (false for a continuation after a block split).
    pub start_edge: bool,
    /// Has its end (right) edges in this IFC.
    pub end_edge: bool,
    pub font: FontInfo,
    /// Baseline shift (y up) relative to the root inline box baseline.
    pub shift: f32,
}

/// An unbreakable piece of a text run.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Seg {
    pub start: u32,
    pub end: u32,
    /// Start of the trailing hangable spaces (`end` if none hang).
    pub ws_start: u32,
    pub width: f32,
    /// Width of the trailing hangable spaces.
    pub trail: f32,
    /// Number of U+0020 in the segment (justification opportunities).
    pub spaces: u32,
    pub trail_spaces: u32,
    pub break_after: bool,
}

/// White-space-processed, shaped text of one DOM text node (or generated text).
#[derive(Debug)]
pub(crate) struct TextRun {
    /// The text node (or the list item element for generated marker text).
    pub dom: DomId,
    pub generated: bool,
    pub parent: Option<u32>,
    pub shift: f32,
    pub style: Arc<ComputedStyle>,
    pub text: String,
    /// `(processed offset, source offset)` checkpoints.
    pub map: Vec<(u32, u32)>,
    pub glyphs: Vec<ShapedGlyph>,
    /// Prefix sums of spaced glyph advances (`len = glyphs + 1`).
    pub prefix: Vec<f32>,
    pub metrics: FontMetrics,
    pub segs: Vec<Seg>,
}

impl TextRun {
    /// Index of the first glyph whose cluster starts at or after `byte`.
    pub fn glyph_at(&self, byte: usize) -> usize {
        self.glyphs.partition_point(|g| (g.cluster as usize) < byte)
    }

    pub fn width(&self, start: usize, end: usize) -> f32 {
        self.prefix[self.glyph_at(end)] - self.prefix[self.glyph_at(start)]
    }

    /// Map a processed byte offset back to the source text node.
    pub fn source_offset(&self, p: usize) -> usize {
        if self.generated {
            return 0;
        }
        crate::inline_build::map_offset(&self.map, p)
    }

    fn font(&self) -> FontInfo {
        FontInfo::new(&self.metrics, &self.style)
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Item {
    Text(u32),
    Start(u32),
    End(u32),
    Atomic { node: NodeId, parent: Option<u32> },
    Float { node: NodeId, parent: Option<u32> },
    Abs { node: NodeId, parent: Option<u32> },
    Break { parent: Option<u32> },
}

/// Content of an inline formatting context plus the result of its last full layout.
#[derive(Debug)]
pub(crate) struct InlineContent {
    pub items: Vec<Item>,
    pub boxes: Vec<InlineBox>,
    pub texts: Vec<TextRun>,
    /// The root inline box's font (the strut).
    pub strut: FontInfo,
    pub text_align: TextAlign,
    pub text_indent: LengthPercentage,
    pub white_space: WhiteSpace,
    /// Whether this IFC holds the container's first formatted line.
    pub indent_applies: bool,
    pub result: Option<InlineResult>,
}

impl InlineContent {
    pub fn new(strut: FontInfo, container: &ComputedStyle) -> InlineContent {
        InlineContent {
            items: Vec::new(),
            boxes: Vec::new(),
            texts: Vec::new(),
            strut,
            text_align: container.text_align,
            text_indent: container.text_indent,
            white_space: container.white_space,
            indent_applies: true,
            result: None,
        }
    }

    fn parent_font(&self, parent: Option<u32>) -> (FontInfo, f32) {
        match parent {
            Some(b) => (self.boxes[b as usize].font, self.boxes[b as usize].shift),
            None => (self.strut, 0.0),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum PieceKind {
    Text { run: u32, seg: u32 },
    Start(u32),
    End(u32),
    Atomic(u32),
    Float { node: NodeId, parent: Option<u32> },
    Abs { node: NodeId, parent: Option<u32> },
    Break { parent: Option<u32> },
}

/// A line-breaking unit.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Piece {
    pub kind: PieceKind,
    pub width: f32,
    pub trail: f32,
    pub break_before: bool,
    pub break_after: bool,
    /// Placed x (content-box coordinates).
    pub x: f32,
    /// Trailing spaces hang at the end of the line (excluded from the fragment).
    pub trim: bool,
    placed: bool,
}

impl Piece {
    fn new(kind: PieceKind, width: f32) -> Piece {
        Piece {
            kind,
            width,
            trail: 0.0,
            break_before: false,
            break_after: false,
            x: 0.0,
            trim: false,
            placed: false,
        }
    }
}

/// An atomic inline's measured box.
#[derive(Clone, Debug)]
pub(crate) struct Atom {
    pub node: NodeId,
    pub parent: Option<u32>,
    pub size: taffy::Size<f32>,
    pub margin: taffy::Rect<f32>,
    pub border: taffy::Rect<f32>,
    pub padding: taffy::Rect<f32>,
    /// Baseline from the border-box top; `None` = bottom margin edge.
    pub baseline: Option<f32>,
    pub valign: VerticalAlign,
    candidates: OofCandidates,
}

impl Atom {
    fn margin_height(&self) -> f32 {
        self.size.height + self.margin.top + self.margin.bottom
    }

    /// Extents of the margin box above/below its baseline.
    fn above_below(&self) -> (f32, f32) {
        let h = self.margin_height();
        match self.baseline {
            Some(b) => (self.margin.top + b, h - self.margin.top - b),
            None => (h, 0.0),
        }
    }
}

/// One line box.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LineOut {
    pub start: u32,
    pub end: u32,
    /// Top of the line box (content-box coordinates).
    pub top: f32,
    pub height: f32,
    /// Root baseline y (content-box coordinates).
    pub baseline: f32,
    /// Extra advance per justification opportunity.
    pub extra: f32,
}

/// Result of the last full layout of an IFC.
#[derive(Debug, Default)]
pub(crate) struct InlineResult {
    pub pieces: Vec<Piece>,
    pub atoms: Vec<Atom>,
    pub lines: Vec<LineOut>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Sizing {
    Min,
    Max,
    Definite(f32),
}

impl Sizing {
    fn basis(self) -> Option<f32> {
        match self {
            Sizing::Definite(w) => Some(w),
            _ => None,
        }
    }
}

fn lp(v: LengthPercentage, basis: Option<f32>) -> f32 {
    v.resolve(basis.unwrap_or(0.0))
}

fn lpa(v: lumen_common::style::LengthPercentageAuto, basis: Option<f32>) -> f32 {
    v.resolve(basis.unwrap_or(0.0)).unwrap_or(0.0)
}

fn input(
    known: taffy::Size<Option<f32>>,
    parent: taffy::Size<Option<f32>>,
    avail: taffy::Size<AvailableSpace>,
    run_mode: RunMode,
) -> TaffyInput {
    TaffyInput {
        known_dimensions: known,
        known_dimensions_are_definite: taffy::Size {
            width: true,
            height: true,
        },
        parent_size: parent,
        available_space: avail,
        sizing_mode: SizingMode::InherentSize,
        axis: RequestedAxis::Both,
        run_mode,
        vertical_margins_are_collapsible: taffy::Line::FALSE,
    }
}

fn edges(
    tree: &BoxTree,
    node: NodeId,
    basis: Option<f32>,
) -> (taffy::Rect<f32>, taffy::Rect<f32>, taffy::Rect<f32>) {
    let s = &tree.node(node).taffy;
    let calc = |_, _| 0.0;
    let margin = s.margin.resolve_or_zero(basis, calc);
    let border = s.border.resolve_or_zero(basis, calc);
    let padding = s.padding.resolve_or_zero(basis, calc);
    (margin, border, padding)
}

/// Lay out an atomic inline (or measure a float for intrinsic sizing).
///
/// Definite sizing always runs a full layout: taffy's measurement cache keeps
/// only sizes, and baseline alignment needs the atom's baselines.
fn measure_atom(tree: &mut BoxTree, node: NodeId, parent: Option<u32>, sizing: Sizing) -> Atom {
    let basis = sizing.basis();
    let (margin, border, padding) = edges(tree, node, basis);
    let (avail, run_mode) = match sizing {
        Sizing::Definite(w) => (
            AvailableSpace::Definite((w - margin.left - margin.right).max(0.0)),
            RunMode::PerformLayout,
        ),
        Sizing::Min => (AvailableSpace::MinContent, RunMode::ComputeSize),
        Sizing::Max => (AvailableSpace::MaxContent, RunMode::ComputeSize),
    };
    let out = tree.compute_node(
        node,
        input(
            taffy::Size::NONE,
            taffy::Size {
                width: basis,
                height: None,
            },
            taffy::Size {
                width: avail,
                height: AvailableSpace::MaxContent,
            },
            run_mode,
        ),
        None,
    );
    let n = tree.node(node);
    let clips =
        n.taffy.overflow.x.is_scroll_container() || n.taffy.overflow.y.is_scroll_container();
    let baseline = match &n.kind {
        BoxKind::Replaced(_) => None,
        _ if clips => None,
        BoxKind::Inline(_) | BoxKind::Block => out.baselines.last.or(out.baselines.first),
        _ => out.baselines.first,
    };
    Atom {
        node,
        parent,
        size: out.size,
        margin,
        border,
        padding,
        baseline,
        valign: n.style.vertical_align,
        candidates: out.oof_candidates,
    }
}

/// Inline-axis start/end widths of an inline box (margin + border + padding).
fn box_edges(b: &InlineBox, basis: Option<f32>) -> (f32, f32) {
    let s = &b.style;
    let start = if b.start_edge {
        lpa(s.margin.left, basis) + s.border_width.left + lp(s.padding.left, basis)
    } else {
        0.0
    };
    let end = if b.end_edge {
        lpa(s.margin.right, basis) + s.border_width.right + lp(s.padding.right, basis)
    } else {
        0.0
    };
    (start, end)
}

/// Turn the content into line-breaking pieces, measuring atomics/floats for `sizing`.
fn build_pieces(
    tree: &mut BoxTree,
    ic: &InlineContent,
    sizing: Sizing,
    atoms: &mut Vec<Atom>,
) -> Vec<Piece> {
    let basis = sizing.basis();
    let mut pieces: Vec<Piece> =
        Vec::with_capacity(ic.items.len() + ic.texts.iter().map(|t| t.segs.len()).sum::<usize>());
    // Moves the preceding break opportunity after a "transparent" piece.
    fn transparent(pieces: &mut [Piece], mut p: Piece) -> Piece {
        if let Some(last) = pieces.last_mut() {
            p.break_after = last.break_after;
            last.break_after = false;
        }
        p
    }
    for item in &ic.items {
        match *item {
            Item::Text(r) => {
                for (si, seg) in ic.texts[r as usize].segs.iter().enumerate() {
                    let mut p = Piece::new(
                        PieceKind::Text {
                            run: r,
                            seg: si as u32,
                        },
                        seg.width,
                    );
                    p.trail = seg.trail;
                    p.break_after = seg.break_after;
                    pieces.push(p);
                }
            }
            Item::Start(b) => {
                let (start, _) = box_edges(&ic.boxes[b as usize], basis);
                pieces.push(Piece::new(PieceKind::Start(b), start));
            }
            Item::End(b) => {
                let (_, end) = box_edges(&ic.boxes[b as usize], basis);
                let p = transparent(&mut pieces, Piece::new(PieceKind::End(b), end));
                pieces.push(p);
            }
            Item::Atomic { node, parent } => {
                let atom = measure_atom(tree, node, parent, sizing);
                let wraps = parent
                    .map_or(ic.white_space, |b| ic.boxes[b as usize].style.white_space)
                    .wraps();
                let mut p = Piece::new(
                    PieceKind::Atomic(atoms.len() as u32),
                    atom.size.width + atom.margin.left + atom.margin.right,
                );
                p.break_before = wraps;
                p.break_after = wraps;
                atoms.push(atom);
                pieces.push(p);
            }
            Item::Float { node, parent } => {
                // Floats take no inline space; intrinsic sizing needs their width.
                let width = match sizing {
                    Sizing::Definite(_) => 0.0,
                    _ => {
                        let a = measure_atom(tree, node, parent, sizing);
                        a.size.width + a.margin.left + a.margin.right
                    }
                };
                let p = transparent(
                    &mut pieces,
                    Piece::new(PieceKind::Float { node, parent }, width),
                );
                pieces.push(p);
            }
            Item::Abs { node, parent } => {
                let p = transparent(
                    &mut pieces,
                    Piece::new(PieceKind::Abs { node, parent }, 0.0),
                );
                pieces.push(p);
            }
            Item::Break { parent } => pieces.push(Piece::new(PieceKind::Break { parent }, 0.0)),
        }
    }
    pieces
}

fn indent(ic: &InlineContent, basis: Option<f32>) -> f32 {
    if ic.indent_applies {
        lp(ic.text_indent, basis)
    } else {
        0.0
    }
}

/// Min-content inline size: the widest unbreakable sequence.
fn min_content(tree: &mut BoxTree, ic: &InlineContent) -> f32 {
    let mut atoms = Vec::new();
    let pieces = build_pieces(tree, ic, Sizing::Min, &mut atoms);
    let mut best = 0.0f32;
    let mut cur = indent(ic, None).max(0.0);
    let mut trail = 0.0f32;
    for (i, p) in pieces.iter().enumerate() {
        if i > 0 && (pieces[i - 1].break_after || p.break_before) {
            best = best.max(cur - trail);
            cur = 0.0;
            trail = 0.0;
        }
        match p.kind {
            PieceKind::Float { .. } => best = best.max(p.width),
            PieceKind::Break { .. } => {
                best = best.max(cur - trail);
                cur = 0.0;
                trail = 0.0;
            }
            PieceKind::Text { .. } => {
                cur += p.width;
                trail = p.trail;
            }
            PieceKind::End(_) | PieceKind::Abs { .. } => cur += p.width,
            _ => {
                cur += p.width;
                trail = 0.0;
            }
        }
    }
    best.max(cur - trail)
}

/// Max-content inline size: the widest forced line.
fn max_content(tree: &mut BoxTree, ic: &InlineContent) -> f32 {
    let mut atoms = Vec::new();
    let pieces = build_pieces(tree, ic, Sizing::Max, &mut atoms);
    let mut best = 0.0f32;
    let mut cur = indent(ic, None).max(0.0);
    let mut trail = 0.0f32;
    for p in &pieces {
        match p.kind {
            PieceKind::Break { .. } => {
                best = best.max(cur - trail);
                cur = 0.0;
                trail = 0.0;
            }
            PieceKind::Text { .. } => {
                cur += p.width;
                trail = p.trail;
            }
            PieceKind::End(_) | PieceKind::Abs { .. } => cur += p.width,
            _ => {
                cur += p.width;
                trail = 0.0;
            }
        }
    }
    best.max(cur - trail)
}

/// Layout entry point for IFC nodes (mirrors taffy's leaf sizing rules).
pub(crate) fn compute_inline(
    tree: &mut BoxTree,
    id: NodeId,
    inputs: TaffyInput,
    ctx: Option<&mut BlockContext<'_>>,
) -> LayoutOutput {
    let idx = usize::from(id);
    let kind = std::mem::replace(&mut tree.nodes[idx].kind, BoxKind::Block);
    let BoxKind::Inline(mut ic) = kind else {
        unreachable!("compute_inline on a non-inline box")
    };
    let output = compute_inline_inner(tree, id, &mut ic, inputs, ctx);
    tree.nodes[idx].kind = BoxKind::Inline(ic);
    output
}

fn compute_inline_inner(
    tree: &mut BoxTree,
    id: NodeId,
    ic: &mut InlineContent,
    inputs: TaffyInput,
    ctx: Option<&mut BlockContext<'_>>,
) -> LayoutOutput {
    let style = &tree.node(id).taffy;
    let calc = |_, _| 0.0;
    let parent = inputs.parent_size;
    let padding = style.padding.resolve_or_zero(parent.width, calc);
    let border = style.border.resolve_or_zero(parent.width, calc);
    let inset = padding + border;
    let pb = inset.sum_axes();
    let adjust = if style.box_sizing == taffy::BoxSizing::ContentBox {
        pb
    } else {
        taffy::Size::ZERO
    };
    let (node_size, min_size, max_size) = if inputs.sizing_mode == SizingMode::InherentSize {
        (
            style.size.maybe_resolve(parent, calc).maybe_add(adjust),
            style.min_size.maybe_resolve(parent, calc).maybe_add(adjust),
            style.max_size.maybe_resolve(parent, calc).maybe_add(adjust),
        )
    } else {
        (taffy::Size::NONE, taffy::Size::NONE, taffy::Size::NONE)
    };
    let is_scroll =
        style.overflow.x.is_scroll_container() || style.overflow.y.is_scroll_container();
    let known = inputs.known_dimensions.or(node_size);

    let border_w = match known.width {
        Some(w) => w,
        None => {
            let content = match inputs.available_space.width {
                AvailableSpace::Definite(a) => {
                    let a = (a - pb.width).max(0.0);
                    let max = max_content(tree, ic);
                    if max <= a {
                        max
                    } else {
                        a.max(min_content(tree, ic))
                    }
                }
                AvailableSpace::MinContent => min_content(tree, ic),
                AvailableSpace::MaxContent => max_content(tree, ic),
            };
            content + pb.width
        }
    }
    .maybe_clamp(min_size.width, max_size.width)
    .max(pb.width);
    let content_w = (border_w - pb.width).max(0.0);

    if inputs.run_mode == RunMode::ComputeSize && inputs.axis == RequestedAxis::Horizontal {
        return LayoutOutput::from_outer_size(taffy::Size {
            width: border_w,
            height: 0.0,
        });
    }
    if inputs.run_mode == RunMode::ComputeSize
        && let Some(h) = known.height
    {
        return LayoutOutput::from_outer_size(taffy::Size {
            width: border_w,
            height: h.max(pb.height),
        });
    }

    let perform = inputs.run_mode == RunMode::PerformLayout;
    let mut candidates = OofCandidates::new();
    let lines = match ctx {
        Some(ctx) if perform && !is_scroll => {
            let mut lines = layout_lines(
                tree,
                id,
                ic,
                content_w,
                inset,
                inputs.run_mode,
                ctx,
                &mut candidates,
            );
            lines.floats_bottom = None;
            lines
        }
        _ => {
            let mut bfc = BlockFormattingContext::new();
            let mut ctx = bfc.root_block_context();
            ctx.set_width(border_w);
            layout_lines(
                tree,
                id,
                ic,
                content_w,
                inset,
                inputs.run_mode,
                &mut ctx,
                &mut candidates,
            )
        }
    };
    let mut content_h = lines.height;
    if let Some(fb) = lines.floats_bottom {
        // A BFC root grows to contain its floats.
        content_h = content_h.max(fb - inset.top);
    }
    let border_h = known
        .height
        .unwrap_or(content_h + pb.height)
        .maybe_clamp(min_size.height, max_size.height)
        .max(pb.height);

    let first = lines.first_baseline.map(|b| b + inset.top);
    let last = lines.last_baseline.map(|b| b + inset.top);
    let collapses_through = lines.height == 0.0
        && pb.height == 0.0
        && known.height.is_none_or(|h| h == 0.0)
        && min_size.height.is_none_or(|h| h == 0.0)
        && !is_scroll;
    LayoutOutput {
        size: taffy::Size {
            width: border_w,
            height: border_h,
        },
        scrollable_overflow_rect: ScrollableOverflow::ZERO,
        baselines: Baselines { first, last },
        top_margin: CollapsibleMarginSet::ZERO,
        bottom_margin: CollapsibleMarginSet::ZERO,
        margins_can_collapse_through: collapses_through,
        oof_candidates: if perform {
            candidates
        } else {
            OofCandidates::NONE
        },
        oof_positioning_area: perform.then(|| OofPositioningArea {
            size: taffy::Size {
                width: (border_w - border.left - border.right).max(0.0),
                height: (border_h - border.top - border.bottom).max(0.0),
            },
            offset: taffy::Point {
                x: border.left,
                y: border.top,
            },
        }),
    }
}

struct Lines {
    height: f32,
    first_baseline: Option<f32>,
    last_baseline: Option<f32>,
    /// Bottom of floats placed in this (own) BFC, from the border-box top.
    floats_bottom: Option<f32>,
}

/// A float-avoiding line slot in content-box coordinates.
#[derive(Clone, Copy)]
struct Slot {
    x: f32,
    width: f32,
    segment: Option<usize>,
}

fn find_slot(
    ctx: &BlockContext<'_>,
    y: f32,
    height: f32,
    inset: taffy::Rect<f32>,
    content_w: f32,
    after: Option<usize>,
) -> (Slot, f32) {
    if !ctx.has_floats() {
        return (
            Slot {
                x: 0.0,
                width: content_w,
                segment: None,
            },
            y,
        );
    }
    let s = ctx.find_content_slot(y + inset.top, height, taffy::Clear::None, after);
    (
        Slot {
            x: s.x - inset.left,
            width: s.width.min(content_w),
            segment: s.segment_id,
        },
        (s.y - inset.top).max(y),
    )
}

/// Place a float that occurs in inline content at content-box y `y`.
#[allow(clippy::too_many_arguments)]
fn place_float(
    tree: &mut BoxTree,
    id: NodeId,
    node: NodeId,
    y: f32,
    content_w: f32,
    inset: taffy::Rect<f32>,
    run_mode: RunMode,
    ctx: &mut BlockContext<'_>,
    candidates: &mut OofCandidates,
) {
    let (margin, border, padding) = edges(tree, node, Some(content_w));
    let avail = (content_w - margin.left - margin.right).max(0.0);
    let mut out = tree.compute_node(
        node,
        input(
            taffy::Size::NONE,
            taffy::Size {
                width: Some(content_w),
                height: None,
            },
            taffy::Size {
                width: AvailableSpace::Definite(avail),
                height: AvailableSpace::MaxContent,
            },
            run_mode,
        ),
        None,
    );
    let style = &tree.node(node).taffy;
    let direction = match style.float {
        taffy::Float::Right => taffy::FloatDirection::Right,
        _ => taffy::FloatDirection::Left,
    };
    let margin_box = taffy::Size {
        width: out.size.width + margin.left + margin.right,
        height: out.size.height + margin.top + margin.bottom,
    };
    let pos = ctx.place_floated_box(
        u64::from(node),
        margin_box,
        y + inset.top,
        direction,
        style.clear,
        false,
    );
    let rel = relative_offset(
        style,
        taffy::Size {
            width: content_w,
            height: 0.0,
        },
    );
    let location = taffy::Point {
        x: pos.x + margin.left + rel.x,
        y: pos.y + margin.top + rel.y,
    };
    if run_mode == RunMode::PerformLayout {
        let order = tree
            .node(id)
            .children
            .iter()
            .position(|&c| c == node)
            .unwrap_or(0) as u32;
        tree.set_unrounded_layout(
            node,
            &Layout {
                order,
                location,
                size: out.size,
                border,
                padding,
                margin,
                ..Layout::with_order(order)
            },
        );
        out.oof_candidates.translate(location);
        candidates.append(&mut out.oof_candidates);
    }
}

fn piece_parent(ic: &InlineContent, atoms: &[Atom], kind: PieceKind) -> Option<u32> {
    match kind {
        PieceKind::Text { run, .. } => ic.texts[run as usize].parent,
        PieceKind::Start(b) | PieceKind::End(b) => Some(b),
        PieceKind::Atomic(a) => atoms[a as usize].parent,
        PieceKind::Float { parent, .. }
        | PieceKind::Abs { parent, .. }
        | PieceKind::Break { parent } => parent,
    }
}

/// Vertical extent of one line relative to its root baseline (y down).
/// Also records each atom's final baseline shift. Returns `(top, bottom)`.
fn line_extent(
    ic: &InlineContent,
    pieces: &[Piece],
    atoms: &mut [Atom],
    shifts: &mut [f32],
    stamp: &mut [u32],
    line_no: u32,
) -> (f32, f32) {
    let mut top = -ic.strut.above();
    let mut bottom = ic.strut.below();
    let mut include = |shift: f32, above: f32, below: f32| {
        top = top.min(-shift - above);
        bottom = bottom.max(-shift + below);
    };
    let mut edge_aligned: Vec<u32> = Vec::new();
    for p in pieces {
        let mut b = piece_parent(ic, atoms, p.kind);
        while let Some(x) = b {
            if stamp[x as usize] == line_no {
                break;
            }
            stamp[x as usize] = line_no;
            let bx = &ic.boxes[x as usize];
            include(bx.shift, bx.font.above(), bx.font.below());
            b = bx.parent;
        }
        match p.kind {
            PieceKind::Text { run, .. } => {
                let r = &ic.texts[run as usize];
                let f = r.font();
                include(r.shift, f.above(), f.below());
            }
            PieceKind::Atomic(a) => {
                let atom = &atoms[a as usize];
                let (above, below) = atom.above_below();
                let (pf, ps) = ic.parent_font(atom.parent);
                let shift = match atom.valign {
                    VerticalAlign::Top | VerticalAlign::Bottom => {
                        edge_aligned.push(a);
                        continue;
                    }
                    VerticalAlign::Baseline => ps,
                    VerticalAlign::Sub => ps - pf.font_size / 5.0,
                    VerticalAlign::Super => ps + pf.font_size / 3.0,
                    VerticalAlign::Px(v) => ps + v,
                    VerticalAlign::Middle => ps + pf.x_height / 2.0 - (above - below) / 2.0,
                    VerticalAlign::TextTop => ps + pf.ascent - above,
                    VerticalAlign::TextBottom => ps - pf.descent + below,
                };
                shifts[a as usize] = shift;
                include(shift, above, below);
            }
            _ => {}
        }
    }
    for a in edge_aligned {
        let h = atoms[a as usize].margin_height();
        if bottom - top < h {
            if atoms[a as usize].valign == VerticalAlign::Top {
                bottom = top + h;
            } else {
                top = bottom - h;
            }
        }
    }
    (top, bottom)
}

fn is_content(p: &Piece) -> bool {
    match p.kind {
        PieceKind::Text { .. } | PieceKind::Atomic(_) | PieceKind::Break { .. } => true,
        PieceKind::Start(_) | PieceKind::End(_) => p.width != 0.0,
        PieceKind::Float { .. } | PieceKind::Abs { .. } => false,
    }
}

#[allow(clippy::too_many_arguments)]
fn layout_lines(
    tree: &mut BoxTree,
    id: NodeId,
    ic: &mut InlineContent,
    content_w: f32,
    inset: taffy::Rect<f32>,
    run_mode: RunMode,
    ctx: &mut BlockContext<'_>,
    candidates: &mut OofCandidates,
) -> Lines {
    let perform = run_mode == RunMode::PerformLayout;
    ctx.apply_content_box_inset(FloatInsets::new(inset.left, inset.right));
    let mut atoms = Vec::new();
    let mut pieces = build_pieces(tree, ic, Sizing::Definite(content_w), &mut atoms);
    let n = pieces.len();
    let first_indent = indent(ic, Some(content_w));
    let strut_h = ic.strut.line_height.max(ic.strut.ascent + ic.strut.descent);
    let mut shifts = vec![0.0f32; atoms.len()];
    let mut stamp = vec![u32::MAX; ic.boxes.len()];
    let mut lines: Vec<LineOut> = Vec::new();
    let mut first_baseline = None;
    let mut last_baseline = None;
    let mut y = 0.0f32;
    let mut first_line = true;
    let mut i = 0usize;

    while i < n {
        let mut after = None;
        let mut attempts = 0;
        let (end, slot, avail, forced) = loop {
            let (mut slot, slot_y) = find_slot(ctx, y, strut_h, inset, content_w, after);
            y = slot_y;
            let ind = if first_line { first_indent } else { 0.0 };
            let mut avail = slot.width - ind;
            let mut w = 0.0f32;
            let mut last_bp: Option<usize> = None;
            let mut j = i;
            let mut forced = false;
            let end = loop {
                if j == n {
                    break n;
                }
                if j > i && (pieces[j - 1].break_after || pieces[j].break_before) {
                    last_bp = Some(j);
                }
                let p = pieces[j];
                if let Some(bp) = last_bp
                    && p.width > 0.0
                    && w + p.width - p.trail > avail + EPS
                {
                    break bp;
                }
                match p.kind {
                    PieceKind::Break { .. } => {
                        forced = true;
                        break j + 1;
                    }
                    PieceKind::Float { node, .. } if !pieces[j].placed => {
                        pieces[j].placed = true;
                        place_float(
                            tree, id, node, y, content_w, inset, run_mode, ctx, candidates,
                        );
                        slot = find_slot(ctx, y, strut_h, inset, content_w, None).0;
                        avail = slot.width - ind;
                    }
                    _ => {}
                }
                w += p.width;
                j += 1;
            };
            let used: f32 = pieces[i..end].iter().map(|p| p.width).sum();
            let narrowed = slot.segment.is_some() && slot.width < content_w - EPS;
            if used - hang_width(&pieces[i..end]) > avail + EPS && narrowed && attempts < 64 {
                attempts += 1;
                after = slot.segment;
                continue;
            }
            break (end, slot, avail, forced);
        };

        // Hanging trailing spaces.
        let mut hang = 0.0;
        let mut hang_spaces = 0u32;
        for k in (i..end).rev() {
            match pieces[k].kind {
                PieceKind::End(_)
                | PieceKind::Float { .. }
                | PieceKind::Abs { .. }
                | PieceKind::Break { .. } => continue,
                PieceKind::Text { run, seg } => {
                    let s = ic.texts[run as usize].segs[seg as usize];
                    if s.trail_spaces > 0 {
                        hang = s.trail;
                        hang_spaces = s.trail_spaces;
                        pieces[k].trim = true;
                    }
                    break;
                }
                _ => break,
            }
        }
        let used: f32 = pieces[i..end].iter().map(|p| p.width).sum::<f32>() - hang;
        let ind = if first_line { first_indent } else { 0.0 };
        let phantom = !pieces[i..end].iter().any(is_content);

        let (top, bottom) = if phantom {
            (0.0, 0.0)
        } else {
            line_extent(
                ic,
                &pieces[i..end],
                &mut atoms,
                &mut shifts,
                &mut stamp,
                lines.len() as u32,
            )
        };
        let height = bottom - top;
        let baseline = y - top;

        // Horizontal alignment.
        let free = (avail - used).max(0.0);
        let mut extra = 0.0;
        let offset = match ic.text_align {
            TextAlign::Start | TextAlign::Left => 0.0,
            TextAlign::End | TextAlign::Right => free,
            TextAlign::Center => free / 2.0,
            TextAlign::Justify => {
                if !forced && end < n && !phantom {
                    let opportunities: u32 = pieces[i..end]
                        .iter()
                        .filter_map(|p| match p.kind {
                            PieceKind::Text { run, seg } => {
                                Some(ic.texts[run as usize].segs[seg as usize].spaces)
                            }
                            _ => None,
                        })
                        .sum::<u32>()
                        - hang_spaces;
                    if opportunities > 0 {
                        extra = free / opportunities as f32;
                    }
                }
                0.0
            }
        };
        let mut x = slot.x + ind + offset;
        for p in &mut pieces[i..end] {
            p.x = x;
            let mut adv = p.width;
            if extra != 0.0
                && let PieceKind::Text { run, seg } = p.kind
            {
                let s = ic.texts[run as usize].segs[seg as usize];
                let spaces = if p.trim {
                    s.spaces - s.trail_spaces
                } else {
                    s.spaces
                };
                adv += extra * spaces as f32;
            }
            x += adv;
        }

        // Place atomics, record out-of-flow static positions.
        for p in &pieces[i..end] {
            match p.kind {
                PieceKind::Atomic(a) if perform => {
                    let atom = &mut atoms[a as usize];
                    let (above, _) = atom.above_below();
                    let margin_top_y = match atom.valign {
                        VerticalAlign::Top => y,
                        VerticalAlign::Bottom => y + height - atom.margin_height(),
                        _ => baseline - shifts[a as usize] - above,
                    };
                    let rel = relative_offset(
                        &tree.node(atom.node).taffy,
                        taffy::Size {
                            width: content_w,
                            height: 0.0,
                        },
                    );
                    let location = taffy::Point {
                        x: inset.left + p.x + atom.margin.left + rel.x,
                        y: inset.top + margin_top_y + atom.margin.top + rel.y,
                    };
                    let order = tree
                        .node(id)
                        .children
                        .iter()
                        .position(|&c| c == atom.node)
                        .unwrap_or(0) as u32;
                    tree.set_unrounded_layout(
                        atom.node,
                        &Layout {
                            order,
                            location,
                            size: atom.size,
                            border: atom.border,
                            padding: atom.padding,
                            margin: atom.margin,
                            ..Layout::with_order(order)
                        },
                    );
                    let mut c = std::mem::take(&mut atom.candidates);
                    c.translate(location);
                    candidates.append(&mut c);
                }
                PieceKind::Abs { node, .. } if perform => {
                    let order = tree
                        .node(id)
                        .children
                        .iter()
                        .position(|&c| c == node)
                        .unwrap_or(0) as u32;
                    candidates.push(OofCandidate {
                        node,
                        order,
                        position: tree.node(node).taffy.position,
                        static_position: taffy::Point {
                            x: AxisStaticPosition::from_edge(
                                inset.left + p.x,
                                AxisStaticEdge::Start,
                            ),
                            y: AxisStaticPosition::from_edge(inset.top + y, AxisStaticEdge::Start),
                        },
                    });
                }
                _ => {}
            }
        }

        if !phantom {
            first_baseline.get_or_insert(baseline);
            last_baseline = Some(baseline);
            first_line = false;
        }
        lines.push(LineOut {
            start: i as u32,
            end: end as u32,
            top: y,
            height,
            baseline,
            extra,
        });
        y += height;
        i = end;
    }

    let floats = ctx.floated_content_height_contribution();
    if perform {
        ic.result = Some(InlineResult {
            pieces,
            atoms,
            lines,
        });
    }
    Lines {
        height: y,
        first_baseline,
        last_baseline,
        floats_bottom: (floats > f32::NEG_INFINITY).then_some(floats),
    }
}

fn hang_width(pieces: &[Piece]) -> f32 {
    for p in pieces.iter().rev() {
        match p.kind {
            PieceKind::End(_)
            | PieceKind::Float { .. }
            | PieceKind::Abs { .. }
            | PieceKind::Break { .. } => continue,
            PieceKind::Text { .. } => return p.trail,
            _ => return 0.0,
        }
    }
    0.0
}
